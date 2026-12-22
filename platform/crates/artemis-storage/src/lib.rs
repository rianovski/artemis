use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
pub mod block;
pub mod ops;
mod segment;
pub mod settings;
pub mod snapshot;

const WAL_MAGIC: &[u8; 8] = b"ARTWAL01";
const WAL_HEADER: u64 = 32;
const FRAME_HEADER: u64 = 20;
const MANIFEST_LIMIT: usize = 4_194_304;
/// Set in a frame's length when its payload is sealed (`artemis_vault`). A
/// version without encryption reads it as a length out of bounds and stops.
const SEALED: u32 = 1 << 31;

fn wal_frame_bytes(payloads: &[&[u8]]) -> u64 {
    payloads.iter().fold(0, |total, payload| {
        total.saturating_add(FRAME_HEADER.saturating_add(payload.len() as u64))
    })
}

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("storage I/O failure: {0}")]
    Io(#[from] std::io::Error),
    #[error("storage directory is locked by another writer")]
    Locked,
    #[error("storage corruption or unsupported format: {0}")]
    Corrupt(&'static str),
    #[error("storage encryption: {0}")]
    Vault(#[from] artemis_vault::VaultError),
    #[error("storage kind does not match this service")]
    WrongKind,
    #[error("storage limit: {0}")]
    Limit(&'static str),
    #[error("storage write state is uncertain after I/O failure; reopen before writing")]
    Poisoned,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub max_record_bytes: usize,
    pub max_wal_bytes: u64,
    pub max_segment_bytes: usize,
    pub max_segments: usize,
    pub compression: Compression,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Compression {
    #[default]
    None,
    Zstd,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            max_record_bytes: 8_388_608,
            max_wal_bytes: 67_108_864,
            max_segment_bytes: 8_388_608,
            max_segments: 16_384,
            compression: Compression::None,
        }
    }
}

impl Options {
    fn validate(&self) -> Result<(), StorageError> {
        if !(1..=134_217_728).contains(&self.max_record_bytes)
            || self.max_wal_bytes < WAL_HEADER + FRAME_HEADER + self.max_record_bytes as u64
            || self.max_wal_bytes > 268_435_456
            || !(1..=134_217_728).contains(&self.max_segment_bytes)
            || !(1..=16_384).contains(&self.max_segments)
        {
            return Err(StorageError::Limit("invalid journal resource bounds"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Snapshot {
        through_sequence: u64,
        partition: i64,
    },
    Wal {
        sequence: u64,
    },
}

pub struct Replay<'a> {
    pub source: Source,
    pub payload: &'a [u8],
}
pub struct SnapshotBlock {
    pub partition: i64,
    pub payload: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Segment {
    filename: String,
    partition: i64,
    payload_bytes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    encoded_bytes: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    database_id: u128,
    kind: String,
    generation: u64,
    through_sequence: u64,
    segments: Vec<Segment>,
}

/// Group commit for `Journal::append_unsynced`: frames written under the
/// writer's lock become durable with one fsync outside it, shared by every
/// caller waiting meanwhile. On a networked volume (Longhorn, ~25 ms an
/// fsync) a sync per request under the lock capped a store at ~30 writes/s.
#[derive(Clone)]
pub struct Syncer {
    inner: Arc<SyncInner>,
}
struct SyncInner {
    /// The current WAL; a checkpoint swaps it before writing past it.
    file: Mutex<Arc<File>>,
    /// The last sequence written, set after its frames are written.
    written: AtomicU64,
    failed: AtomicBool,
    /// The last sequence known durable; held across the fsync, so callers
    /// queue here and the first one's fsync answers the rest.
    durable: Mutex<u64>,
}

impl Syncer {
    fn new(file: Arc<File>, sequence: u64) -> Self {
        Self {
            inner: Arc::new(SyncInner {
                file: Mutex::new(file),
                written: AtomicU64::new(sequence),
                failed: AtomicBool::new(false),
                durable: Mutex::new(sequence),
            }),
        }
    }

    /// Returns once every frame through `sequence` is on disk. A failed
    /// fsync fails this and every later call; the journal refuses writes.
    pub fn sync_through(&self, sequence: u64) -> Result<(), StorageError> {
        let mut durable = self
            .inner
            .durable
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.inner.failed.load(Ordering::Acquire) {
            return Err(StorageError::Poisoned);
        }
        if *durable >= sequence {
            return Ok(());
        }
        // `written` first: a value past a checkpoint's swap pairs with the
        // new file, and frames before the swap are in the checkpoint.
        let target = self.inner.written.load(Ordering::Acquire);
        let file = Arc::clone(
            &self
                .inner
                .file
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        if let Err(error) = file.sync_data() {
            self.inner.failed.store(true, Ordering::Release);
            return Err(error.into());
        }
        *durable = target;
        Ok(())
    }

    fn written(&self, sequence: u64) {
        self.inner.written.store(sequence, Ordering::Release);
    }

    fn swap(&self, file: Arc<File>) {
        *self
            .inner
            .file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = file;
    }

    fn failed(&self) -> bool {
        self.inner.failed.load(Ordering::Acquire)
    }
}

pub struct Journal {
    root: PathBuf,
    _lock: File,
    wal: Arc<File>,
    syncer: Syncer,
    manifest: Manifest,
    sequence: u64,
    /// The WAL's size without what sealing adds, which the limits count.
    wal_bytes: u64,
    /// What sealing added to it on disk.
    wal_sealing: u64,
    options: Options,
    poisoned: bool,
}

fn create_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn sync_directory(path: &Path) -> Result<(), StorageError> {
    File::open(path)?.sync_all()?;
    Ok(())
}

fn private_directory(path: &Path) -> Result<(), StorageError> {
    let mut missing = Vec::new();
    let mut candidate = path;
    while !candidate.try_exists()? {
        missing.push(candidate.to_path_buf());
        candidate = match candidate.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    for created in missing.iter().rev() {
        sync_directory(created)?;
        let parent = created
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        sync_directory(parent)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
            return Err(StorageError::Corrupt(
                "data directory must not be accessible by group/other users",
            ));
        }
    }
    Ok(())
}

fn wal_header(id: u128, sequence: u64) -> [u8; 32] {
    let mut bytes = [0; 32];
    bytes[..8].copy_from_slice(WAL_MAGIC);
    bytes[8..24].copy_from_slice(&id.to_le_bytes());
    bytes[24..].copy_from_slice(&sequence.to_le_bytes());
    bytes
}

fn frame_header(sequence: u64, payload: &[u8], sealed: bool) -> [u8; 20] {
    let mut bytes = [0; 20];
    bytes[..8].copy_from_slice(&sequence.to_le_bytes());
    let length = payload.len() as u32 | if sealed { SEALED } else { 0 };
    bytes[8..12].copy_from_slice(&length.to_le_bytes());
    let header_crc = crc32fast::hash(&bytes[..12]);
    bytes[12..16].copy_from_slice(&header_crc.to_le_bytes());
    bytes[16..20].copy_from_slice(&crc32fast::hash(payload).to_le_bytes());
    bytes
}

fn number<const N: usize>(bytes: &[u8]) -> Result<[u8; N], StorageError> {
    bytes
        .try_into()
        .map_err(|_| StorageError::Corrupt("invalid numeric field width"))
}

fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, StorageError> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(StorageError::Limit("file exceeds read budget"));
    }
    Ok(bytes)
}

/// `atomic_file`, sealed when encryption is on.
fn sealed_file(root: &Path, name: &str, bytes: &[u8]) -> Result<(), StorageError> {
    replace_file(root, name, |file| {
        let mut out = artemis_vault::Writer::new(file)?;
        out.write_all(bytes)?;
        out.finish()
    })
}

fn atomic_file(root: &Path, name: &str, bytes: &[u8]) -> Result<(), StorageError> {
    replace_file(root, name, |mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    })
}

fn replace_file(
    root: &Path,
    name: &str,
    write: impl FnOnce(File) -> std::io::Result<()>,
) -> Result<(), StorageError> {
    let temporary = root.join(format!("{name}.tmp"));
    match fs::remove_file(&temporary) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    write(create_options().open(&temporary)?)?;
    fs::rename(temporary, root.join(name))?;
    sync_directory(root)
}

impl Journal {
    pub fn open(
        mut root: PathBuf,
        kind: &str,
        options: Options,
        mut apply: impl FnMut(Replay<'_>) -> Result<(), StorageError>,
    ) -> Result<Self, StorageError> {
        options.validate()?;
        if kind.is_empty()
            || kind.len() > 64
            || !kind
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(StorageError::WrongKind);
        }
        private_directory(&root)?;
        root = fs::canonicalize(root)?;
        let mut lock_options = OpenOptions::new();
        lock_options
            .read(true)
            .write(true)
            .create(true)
            .truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            lock_options.mode(0o600);
        }
        let lock = lock_options.open(root.join("LOCK"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(StorageError::Locked),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        let manifest_path = root.join("manifest.json");
        let manifest = if manifest_path.try_exists()? {
            serde_json::from_slice::<Manifest>(&read_bounded(&manifest_path, MANIFEST_LIMIT)?)
                .map_err(|_| StorageError::Corrupt("invalid manifest"))?
        } else {
            for entry in fs::read_dir(&root)? {
                let name = entry?.file_name();
                let name = name.to_string_lossy();
                if !matches!(name.as_ref(), "LOCK" | "wal.log" | "manifest.json.tmp") {
                    return Err(StorageError::Corrupt(
                        "refusing to initialize an unowned nonempty directory",
                    ));
                }
            }
            let wal_path = root.join("wal.log");
            let id = if wal_path.try_exists()? {
                let bytes = read_bounded(&wal_path, WAL_HEADER as usize)?;
                if bytes.len() != WAL_HEADER as usize
                    || &bytes[..8] != WAL_MAGIC
                    || u64::from_le_bytes(number(&bytes[24..32])?) != 0
                {
                    return Err(StorageError::Corrupt(
                        "manifest missing for an existing WAL",
                    ));
                }
                u128::from_le_bytes(number(&bytes[8..24])?)
            } else {
                let id = fastrand::u128(..);
                let mut wal = create_options().open(wal_path)?;
                wal.write_all(&wal_header(id, 0))?;
                wal.sync_all()?;
                sync_directory(&root)?;
                id
            };
            let value = Manifest {
                version: 1,
                database_id: id,
                kind: kind.into(),
                generation: 0,
                through_sequence: 0,
                segments: Vec::new(),
            };
            let bytes = serde_json::to_vec(&value)
                .map_err(|_| StorageError::Corrupt("could not encode initial manifest"))?;
            atomic_file(&root, "manifest.json", &bytes)?;
            value
        };
        if !matches!(manifest.version, 1 | 2) {
            return Err(StorageError::Corrupt("unsupported manifest version"));
        }
        if manifest.kind != kind {
            return Err(StorageError::WrongKind);
        }
        if manifest.segments.len() > options.max_segments {
            return Err(StorageError::Limit("too many snapshot segments"));
        }
        for (index, segment) in manifest.segments.iter().enumerate() {
            if segment.filename != format!("segment-{:020}-{index:06}.seg", manifest.generation)
                || segment.payload_bytes > options.max_segment_bytes
                || segment.encoded_bytes.is_some_and(|length| {
                    manifest.version != 2 || length.saturating_add(8) >= segment.payload_bytes
                })
            {
                return Err(StorageError::Corrupt("invalid segment reference or size"));
            }
            let bytes = artemis_vault::read(
                &root.join(&segment.filename),
                (options.max_segment_bytes + segment::MAX_HEADER) as u64,
            )?
            .ok_or(StorageError::Limit("file exceeds read budget"))?;
            let payload = segment::decode(&bytes, segment, &manifest)?;
            apply(Replay {
                source: Source::Snapshot {
                    through_sequence: manifest.through_sequence,
                    partition: segment.partition,
                },
                payload: &payload,
            })?;
        }
        let mut wal = OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join("wal.log"))?;
        let wal_len = wal.metadata()?.len();
        if wal_len < WAL_HEADER {
            return Err(StorageError::Corrupt("invalid WAL file size"));
        }
        let mut header = [0; 32];
        wal.read_exact(&mut header)?;
        if &header[..8] != WAL_MAGIC
            || u128::from_le_bytes(number(&header[8..24])?) != manifest.database_id
        {
            return Err(StorageError::Corrupt(
                "WAL format/database identity mismatch",
            ));
        }
        let base = u64::from_le_bytes(number(&header[24..32])?);
        if base > manifest.through_sequence {
            return Err(StorageError::Corrupt("WAL checkpoint exceeds manifest"));
        }
        let mut sequence = base;
        let mut offset = WAL_HEADER;
        let mut delta_offset = None;
        // What sealing added, in all frames and in those kept below.
        let (mut sealing, mut delta_sealing) = (0, 0);
        while offset < wal_len {
            if wal_len - offset < FRAME_HEADER {
                break;
            }
            let mut header = [0; 20];
            wal.read_exact(&mut header)?;
            if crc32fast::hash(&header[..12]) != u32::from_le_bytes(number(&header[12..16])?) {
                return Err(StorageError::Corrupt("WAL frame header checksum mismatch"));
            }
            let length = u32::from_le_bytes(number(&header[8..12])?);
            let sealed = length & SEALED != 0;
            let length = (length & !SEALED) as usize;
            let overhead = if sealed { artemis_vault::OVERHEAD } else { 0 };
            if length > options.max_record_bytes + overhead {
                return Err(StorageError::Corrupt("WAL frame length exceeds bound"));
            }
            if wal_len - offset - FRAME_HEADER < length as u64 {
                break;
            }
            let next = u64::from_le_bytes(number(&header[..8])?);
            if sequence.checked_add(1) != Some(next) {
                return Err(StorageError::Corrupt("WAL sequence discontinuity"));
            }
            let mut payload = vec![0; length];
            wal.read_exact(&mut payload)?;
            if crc32fast::hash(&payload) != u32::from_le_bytes(number(&header[16..20])?) {
                return Err(StorageError::Corrupt("WAL payload checksum mismatch"));
            }
            if sealed {
                payload = artemis_vault::open(&next.to_le_bytes(), payload)?;
            }
            sequence = next;
            sealing += overhead as u64;
            if sequence > manifest.through_sequence {
                delta_offset.get_or_insert(offset);
                delta_sealing += overhead as u64;
                apply(Replay {
                    source: Source::Wal { sequence },
                    payload: &payload,
                })?;
            }
            offset += FRAME_HEADER + length as u64;
        }
        if wal_len - sealing > options.max_wal_bytes {
            return Err(StorageError::Corrupt("invalid WAL file size"));
        }
        if sequence < manifest.through_sequence {
            return Err(StorageError::Corrupt(
                "WAL does not reach checkpoint sequence",
            ));
        }
        if offset < wal_len {
            wal.set_len(offset)?;
            wal.sync_all()?;
        }
        if base < manifest.through_sequence {
            let mut canonical =
                wal_header(manifest.database_id, manifest.through_sequence).to_vec();
            if let Some(start) = delta_offset {
                wal.seek(SeekFrom::Start(start))?;
                (&mut wal)
                    .take(offset - start)
                    .read_to_end(&mut canonical)?;
            }
            atomic_file(&root, "wal.log", &canonical)?;
            wal = OpenOptions::new()
                .read(true)
                .write(true)
                .open(root.join("wal.log"))?;
            offset = canonical.len() as u64;
            sealing = delta_sealing;
        }
        wal.seek(SeekFrom::End(0))?;
        let wal = Arc::new(wal);
        let journal = Self {
            root,
            _lock: lock,
            syncer: Syncer::new(Arc::clone(&wal), sequence),
            wal,
            manifest,
            sequence,
            wal_bytes: offset - sealing,
            wal_sealing: sealing,
            options,
            poisoned: false,
        };
        journal.cleanup_orphans()?;
        Ok(journal)
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    pub fn wal_bytes(&self) -> u64 {
        self.wal_bytes
    }
    pub fn is_poisoned(&self) -> bool {
        self.poisoned || self.syncer.failed()
    }
    pub fn needs_checkpoint(&self, payload_bytes: usize) -> bool {
        self.wal_bytes
            .saturating_add(FRAME_HEADER.saturating_add(payload_bytes as u64))
            > self.options.max_wal_bytes
    }
    pub fn needs_checkpoint_batch(&self, payloads: &[&[u8]]) -> bool {
        self.wal_bytes.saturating_add(wal_frame_bytes(payloads)) > self.options.max_wal_bytes
    }
    pub fn segment_count(&self) -> usize {
        self.manifest.segments.len()
    }

    pub fn append(&mut self, payload: &[u8]) -> Result<u64, StorageError> {
        self.append_batch(&[payload])
    }

    /// Sync consecutive WAL frames together. After I/O failure, recovery may
    /// replay a complete prefix even though the batch did not report success.
    pub fn append_batch(&mut self, payloads: &[&[u8]]) -> Result<u64, StorageError> {
        self.write_frames(payloads, true)
    }

    /// Writes one frame without syncing it: durable once `syncer()`'s
    /// `sync_through` of the returned sequence succeeds. A crash before
    /// then may lose it (replay keeps the complete prefix).
    pub fn append_unsynced(&mut self, payload: &[u8]) -> Result<u64, StorageError> {
        self.write_frames(&[payload], false)
    }

    pub fn syncer(&self) -> Syncer {
        self.syncer.clone()
    }

    fn write_frames(&mut self, payloads: &[&[u8]], sync: bool) -> Result<u64, StorageError> {
        if self.syncer.failed() {
            self.poisoned = true;
        }
        if self.poisoned {
            return Err(StorageError::Poisoned);
        }
        if payloads.is_empty() {
            return Ok(self.sequence);
        }
        let frame_bytes = wal_frame_bytes(payloads);
        if self.wal_bytes.saturating_add(frame_bytes) > self.options.max_wal_bytes
            || payloads
                .iter()
                .any(|payload| payload.len() > self.options.max_record_bytes)
        {
            return Err(StorageError::Limit(
                "record or WAL capacity exceeded; checkpoint required",
            ));
        }
        let sequence = self
            .sequence
            .checked_add(payloads.len() as u64)
            .ok_or(StorageError::Limit("sequence exhausted"))?;
        let mut sealed = Vec::new();
        for (index, payload) in payloads.iter().enumerate() {
            let context = (self.sequence + index as u64 + 1).to_le_bytes();
            sealed.extend(artemis_vault::seal(&context, payload)?);
        }
        let written = (|| -> std::io::Result<()> {
            let mut wal = &*self.wal;
            for (index, payload) in payloads.iter().enumerate() {
                let sealed = sealed.get(index);
                let payload = sealed.map_or(*payload, Vec::as_slice);
                let sequence = self.sequence + index as u64 + 1;
                wal.write_all(&frame_header(sequence, payload, sealed.is_some()))?;
                wal.write_all(payload)?;
            }
            if sync { wal.sync_all() } else { Ok(()) }
        })();
        if let Err(error) = written {
            self.poisoned = true;
            return Err(error.into());
        }
        self.sequence = sequence;
        self.syncer.written(sequence);
        self.wal_bytes += frame_bytes;
        self.wal_sealing += (sealed.len() * artemis_vault::OVERHEAD) as u64;
        Ok(sequence)
    }

    /// Adds this journal to an online snapshot, its files under `prefix`
    /// ("" for the data directory itself): the segments the manifest names
    /// are linked, the manifest is written as it is in memory, and the WAL is
    /// copied later up to what is written now. Call it with the store's write
    /// lock held, so nothing is appended or checkpointed meanwhile.
    pub fn snapshot(
        &self,
        snapshot: &mut snapshot::Snapshot,
        prefix: &str,
    ) -> Result<(), StorageError> {
        if self.poisoned {
            return Err(StorageError::Poisoned);
        }
        let at = |name: &str| {
            if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            }
        };
        for segment in &self.manifest.segments {
            snapshot.link(&self.root.join(&segment.filename), &at(&segment.filename))?;
        }
        if self.root.join("manifest.json").try_exists()? {
            let bytes = serde_json::to_vec(&self.manifest)
                .map_err(|_| StorageError::Corrupt("could not encode snapshot manifest"))?;
            snapshot.write(&at("manifest.json"), &bytes)?;
        }
        snapshot.grow(
            &self.root.join("wal.log"),
            self.wal_bytes + self.wal_sealing,
            &at("wal.log"),
        )
    }

    pub fn checkpoint(&mut self, blocks: &[SnapshotBlock]) -> Result<(), StorageError> {
        if self.poisoned {
            return Err(StorageError::Poisoned);
        }
        if blocks.len() > self.options.max_segments
            || blocks
                .iter()
                .any(|block| block.payload.len() > self.options.max_segment_bytes)
        {
            return Err(StorageError::Limit("snapshot segment count/size exceeded"));
        }
        let result = self.checkpoint_inner(blocks);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn checkpoint_inner(&mut self, blocks: &[SnapshotBlock]) -> Result<(), StorageError> {
        let generation = self
            .manifest
            .generation
            .checked_add(1)
            .ok_or(StorageError::Limit("generation exhausted"))?;
        let mut manifest = self.manifest.clone();
        manifest.generation = generation;
        manifest.through_sequence = self.sequence;
        manifest.segments.clear();
        if self.options.compression == Compression::Zstd {
            manifest.version = 2;
        }
        for (index, block) in blocks.iter().enumerate() {
            let filename = format!("segment-{generation:020}-{index:06}.seg");
            let (bytes, encoded_bytes) =
                segment::encode(block, &manifest, self.options.compression)?;
            sealed_file(&self.root, &filename, &bytes)?;
            manifest.segments.push(Segment {
                filename,
                partition: block.partition,
                payload_bytes: block.payload.len(),
                encoded_bytes,
            });
        }
        let bytes = serde_json::to_vec(&manifest)
            .map_err(|_| StorageError::Corrupt("could not encode snapshot manifest"))?;
        if bytes.len() > MANIFEST_LIMIT {
            return Err(StorageError::Limit("manifest size exceeded"));
        }
        atomic_file(&self.root, "manifest.json", &bytes)?;
        self.manifest = manifest;
        atomic_file(
            &self.root,
            "wal.log",
            &wal_header(self.manifest.database_id, self.sequence),
        )?;
        let mut wal = OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.root.join("wal.log"))?;
        wal.seek(SeekFrom::End(0))?;
        self.wal = Arc::new(wal);
        // Frames before this point are in the checkpoint, synced above.
        self.syncer.swap(Arc::clone(&self.wal));
        self.wal_bytes = WAL_HEADER;
        self.wal_sealing = 0;
        self.cleanup_orphans()
    }

    fn cleanup_orphans(&self) -> Result<(), StorageError> {
        let referenced: std::collections::BTreeSet<_> = self
            .manifest
            .segments
            .iter()
            .map(|segment| segment.filename.as_str())
            .collect();
        let mut removed = false;
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let base = name.strip_suffix(".tmp").unwrap_or(&name);
            let segment_owned = base
                .strip_prefix("segment-")
                .and_then(|name| name.strip_suffix(".seg"))
                .and_then(|name| name.split_once('-'))
                .is_some_and(|(generation, index)| {
                    generation.len() == 20
                        && index.len() == 6
                        && generation
                            .bytes()
                            .chain(index.bytes())
                            .all(|byte| byte.is_ascii_digit())
                        && generation.parse::<u64>().is_ok()
                });
            if (segment_owned && !referenced.contains(name.as_ref()))
                || name == "wal.log.tmp"
                || name == "manifest.json.tmp"
            {
                fs::remove_file(entry.path())?;
                removed = true;
            }
        }
        if removed {
            sync_directory(&self.root)?;
        }
        Ok(())
    }
}
