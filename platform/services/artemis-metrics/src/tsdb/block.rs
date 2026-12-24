//! Immutable blocks on disk: one directory per tenant and time range.
//!
//! - `chunks`: Gorilla chunks. In format 2 they are packed into zstd frames
//!   of about 64 KiB, cut on chunk boundaries; each frame has a header of
//!   compressed length, decoded length and a CRC-32 over both and the
//!   compressed bytes. Format 1 (chunks back to back) is still read.
//! - `index`: symbols (sorted), series (label pairs as symbol ids and their
//!   chunks), postings (series offsets per label pair), the postings table,
//!   and a table of contents with a checksum.
//! - `meta.json`: range, counts, compaction level.
//!
//! Series sent by one agent share their timestamps and sit next to each other
//! in label order, so zstd over a frame finds what Gorilla, compressing each
//! series alone, cannot: on the hub's data 1.94 → ~0.3 B/sample.
//!
//! The workspace forbids unsafe code, so blocks are read with positioned
//! reads (`read_at`) rather than memory maps; the page cache still holds the
//! files. The heap keeps one offset per symbol and one entry per label pair.
//! A block is written into `<name>.tmp` and renamed, so a crash leaves no
//! half-written block behind.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    fs,
    io::{BufReader, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use artemis_protocol::remote_write::Label;
use artemis_vault::{File, Writer as FileWriter};
use serde::{Deserialize, Serialize};

use super::chunk::{Chunk, Iter};
use crate::engine::Matcher;

const MAGIC: &[u8; 8] = b"ARTIDX01";
const TOC_BYTES: u64 = 4 * 8 + 4;
/// The format new blocks are written in.
pub const VERSION: u32 = 2;
/// A frame is closed once the next chunk would take it past this.
const FRAME_TARGET: usize = 64 << 10;
/// Compressed length, decoded length, CRC-32.
const FRAME_HEADER: usize = 12;
/// A decoded length above this is a damaged header, not a frame.
const FRAME_MAX: usize = 16 << 20;
const ZSTD_LEVEL: i32 = 3;
/// Decoded frames an open block keeps for neighbouring reads.
const CACHE_BYTES: usize = 512 << 10;

#[derive(Debug, thiserror::Error)]
pub enum BlockError {
    #[error("block I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("block corrupt: {0}")]
    Corrupt(&'static str),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Meta {
    pub version: u32,
    pub tenant: String,
    /// Inclusive range of the samples it holds, in milliseconds.
    pub min_time: i64,
    pub max_time: i64,
    pub series: u64,
    pub samples: u64,
    pub chunks: u64,
    pub level: u32,
    /// Written from samples that arrived after their range was cut: it may
    /// overlap other blocks, and is not a leftover source of a compaction.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub out_of_order: bool,
}

/// One chunk of a series as the index lists it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChunkMeta {
    pub min_time: i64,
    pub max_time: i64,
    pub count: u16,
    /// File offset of the zstd frame holding the chunk (format 2), or `None`
    /// in format 1, where `offset` is the chunk's own file offset.
    pub frame: Option<u64>,
    /// Offset of the chunk in its decoded frame (format 2) or in the file.
    pub offset: u64,
    pub len: u32,
}

fn put_uvarint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_varint(out: &mut Vec<u8>, v: i64) {
    put_uvarint(out, ((v << 1) ^ (v >> 63)) as u64);
}

struct Cursor<'a> {
    data: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn uvarint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *self.data.get(self.at)?;
            self.at += 1;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    fn varint(&mut self) -> Option<i64> {
        let raw = self.uvarint()?;
        Some(((raw >> 1) as i64) ^ -((raw & 1) as i64))
    }
}

/// Samples of one series to write, as `(t, v)` in time order.
pub struct SeriesData {
    pub labels: Vec<Label>,
    pub samples: Vec<(i64, f64)>,
}

/// Streams a block to disk: series must be added in label order. The index
/// is buffered in a temporary file except for the postings, which hold one
/// `u64` per (series, label pair).
pub struct Writer {
    parent: PathBuf,
    tmp: PathBuf,
    tenant: String,
    level: u32,
    out_of_order: bool,
    version: u32,
    chunks: FileWriter,
    /// Bytes written to `chunks` so far.
    chunk_offset: u64,
    /// The open frame's decoded bytes (format 2).
    frame: Vec<u8>,
    series: FileWriter,
    series_len: u64,
    symbols: Vec<String>,
    symbol_ids: HashMap<String, u64>,
    postings: BTreeMap<(u64, u64), Vec<u64>>,
    last: Option<Vec<Label>>,
    min_time: i64,
    max_time: i64,
    counts: (u64, u64, u64),
}

impl Writer {
    /// `symbols` must hold every label name and value that will be added.
    pub fn new(
        parent: &Path,
        tenant: &str,
        level: u32,
        symbols: BTreeSet<String>,
    ) -> Result<Self, BlockError> {
        Self::with_version(parent, tenant, level, symbols, VERSION)
    }

    /// A level-0 block of samples that arrived after their range was cut.
    pub fn new_out_of_order(
        parent: &Path,
        tenant: &str,
        symbols: BTreeSet<String>,
    ) -> Result<Self, BlockError> {
        let mut writer = Self::with_version(parent, tenant, 0, symbols, VERSION)?;
        writer.out_of_order = true;
        Ok(writer)
    }

