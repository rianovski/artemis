//! Write-ahead log for the head, shaped like Prometheus' WAL: a series
//! record carries a new series' labels once, sample records carry
//! `(ref, t, v)` only (zstd-compressed), so a sample costs a few bytes.
//!
//! Layout: `wal/<seq>.seg` segments of framed records, and at most one
//! `wal/<seq>.ckpt` checkpoint holding the head as it was when segment `seq`
//! began (series and chunk records). Replay reads the checkpoint, then every
//! segment from `seq` on. Frames are `[len u32][crc32 u32][payload]`; a torn
//! frame at the end of the last segment (a crash mid-write) is cut off, any
//! other damage is an error.

use std::{
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

use artemis_protocol::remote_write::Label;
use zstd::bulk::Compressor;

const MAX_FRAME: usize = 64 << 20;
/// The kind byte of a frame that holds a sealed record (`artemis_vault`). A
/// version without encryption stops at it as an unknown record.
const SEALED: u8 = 0x53;
const CONTEXT: &[u8] = b"metrics wal";
const SEGMENT_BYTES: u64 = 128 << 20;

#[derive(Debug, thiserror::Error)]
pub enum WalError {
    #[error("wal I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("wal encryption: {0}")]
    Vault(#[from] artemis_vault::VaultError),
    #[error("wal corrupt: {0}")]
    Corrupt(&'static str),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Record {
    Series {
        tenant: u8,
        id: u32,
        labels: Vec<Label>,
    },
    Samples {
        tenant: u8,
        samples: Vec<(u32, i64, f64)>,
    },
    /// A chunk already closed (checkpoints only).
    Chunk {
        tenant: u8,
        id: u32,
        count: u16,
        bytes: std::sync::Arc<[u8]>,
    },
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

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_uvarint(out, b.len() as u64);
    out.extend_from_slice(b);
}

struct Cursor<'a>(&'a [u8]);

impl Cursor<'_> {
    fn byte(&mut self) -> Result<u8, WalError> {
        let (first, rest) = self
            .0
            .split_first()
            .ok_or(WalError::Corrupt("short record"))?;
        self.0 = rest;
        Ok(*first)
    }
    fn uvarint(&mut self) -> Result<u64, WalError> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(WalError::Corrupt("varint"))
    }
    fn varint(&mut self) -> Result<i64, WalError> {
        let raw = self.uvarint()?;
        Ok(((raw >> 1) as i64) ^ -((raw & 1) as i64))
    }
    fn bytes(&mut self) -> Result<&[u8], WalError> {
        let n = self.uvarint()? as usize;
        if n > self.0.len() {
            return Err(WalError::Corrupt("short record"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }
    fn string(&mut self) -> Result<String, WalError> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| WalError::Corrupt("label utf-8"))
    }
}

fn compressor() -> std::io::Result<Compressor<'static>> {
    Compressor::new(1)
}

impl Record {
    pub fn encode(&self) -> Vec<u8> {
        self.encode_with(&mut compressor().expect("zstd in memory"))
    }

    /// `encode` with a compressor to reuse: setting one up cost more than
    /// compressing a small write.
    fn encode_with(&self, zstd: &mut Compressor<'static>) -> Vec<u8> {
        let mut out = vec![];
        match self {
            Self::Series { tenant, id, labels } => {
                out.extend([1, *tenant]);
                put_uvarint(&mut out, u64::from(*id));
                put_uvarint(&mut out, labels.len() as u64);
                for l in labels {
                    put_bytes(&mut out, l.name.as_bytes());
                    put_bytes(&mut out, l.value.as_bytes());
                }
            }
            Self::Samples { tenant, samples } => {
                out.extend([2, *tenant]);
                let mut raw = vec![];
                put_uvarint(&mut raw, samples.len() as u64);
                let base = samples.first().map_or(0, |s| s.1);
                put_varint(&mut raw, base);
                for (id, t, v) in samples {
                    put_uvarint(&mut raw, u64::from(*id));
                    put_varint(&mut raw, t - base);
                    raw.extend_from_slice(&v.to_bits().to_le_bytes());
                }
                let packed = zstd.compress(&raw).expect("zstd in memory");
                put_uvarint(&mut out, raw.len() as u64);
                out.extend_from_slice(&packed);
            }
            Self::Chunk {
                tenant,
                id,
                count,
                bytes,
            } => {
                out.extend([3, *tenant]);
                put_uvarint(&mut out, u64::from(*id));
                put_uvarint(&mut out, u64::from(*count));
                put_bytes(&mut out, bytes);
            }
        }
        out
    }

