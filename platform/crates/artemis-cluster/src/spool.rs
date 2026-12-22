//! A durable FIFO of byte records: what a distributor has accepted for one
//! ingester and not yet delivered. Records are appended to segment files
//! (`<seq>.seg`, length + CRC32 + payload) and read from a cursor that
//! `ack` moves forward and persists; a segment wholly behind the cursor is
//! deleted. A torn tail from a crash is cut off on open. Records survive a
//! restart until acknowledged, so a record can be delivered twice (the
//! ingesters deduplicate identical samples) but is not lost once `sync`
//! returned.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const HEADER: u64 = 8;
const MAX_RECORD: u32 = 256 << 20;
/// Set in a record's length when its payload is sealed (`artemis_vault`).
const SEALED: u32 = 1 << 31;
const CONTEXT: &[u8] = b"spool";

#[derive(Debug, thiserror::Error)]
pub enum SpoolError {
    #[error("spool I/O: {0}")]
    Io(#[from] io::Error),
    #[error("spool encryption: {0}")]
    Vault(#[from] artemis_vault::VaultError),
    #[error("record of {0} bytes exceeds the spool's limit")]
    TooLarge(usize),
    #[error("spool is full ({0} bytes pending)")]
    Full(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Position {
    segment: u64,
    offset: u64,
}

pub struct Spool {
    dir: PathBuf,
    segment_bytes: u64,
    max_bytes: u64,
    /// Segments on disk, oldest first, with their sizes.
    segments: Vec<(u64, u64)>,
    writer: File,
    read: Position,
    reader: Option<BufReader<File>>,
    pending: u64,
}

fn segment_path(dir: &Path, seq: u64) -> PathBuf {
    dir.join(format!("{seq:020}.seg"))
}

/// A record as it lies on disk, checked but not opened.
struct Stored {
    payload: Vec<u8>,
    sealed: bool,
}

impl Stored {
    fn size(&self) -> u64 {
        HEADER + self.payload.len() as u64
    }

    fn open(self) -> Result<Vec<u8>, SpoolError> {
        if self.sealed {
            Ok(artemis_vault::open(CONTEXT, self.payload)?)
        } else {
            Ok(self.payload)
        }
    }
}

fn read_record(reader: &mut impl Read) -> io::Result<Option<Stored>> {
    let mut header = [0u8; HEADER as usize];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(header[..4].try_into().expect("4 bytes"));
    let sealed = len & SEALED != 0;
    let len = len & !SEALED;
    let crc = u32::from_le_bytes(header[4..].try_into().expect("4 bytes"));
    if len > MAX_RECORD + artemis_vault::OVERHEAD as u32 {
        return Ok(None);
    }
    let mut payload = vec![0u8; len as usize];
    match reader.read_exact(&mut payload) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    Ok((crc32fast::hash(&payload) == crc).then_some(Stored { payload, sealed }))
}

impl Spool {
    /// Opens (or creates) the spool in `dir`. `segment_bytes` is where a new
    /// segment starts; `max_bytes` bounds what may be pending.
    pub fn open(
        dir: impl AsRef<Path>,
        segment_bytes: u64,
        max_bytes: u64,
    ) -> Result<Self, SpoolError> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let mut seqs: Vec<u64> = fs::read_dir(&dir)?
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                name.strip_suffix(".seg")?.parse().ok()
            })
            .collect();
        seqs.sort_unstable();
        let read = match fs::read_to_string(dir.join("cursor")) {
            Ok(text) => {
                let mut parts = text.split_whitespace().map(|p| p.parse::<u64>());
                match (parts.next(), parts.next()) {
                    (Some(Ok(segment)), Some(Ok(offset))) => Position { segment, offset },
                    _ => Position {
                        segment: seqs.first().copied().unwrap_or(0),
                        offset: 0,
                    },
                }
            }
            Err(_) => Position {
                segment: seqs.first().copied().unwrap_or(0),
                offset: 0,
            },
        };
        // Segments wholly before the cursor were delivered.
        for seq in seqs.iter().filter(|seq| **seq < read.segment) {
            fs::remove_file(segment_path(&dir, *seq))?;
        }
        seqs.retain(|seq| *seq >= read.segment);
        // Cut a torn tail off the newest segment.
        let mut segments = Vec::new();
        for (index, seq) in seqs.iter().enumerate() {
            let path = segment_path(&dir, *seq);
            let mut size = fs::metadata(&path)?.len();
            if index + 1 == seqs.len() {
                let mut reader = BufReader::new(File::open(&path)?);
                let mut valid = 0;
                while let Some(record) = read_record(&mut reader)? {
                    valid += record.size();
                }
                if valid != size {
                    OpenOptions::new().write(true).open(&path)?.set_len(valid)?;
                    size = valid;
                }
            }
            segments.push((*seq, size));
        }
        if segments.is_empty() {
            let seq = read.segment.max(1);
            File::create(segment_path(&dir, seq))?;
            segments.push((seq, 0));
        }
        let read = if read.segment < segments[0].0 {
            Position {
                segment: segments[0].0,
                offset: 0,
            }
        } else {
            read
        };
        let (last, _) = *segments.last().expect("one segment");
        let writer = OpenOptions::new()
            .append(true)
            .open(segment_path(&dir, last))?;
        let pending = segments
            .iter()
            .map(|(seq, size)| {
                if *seq == read.segment {
                    size.saturating_sub(read.offset)
                } else {
                    *size
                }
            })
            .sum();
        Ok(Self {
            dir,
            segment_bytes,
            max_bytes,
            segments,
            writer,
            read,
            reader: None,
            pending,
        })
    }

    /// Bytes appended and not yet acknowledged (headers included).
    pub fn pending_bytes(&self) -> u64 {
        self.pending
    }

    pub fn is_empty(&self) -> bool {
        self.pending == 0
    }

    /// Appends one record; durable after `sync`.
    pub fn append(&mut self, payload: &[u8]) -> Result<(), SpoolError> {
        if payload.len() as u64 > u64::from(MAX_RECORD) {
            return Err(SpoolError::TooLarge(payload.len()));
        }
        let sealed = artemis_vault::seal(CONTEXT, payload)?;
        let flag = if sealed.is_some() { SEALED } else { 0 };
        let payload = sealed.as_deref().unwrap_or(payload);
        let size = HEADER + payload.len() as u64;
        if self.pending + size > self.max_bytes {
            return Err(SpoolError::Full(self.pending));
        }
        let (last, last_size) = *self.segments.last().expect("one segment");
        if last_size > 0 && last_size + size > self.segment_bytes {
            self.writer.sync_data()?;
            let seq = last + 1;
            self.writer = OpenOptions::new()
                .create_new(true)
                .append(true)
                .open(segment_path(&self.dir, seq))?;
            self.segments.push((seq, 0));
        }
        let mut record = Vec::with_capacity(size as usize);
        record.extend_from_slice(&(payload.len() as u32 | flag).to_le_bytes());
        record.extend_from_slice(&crc32fast::hash(payload).to_le_bytes());
        record.extend_from_slice(payload);
        self.writer.write_all(&record)?;
        self.segments.last_mut().expect("one segment").1 += size;
        self.pending += size;
        Ok(())
    }

    /// A handle on the segment being written: `sync_data` on it makes every
    /// record appended so far durable, without holding the spool (earlier
    /// segments were synced when the next one began).
    pub fn sync_handle(&self) -> Result<File, SpoolError> {
        Ok(self.writer.try_clone()?)
    }

    /// Makes every appended record durable.
    pub fn sync(&mut self) -> Result<(), SpoolError> {
        self.writer.sync_data()?;
        Ok(())
    }

    /// Up to `max_records` records from the head, at most `max_bytes` in all
    /// (always at least one when any is pending). Nothing is consumed until
    /// `ack`.
    pub fn peek(
        &mut self,
        max_records: usize,
        max_bytes: usize,
    ) -> Result<Vec<Vec<u8>>, SpoolError> {
        let mut out = Vec::new();
        let mut bytes = 0usize;
        let mut position = self.read;
        let mut reader = match self.reader.take() {
            Some(reader) => reader,
            None => {
                let mut file = File::open(segment_path(&self.dir, position.segment))?;
                file.seek(SeekFrom::Start(position.offset))?;
                BufReader::new(file)
            }
        };
        reader.seek(SeekFrom::Start(position.offset))?;
        while out.len() < max_records {
            match read_record(&mut reader)? {
                Some(record) => {
                    let size = record.size();
                    let payload = record.open()?;
                    if !out.is_empty() && bytes + payload.len() > max_bytes {
                        break;
                    }
                    bytes += payload.len();
                    position.offset += size;
                    out.push(payload);
                }
                None => {
                    let next = self
                        .segments
                        .iter()
                        .map(|(seq, _)| *seq)
                        .find(|seq| *seq > position.segment);
                    match next {
                        Some(seq) => {
                            position = Position {
                                segment: seq,
                                offset: 0,
                            };
                            reader = BufReader::new(File::open(segment_path(&self.dir, seq))?);
                        }
                        None => break,
                    }
                }
            }
        }
        // Keep the reader only while it still points at the cursor's segment.
        if position.segment == self.read.segment {
            self.reader = Some(reader);
        }
        Ok(out)
    }

    /// Consumes the first `count` records (as `peek` returned them) and
    /// persists the cursor; deletes segments left wholly behind.
    pub fn ack(&mut self, count: usize) -> Result<(), SpoolError> {
        let mut reader = BufReader::new(File::open(segment_path(&self.dir, self.read.segment))?);
        reader.seek(SeekFrom::Start(self.read.offset))?;
        let mut left = count;
        while left > 0 {
            // `peek` checked these records; only their lengths are needed.
            let size = self
                .segments
                .iter()
                .find(|(seq, _)| *seq == self.read.segment)
                .map_or(0, |(_, size)| *size);
            let mut header = [0u8; HEADER as usize];
            let record = if self.read.offset + HEADER <= size {
                reader.read_exact(&mut header)?;
                let len = u32::from_le_bytes(header[..4].try_into().expect("4 bytes"));
                let len = u64::from(len & !SEALED);
                (self.read.offset + HEADER + len <= size).then_some(HEADER + len)
            } else {
                None
            };
            match record {
                Some(record) => {
                    reader.seek_relative((record - HEADER) as i64)?;
                    self.read.offset += record;
                    self.pending = self.pending.saturating_sub(record);
                    left -= 1;
                }
                None => {
                    let next = self
                        .segments
                        .iter()
                        .map(|(seq, _)| *seq)
                        .find(|seq| *seq > self.read.segment);
                    match next {
                        Some(seq) => {
                            self.read = Position {
                                segment: seq,
                                offset: 0,
                            };
                            reader = BufReader::new(File::open(segment_path(&self.dir, seq))?);
                        }
                        None => break,
                    }
                }
            }
        }
        let tmp = self.dir.join("cursor.tmp");
        fs::write(&tmp, format!("{} {}", self.read.segment, self.read.offset))?;
        File::open(&tmp)?.sync_all()?;
        fs::rename(&tmp, self.dir.join("cursor"))?;
        let last = self.segments.last().expect("one segment").0;
        while self.segments[0].0 < self.read.segment && self.segments[0].0 != last {
            let (seq, _) = self.segments.remove(0);
            fs::remove_file(segment_path(&self.dir, seq))?;
        }
        self.reader = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_come_back_in_order_across_segments_and_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let mut spool = Spool::open(dir.path(), 64, 1 << 20).unwrap();
        for i in 0..20u8 {
            spool.append(&[i; 10]).unwrap();
        }
        spool.sync().unwrap();
        let head = spool.peek(5, 1 << 20).unwrap();
        assert_eq!(head, (0..5u8).map(|i| vec![i; 10]).collect::<Vec<_>>());
        spool.ack(5).unwrap();
        drop(spool);
        let mut spool = Spool::open(dir.path(), 64, 1 << 20).unwrap();
        assert_eq!(spool.pending_bytes(), 15 * 18);
        let rest = spool.peek(100, 1 << 20).unwrap();
        assert_eq!(rest, (5..20u8).map(|i| vec![i; 10]).collect::<Vec<_>>());
        spool.ack(rest.len()).unwrap();
        assert!(spool.is_empty());
        // Delivered segments are gone except the one being written.
        let segs = fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|x| x == "seg")
            })
            .count();
        assert_eq!(segs, 1);
    }

    #[test]
    fn a_torn_tail_is_cut_and_later_appends_survive() {
        let dir = tempfile::tempdir().unwrap();
        let mut spool = Spool::open(dir.path(), 1 << 20, 1 << 20).unwrap();
        spool.append(b"first").unwrap();
        spool.append(b"second").unwrap();
        spool.sync().unwrap();
        drop(spool);
        let seg = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|x| x == "seg"))
            .unwrap();
        let len = fs::metadata(&seg).unwrap().len();
        OpenOptions::new()
            .write(true)
            .open(&seg)
            .unwrap()
            .set_len(len - 3)
            .unwrap();
        let mut spool = Spool::open(dir.path(), 1 << 20, 1 << 20).unwrap();
        spool.append(b"third").unwrap();
        assert_eq!(
            spool.peek(10, 1 << 20).unwrap(),
            vec![b"first".to_vec(), b"third".to_vec()]
        );
    }

    #[test]
    fn a_full_spool_refuses_and_peek_respects_the_byte_budget() {
        let dir = tempfile::tempdir().unwrap();
        let mut spool = Spool::open(dir.path(), 1 << 20, 40).unwrap();
        spool.append(&[1; 10]).unwrap();
        spool.append(&[2; 10]).unwrap();
        assert!(matches!(spool.append(&[3; 10]), Err(SpoolError::Full(_))));
        assert_eq!(spool.peek(10, 15).unwrap().len(), 1);
        assert_eq!(spool.peek(10, 1).unwrap().len(), 1);
    }
}