    fn with_version(
        parent: &Path,
        tenant: &str,
        level: u32,
        symbols: BTreeSet<String>,
        version: u32,
    ) -> Result<Self, BlockError> {
        fs::create_dir_all(parent)?;
        let tmp = parent.join(format!("writing-{}.tmp", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp)?;
        let symbols: Vec<String> = symbols.into_iter().collect();
        let symbol_ids = symbols
            .iter()
            .enumerate()
            .map(|(i, s)| (s.clone(), i as u64))
            .collect();
        Ok(Self {
            parent: parent.to_path_buf(),
            chunks: FileWriter::create(&tmp.join("chunks"))?,
            series: FileWriter::create(&tmp.join("series.tmp"))?,
            tmp,
            tenant: tenant.into(),
            level,
            out_of_order: false,
            version,
            chunk_offset: 0,
            frame: Vec::with_capacity(FRAME_TARGET + 4096),
            series_len: 0,
            symbols,
            symbol_ids,
            postings: BTreeMap::new(),
            last: None,
            min_time: i64::MAX,
            max_time: i64::MIN,
            counts: (0, 0, 0),
        })
    }

    /// Adds a series as chunks already encoded, in time order and not
    /// overlapping: `(min_time, max_time, count, bytes)`.
    pub fn add_chunks(
        &mut self,
        labels: &[Label],
        chunks: &[(i64, i64, u16, &[u8])],
    ) -> Result<(), BlockError> {
        if chunks.is_empty() {
            return Ok(());
        }
        let mut entry = self.begin_series(labels)?;
        put_uvarint(&mut entry, chunks.len() as u64);
        let mut previous = i64::MIN;
        let mut samples = 0u64;
        for (min_time, max_time, count, bytes) in chunks {
            if *min_time <= previous || max_time < min_time {
                return Err(BlockError::Corrupt("chunks not in time order"));
            }
            previous = *max_time;
            self.put_chunk(&mut entry, *min_time, *max_time, *count, bytes)?;
            samples += u64::from(*count);
        }
        self.end_series(labels, entry, chunks[0].0, previous, samples)
    }

    /// Stores one chunk and appends its index entry: min time, span, count,
    /// then (format 2) frame offset and offset in the frame, or (format 1)
    /// file offset, then length.
    fn put_chunk(
        &mut self,
        entry: &mut Vec<u8>,
        min_time: i64,
        max_time: i64,
        count: u16,
        bytes: &[u8],
    ) -> Result<(), BlockError> {
        put_varint(entry, min_time);
        put_uvarint(entry, (max_time - min_time) as u64);
        put_uvarint(entry, u64::from(count));
        if self.version == 1 {
            self.chunks.write_all(bytes)?;
            put_uvarint(entry, self.chunk_offset);
            self.chunk_offset += bytes.len() as u64;
        } else {
            if !self.frame.is_empty() && self.frame.len() + bytes.len() > FRAME_TARGET {
                self.flush_frame()?;
            }
            put_uvarint(entry, self.chunk_offset);
            put_uvarint(entry, self.frame.len() as u64);
            self.frame.extend_from_slice(bytes);
        }
        put_uvarint(entry, bytes.len() as u64);
        self.counts.2 += 1;
        Ok(())
    }

    fn flush_frame(&mut self) -> Result<(), BlockError> {
        if self.frame.is_empty() {
            return Ok(());
        }
        let packed = zstd::bulk::compress(&self.frame, ZSTD_LEVEL)?;
        let header = frame_header(packed.len() as u32, self.frame.len() as u32, &packed);
        self.chunks.write_all(&header)?;
        self.chunks.write_all(&packed)?;
        self.chunk_offset += (FRAME_HEADER + packed.len()) as u64;
        self.frame.clear();
        Ok(())
    }

    fn begin_series(&mut self, labels: &[Label]) -> Result<Vec<u8>, BlockError> {
        let key = |l: &[Label]| -> Vec<(String, String)> {
            l.iter()
                .map(|l| (l.name.clone(), l.value.clone()))
                .collect()
        };
        if self
            .last
            .as_deref()
            .is_some_and(|last| key(last) >= key(labels))
        {
            return Err(BlockError::Corrupt("series not in label order"));
        }
        let mut entry = vec![];
        let offset = self.series_len;
        put_uvarint(&mut entry, labels.len() as u64);
        for l in labels {
            let pair = (
                *self
                    .symbol_ids
                    .get(&l.name)
                    .ok_or(BlockError::Corrupt("label missing from symbols"))?,
                *self
                    .symbol_ids
                    .get(&l.value)
                    .ok_or(BlockError::Corrupt("label missing from symbols"))?,
            );
            put_uvarint(&mut entry, pair.0);
            put_uvarint(&mut entry, pair.1);
            self.postings.entry(pair).or_default().push(offset);
        }
        Ok(entry)
    }

    fn end_series(
        &mut self,
        labels: &[Label],
        entry: Vec<u8>,
        min_time: i64,
        max_time: i64,
        samples: u64,
    ) -> Result<(), BlockError> {
        self.series.write_all(&entry)?;
        self.series_len += entry.len() as u64;
        self.min_time = self.min_time.min(min_time);
        self.max_time = self.max_time.max(max_time);
        self.counts.0 += 1;
        self.counts.1 += samples;
        self.last = Some(labels.to_vec());
        Ok(())
    }

    /// Adds a series' samples, in time order; an empty series is skipped.
    pub fn add(&mut self, labels: &[Label], samples: &[(i64, f64)]) -> Result<(), BlockError> {
        if samples.is_empty() {
            return Ok(());
        }
        let mut entry = self.begin_series(labels)?;
        let parts: Vec<&[(i64, f64)]> = samples
            .chunks(usize::from(super::chunk::MAX_SAMPLES))
            .collect();
        put_uvarint(&mut entry, parts.len() as u64);
        for part in parts {
            let mut chunk = Chunk::new();
            for (t, v) in part {
                if !chunk.append(*t, *v) {
                    return Err(BlockError::Corrupt("samples not in time order"));
                }
            }
            self.put_chunk(
                &mut entry,
                chunk.min_time(),
                chunk.max_time(),
                chunk.len(),
                chunk.bytes(),
            )?;
        }
        self.end_series(
            labels,
            entry,
            samples[0].0,
            samples[samples.len() - 1].0,
            samples.len() as u64,
        )
    }

    /// Writes the index and meta, then renames the block into place.
    pub fn finish(mut self) -> Result<Option<PathBuf>, BlockError> {
        self.flush_frame()?;
        self.chunks.finish()?;
        self.series.finish()?;
        if self.counts.0 == 0 {
            fs::remove_dir_all(&self.tmp)?;
            return Ok(None);
        }
        let mut index = FileWriter::create(&self.tmp.join("index"))?;
        let mut head = Vec::from(&MAGIC[..]);
        let symbols_at = head.len() as u64;
        put_uvarint(&mut head, self.symbols.len() as u64);
        for symbol in &self.symbols {
            put_uvarint(&mut head, symbol.len() as u64);
            head.extend_from_slice(symbol.as_bytes());
        }
        let series_at = head.len() as u64;
        index.write_all(&head)?;
        let series = File::open(&self.tmp.join("series.tmp"))?;
        std::io::copy(
            &mut BufReader::with_capacity(1 << 20, series.reader()),
            &mut index,
        )?;
        drop(series);
        fs::remove_file(self.tmp.join("series.tmp"))?;
        let mut at = series_at + self.series_len;
        let postings_at = at;
        let mut table = vec![];
        let mut buf = vec![];
        for (pair, offsets) in &self.postings {
            buf.clear();
            put_uvarint(&mut buf, offsets.len() as u64);
            let mut previous = 0;
            for offset in offsets {
                // Offsets are relative to the series section in the writer.
                let absolute = offset + series_at;
                put_uvarint(&mut buf, absolute - previous);
                previous = absolute;
            }
            table.push((*pair, at));
            index.write_all(&buf)?;
            at += buf.len() as u64;
        }
        let table_at = at;
        buf.clear();
        put_uvarint(&mut buf, table.len() as u64);
        for ((name, value), offset) in &table {
            put_uvarint(&mut buf, *name);
            put_uvarint(&mut buf, *value);
            put_uvarint(&mut buf, *offset);
        }
        let mut toc = vec![];
        for at in [symbols_at, series_at, postings_at, table_at] {
            toc.extend_from_slice(&at.to_le_bytes());
        }
        toc.extend_from_slice(&crc32fast::hash(&toc).to_le_bytes());
        buf.extend_from_slice(&toc);
        index.write_all(&buf)?;
        index.finish()?;

        let meta = Meta {
            version: self.version,
            tenant: self.tenant.clone(),
            min_time: self.min_time,
            max_time: self.max_time,
            series: self.counts.0,
            samples: self.counts.1,
            chunks: self.counts.2,
            level: self.level,
            out_of_order: self.out_of_order,
        };
        let mut out = fs::File::create(self.tmp.join("meta.json"))?;
        out.write_all(&serde_json::to_vec_pretty(&meta).expect("meta json"))?;
        out.sync_all()?;
        fs::File::open(&self.tmp)?.sync_all()?;
        let mut name = format!(
            "{:016x}-{:016x}-{}",
            self.min_time, self.max_time, self.level
        );
        if self.out_of_order {
            // Unique: it may cover exactly the range of another block.
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            name.push_str(&format!("-ooo-{nanos:x}"));
        }
        let dir = self.parent.join(&name);
        let _ = fs::remove_dir_all(&dir);
        fs::rename(&self.tmp, &dir)?;
        fs::File::open(&self.parent)?.sync_all()?;
        Ok(Some(dir))
    }
}

fn frame_header(packed: u32, decoded: u32, bytes: &[u8]) -> [u8; FRAME_HEADER] {
    let mut header = [0u8; FRAME_HEADER];
    header[0..4].copy_from_slice(&packed.to_le_bytes());
    header[4..8].copy_from_slice(&decoded.to_le_bytes());
    let mut crc = crc32fast::Hasher::new();
    crc.update(&header[0..8]);
    crc.update(bytes);
    header[8..12].copy_from_slice(&crc.finalize().to_le_bytes());
    header
}

/// Decoded frames by file offset, oldest dropped first past `CACHE_BYTES`.
#[derive(Default)]
struct FrameCache {
    frames: HashMap<u64, Arc<Vec<u8>>>,
    order: VecDeque<u64>,
    bytes: usize,
}

impl FrameCache {
    fn insert(&mut self, at: u64, frame: Arc<Vec<u8>>) {
        if frame.len() > CACHE_BYTES || self.frames.contains_key(&at) {
            return;
        }
        while self.bytes + frame.len() > CACHE_BYTES {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some(old) = self.frames.remove(&old) {
                self.bytes -= old.len();
            }
        }
        self.bytes += frame.len();
        self.order.push_back(at);
        self.frames.insert(at, frame);
    }
}

/// Writes a block for `tenant` under `parent` and returns its directory.
/// Series are written in label order; empty series are skipped.
pub fn write(
    parent: &Path,
    tenant: &str,
    level: u32,
    mut series: Vec<SeriesData>,
) -> Result<Option<PathBuf>, BlockError> {
    series.retain(|s| !s.samples.is_empty());
    series.sort_by(|a, b| {
        a.labels
            .iter()
            .map(|l| (&l.name, &l.value))
            .cmp(b.labels.iter().map(|l| (&l.name, &l.value)))
    });
    let symbols = series
        .iter()
        .flat_map(|s| {
            s.labels
                .iter()
                .flat_map(|l| [l.name.clone(), l.value.clone()])
        })
        .collect();
    let mut writer = Writer::new(parent, tenant, level, symbols)?;
    for s in &series {
        writer.add(&s.labels, &s.samples)?;
    }
    writer.finish()
}

/// Merges `blocks` into one block of `level`, a series at a time: the
/// sources are read in label order and a timestamp present in several keeps
/// one sample. The sources are left for the caller to delete.
pub fn compact(
    parent: &Path,
    tenant: &str,
    level: u32,
    blocks: &[&Block],
) -> Result<Option<PathBuf>, BlockError> {
    let mut symbols = BTreeSet::new();
    let mut cursors = vec![];
    for block in blocks {
        let offsets = block.all_series()?;
        for offset in &offsets {
            for l in block.series(*offset)?.0 {
                symbols.insert(l.name);
                symbols.insert(l.value);
            }
        }
        cursors.push((offsets, 0usize));
    }
    let mut writer = Writer::new(parent, tenant, level, symbols)?;
    let key = |l: &[Label]| -> Vec<(String, String)> {
        l.iter()
            .map(|l| (l.name.clone(), l.value.clone()))
            .collect()
    };
    loop {
        let mut current: Vec<(usize, Vec<Label>, Vec<ChunkMeta>)> = vec![];
        for (i, (offsets, at)) in cursors.iter().enumerate() {
            if let Some(offset) = offsets.get(*at) {
                let (labels, metas) = blocks[i].series(*offset)?;
                current.push((i, labels, metas));
            }
        }
        let Some(smallest) = current.iter().map(|(_, l, _)| key(l)).min() else {
            break;
        };
        let mut merged: BTreeMap<i64, f64> = BTreeMap::new();
        let mut labels = None;
        for (i, l, metas) in current {
            if key(&l) != smallest {
                continue;
            }
            merged.extend(blocks[i].samples(&metas, i64::MIN, i64::MAX)?);
            cursors[i].1 += 1;
            labels = Some(l);
        }
        let samples: Vec<(i64, f64)> = merged.into_iter().collect();
        writer.add(&labels.expect("a cursor matched"), &samples)?;
    }
    writer.finish()
}

pub struct Block {
    dir: PathBuf,
    meta: Meta,
    index: File,
    chunks: File,
    /// Byte offset of each symbol's length prefix, in symbol order.
    symbol_offsets: Vec<u64>,
    /// ((name, value), postings offset), sorted by symbol ids.
    table: Vec<((u32, u32), u64)>,
    series_at: u64,
    postings_at: u64,
    cache: Mutex<FrameCache>,
}

impl Block {
    pub fn open(dir: impl AsRef<Path>) -> Result<Self, BlockError> {
        let dir = dir.as_ref().to_path_buf();
        let meta: Meta = serde_json::from_slice(&fs::read(dir.join("meta.json"))?)
            .map_err(|_| BlockError::Corrupt("meta.json"))?;
        if !(1..=VERSION).contains(&meta.version) {
            return Err(BlockError::Corrupt("block version"));
        }
        let index = File::open(&dir.join("index"))?;
        let chunks = File::open(&dir.join("chunks"))?;
        let len = index.len();
        if len < MAGIC.len() as u64 + TOC_BYTES {
            return Err(BlockError::Corrupt("index too short"));
        }
        let mut toc = [0u8; TOC_BYTES as usize];
        index.read_exact_at(&mut toc, len - TOC_BYTES)?;
        let crc = u32::from_le_bytes(toc[32..36].try_into().expect("4 bytes"));
        if crc32fast::hash(&toc[..32]) != crc {
            return Err(BlockError::Corrupt("index table of contents"));
        }
        let at = |i: usize| u64::from_le_bytes(toc[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
        let (symbols_at, series_at, postings_at, table_at) = (at(0), at(1), at(2), at(3));
        if !(symbols_at <= series_at
            && series_at <= postings_at
            && postings_at <= table_at
            && table_at <= len - TOC_BYTES)
        {
            return Err(BlockError::Corrupt("index sections"));
        }
        let read = |from: u64, to: u64| -> Result<Vec<u8>, BlockError> {
            let mut buf = vec![0u8; (to - from) as usize];
            index.read_exact_at(&mut buf, from)?;
            Ok(buf)
        };
        let symbols = read(symbols_at, series_at)?;
        let mut c = Cursor {
            data: &symbols,
            at: 0,
        };
        let n = c.uvarint().ok_or(BlockError::Corrupt("symbols"))? as usize;
        let mut symbol_offsets = Vec::with_capacity(n.min(symbols.len()));
        for _ in 0..n {
            symbol_offsets.push(symbols_at + c.at as u64);
            let len = c.uvarint().ok_or(BlockError::Corrupt("symbols"))? as usize;
            c.at += len;
            if c.at > symbols.len() {
                return Err(BlockError::Corrupt("symbols"));
            }
        }
        let raw = read(table_at, len - TOC_BYTES)?;
        let mut c = Cursor { data: &raw, at: 0 };
        let n = c.uvarint().ok_or(BlockError::Corrupt("postings table"))? as usize;
        let mut table = Vec::with_capacity(n.min(raw.len()));
        for _ in 0..n {
            let mut next = || c.uvarint().ok_or(BlockError::Corrupt("postings table"));
            let name = u32::try_from(next()?).map_err(|_| BlockError::Corrupt("symbol id"))?;
            let value = u32::try_from(next()?).map_err(|_| BlockError::Corrupt("symbol id"))?;
            table.push(((name, value), next()?));
        }
        Ok(Self {
            dir,
            meta,
            index,
            chunks,
            symbol_offsets,
            table,
            series_at,
            postings_at,
            cache: Mutex::new(FrameCache::default()),
        })
    }

    pub fn meta(&self) -> &Meta {
        &self.meta
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Heap bytes the open block holds.
    pub fn heap_bytes(&self) -> usize {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner()).bytes;
        self.symbol_offsets.capacity() * 8 + self.table.capacity() * 16 + cache
    }

    /// The decoded frame at file offset `at`, checked against its CRC.
    fn frame(&self, at: u64) -> Result<Arc<Vec<u8>>, BlockError> {
        if let Some(frame) = self
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .frames
            .get(&at)
        {
            return Ok(Arc::clone(frame));
        }
        let mut header = [0u8; FRAME_HEADER];
        self.chunks
            .read_exact_at(&mut header, at)
            .map_err(|_| BlockError::Corrupt("chunk frame"))?;
        let word = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().expect("4 bytes"));
        let (packed, decoded) = (word(0) as usize, word(4) as usize);
        if packed > FRAME_MAX || decoded > FRAME_MAX {
            return Err(BlockError::Corrupt("chunk frame"));
        }
        let mut bytes = vec![0u8; packed];
        self.chunks
            .read_exact_at(&mut bytes, at + FRAME_HEADER as u64)
            .map_err(|_| BlockError::Corrupt("chunk frame"))?;
        if frame_header(packed as u32, decoded as u32, &bytes) != header {
            return Err(BlockError::Corrupt("chunk frame checksum"));
        }
        let frame = zstd::bulk::decompress(&bytes, decoded)
            .map_err(|_| BlockError::Corrupt("chunk frame"))?;
        if frame.len() != decoded {
            return Err(BlockError::Corrupt("chunk frame"));
        }
        let frame = Arc::new(frame);
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(at, Arc::clone(&frame));
        Ok(frame)
    }

    fn read_varlen(&self, offset: u64, max: usize) -> Result<Vec<u8>, BlockError> {
        let mut buf = vec![0u8; max];
        let n = self.index.read_at(&mut buf, offset)?;
        buf.truncate(n);
        Ok(buf)
    }

    pub fn symbol(&self, id: u32) -> Result<String, BlockError> {
        let offset = *self
            .symbol_offsets
            .get(id as usize)
            .ok_or(BlockError::Corrupt("symbol id"))?;
        let head = self.read_varlen(offset, 10)?;
        let mut c = Cursor { data: &head, at: 0 };
        let len = c.uvarint().ok_or(BlockError::Corrupt("symbol"))? as usize;
        let mut buf = vec![0u8; len];
        self.index.read_exact_at(&mut buf, offset + c.at as u64)?;
        String::from_utf8(buf).map_err(|_| BlockError::Corrupt("symbol utf-8"))
    }

    /// The id of a symbol, by binary search over the sorted symbols.
    pub fn lookup(&self, value: &str) -> Result<Option<u32>, BlockError> {
        let (mut lo, mut hi) = (0usize, self.symbol_offsets.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            match self.symbol(mid as u32)?.as_str().cmp(value) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Ok(Some(mid as u32)),
            }
        }
        Ok(None)
    }

