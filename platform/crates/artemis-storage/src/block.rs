//! Immutable block files: sealed data of one tenant and one time span.
//!
//! A block holds frames (each one zstd frame of an engine's encoding of one
//! stream or trace), postings that map an index key to frame numbers, and
//! opaque metadata. Layout:
//!
//! ```text
//! "ARTBLK01" | frame 0 | frame 1 | … | footer | trailer
//! trailer = footer offset (u64) | footer length (u32) | footer CRC32 (u32) | "ARTBLKND"
//! ```
//!
//! The footer lists every frame's key, position, compressed and decoded
//! size, CRC32 of its compressed bytes, first and last time and item count;
//! then the postings and the metadata. Only the footer is read on open;
//! frames are read with positioned reads when a query reaches them, and
//! checked against their CRC and size. A block is written to a temporary
//! name, fsynced and renamed, so a crash leaves either the whole block or
//! none of it (and at worst a stale temporary file, removed on the next
//! [`remove_temporary`]).

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{BufWriter, Read, Write},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
};

use crate::StorageError;

const MAGIC: &[u8; 8] = b"ARTBLK01";
const END: &[u8; 8] = b"ARTBLKND";
const TRAILER: u64 = 24;
const TEMPORARY: &str = ".writing";
/// The largest footer a reader accepts.
pub const MAX_FOOTER_BYTES: u32 = 256 << 20;
/// The largest decoded frame a reader accepts.
pub const MAX_FRAME_BYTES: u32 = 256 << 20;
const MAX_KEY_BYTES: usize = 64 << 10;

/// Where one frame lies and what it covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub key: Vec<u8>,
    pub first: u64,
    pub last: u64,
    pub count: u32,
    offset: u64,
    length: u32,
    decoded: u32,
    crc: u32,
}

impl Frame {
    /// The frame's payload size before compression.
    pub fn decoded_bytes(&self) -> u32 {
        self.decoded
    }
}

/// Writes one block. Frames are added in any order; their numbers are the
/// order of [`BlockWriter::add`].
pub struct BlockWriter {
    out: BufWriter<File>,
    temporary: PathBuf,
    target: PathBuf,
    frames: Vec<Frame>,
    offset: u64,
    level: i32,
}

impl BlockWriter {
    /// Starts `<dir>/<name>`. `name` must be a plain file name.
    pub fn create(dir: &Path, name: &str, level: i32) -> Result<Self, StorageError> {
        if name.is_empty() || name.contains('/') || name.starts_with('.') {
            return Err(StorageError::Corrupt("invalid block name"));
        }
        fs::create_dir_all(dir)?;
        let temporary = dir.join(format!("{name}{TEMPORARY}"));
        let mut out = BufWriter::new(File::create(&temporary)?);
        out.write_all(MAGIC)?;
        Ok(Self {
            out,
            temporary,
            target: dir.join(name),
            frames: Vec::new(),
            offset: MAGIC.len() as u64,
            level,
        })
    }

    /// Compresses and appends one frame; returns its number.
    pub fn add(
        &mut self,
        key: &[u8],
        (first, last): (u64, u64),
        count: u32,
        payload: &[u8],
    ) -> Result<u32, StorageError> {
        if key.len() > MAX_KEY_BYTES || first > last || payload.len() > MAX_FRAME_BYTES as usize {
            return Err(StorageError::Corrupt("block frame out of bounds"));
        }
        let encoded = zstd::bulk::compress(payload, self.level)
            .map_err(|_| StorageError::Corrupt("could not compress block frame"))?;
        self.out.write_all(&encoded)?;
        self.frames.push(Frame {
            key: key.to_vec(),
            first,
            last,
            count,
            offset: self.offset,
            length: encoded.len() as u32,
            decoded: payload.len() as u32,
            crc: crc32fast::hash(&encoded),
        });
        self.offset += encoded.len() as u64;
        u32::try_from(self.frames.len() - 1).map_err(|_| StorageError::Corrupt("too many frames"))
    }