    pub fn decode(payload: &[u8]) -> Result<Self, WalError> {
        let mut c = Cursor(payload);
        let kind = c.byte()?;
        let tenant = c.byte()?;
        let record = match kind {
            1 => {
                let id = u32::try_from(c.uvarint()?).map_err(|_| WalError::Corrupt("id"))?;
                let n = c.uvarint()? as usize;
                if n > 256 {
                    return Err(WalError::Corrupt("label count"));
                }
                let mut labels = Vec::with_capacity(n);
                for _ in 0..n {
                    labels.push(Label {
                        name: c.string()?,
                        value: c.string()?,
                    });
                }
                Self::Series { tenant, id, labels }
            }
            2 => {
                let raw_len = c.uvarint()? as usize;
                if raw_len > MAX_FRAME * 4 {
                    return Err(WalError::Corrupt("samples size"));
                }
                let raw = zstd::bulk::decompress(c.0, raw_len)
                    .map_err(|_| WalError::Corrupt("samples zstd"))?;
                let mut r = Cursor(&raw);
                let n = r.uvarint()? as usize;
                if n > raw.len() {
                    return Err(WalError::Corrupt("sample count"));
                }
                let base = r.varint()?;
                let mut samples = Vec::with_capacity(n);
                for _ in 0..n {
                    let id = u32::try_from(r.uvarint()?).map_err(|_| WalError::Corrupt("id"))?;
                    let t = base.wrapping_add(r.varint()?);
                    let mut bits = [0u8; 8];
                    for b in &mut bits {
                        *b = r.byte()?;
                    }
                    samples.push((id, t, f64::from_bits(u64::from_le_bytes(bits))));
                }
                c.0 = &[];
                Self::Samples { tenant, samples }
            }
            3 => {
                let id = u32::try_from(c.uvarint()?).map_err(|_| WalError::Corrupt("id"))?;
                let count =
                    u16::try_from(c.uvarint()?).map_err(|_| WalError::Corrupt("chunk count"))?;
                Self::Chunk {
                    tenant,
                    id,
                    count,
                    bytes: c.bytes()?.into(),
                }
            }
            _ => return Err(WalError::Corrupt("record type")),
        };
        if !c.0.is_empty() {
            return Err(WalError::Corrupt("trailing bytes"));
        }
        Ok(record)
    }
}

fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 8);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc32fast::hash(payload).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// `frame` for an append to a segment: the record sealed when encryption is
/// on. A checkpoint is sealed as a whole file instead.
fn segment_frame(payload: &[u8]) -> Result<Vec<u8>, WalError> {
    match artemis_vault::seal(CONTEXT, payload)? {
        None => Ok(frame(payload)),
        Some(mut sealed) => {
            sealed.insert(0, SEALED);
            Ok(frame(&sealed))
        }
    }
}

/// Reads frames one at a time and hands each record to `apply`; returns the
/// byte length of the valid prefix. A torn or corrupt frame ends the read
/// with `Err` unless `tail`. Only one frame is held at a time, so replaying
/// a log never needs memory for the whole log.
fn read_frames(
    path: &Path,
    tail: bool,
    apply: &mut dyn FnMut(Record) -> Result<(), WalError>,
) -> Result<u64, WalError> {
    let file = artemis_vault::File::open(path)?;
    let size = file.len();
    let mut reader = BufReader::with_capacity(1 << 20, file.reader());
    let mut payload = vec![];
    let mut at = 0u64;
    let torn = |what| {
        if tail {
            Ok(())
        } else {
            Err(WalError::Corrupt(what))
        }
    };
    while at < size {
        if size - at < 8 {
            torn("torn frame header")?;
            break;
        }
        let mut header = [0u8; 8];
        reader.read_exact(&mut header)?;
        let len = u32::from_le_bytes(header[..4].try_into().expect("4 bytes")) as usize;
        let crc = u32::from_le_bytes(header[4..].try_into().expect("4 bytes"));
        if len > MAX_FRAME || size - at - 8 < len as u64 {
            torn("torn frame")?;
            break;
        }
        payload.resize(len, 0);
        reader.read_exact(&mut payload)?;
        if crc32fast::hash(&payload) != crc {
            torn("frame checksum")?;
            break;
        }
        let record = match payload.first() {
            Some(&SEALED) => Record::decode(&artemis_vault::open(CONTEXT, payload.split_off(1))?)?,
            _ => Record::decode(&payload)?,
        };
        apply(record)?;
        at += 8 + len as u64;
    }
    Ok(at)
}