    fn postings(&self, offset: u64) -> Result<Vec<u64>, BlockError> {
        let mut size = 4096usize;
        loop {
            let data = self.read_varlen(offset, size)?;
            let mut c = Cursor { data: &data, at: 0 };
            let parsed = (|| {
                let n = c.uvarint()? as usize;
                let mut out = Vec::with_capacity(n);
                let mut previous = 0u64;
                for _ in 0..n {
                    previous += c.uvarint()?;
                    out.push(previous);
                }
                Some(out)
            })();
            match parsed {
                Some(out) => return Ok(out),
                None if offset + (data.len() as u64) < self.postings_at.max(offset + 1)
                    || data.len() == size =>
                {
                    size *= 4;
                }
                None => return Err(BlockError::Corrupt("postings")),
            }
        }
    }

    /// Every label name of the block's series, from its postings table.
    pub fn label_names(&self) -> Result<Vec<String>, BlockError> {
        let mut ids: Vec<u32> = self.table.iter().map(|((name, _), _)| *name).collect();
        ids.dedup();
        ids.into_iter().map(|id| self.symbol(id)).collect()
    }

    /// Every value of label `name` among the block's series, from its
    /// postings table.
    pub fn label_values(&self, name: &str) -> Result<Vec<String>, BlockError> {
        let Some(id) = self.lookup(name)? else {
            return Ok(Vec::new());
        };
        self.pair_range(id)
            .iter()
            .map(|((_, value), _)| self.symbol(*value))
            .collect()
    }