    /// Writes the footer and trailer, then renames the block into place and
    /// syncs its directory. Postings name frame numbers.
    pub fn finish(
        mut self,
        postings: &BTreeMap<Vec<u8>, Vec<u32>>,
        meta: &[u8],
    ) -> Result<PathBuf, StorageError> {
        let mut footer = Vec::new();
        put_u32(&mut footer, self.frames.len() as u32);
        for frame in &self.frames {
            put_bytes(&mut footer, &frame.key);
            for value in [frame.offset, frame.first, frame.last] {
                footer.extend_from_slice(&value.to_le_bytes());
            }
            for value in [frame.count, frame.length, frame.decoded, frame.crc] {
                put_u32(&mut footer, value);
            }
        }
        put_u32(&mut footer, postings.len() as u32);
        for (key, ids) in postings {
            if ids.iter().any(|id| *id as usize >= self.frames.len()) {
                return Err(StorageError::Corrupt("posting names a missing frame"));
            }
            put_bytes(&mut footer, key);
            put_u32(&mut footer, ids.len() as u32);
            for id in ids {
                put_u32(&mut footer, *id);
            }
        }
        put_bytes(&mut footer, meta);
        if footer.len() > MAX_FOOTER_BYTES as usize {
            return Err(StorageError::Corrupt("block footer too large"));
        }
        self.out.write_all(&footer)?;
        self.out.write_all(&self.offset.to_le_bytes())?;
        self.out.write_all(&(footer.len() as u32).to_le_bytes())?;
        self.out
            .write_all(&crc32fast::hash(&footer).to_le_bytes())?;
        self.out.write_all(END)?;
        let file = self
            .out
            .into_inner()
            .map_err(|error| StorageError::Io(error.into_error()))?;
        file.sync_all()?;
        drop(file);
        fs::rename(&self.temporary, &self.target)?;
        if let Some(parent) = self.target.parent() {
            File::open(parent)?.sync_all()?;
        }
        Ok(self.target)
    }
}