fn numbered(dir: &Path, extension: &str) -> Result<Vec<(u64, PathBuf)>, WalError> {
    let mut out = vec![];
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) == Some(extension)
            && let Some(seq) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.parse::<u64>().ok())
        {
            out.push((seq, path));
        }
    }
    out.sort();
    Ok(out)
}

fn sync_dir(dir: &Path) -> Result<(), WalError> {
    File::open(dir)?.sync_all()?;
    Ok(())
}

/// What `Wal::checkpoint` does, callable without the log itself, so a
/// large checkpoint can be written while writes continue into segment `seq`
/// and later. Segments and checkpoints older than `seq` are deleted; a newer
/// checkpoint already written is left alone.
pub fn write_checkpoint(dir: &Path, seq: u64, records: &[Record]) -> Result<(), WalError> {
    write_checkpoint_with(dir, seq, |out| {
        for record in records {
            out.write_all(&frame(&record.encode()))?;
        }
        Ok(())
    })
}

/// A tenant's head as a checkpoint takes it: labels stay symbol ids into a
/// shared table and chunk bytes stay shared, so taking it copies little
/// while the head keeps taking writes. Written as the same `Series` and
/// `Chunk` frames `Head::checkpoint_records` would give.
pub struct HeadSnapshot {
    pub tenant: u8,
    pub symbols: Vec<std::sync::Arc<str>>,
    /// (series id, (name, value) symbol ids, chunks as (count, bytes)).
    pub series: Vec<SnapshotSeries>,
}

pub type SnapshotSeries = (u32, Box<[(u32, u32)]>, Vec<(u16, std::sync::Arc<[u8]>)>);

impl HeadSnapshot {
    fn write(&self, out: &mut impl Write) -> Result<(), WalError> {
        let mut payload = vec![];
        for (id, labels, chunks) in &self.series {
            payload.clear();
            payload.extend([1, self.tenant]);
            put_uvarint(&mut payload, u64::from(*id));
            put_uvarint(&mut payload, labels.len() as u64);
            for (name, value) in labels.iter() {
                put_bytes(&mut payload, self.symbols[*name as usize].as_bytes());
                put_bytes(&mut payload, self.symbols[*value as usize].as_bytes());
            }
            out.write_all(&frame(&payload))?;
            for (count, bytes) in chunks {
                payload.clear();
                payload.extend([3, self.tenant]);
                put_uvarint(&mut payload, u64::from(*id));
                put_uvarint(&mut payload, u64::from(*count));
                put_bytes(&mut payload, bytes);
                out.write_all(&frame(&payload))?;
            }
        }
        Ok(())
    }
}

pub fn write_checkpoint_heads(
    dir: &Path,
    seq: u64,
    heads: &[HeadSnapshot],
) -> Result<(), WalError> {
    write_checkpoint_with(dir, seq, |out| {
        for head in heads {
            head.write(out)?;
        }
        Ok(())
    })
}

fn write_checkpoint_with(
    dir: &Path,
    seq: u64,
    body: impl FnOnce(&mut artemis_vault::Writer) -> Result<(), WalError>,
) -> Result<(), WalError> {
    let tmp = dir.join(format!("{seq:010}.ckpt.tmp"));
    {
        let mut out = artemis_vault::Writer::create(&tmp)?;
        body(&mut out)?;
        out.finish()?;
    }
    fs::rename(&tmp, dir.join(format!("{seq:010}.ckpt")))?;
    sync_dir(dir)?;
    for (old, path) in numbered(dir, "ckpt")? {
        if old < seq {
            fs::remove_file(path)?;
        }
    }
    for (old, path) in numbered(dir, "seg")? {
        if old < seq {
            fs::remove_file(path)?;
        }
    }
    sync_dir(dir)?;
    Ok(())
}