    /// Whether a series of the postings at `offset` has a chunk in
    /// `[lo, hi]`, reading series entries until one does.
    fn any_in(&self, offset: u64, (lo, hi): (i64, i64)) -> Result<bool, BlockError> {
        for series in self.postings(offset)? {
            let (_, metas, _) = self.series_entry(series)?;
            if metas.iter().any(|m| m.max_time >= lo && m.min_time <= hi) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// `label_names` of the series with a chunk in `[lo, hi]`: per name,
    /// its value postings are read only until one has such a series.
    pub fn label_names_in(&self, range: (i64, i64)) -> Result<Vec<String>, BlockError> {
        let mut names = Vec::new();
        let mut at = 0;
        while at < self.table.len() {
            let name = self.table[at].0.0;
            let pairs = self.pair_range(name);
            at += pairs.len();
            for (_, offset) in pairs {
                if self.any_in(*offset, range)? {
                    names.push(self.symbol(name)?);
                    break;
                }
            }
        }
        Ok(names)
    }

    /// `label_values` of the series with a chunk in `[lo, hi]`: per value,
    /// its postings are read only until one such series is found.
    pub fn label_values_in(
        &self,
        name: &str,
        range: (i64, i64),
    ) -> Result<Vec<String>, BlockError> {
        let Some(id) = self.lookup(name)? else {
            return Ok(Vec::new());
        };
        let mut values = Vec::new();
        for ((_, value), offset) in self.pair_range(id) {
            if self.any_in(*offset, range)? {
                values.push(self.symbol(*value)?);
            }
        }
        Ok(values)
    }

    fn pair_range(&self, name: u32) -> &[((u32, u32), u64)] {
        let start = self.table.partition_point(|((n, _), _)| *n < name);
        let end = self.table.partition_point(|((n, _), _)| *n <= name);
        &self.table[start..end]
    }

    /// Offsets of series matching every matcher (a missing label is "").
    pub fn matching(&self, matchers: &[Matcher]) -> Result<Vec<u64>, BlockError> {
        let mut symbols = std::collections::HashMap::new();
        let mut out = vec![];
        for offset in self.candidates(matchers)? {
            let (labels, _) = self.series_with(offset, &mut symbols)?;
            if matchers.iter().all(|m| matches(m, &labels)) {
                out.push(offset);
            }
        }
        Ok(out)
    }

    /// Series the postings allow for `matchers`: every match and possibly
    /// more (matchers the index cannot answer are left out), so the caller
    /// checks each against [`matches`] once it has read its labels.
    pub fn candidates(&self, matchers: &[Matcher]) -> Result<Vec<u64>, BlockError> {
        let mut candidates: Option<Vec<u64>> = None;
        for matcher in matchers {
            let list = match matcher {
                Matcher::Equal(name, value) if !value.is_empty() => {
                    match (self.lookup(name)?, self.lookup(value)?) {
                        (Some(n), Some(v)) => {
                            match self.table.binary_search_by(|(pair, _)| pair.cmp(&(n, v))) {
                                Ok(i) => self.postings(self.table[i].1)?,
                                Err(_) => return Ok(vec![]),
                            }
                        }
                        _ => return Ok(vec![]),
                    }
                }
                Matcher::Regex(name, regex, false) if !regex.is_match("") => {
                    let Some(n) = self.lookup(name)? else {
                        return Ok(vec![]);
                    };
                    let mut out = vec![];
                    for ((_, v), offset) in self.pair_range(n) {
                        if regex.is_match(&self.symbol(*v)?) {
                            out.extend(self.postings(*offset)?);
                        }
                    }
                    out.sort_unstable();
                    out.dedup();
                    out
                }
                _ => continue,
            };
            candidates = Some(match candidates {
                None => list,
                Some(previous) => {
                    let keep: BTreeSet<u64> = list.into_iter().collect();
                    previous.into_iter().filter(|o| keep.contains(o)).collect()
                }
            });
            if candidates.as_ref().is_some_and(Vec::is_empty) {
                return Ok(vec![]);
            }
        }
        match candidates {
            Some(offsets) => Ok(offsets),
            None => self.all_series(),
        }
    }

    /// Offsets of every series, in label order.
    pub fn all_series(&self) -> Result<Vec<u64>, BlockError> {
        let mut out = vec![];
        let mut offset = self.series_at;
        while offset < self.postings_at {
            out.push(offset);
            offset += self.series_entry(offset)?.2;
        }
        Ok(out)
    }

    #[allow(clippy::type_complexity)]
    fn series_entry(
        &self,
        offset: u64,
    ) -> Result<(Vec<(u32, u32)>, Vec<ChunkMeta>, u64), BlockError> {
        let framed = self.meta.version >= 2;
        let mut size = 4096usize;
        loop {
            let data = self.read_varlen(offset, size)?;
            let mut c = Cursor { data: &data, at: 0 };
            let parsed = (|| {
                let n = c.uvarint()? as usize;
                let mut pairs = Vec::with_capacity(n.min(256));
                for _ in 0..n {
                    pairs.push((c.uvarint()? as u32, c.uvarint()? as u32));
                }
                let m = c.uvarint()? as usize;
                let mut metas = Vec::with_capacity(m.min(4096));
                for _ in 0..m {
                    let min_time = c.varint()?;
                    let span = c.uvarint()? as i64;
                    let count = c.uvarint()? as u16;
                    let frame = if framed { Some(c.uvarint()?) } else { None };
                    metas.push(ChunkMeta {
                        min_time,
                        max_time: min_time + span,
                        count,
                        frame,
                        offset: c.uvarint()?,
                        len: c.uvarint()? as u32,
                    });
                }
                Some((pairs, metas, c.at as u64))
            })();
            match parsed {
                Some(entry) => return Ok(entry),
                None if data.len() == size => size *= 4,
                None => return Err(BlockError::Corrupt("series entry")),
            }
        }
    }

    /// A series' labels and chunk list.
    pub fn series(&self, offset: u64) -> Result<(Vec<Label>, Vec<ChunkMeta>), BlockError> {
        if offset < self.series_at || offset >= self.postings_at {
            return Err(BlockError::Corrupt("series offset"));
        }
        let (pairs, metas, _) = self.series_entry(offset)?;
        let labels = pairs
            .iter()
            .map(|(n, v)| {
                Ok(Label {
                    name: self.symbol(*n)?,
                    value: self.symbol(*v)?,
                })
            })
            .collect::<Result<Vec<_>, BlockError>>()?;
        Ok((labels, metas))
    }

    /// [`Self::series`], resolving symbols through `symbols`: a selection
    /// sees the same few names and values again and again, and each miss
    /// is a read of the index file.
    pub fn series_with(
        &self,
        offset: u64,
        symbols: &mut std::collections::HashMap<u32, String>,
    ) -> Result<(Vec<Label>, Vec<ChunkMeta>), BlockError> {
        if offset < self.series_at || offset >= self.postings_at {
            return Err(BlockError::Corrupt("series offset"));
        }
        let (pairs, metas, _) = self.series_entry(offset)?;
        let mut resolve = |id: u32| -> Result<String, BlockError> {
            if let Some(known) = symbols.get(&id) {
                return Ok(known.clone());
            }
            let value = self.symbol(id)?;
            symbols.insert(id, value.clone());
            Ok(value)
        };
        let labels = pairs
            .iter()
            .map(|(n, v)| {
                Ok(Label {
                    name: resolve(*n)?,
                    value: resolve(*v)?,
                })
            })
            .collect::<Result<Vec<_>, BlockError>>()?;
        Ok((labels, metas))
    }

    /// Samples of the chunks in `[start, end]`.
    pub fn samples(
        &self,
        metas: &[ChunkMeta],
        start: i64,
        end: i64,
    ) -> Result<Vec<(i64, f64)>, BlockError> {
        let mut out = vec![];
        for m in metas {
            if m.max_time < start || m.min_time > end {
                continue;
            }
            let span = (m.min_time, m.max_time);
            match m.frame {
                Some(at) => {
                    let frame = self.frame(at)?;
                    let from = usize::try_from(m.offset).unwrap_or(usize::MAX);
                    let bytes = from
                        .checked_add(m.len as usize)
                        .and_then(|to| frame.get(from..to))
                        .ok_or(BlockError::Corrupt("chunk outside its frame"))?;
                    Iter::new(bytes, m.count).read_into(span, (start, end), &mut out);
                }
                None => {
                    let mut buf = vec![0u8; m.len as usize];
                    self.chunks.read_exact_at(&mut buf, m.offset)?;
                    Iter::new(&buf, m.count).read_into(span, (start, end), &mut out);
                }
            }
        }
        Ok(out)
    }
}

/// Writes every head chunk ending before `before` into a block, then drops
/// them from the head. Only whole chunks move, so no sample lives in both; a
/// chunk straddling `before` stays in the head until the next cut.
pub fn cut_head(
    head: &mut super::head::Head,
    parent: &Path,
    tenant: &str,
    before: i64,
) -> Result<Option<PathBuf>, BlockError> {
    let ids: Vec<u32> = head.ids().collect();
    let mut data = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(series) = head.series(id) else {
            continue;
        };
        let mut samples = vec![];
        for chunk in series.closed().iter().filter(|c| c.max_time < before) {
            samples.extend(chunk.iter());
        }
        let open = series.open();
        if !open.is_empty() && open.max_time() < before {
            samples.extend(open.iter());
        }
        if !samples.is_empty() {
            data.push(SeriesData {
                labels: head.labels(id),
                samples,
            });
        }
    }
    let dir = write(parent, tenant, 0, data)?;
    head.truncate_before(before);
    Ok(dir)
}

pub(crate) fn matches(matcher: &Matcher, labels: &[Label]) -> bool {
    let name = match matcher {
        Matcher::Equal(n, _) | Matcher::NotEqual(n, _) | Matcher::Regex(n, _, _) => n,
    };
    let actual = labels
        .iter()
        .find(|l| &l.name == name)
        .map_or("", |l| l.value.as_str());
    match matcher {
        Matcher::Equal(_, expected) => actual == expected,
        Matcher::NotEqual(_, expected) => actual != expected,
        Matcher::Regex(_, regex, negate) => regex.is_match(actual) != *negate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(pairs: &[(&str, &str)]) -> Vec<Label> {
        pairs
            .iter()
            .map(|(n, v)| Label {
                name: (*n).into(),
                value: (*v).into(),
            })
            .collect()
    }

    #[test]
    fn written_blocks_read_back() {
        let parent = tempfile::tempdir().unwrap();
        let data = vec![
            SeriesData {
                labels: labels(&[("__name__", "up"), ("job", "b")]),
                samples: (0..300).map(|i| (i * 1000, i as f64)).collect(),
            },
            SeriesData {
                labels: labels(&[("__name__", "up"), ("job", "a"), ("x", "1")]),
                samples: vec![(500, 1.0), (1500, 2.0)],
            },
            SeriesData {
                labels: labels(&[("__name__", "down")]),
                samples: vec![],
            },
        ];
        let dir = write(parent.path(), "hub", 0, data).unwrap().unwrap();
        assert!(
            !parent
                .path()
                .join(format!(
                    "{}.tmp",
                    dir.file_name().unwrap().to_str().unwrap()
                ))
                .exists()
        );
        let block = Block::open(&dir).unwrap();
        assert_eq!(block.meta().series, 2);
        assert_eq!(block.meta().samples, 302);
        assert_eq!((block.meta().min_time, block.meta().max_time), (0, 299_000));
        let rx = regex::Regex::new("^(?:a|z)$").unwrap();
        let up = block
            .matching(&[Matcher::Equal("__name__".into(), "up".into())])
            .unwrap();
        assert_eq!(up.len(), 2);
        let a = block
            .matching(&[Matcher::Regex("job".into(), rx, false)])
            .unwrap();
        assert_eq!(a.len(), 1);
        let (got, metas) = block.series(a[0]).unwrap();
        assert_eq!(got, labels(&[("__name__", "up"), ("job", "a"), ("x", "1")]));
        assert_eq!(block.samples(&metas, 0, 1000).unwrap(), vec![(500, 1.0)]);
        let b = block
            .matching(&[
                Matcher::Equal("__name__".into(), "up".into()),
                Matcher::Equal("x".into(), String::new()),
            ])
            .unwrap();
        let (_, metas) = block.series(b[0]).unwrap();
        assert_eq!(metas.len(), 3);
        let window = block.samples(&metas, 119_500, 121_000).unwrap();
        assert_eq!(window, vec![(120_000, 120.0), (121_000, 121.0)]);
        assert!(
            block
                .matching(&[Matcher::Equal("job".into(), "zz".into())])
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            block
                .matching(&[Matcher::NotEqual("job".into(), "a".into())])
                .unwrap(),
            b
        );
    }

    #[test]
    fn cutting_moves_whole_chunks_only() {
        let parent = tempfile::tempdir().unwrap();
        let mut head = super::super::head::Head::new();
        let a = head.get_or_create(&labels(&[("__name__", "a")]));
        let b = head.get_or_create(&labels(&[("__name__", "b")]));
        for i in 0..300i64 {
            head.append(a, i * 1000, i as f64).unwrap();
        }
        head.append(b, 250_000, 1.0).unwrap();
        let dir = cut_head(&mut head, parent.path(), "hub", 200_000)
            .unwrap()
            .unwrap();
        let block = Block::open(&dir).unwrap();
        // Chunks of `a`: 0..119_000 and 120_000..239_000 closed, the rest open.
        assert_eq!(block.meta().samples, 120);
        assert_eq!(block.meta().series, 1);
        let in_head = head.samples_in(a, 0, i64::MAX);
        assert_eq!(in_head.first(), Some(&(120_000, 120.0)));
        assert_eq!(in_head.len(), 180);
        assert_eq!(head.samples_in(b, 0, i64::MAX).len(), 1);
        assert!(
            cut_head(&mut head, parent.path(), "hub", 0)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn damaged_index_is_refused() {
        let parent = tempfile::tempdir().unwrap();
        let dir = write(
            parent.path(),
            "hub",
            0,
            vec![SeriesData {
                labels: labels(&[("__name__", "up")]),
                samples: vec![(1, 1.0)],
            }],
        )
        .unwrap()
        .unwrap();
        let path = dir.join("index");
        let mut data = fs::read(&path).unwrap();
        let last = data.len() - 6;
        data[last] ^= 0xff;
        fs::write(&path, data).unwrap();
        assert!(matches!(Block::open(&dir), Err(BlockError::Corrupt(_))));
    }

    /// Series like an agent's: shared timestamps, values that move slowly.
    fn agent_series(n: usize, samples: i64, from: i64) -> Vec<SeriesData> {
        (0..n)
            .map(|i| SeriesData {
                labels: labels(&[("__name__", "load"), ("pod", &format!("p{i:05}"))]),
                samples: (0..samples)
                    .map(|t| from + t * 15_000)
                    .map(|t| (t, ((i as i64 * 7 + t / 150_000) % 50) as f64))
                    .collect(),
            })
            .collect()
    }

    fn write_v1(parent: &Path, data: Vec<SeriesData>) -> PathBuf {
        let symbols = data
            .iter()
            .flat_map(|s| {
                s.labels
                    .iter()
                    .flat_map(|l| [l.name.clone(), l.value.clone()])
            })
            .collect();
        let mut writer = Writer::with_version(parent, "hub", 0, symbols, 1).unwrap();
        for s in &data {
            writer.add(&s.labels, &s.samples).unwrap();
        }
        writer.finish().unwrap().unwrap()
    }

    type Contents = Vec<(Vec<Label>, Vec<(i64, f64)>)>;

    fn everything(block: &Block) -> Contents {
        block
            .all_series()
            .unwrap()
            .into_iter()
            .map(|offset| {
                let (labels, metas) = block.series(offset).unwrap();
                (labels, block.samples(&metas, i64::MIN, i64::MAX).unwrap())
            })
            .collect()
    }

    #[test]
    fn frames_round_trip_and_shrink_the_chunks() {
        let parent = tempfile::tempdir().unwrap();
        let data = agent_series(2_000, 240, 0);
        let expected: Vec<_> = data
            .iter()
            .map(|s| (s.labels.clone(), s.samples.clone()))
            .collect();
        let v2 = write(parent.path(), "hub", 0, agent_series(2_000, 240, 0))
            .unwrap()
            .unwrap();
        let v1_parent = tempfile::tempdir().unwrap();
        let v1 = write_v1(v1_parent.path(), data);
        let (b1, b2) = (Block::open(&v1).unwrap(), Block::open(&v2).unwrap());
        assert_eq!((b1.meta().version, b2.meta().version), (1, VERSION));
        assert_eq!(everything(&b1), expected);
        assert_eq!(everything(&b2), expected);
        let size = |dir: &Path| fs::metadata(dir.join("chunks")).unwrap().len();
        assert!(size(&v2) * 3 < size(&v1), "{} vs {}", size(&v2), size(&v1));
        let (_, metas) = b2.series(b2.all_series().unwrap()[1_999]).unwrap();
        assert!(metas.iter().all(|m| m.frame.is_some_and(|f| f > 0)));
        assert!(b2.heap_bytes() <= CACHE_BYTES + (1 << 20));
    }

    #[test]
    fn version_one_blocks_compact_into_version_two() {
        let parent = tempfile::tempdir().unwrap();
        let old = write_v1(parent.path(), agent_series(300, 120, 0));
        let new = write(parent.path(), "hub", 0, agent_series(300, 120, 1_800_000))
            .unwrap()
            .unwrap();
        let (old, new) = (Block::open(&old).unwrap(), Block::open(&new).unwrap());
        let out = tempfile::tempdir().unwrap();
        let merged = compact(out.path(), "hub", 1, &[&old, &new])
            .unwrap()
            .unwrap();
        let merged = Block::open(&merged).unwrap();
        assert_eq!(merged.meta().version, VERSION);
        assert_eq!(merged.meta().samples, 300 * 240);
        let all = agent_series(300, 240, 0);
        let expected: Vec<_> = all.into_iter().map(|s| (s.labels, s.samples)).collect();
        assert_eq!(everything(&merged), expected);
    }

    #[test]
    fn damaged_frame_is_an_error_not_an_answer() {
        let parent = tempfile::tempdir().unwrap();
        let dir = write(parent.path(), "hub", 0, agent_series(2_000, 240, 0))
            .unwrap()
            .unwrap();
        let path = dir.join("chunks");
        let mut data = fs::read(&path).unwrap();
        let middle = data.len() / 2;
        data[middle] ^= 0x01;
        fs::write(&path, data).unwrap();
        let block = Block::open(&dir).unwrap();
        let mut errors = 0;
        for offset in block.all_series().unwrap() {
            let (_, metas) = block.series(offset).unwrap();
            match block.samples(&metas, i64::MIN, i64::MAX) {
                Err(BlockError::Corrupt(_)) => errors += 1,
                Err(e) => panic!("{e}"),
                Ok(_) => {}
            }
        }
        assert!(errors > 0);
    }
}