/// Removes blocks a crash left half-written in `dir`.
pub fn remove_temporary(dir: &Path) -> Result<(), StorageError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_string_lossy().ends_with(TEMPORARY) {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// An open block: its footer in memory, frames read on demand.
pub struct Block {
    file: File,
    path: PathBuf,
    frames: Vec<Frame>,
    postings: BTreeMap<Vec<u8>, Vec<u32>>,
    meta: Vec<u8>,
}

impl Block {
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let corrupt = |what| StorageError::Corrupt(what);
        if size < MAGIC.len() as u64 + TRAILER {
            return Err(corrupt("block too short"));
        }
        let mut head = [0u8; 8];
        file.read_exact_at(&mut head, 0)?;
        let mut trailer = [0u8; TRAILER as usize];
        file.read_exact_at(&mut trailer, size - TRAILER)?;
        if &head != MAGIC || &trailer[16..] != END {
            return Err(corrupt("block magic"));
        }
        let footer_offset = u64::from_le_bytes(trailer[..8].try_into().expect("8 bytes"));
        let footer_length = u32::from_le_bytes(trailer[8..12].try_into().expect("4 bytes"));
        if footer_length > MAX_FOOTER_BYTES
            || footer_offset < MAGIC.len() as u64
            || footer_offset.checked_add(u64::from(footer_length)) != Some(size - TRAILER)
        {
            return Err(corrupt("block footer bounds"));
        }
        let mut footer = vec![0u8; footer_length as usize];
        file.read_exact_at(&mut footer, footer_offset)?;
        if crc32fast::hash(&footer) != u32::from_le_bytes(trailer[12..16].try_into().expect("4")) {
            return Err(corrupt("block footer checksum"));
        }
        let mut reader = Reader(&footer);
        let count = reader.u32()? as usize;
        let mut frames = Vec::with_capacity(count.min(footer.len() / 48));
        let mut next = MAGIC.len() as u64;
        for _ in 0..count {
            let key = reader.bytes()?.to_vec();
            let (offset, first, last) = (reader.u64()?, reader.u64()?, reader.u64()?);
            let (count, length, decoded, crc) =
                (reader.u32()?, reader.u32()?, reader.u32()?, reader.u32()?);
            // Frames are contiguous, in order, and end where the footer starts.
            if offset != next || first > last || decoded > MAX_FRAME_BYTES {
                return Err(corrupt("block frame bounds"));
            }
            next = offset + u64::from(length);
            frames.push(Frame {
                key,
                first,
                last,
                count,
                offset,
                length,
                decoded,
                crc,
            });
        }
        if next != footer_offset {
            return Err(corrupt("block frames do not reach the footer"));
        }
        let mut postings = BTreeMap::new();
        for _ in 0..reader.u32()? {
            let key = reader.bytes()?.to_vec();
            let n = reader.u32()? as usize;
            let mut ids = Vec::with_capacity(n.min(frames.len()));
            for _ in 0..n {
                let id = reader.u32()?;
                if id as usize >= frames.len() {
                    return Err(corrupt("block posting names a missing frame"));
                }
                ids.push(id);
            }
            postings.insert(key, ids);
        }
        let meta = reader.bytes()?.to_vec();
        if !reader.0.is_empty() {
            return Err(corrupt("block footer has trailing bytes"));
        }
        Ok(Self {
            file,
            path: path.to_path_buf(),
            frames,
            postings,
            meta,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn frames(&self) -> &[Frame] {
        &self.frames
    }

    pub fn postings(&self, key: &[u8]) -> Option<&[u32]> {
        self.postings.get(key).map(Vec::as_slice)
    }

    pub fn posting_keys(&self) -> impl Iterator<Item = &[u8]> {
        self.postings.keys().map(Vec::as_slice)
    }

    pub fn meta(&self) -> &[u8] {
        &self.meta
    }

    /// The disk size of the block's frames and footer, plus the memory its
    /// footer takes.
    /// Frees the frames' keys once the caller has decoded what it needs
    /// from them (`frames()` then reports empty keys). A frame's key is
    /// usually its stream's labels, repeated in every frame of the stream.
    /// Frees the metadata once its owner has decoded what it needs.
    pub fn release_meta(&mut self) {
        self.meta = Vec::new();
    }

    pub fn release_keys(&mut self) {
        for frame in &mut self.frames {
            frame.key = Vec::new();
        }
    }

    pub fn heap_bytes(&self) -> usize {
        self.frames
            .iter()
            .map(|frame| frame.key.len() + std::mem::size_of::<Frame>())
            .sum::<usize>()
            + self
                .postings
                .iter()
                .map(|(key, ids)| key.len() + 4 * ids.len() + 48)
                .sum::<usize>()
            + self.meta.len()
    }

    /// Reads and decodes frame `id`, checking its checksum and size.
    pub fn read(&self, id: u32) -> Result<Vec<u8>, StorageError> {
        let frame = self
            .frames
            .get(id as usize)
            .ok_or(StorageError::Corrupt("missing block frame"))?;
        let mut encoded = vec![0u8; frame.length as usize];
        self.file.read_exact_at(&mut encoded, frame.offset)?;
        if crc32fast::hash(&encoded) != frame.crc {
            return Err(StorageError::Corrupt("block frame checksum"));
        }
        let fail = |_| StorageError::Corrupt("invalid compressed block frame");
        let mut decoder = zstd::stream::read::Decoder::new(encoded.as_slice()).map_err(fail)?;
        decoder.window_log_max(27).map_err(fail)?;
        let mut decoded = Vec::with_capacity(frame.decoded as usize);
        decoder
            .take(u64::from(frame.decoded) + 1)
            .read_to_end(&mut decoded)
            .map_err(fail)?;
        if decoded.len() != frame.decoded as usize {
            return Err(StorageError::Corrupt("block frame decoded size"));
        }
        Ok(decoded)
    }
}

fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_u32(out, bytes.len() as u32);
    out.extend_from_slice(bytes);
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], StorageError> {
        if self.0.len() < n {
            return Err(StorageError::Corrupt("block footer truncated"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    fn u32(&mut self) -> Result<u32, StorageError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    fn u64(&mut self) -> Result<u64, StorageError> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }

    fn bytes(&mut self) -> Result<&'a [u8], StorageError> {
        let n = self.u32()? as usize;
        self.take(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path) -> PathBuf {
        let mut writer = BlockWriter::create(dir, "0001.blk", 3).unwrap();
        let a = writer
            .add(
                b"stream-a",
                (10, 20),
                2,
                &b"line one\nline two\n".repeat(100),
            )
            .unwrap();
        let b = writer.add(b"stream-b", (15, 15), 1, b"").unwrap();
        let postings = BTreeMap::from([
            (b"app=api".to_vec(), vec![a]),
            (b"app=web".to_vec(), vec![a, b]),
        ]);
        writer.finish(&postings, b"meta").unwrap()
    }

    #[test]
    fn round_trips_frames_postings_and_meta() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path());
        let block = Block::open(&path).unwrap();
        assert_eq!(block.frames().len(), 2);
        assert_eq!(block.frames()[0].key, b"stream-a");
        assert_eq!((block.frames()[0].first, block.frames()[0].last), (10, 20));
        assert_eq!(block.read(0).unwrap(), b"line one\nline two\n".repeat(100));
        assert_eq!(block.read(1).unwrap(), b"");
        assert_eq!(block.postings(b"app=web"), Some(&[0, 1][..]));
        assert_eq!(block.postings(b"app=x"), None);
        assert_eq!(block.meta(), b"meta");
        assert!(block.read(2).is_err());
        // Repetitive frames compress: the file is far smaller than its data.
        assert!(fs::metadata(&path).unwrap().len() < 400);
    }

    #[test]
    fn released_keys_free_memory_and_frames_still_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut block = Block::open(&write(dir.path())).unwrap();
        let before = block.heap_bytes();
        block.release_keys();
        assert_eq!(
            before - block.heap_bytes(),
            "stream-a".len() + "stream-b".len()
        );
        assert!(block.frames().iter().all(|frame| frame.key.is_empty()));
        assert_eq!(block.read(0).unwrap(), b"line one\nline two\n".repeat(100));
        assert_eq!(block.postings(b"app=web"), Some(&[0, 1][..]));
    }

    #[test]
    fn a_crash_before_finish_leaves_only_a_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = BlockWriter::create(dir.path(), "0002.blk", 3).unwrap();
        writer.add(b"k", (1, 1), 1, b"x").unwrap();
        drop(writer);
        assert!(!dir.path().join("0002.blk").exists());
        remove_temporary(dir.path()).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn refuses_every_single_byte_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path());
        let good = fs::read(&path).unwrap();
        for index in 0..good.len() {
            let mut bad = good.clone();
            bad[index] ^= 0x40;
            fs::write(&path, &bad).unwrap();
            let detected = match Block::open(&path) {
                Err(_) => true,
                Ok(block) => (0..block.frames().len() as u32).any(|id| block.read(id).is_err()),
            };
            assert!(detected, "corruption at byte {index} went unnoticed");
        }
    }

    #[test]
    fn refuses_truncation_and_bad_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path());
        let good = fs::read(&path).unwrap();
        for cut in [0, 7, 30, good.len() - 1] {
            fs::write(&path, &good[..cut]).unwrap();
            assert!(Block::open(&path).is_err(), "truncated at {cut}");
        }
        for name in ["", "a/b", ".hidden"] {
            assert!(BlockWriter::create(dir.path(), name, 3).is_err());
        }
    }
}