pub struct Wal {
    dir: PathBuf,
    seq: u64,
    file: BufWriter<File>,
    bytes: u64,
    /// Bytes appended since open, across segments: a deferred append's
    /// token, and what `SyncHandle::sync` makes durable.
    written: u64,
    sync: SyncHandle,
    zstd: Compressor<'static>,
}

/// Group commit for deferred appends (`Wal::append_deferred`). Writers append
/// under the store lock without syncing; each then calls `sync` with its
/// token outside the lock. One `sync_data` covers every append written
/// before it, so writers queued behind a sync usually find their bytes
/// already durable.
#[derive(Clone)]
pub struct SyncHandle(std::sync::Arc<SyncState>);

struct SyncState {
    /// The active segment and the `written` total it holds. Updated
    /// together, so a sync never claims bytes of a newer segment.
    current: std::sync::Mutex<(std::sync::Arc<File>, u64)>,
    /// Durable up to this `written` total; also serialises syncs.
    synced: std::sync::Mutex<u64>,
    failed: std::sync::atomic::AtomicBool,
}

impl SyncHandle {
    fn new(file: &File, written: u64) -> Result<Self, WalError> {
        Ok(Self(std::sync::Arc::new(SyncState {
            current: std::sync::Mutex::new((std::sync::Arc::new(file.try_clone()?), written)),
            synced: std::sync::Mutex::new(written),
            failed: std::sync::atomic::AtomicBool::new(false),
        })))
    }

    /// Makes every append up to `token` durable. A failed sync fails this
    /// and every later append: what reached the head may not be on disk.
    pub fn sync(&self, token: u64) -> Result<(), WalError> {
        let state = &self.0;
        let mut synced = state.synced.lock().unwrap_or_else(|e| e.into_inner());
        if state.failed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(WalError::Corrupt("an earlier log sync failed"));
        }
        if *synced >= token {
            return Ok(());
        }
        let (file, written) = state
            .current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Err(error) = file.sync_data() {
            state
                .failed
                .store(true, std::sync::atomic::Ordering::Release);
            return Err(error.into());
        }
        *synced = (*synced).max(written);
        Ok(())
    }

    fn failed(&self) -> bool {
        self.0.failed.load(std::sync::atomic::Ordering::Acquire)
    }

    fn written(&self, written: u64) {
        self.0.current.lock().unwrap_or_else(|e| e.into_inner()).1 = written;
    }

    /// After a segment was synced whole and replaced.
    fn replaced(&self, file: &File, written: u64) -> Result<(), WalError> {
        let clone = std::sync::Arc::new(file.try_clone()?);
        *self.0.current.lock().unwrap_or_else(|e| e.into_inner()) = (clone, written);
        let mut synced = self.0.synced.lock().unwrap_or_else(|e| e.into_inner());
        *synced = (*synced).max(written);
        Ok(())
    }
}

impl Wal {
    /// Opens the log, returning it and every record to replay, in order.
    /// Holds the whole log in memory: tests and tools only.
    pub fn open(dir: impl AsRef<Path>) -> Result<(Self, Vec<Record>), WalError> {
        let mut records = vec![];
        let wal = Self::open_with(dir, |record| {
            records.push(record);
            Ok(())
        })?;
        Ok((wal, records))
    }

    /// Opens the log, handing every record to replay to `apply`, in order.
    pub fn open_with(
        dir: impl AsRef<Path>,
        mut apply: impl FnMut(Record) -> Result<(), WalError>,
    ) -> Result<Self, WalError> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let checkpoints = numbered(&dir, "ckpt")?;
        let mut from = 0;
        if let Some((seq, path)) = checkpoints.last() {
            read_frames(path, false, &mut apply)?;
            from = *seq;
        }
        let segments: Vec<_> = numbered(&dir, "seg")?
            .into_iter()
            .filter(|(seq, _)| *seq >= from)
            .collect();
        let mut last_valid = None;
        for (i, (seq, path)) in segments.iter().enumerate() {
            let last = i + 1 == segments.len();
            let valid = read_frames(path, last, &mut apply)?;
            if last {
                last_valid = Some((*seq, path.clone(), valid));
            }
        }
        let (seq, file, bytes) = match last_valid {
            Some((seq, path, valid)) => {
                let file = OpenOptions::new().write(true).open(&path)?;
                file.set_len(valid)?;
                file.sync_all()?;
                let mut file = file;
                std::io::Seek::seek(&mut file, std::io::SeekFrom::End(0))?;
                (seq, file, valid)
            }
            None => {
                let seq = from.max(1);
                let file = Self::create(&dir, seq)?;
                (seq, file, 0)
            }
        };
        let sync = SyncHandle::new(&file, 0)?;
        Ok(Self {
            dir,
            seq,
            file: BufWriter::new(file),
            bytes,
            written: 0,
            sync,
            zstd: compressor()?,
        })
    }

    fn create(dir: &Path, seq: u64) -> Result<File, WalError> {
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(dir.join(format!("{seq:010}.seg")))?;
        sync_dir(dir)?;
        Ok(file)
    }

    pub fn segment(&self) -> u64 {
        self.seq
    }

    /// Appends records and makes them durable before returning.
    pub fn append(&mut self, records: &[Record]) -> Result<(), WalError> {
        let token = self.append_deferred(records)?;
        self.sync.sync(token)
    }

    /// Appends records and hands them to the OS without syncing; returns
    /// the token `SyncHandle::sync` takes to make them durable.
    pub fn append_deferred(&mut self, records: &[Record]) -> Result<u64, WalError> {
        if self.sync.failed() {
            return Err(WalError::Corrupt("an earlier log sync failed"));
        }
        if self.bytes >= SEGMENT_BYTES {
            self.cut()?;
        }
        for record in records {
            let framed = segment_frame(&record.encode_with(&mut self.zstd))?;
            if framed.len() > MAX_FRAME {
                return Err(WalError::Corrupt("record too large"));
            }
            self.file.write_all(&framed)?;
            self.bytes += framed.len() as u64;
            self.written += framed.len() as u64;
        }
        self.file.flush()?;
        self.sync.written(self.written);
        Ok(self.written)
    }

    pub fn sync_handle(&self) -> SyncHandle {
        self.sync.clone()
    }

    /// Starts a new segment and returns its number.
    pub fn cut(&mut self) -> Result<u64, WalError> {
        self.file.flush()?;
        self.file.get_ref().sync_all()?;
        self.seq += 1;
        self.file = BufWriter::new(Self::create(&self.dir, self.seq)?);
        self.bytes = 0;
        self.sync.replaced(self.file.get_ref(), self.written)?;
        Ok(self.seq)
    }

    /// Writes the head's state as of the start of segment `seq` (from `cut`)
    /// and deletes what it replaces: older checkpoints and segments.
    pub fn checkpoint(&mut self, seq: u64, records: &[Record]) -> Result<(), WalError> {
        write_checkpoint(&self.dir, seq, records)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Adds the log to an online snapshot under `prefix`: the newest
    /// checkpoint and the segments after it linked, the active segment
    /// copied up to what is already flushed. Call it with the store locked
    /// and no checkpoint running, so none of these files is deleted first.
    pub fn backup_into(
        &self,
        snapshot: &mut artemis_storage::snapshot::Snapshot,
        prefix: &str,
    ) -> Result<(), artemis_storage::StorageError> {
        let io = artemis_storage::StorageError::from;
        let checkpoints = numbered(&self.dir, "ckpt").map_err(io)?;
        let from = checkpoints.last().map_or(0, |(seq, _)| *seq);
        if let Some((seq, path)) = checkpoints.last() {
            snapshot.link(path, &format!("{prefix}/{seq:010}.ckpt"))?;
        }
        for (seq, path) in numbered(&self.dir, "seg").map_err(io)? {
            let name = format!("{prefix}/{seq:010}.seg");
            if seq < from || seq > self.seq {
                continue;
            }
            if seq == self.seq {
                snapshot.grow(&path, self.bytes, &name)?;
            } else {
                snapshot.link(&path, &name)?;
            }
        }
        Ok(())
    }

    /// Bytes on disk (segments and checkpoint).
    pub fn disk_bytes(&self) -> u64 {
        fs::read_dir(&self.dir)
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok()?.metadata().ok())
                    .map(|m| m.len())
                    .sum()
            })
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("artemis-wal-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn series(id: u32) -> Record {
        Record::Series {
            tenant: 0,
            id,
            labels: vec![Label {
                name: "__name__".into(),
                value: format!("m{id}"),
            }],
        }
    }

    fn samples(n: u32, t: i64) -> Record {
        Record::Samples {
            tenant: 0,
            samples: (0..n)
                .map(|i| (i, t + i64::from(i), f64::from(i) * 0.5))
                .collect(),
        }
    }

    #[test]
    fn deferred_appends_are_made_durable_by_one_group_sync() {
        let d = dir("group");
        {
            let (mut wal, _) = Wal::open(&d).unwrap();
            let handle = wal.sync_handle();
            let a = wal.append_deferred(&[series(0), samples(1, 1000)]).unwrap();
            let b = wal.append_deferred(&[samples(1, 2000)]).unwrap();
            assert!(b > a);
            // One sync for the later token covers the earlier one too.
            handle.sync(b).unwrap();
            assert_eq!(*handle.0.synced.lock().unwrap(), b);
            handle.sync(a).unwrap();
            // A cut syncs the old segment whole: its tokens need no sync.
            let c = wal.append_deferred(&[samples(1, 3000)]).unwrap();
            wal.cut().unwrap();
            assert!(*handle.0.synced.lock().unwrap() >= c);
            let e = wal.append_deferred(&[samples(1, 4000)]).unwrap();
            handle.sync(e).unwrap();
        }
        let (_, replay) = Wal::open(&d).unwrap();
        assert_eq!(
            replay,
            vec![
                series(0),
                samples(1, 1000),
                samples(1, 2000),
                samples(1, 3000),
                samples(1, 4000)
            ]
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn replays_in_order_and_survives_a_torn_tail() {
        let d = dir("torn");
        {
            let (mut wal, replay) = Wal::open(&d).unwrap();
            assert!(replay.is_empty());
            wal.append(&[series(0), series(1), samples(2, 1000)])
                .unwrap();
            wal.append(&[samples(2, 2000)]).unwrap();
        }
        let seg = numbered(&d, "seg").unwrap()[0].1.clone();
        let len = fs::metadata(&seg).unwrap().len();
        OpenOptions::new()
            .write(true)
            .open(&seg)
            .unwrap()
            .set_len(len - 3)
            .unwrap();
        let (mut wal, replay) = Wal::open(&d).unwrap();
        assert_eq!(replay, vec![series(0), series(1), samples(2, 1000)]);
        wal.append(&[samples(2, 3000)]).unwrap();
        drop(wal);
        let (_, replay) = Wal::open(&d).unwrap();
        assert_eq!(replay.len(), 4);
        assert_eq!(replay[3], samples(2, 3000));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn checkpoint_replaces_older_segments() {
        let d = dir("ckpt");
        let (mut wal, _) = Wal::open(&d).unwrap();
        wal.append(&[series(0), samples(1, 10)]).unwrap();
        let seq = wal.cut().unwrap();
        wal.append(&[samples(1, 20)]).unwrap();
        let chunk = Record::Chunk {
            tenant: 0,
            id: 0,
            count: 1,
            bytes: vec![1, 2, 3].into(),
        };
        wal.checkpoint(seq, &[series(0), chunk.clone()]).unwrap();
        drop(wal);
        let (_, replay) = Wal::open(&d).unwrap();
        assert_eq!(replay, vec![series(0), chunk, samples(1, 20)]);
        assert_eq!(numbered(&d, "seg").unwrap().len(), 1);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn damage_before_the_tail_is_an_error() {
        let d = dir("damage");
        {
            let (mut wal, _) = Wal::open(&d).unwrap();
            wal.append(&[series(0)]).unwrap();
            wal.cut().unwrap();
            wal.append(&[series(1)]).unwrap();
        }
        let first = numbered(&d, "seg").unwrap()[0].1.clone();
        let mut data = fs::read(&first).unwrap();
        let last = data.len() - 1;
        data[last] ^= 0xff;
        fs::write(&first, data).unwrap();
        assert!(matches!(Wal::open(&d), Err(WalError::Corrupt(_))));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn samples_cost_a_few_bytes() {
        let record = Record::Samples {
            tenant: 0,
            samples: (0..10_000u32)
                .map(|i| (i, 1_700_000_000_000 + i64::from(i % 7), f64::from(i % 50)))
                .collect(),
        };
        let bytes = record.encode().len();
        assert!(bytes < 10_000 * 6, "{bytes} bytes for 10k samples");
        assert_eq!(Record::decode(&record.encode()).unwrap(), record);
    }
}
