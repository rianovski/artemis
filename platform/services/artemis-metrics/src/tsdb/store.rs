//! The TSDB behind `Engine` when `storage = "tsdb"`: per tenant a head of
//! active series, immutable blocks on disk, and one WAL for all tenants.
//!
//! Differences from the journal engine, by design:
//! - timestamps are whole milliseconds (sub-millisecond precision is cut
//!   off) and every value is stored as float bits (integers convert);
//! - a sample older than its series' newest sample in the head is refused
//!   unless it is already stored with the same value;
//! - points and state-bytes limits apply to what the head holds in memory,
//!   not to blocks on disk (the disk guard covers those).

use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use artemis_protocol::remote_write::{Label, MetricMetadata};

/// Samples dropped under `limits.skip_out_of_order`, process-wide.
pub static SKIPPED_OUT_OF_ORDER: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
/// Samples dropped under `limits.skip_out_of_order` because their series
/// already holds a different value at that timestamp (the first value stays).
/// Refusing the batch instead dropped its other samples with it (2026-12-02).
/// Live head series over all tenants, as of the last ingest
/// (`artemis_metrics_head_series`).
pub static HEAD_SERIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static SKIPPED_CONFLICTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Unix seconds of the last conflict logged, so at most one a minute is.
static CONFLICT_LOGGED: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// Adds one sample of a batch. Two values for one sample refused the whole
/// batch: ~24 batches a minute on the hub (2026-12-02); Prometheus refuses
/// only the sample. With `skip_out_of_order` the first value is kept.
fn keep_first(
    points: &mut Points,
    labels: &[Label],
    time: i64,
    bits: u64,
    limits: &Limits,
) -> Result<(), EngineError> {
    // Senders write in time order, most often one sample per series.
    if points.last().is_none_or(|(last, _)| *last < time) {
        points.push((time, bits));
        return Ok(());
    }
    match points.binary_search_by_key(&time, |(t, _)| *t) {
        Err(at) => points.insert(at, (time, bits)),
        Ok(at) if points[at].1 != bits => {
            if !limits.skip_out_of_order {
                return Err(EngineError::Conflict);
            }
            note_conflict(
                labels,
                time,
                "two values for one sample in a batch; kept the first",
            );
        }
        Ok(_) => {}
    }
    Ok(())
}

/// Merges the series of a batch that carry the same labels (two scrape
/// targets relabelled alike) into the first of them.
fn merge_repeated(series: &mut Vec<PreparedSeries>, limits: &Limits) -> Result<(), EngineError> {
    let mut order: Vec<(u64, u32)> = series
        .iter()
        .enumerate()
        .map(|(at, one)| (one.hash, at as u32))
        .collect();
    order.sort_unstable();
    let mut merged = false;
    for same in order.chunk_by(|a, b| a.0 == b.0) {
        // Different labels may share a hash, so each is compared with all before it.
        for (n, (_, at)) in same.iter().enumerate().skip(1) {
            let at = *at as usize;
            let Some(first) = same[..n]
                .iter()
                .map(|(_, first)| *first as usize)
                .find(|first| series[*first].labels == series[at].labels)
            else {
                continue;
            };
            merged = true;
            let labels = std::mem::take(&mut series[at].labels);
            for (time, bits) in std::mem::take(&mut series[at].points) {
                keep_first(&mut series[first].points, &labels, time, bits, limits)?;
            }
        }
    }
    if merged {
        // Canonical labels always hold the metric's name.
        series.retain(|one| !one.labels.is_empty());
    }
    Ok(())
}

/// Counts a sample kept at its first value and logs its series once a
/// minute, so the sender can be found.
fn note_conflict(labels: &[Label], timestamp_ms: i64, message: &'static str) {
    use std::sync::atomic::Ordering::Relaxed;
    SKIPPED_CONFLICTS.fetch_add(1, Relaxed);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let last = CONFLICT_LOGGED.load(Relaxed);
    if now - last >= 60
        && CONFLICT_LOGGED
            .compare_exchange(last, now, Relaxed, Relaxed)
            .is_ok()
    {
        let series = labels
            .iter()
            .map(|l| format!("{}={:?}", l.name, l.value))
            .collect::<Vec<_>>()
            .join(",");
        tracing::warn!(%series, timestamp_ms, "{message}");
    }
}
/// Samples taken into a tenant's out-of-order head, process-wide.
pub static ACCEPTED_OUT_OF_ORDER: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// WAL and checkpoint records of a tenant's out-of-order head carry its
/// index with this bit set (so out-of-order ingest needs < 128 tenants).
const OOO_TENANT_BIT: u8 = 0x80;
/// The out-of-order head is written to a block once it holds this many
/// samples, or once no out-of-order sample arrived for `ooo_idle_ms`.
const OOO_FLUSH_SAMPLES: u64 = 1_000_000;
/// Beyond this the out-of-order head takes nothing more until it is flushed.
const OOO_MAX_SAMPLES: u64 = 4_000_000;

fn wall_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
use artemis_storage::StorageError;
use prost::Message;
use serde::{Deserialize, Serialize};

use super::{
    block::{self, Block, BlockError},
    head::{AppendError, Appended, Head, label_hash},
    wal::{Record, Wal, WalError},
};
use crate::engine::{
    Accounting, Batch, EngineError, Limits, Matcher, Point, Series, Timestamp, Value,
    canonical_labels, metadata_charge, validate_metadata,
};

const HOUR_MS: i64 = 3_600_000;
/// Default width of a block cut from the head (`Store::set_head_window`).
pub const BLOCK_MS: i64 = 2 * HOUR_MS;
/// Width of a compacted block.
pub const DAY_MS: i64 = 24 * HOUR_MS;

impl From<WalError> for StorageError {
    fn from(error: WalError) -> Self {
        match error {
            WalError::Io(e) => StorageError::Io(e),
            WalError::Vault(e) => StorageError::Vault(e),
            WalError::Corrupt(what) => StorageError::Corrupt(what),
        }
    }
}

impl From<BlockError> for StorageError {
    fn from(error: BlockError) -> Self {
        match error {
            BlockError::Io(e) => StorageError::Io(e),
            BlockError::Corrupt(what) => StorageError::Corrupt(what),
        }
    }
}

fn storage(error: impl Into<StorageError>) -> EngineError {
    EngineError::Storage(error.into())
}

#[derive(Clone, PartialEq, Message)]
struct MetadataFile {
    #[prost(message, repeated, tag = "1")]
    entries: Vec<MetricMetadata>,
}

#[derive(Default, Serialize, Deserialize)]
struct StateFile {
    tenants: Vec<String>,
    floor: Option<(i64, u32)>,
}

struct Tenant {
    index: u8,
    head: Head,
    blocks: Vec<Arc<Block>>,
    metadata: BTreeMap<String, MetricMetadata>,
    max_time: Option<i64>,
    cut_to: i64,
    /// `head.heap_bytes()` as of the last cut, retention or open, plus an
    /// estimate for what was written since: measuring walks every series,
    /// too slow for every write.
    head_bytes: usize,
    /// Samples older than the head could take (see `set_out_of_order_window`),
    /// held until written to an out-of-order block.
    ooo: Head,
    /// Wall-clock time of the last out-of-order sample taken.
    ooo_last_write: i64,
}

/// (time in ms, value bits), sorted by time, one per time.
type Points = Vec<(i64, u64)>;

struct PreparedSeries {
    /// `label_hash` of the labels, computed outside the lock.
    hash: u64,
    labels: Vec<Label>,
    points: Points,
}

/// A write checked and canonicalized outside the engine lock (`Store::prepare`).
pub struct Prepared {
    tenant: String,
    series: Vec<PreparedSeries>,
    metadata: BTreeMap<String, MetricMetadata>,
    min_time: Option<Timestamp>,
}

pub struct Store {
    dir: PathBuf,
    _lock: File,
    wal: Wal,
    tenants: BTreeMap<String, Tenant>,
    floor: Option<Timestamp>,
    generation: u64,
    sequence: u64,
    poisoned: bool,
    background: bool,
    job_running: bool,
    /// A block's width and how long after its end it is cut.
    block_ms: i64,
    lag_ms: i64,
    /// How far behind the newest sample an out-of-order sample is still
    /// taken (0: never), and how long its head waits idle before a flush.
    ooo_window_ms: i64,
    ooo_idle_ms: i64,
}

/// A series' labels as head symbol ids, and the chunks a cut moves.
type CutSeries = (Box<[(u32, u32)]>, Vec<ChunkRef>);

/// A head chunk handed to a cut, shared rather than copied.
pub struct ChunkRef {
    min_time: i64,
    max_time: i64,
    count: u16,
    bytes: std::sync::Arc<[u8]>,
}

/// Work that runs without the engine lock: everything it reads is
/// immutable (shared chunks, blocks on disk) and everything it writes is new.
pub enum Job {
    Cut {
        tenant: String,
        parent: PathBuf,
        before: i64,
        symbols: Vec<std::sync::Arc<str>>,
        series: Vec<CutSeries>,
        /// For a flush of the out-of-order head: its series and sample
        /// counts as written.
        out_of_order: Option<Vec<(u32, u64)>>,
    },
    Checkpoint {
        dir: PathBuf,
        seq: u64,
        heads: Vec<super::wal::HeadSnapshot>,
    },
    Compact {
        tenant: String,
        parent: PathBuf,
        sources: Vec<PathBuf>,
    },
}

pub enum Done {
    Cut {
        tenant: String,
        before: i64,
        dir: Option<PathBuf>,
        out_of_order: Option<Vec<(u32, u64)>>,
    },
    Checkpoint,
    Compact {
        tenant: String,
        sources: Vec<PathBuf>,
        dir: Option<PathBuf>,
    },
}

impl Job {
    pub fn kind(&self) -> &'static str {
        match self {
            Job::Cut {
                out_of_order: Some(_),
                ..
            } => "out_of_order_flush",
            Job::Cut { .. } => "cut",
            Job::Checkpoint { .. } => "checkpoint",
            Job::Compact { .. } => "compact",
        }
    }

    pub fn run(self) -> Result<Done, EngineError> {
        match self {
            Job::Cut {
                tenant,
                parent,
                before,
                symbols,
                mut series,
                out_of_order,
            } => {
                let name = |id: u32| -> &str { &symbols[id as usize] };
                series.sort_by(|a, b| {
                    a.0.iter()
                        .map(|(n, v)| (name(*n), name(*v)))
                        .cmp(b.0.iter().map(|(n, v)| (name(*n), name(*v))))
                });
                let used: std::collections::BTreeSet<String> = series
                    .iter()
                    .flat_map(|(pairs, _)| pairs.iter().flat_map(|(n, v)| [*n, *v]))
                    .collect::<std::collections::HashSet<u32>>()
                    .into_iter()
                    .map(|id| name(id).to_owned())
                    .collect();
                let mut writer = if out_of_order.is_some() {
                    block::Writer::new_out_of_order(&parent, &tenant, used)
                } else {
                    block::Writer::new(&parent, &tenant, 0, used)
                }
                .map_err(storage)?;
                let key = |pairs: &[(u32, u32)]| -> Vec<(&str, &str)> {
                    pairs.iter().map(|(n, v)| (name(*n), name(*v))).collect()
                };
                // An out-of-order head replayed from the log may hold one label
                // set under two ids (written, flushed, written again): merged.
                for group in series.chunk_by(|a, b| key(&a.0) == key(&b.0)) {
                    let (pairs, chunks) = &group[0];
                    let labels: Vec<Label> = pairs
                        .iter()
                        .map(|(n, v)| Label {
                            name: name(*n).into(),
                            value: name(*v).into(),
                        })
                        .collect();
                    let raw: Vec<(i64, i64, u16, &[u8])> = chunks
                        .iter()
                        .map(|c| (c.min_time, c.max_time, c.count, &c.bytes[..]))
                        .collect();
                    if group.len() == 1 {
                        writer.add_chunks(&labels, &raw).map_err(storage)?;
                        continue;
                    }
                    let mut merged = BTreeMap::new();
                    for (_, chunks) in group {
                        for c in chunks {
                            merged.extend(super::chunk::Iter::new(&c.bytes, c.count));
                        }
                    }
                    let samples: Vec<(i64, f64)> = merged.into_iter().collect();
                    writer.add(&labels, &samples).map_err(storage)?;
                }
                let dir = writer.finish().map_err(storage)?;
                Ok(Done::Cut {
                    tenant,
                    before,
                    dir,
                    out_of_order,
                })
            }
            Job::Checkpoint { dir, seq, heads } => {
                super::wal::write_checkpoint_heads(&dir, seq, &heads).map_err(storage)?;
                Ok(Done::Checkpoint)
            }
            Job::Compact {
                tenant,
                parent,
                sources,
            } => {
                let blocks = sources
                    .iter()
                    .map(Block::open)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(storage)?;
                let dir = block::compact(&parent, &tenant, 1, &blocks.iter().collect::<Vec<_>>())
                    .map_err(storage)?;
                Ok(Done::Compact {
                    tenant,
                    sources,
                    dir,
                })
            }
        }
    }
}

fn read_all(path: &Path) -> std::io::Result<Vec<u8>> {
    Ok(artemis_vault::read(path, u64::MAX)?.unwrap_or_default())
}

/// Replaces a file, sealed when encryption is on.
fn write_atomic(path: &Path, data: &[u8]) -> Result<(), EngineError> {
    let tmp = path.with_extension("tmp");
    let mut out = artemis_vault::Writer::create(&tmp).map_err(storage)?;
    out.write_all(data).map_err(storage)?;
    out.finish().map_err(storage)?;
    fs::rename(&tmp, path).map_err(storage)?;
    if let Some(parent) = path.parent() {
        File::open(parent)
            .and_then(|d| d.sync_all())
            .map_err(storage)?;
    }
    Ok(())
}

impl Store {
    pub fn open(path: &Path, tenants: &[String]) -> Result<Self, EngineError> {
        let dir = path.join("tsdb");
        fs::create_dir_all(&dir).map_err(storage)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("LOCK"))
            .map_err(storage)?;
        if lock.try_lock().is_err() {
            return Err(storage(StorageError::Locked));
        }
        let state_path = dir.join("state.json");
        let mut state: StateFile = match read_all(&state_path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| storage(StorageError::Corrupt("tsdb state")))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => StateFile::default(),
            Err(e) => return Err(storage(e)),
        };
        if state.tenants.iter().any(|t| !tenants.contains(t)) {
            return Err(storage(StorageError::Corrupt(
                "stored tenant is no longer configured",
            )));
        }
        for tenant in tenants {
            if !state.tenants.contains(tenant) {
                state.tenants.push(tenant.clone());
            }
        }
        if state.tenants.len() > usize::from(u8::MAX) {
            return Err(EngineError::Invalid("too many tenants"));
        }
        write_atomic(
            &state_path,
            &serde_json::to_vec(&state).expect("state json"),
        )?;
        let floor = state.floor.map(|(millis, sub_millis_ns)| Timestamp {
            millis,
            sub_millis_ns,
        });

        let mut by_index = BTreeMap::new();
        let mut map = BTreeMap::new();
        for (index, name) in state.tenants.iter().enumerate() {
            let blocks_dir = dir.join("blocks").join(name);
            fs::create_dir_all(&blocks_dir).map_err(storage)?;
            let mut blocks = vec![];
            let mut entries: Vec<_> = fs::read_dir(&blocks_dir)
                .map_err(storage)?
                .filter_map(Result::ok)
                .map(|e| e.path())
                .collect();
            entries.sort();
            for entry in entries {
                if entry.extension().is_some_and(|e| e == "tmp") {
                    fs::remove_dir_all(&entry).map_err(storage)?;
                    continue;
                }
                blocks.push(Arc::new(Block::open(&entry).map_err(storage)?));
            }
            // A crash after compaction but before its sources were deleted
            // leaves level-0 blocks inside a compacted one: drop them.
            let compacted: Vec<(i64, i64)> = blocks
                .iter()
                .filter(|b| b.meta().level > 0)
                .map(|b| (b.meta().min_time, b.meta().max_time))
                .collect();
            let mut kept = vec![];
            for block in blocks {
                let m = block.meta();
                if m.level == 0
                    && !m.out_of_order
                    && compacted
                        .iter()
                        .any(|(lo, hi)| *lo <= m.min_time && m.max_time <= *hi)
                {
                    fs::remove_dir_all(block.dir()).map_err(storage)?;
                } else {
                    kept.push(block);
                }
            }
            let blocks = kept;
            let metadata = match read_all(&dir.join(format!("metadata-{name}.pb"))) {
                Ok(bytes) => MetadataFile::decode(bytes.as_slice())
                    .map_err(|_| storage(StorageError::Corrupt("tsdb metadata")))?
                    .entries
                    .into_iter()
                    .map(|m| (m.metric_family_name.clone(), m))
                    .collect(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
                Err(e) => return Err(storage(e)),
            };
            let cut_to = blocks
                .iter()
                .map(|b| b.meta().max_time + 1)
                .max()
                .unwrap_or(i64::MIN);
            by_index.insert(index as u8, name.clone());
            map.insert(
                name.clone(),
                Tenant {
                    index: index as u8,
                    head: Head::new(),
                    blocks,
                    metadata,
                    max_time: None,
                    cut_to,
                    head_bytes: 0,
                    ooo: Head::new(),
                    ooo_last_write: 0,
                },
            );
        }

        let wal = Wal::open_with(dir.join("wal"), |record| {
            let tenant = match &record {
                Record::Series { tenant, .. }
                | Record::Chunk { tenant, .. }
                | Record::Samples { tenant, .. } => *tenant,
            };
            // An index of no tenant with the out-of-order bit set names that
            // tenant's out-of-order head.
            let (index, ooo) = if !by_index.contains_key(&tenant) && tenant & OOO_TENANT_BIT != 0 {
                (tenant & !OOO_TENANT_BIT, true)
            } else {
                (tenant, false)
            };
            let head = by_index
                .get(&index)
                .and_then(|name| map.get_mut(name))
                .map(|t| if ooo { &mut t.ooo } else { &mut t.head })
                .ok_or(super::wal::WalError::Corrupt("tsdb wal tenant"))?;
            match record {
                Record::Series { id, labels, .. } => head.restore_series(id, &labels),
                Record::Chunk {
                    id, count, bytes, ..
                } => head.restore_chunk(id, count, &bytes),
                Record::Samples { samples, .. } => {
                    for (id, t, v) in samples {
                        if floor.is_none_or(|f| Timestamp::milliseconds(t) >= f) {
                            let _ = head.append(id, t, v);
                        }
                    }
                }
            }
            Ok(())
        })
        .map_err(storage)?;
        for tenant in map.values_mut() {
            tenant.max_time = tenant
                .head
                .ids()
                .filter_map(|id| {
                    let s = tenant.head.series(id)?;
                    let open = s.open();
                    if open.is_empty() {
                        s.closed().last().map(|c| c.max_time)
                    } else {
                        Some(open.max_time())
                    }
                })
                .max();
            tenant.head_bytes = tenant.head.heap_bytes();
        }
        Ok(Self {
            dir,
            _lock: lock,
            wal,
            tenants: map,
            floor,
            generation: 0,
            sequence: 0,
            poisoned: false,
            background: false,
            job_running: false,
            block_ms: BLOCK_MS,
            lag_ms: HOUR_MS,
            ooo_window_ms: 0,
            ooo_idle_ms: 120_000,
        })
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    pub fn retention_floor(&self) -> Option<Timestamp> {
        self.floor
    }

    fn tenant(&self, name: &str) -> Result<&Tenant, EngineError> {
        self.tenants.get(name).ok_or(EngineError::Tenant)
    }

    pub fn accounting(&self, name: &str) -> Result<Accounting, EngineError> {
        let tenant = self.tenant(name)?;
        let block_samples: u64 = tenant.blocks.iter().map(|b| b.meta().samples).sum();
        Ok(Accounting {
            series: tenant.head.series_count(),
            points: (tenant.head.samples() + block_samples) as usize,
            // Exact here (reports, admin); writes check limits against the
            // running estimate in `head_bytes`.
            state_bytes: tenant.head.heap_bytes()
                + tenant.blocks.iter().map(|b| b.heap_bytes()).sum::<usize>()
                + tenant.metadata.values().map(metadata_charge).sum::<usize>(),
            metadata: tenant.metadata.len(),
        })
    }

    fn totals(&self) -> (usize, usize, usize) {
        self.tenants.values().fold((0, 0, 0), |(s, p, b), t| {
            (
                s + t.head.series_count(),
                p + t.head.samples() as usize,
                b + t.head_bytes,
            )
        })
    }

    /// The head's memory breakdown for one tenant (`examples/head_report.rs`).
    pub fn head_report(&self, name: &str) -> Option<Vec<(&'static str, u64)>> {
        self.tenants.get(name).map(|t| t.head.report())
    }

    pub fn metadata(&self, name: &str) -> Result<Vec<MetricMetadata>, EngineError> {
        Ok(self.tenant(name)?.metadata.values().cloned().collect())
    }

    pub fn ingest(&mut self, batch: Batch, limits: &Limits) -> Result<usize, EngineError> {
        let (count, token) = self.ingest_deferred(batch, limits)?;
        if let Some(token) = token {
            self.wal.sync_handle().sync(token).map_err(|error| {
                self.poisoned = true;
                storage(error)
            })?;
        }
        Ok(count)
    }

    /// The log's group commit (`SyncHandle`), for `ingest_deferred`.
    pub fn sync_handle(&self) -> super::wal::SyncHandle {
        self.wal.sync_handle()
    }

    /// `ingest` without the log sync: the samples are in the head and
    /// written to the log, durable once `sync_handle().sync(token)` returns.
    /// Acknowledge a write only after that.
    pub fn ingest_deferred(
        &mut self,
        batch: Batch,
        limits: &Limits,
    ) -> Result<(usize, Option<u64>), EngineError> {
        let prepared = Self::prepare(batch, limits)?;
        self.ingest_prepared(prepared, limits)
    }

    /// The part of a write that needs no store: limits, canonical labels,
    /// samples sorted per series, conflicts within the batch, metadata.
    /// Run it before taking the engine lock (`ingest_prepared`).
    pub fn prepare(batch: Batch, limits: &Limits) -> Result<Prepared, EngineError> {
        if batch.series.len() > limits.max_batch_series
            || batch.metadata.len() > limits.max_metadata
            || batch.encoded_len() > limits.max_batch_bytes
        {
            return Err(EngineError::Limit("batch size"));
        }
        let mut prepared: Vec<PreparedSeries> = Vec::with_capacity(batch.series.len());
        let mut raw = 0usize;
        let mut min_time: Option<Timestamp> = None;
        for series in batch.series {
            raw = raw
                .checked_add(series.points.len())
                .ok_or(EngineError::Limit("batch points"))?;
            if raw > limits.max_batch_points {
                return Err(EngineError::Limit("batch points"));
            }
            let labels = canonical_labels(series.labels)?;
            let mut points = Points::with_capacity(series.points.len());
            for point in series.points {
                let time = point
                    .timestamp
                    .ok_or(EngineError::Invalid("missing timestamp"))?;
                let value = point
                    .value
                    .ok_or(EngineError::Invalid("missing sample value"))?;
                if time.sub_millis_ns >= 1_000_000 {
                    return Err(EngineError::Invalid("invalid timestamp precision"));
                }
                min_time = Some(min_time.map_or(time, |m: Timestamp| m.min(time)));
                keep_first(
                    &mut points,
                    &labels,
                    time.millis,
                    value.as_f64().to_bits(),
                    limits,
                )?;
            }
            prepared.push(PreparedSeries {
                hash: label_hash(&labels),
                labels,
                points,
            });
        }
        merge_repeated(&mut prepared, limits)?;
        let mut metadata = BTreeMap::new();
        for entry in batch.metadata {
            validate_metadata(&entry)?;
            // Senders merge families from several targets whose HELP or
            // TYPE differ (vmagent); the last one wins, as in Prometheus.
            metadata.insert(entry.metric_family_name.clone(), entry);
        }
        Ok(Prepared {
            tenant: batch.tenant,
            series: prepared,
            metadata,
            min_time,
        })
    }

    /// Applies a prepared write: under the engine lock.
    pub fn ingest_prepared(
        &mut self,
        prepared: Prepared,
        limits: &Limits,
    ) -> Result<(usize, Option<u64>), EngineError> {
        if self.poisoned {
            return Err(storage(StorageError::Poisoned));
        }
        let Prepared {
            tenant: name,
            series,
            metadata,
            min_time,
        } = prepared;
        let mut token = None;
        let tenant = self.tenant(&name)?;
        if let (Some(floor), Some(min)) = (self.floor, min_time)
            && min < floor
        {
            return Err(EngineError::Invalid("sample precedes retention floor"));
        }
        let mut next_id = tenant.head.next_id();
        let mut new_series: Vec<(u32, Vec<Label>)> = vec![];
        let mut samples: Vec<(u32, i64, f64)> = vec![];
        // Out of order: taken when older than the head's lag (a backfill,
        // not a sender's reordering) and within the window.
        let ooo_range = match tenant.max_time {
            Some(max) if self.ooo_window_ms > 0 && tenant.ooo.samples() < OOO_MAX_SAMPLES => {
                (max - self.ooo_window_ms)..(max - self.lag_ms)
            }
            _ => 0..0,
        };
        let mut ooo_next_id = tenant.ooo.next_id();
        let mut ooo_new_series: Vec<(u32, Vec<Label>)> = vec![];
        let mut ooo_samples: Vec<(u32, i64, f64)> = vec![];
        samples.reserve(series.iter().map(|one| one.points.len()).sum());
        for PreparedSeries {
            hash,
            labels,
            points,
        } in series
        {
            let existing = tenant.head.lookup_hashed(hash, &labels);
            let mut pending = vec![];
            let mut late = vec![];
            for (t, bits) in points {
                let v = f64::from_bits(bits);
                match existing.map(|id| tenant.head.check(id, t, v)) {
                    None | Some(Ok(Appended::New)) => pending.push((t, v)),
                    Some(Ok(Appended::Duplicate)) => {}
                    Some(Err(AppendError::Conflict)) if limits.skip_out_of_order => {
                        note_conflict(
                            &labels,
                            t,
                            "sample conflicts with a stored value; kept the first",
                        );
                    }
                    Some(Err(AppendError::Conflict)) => return Err(EngineError::Conflict),
                    Some(Err(AppendError::OutOfOrder)) if ooo_range.contains(&t) => {
                        late.push((t, v));
                    }
                    Some(Err(AppendError::OutOfOrder)) if limits.skip_out_of_order => {
                        SKIPPED_OUT_OF_ORDER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    Some(Err(AppendError::OutOfOrder)) => {
                        return Err(EngineError::Invalid(
                            "sample is older than the series' newest sample",
                        ));
                    }
                }
            }
            if !late.is_empty() {
                let known = tenant.ooo.lookup(&labels);
                let mut taken = vec![];
                for (t, v) in late {
                    match known.map(|id| tenant.ooo.check(id, t, v)) {
                        None | Some(Ok(Appended::New)) => taken.push((t, v)),
                        Some(Ok(Appended::Duplicate)) => {}
                        // Older than what the out-of-order head holds, or
                        // a different value there: dropped, as before.
                        Some(Err(_)) => {
                            SKIPPED_OUT_OF_ORDER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                }
                if !taken.is_empty() {
                    let id = known.unwrap_or_else(|| {
                        let id = ooo_next_id;
                        ooo_next_id += 1;
                        ooo_new_series.push((id, labels.clone()));
                        id
                    });
                    ooo_samples.extend(taken.into_iter().map(|(t, v)| (id, t, v)));
                }
            }
            if pending.is_empty() {
                continue;
            }
            let id = existing.unwrap_or_else(|| {
                let id = next_id;
                next_id += 1;
                new_series.push((id, labels));
                id
            });
            samples.extend(pending.into_iter().map(|(t, v)| (id, t, v)));
        }
        let changed_metadata: Vec<MetricMetadata> = metadata
            .into_values()
            .filter(|entry| tenant.metadata.get(&entry.metric_family_name) != Some(entry))
            .collect();
        let added_metadata = changed_metadata
            .iter()
            .filter(|e| !tenant.metadata.contains_key(&e.metric_family_name))
            .count();

        let (total_series, total_points, total_bytes) = self.totals();
        HEAD_SERIES.store(total_series as u64, std::sync::atomic::Ordering::Relaxed);
        let new_bytes = new_series.len() * 1024 + samples.len() * 2;
        if tenant.head.series_count() + new_series.len() > limits.max_tenant_series
            || total_series + new_series.len() > limits.max_total_series
        {
            return Err(EngineError::Limit("series"));
        }
        if tenant.head.samples() as usize + samples.len() > limits.max_tenant_points
            || total_points + samples.len() > limits.max_total_points
        {
            return Err(EngineError::Limit("points"));
        }
        if tenant.head_bytes + new_bytes > limits.max_tenant_state_bytes
            || total_bytes + new_bytes > limits.max_total_state_bytes
        {
            return Err(EngineError::Limit("state bytes"));
        }
        if tenant.metadata.len() + added_metadata > limits.max_metadata {
            return Err(EngineError::Limit("metadata"));
        }
        if samples.is_empty() && ooo_samples.is_empty() && changed_metadata.is_empty() {
            return Ok((0, None));
        }

        let index = tenant.index;
        if !changed_metadata.is_empty() {
            let mut all = tenant.metadata.clone();
            for entry in &changed_metadata {
                all.insert(entry.metric_family_name.clone(), entry.clone());
            }
            write_atomic(
                &self.dir.join(format!("metadata-{name}.pb")),
                &MetadataFile {
                    entries: all.into_values().collect(),
                }
                .encode_to_vec(),
            )?;
        }
        if !samples.is_empty() || !ooo_samples.is_empty() {
            let mut records: Vec<Record> = new_series
                .iter()
                .map(|(id, labels)| Record::Series {
                    tenant: index,
                    id: *id,
                    labels: labels.clone(),
                })
                .collect();
            if !samples.is_empty() {
                records.push(Record::Samples {
                    tenant: index,
                    samples: samples.clone(),
                });
            }
            let ooo_index = index | OOO_TENANT_BIT;
            records.extend(ooo_new_series.iter().map(|(id, labels)| Record::Series {
                tenant: ooo_index,
                id: *id,
                labels: labels.clone(),
            }));
            if !ooo_samples.is_empty() {
                records.push(Record::Samples {
                    tenant: ooo_index,
                    samples: ooo_samples.clone(),
                });
            }
            match self.wal.append_deferred(&records) {
                Ok(written) => token = Some(written),
                Err(error) => {
                    self.poisoned = true;
                    return Err(storage(error));
                }
            }
        }
        let tenant = self.tenants.get_mut(&name).expect("tenant");
        for (id, labels) in &new_series {
            let created = tenant.head.get_or_create(labels);
            debug_assert_eq!(created, *id);
        }
        for (id, t, v) in &samples {
            let _ = tenant.head.append(*id, *t, *v);
            tenant.max_time = Some(tenant.max_time.map_or(*t, |m| m.max(*t)));
        }
        for (id, labels) in &ooo_new_series {
            let created = tenant.ooo.get_or_create(labels);
            debug_assert_eq!(created, *id);
        }
        for (id, t, v) in &ooo_samples {
            let _ = tenant.ooo.append(*id, *t, *v);
        }
        if !ooo_samples.is_empty() {
            tenant.ooo_last_write = wall_ms();
            ACCEPTED_OUT_OF_ORDER.fetch_add(
                ooo_samples.len() as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        tenant.head_bytes += new_bytes;
        for entry in changed_metadata {
            tenant
                .metadata
                .insert(entry.metric_family_name.clone(), entry);
        }
        self.generation = self.generation.wrapping_add(1);
        self.sequence += 1;
        if !self.background {
            self.run_inline()?;
        }
        Ok((samples.len() + ooo_samples.len(), token))
    }

    /// Runs every due job here (tests and tools without a server).
    fn run_inline(&mut self) -> Result<(), EngineError> {
        while let Some(mut job) = self.next_job()? {
            loop {
                let done = job.run();
                match self.finish_job(done)? {
                    Some(next) => job = next,
                    None => break,
                }
            }
        }
        Ok(())
    }

    /// Sets the head window: blocks `block_ms` wide (dividing a day), cut
    /// `lag_ms` after their end. The head holds up to their sum.
    pub fn set_head_window(&mut self, block_ms: i64, lag_ms: i64) {
        assert!(block_ms > 0 && DAY_MS % block_ms == 0 && (0..=block_ms).contains(&lag_ms));
        self.block_ms = block_ms;
        self.lag_ms = lag_ms;
    }

    /// Takes samples up to `window_ms` behind the newest one into an
    /// out-of-order head when the head refuses them, instead of dropping
    /// them: those older than the head's lag only, so a sender's reordering
    /// still goes by `skip_out_of_order`. The out-of-order head is logged like
    /// the head and written to its own level-0 block once idle for
    /// `idle_ms` or large. 0 turns it off.
    pub fn set_out_of_order_window(
        &mut self,
        window_ms: i64,
        idle_ms: i64,
    ) -> Result<(), EngineError> {
        if window_ms > 0 && self.tenants.values().any(|t| t.index & OOO_TENANT_BIT != 0) {
            return Err(EngineError::Invalid(
                "out-of-order ingest needs fewer than 128 tenants",
            ));
        }
        self.ooo_window_ms = window_ms.max(0);
        self.ooo_idle_ms = idle_ms.max(0);
        Ok(())
    }

    /// With background maintenance on, writes never cut, compact or
    /// checkpoint; the server runs `next_job` / `Job::run` / `finish_job`
    /// on its own thread, holding the engine lock only to start and finish.
    pub fn set_background(&mut self, background: bool) {
        self.background = background;
    }

    /// The next cut or compaction to run, if one is due and none is running.
    /// A cut takes every head chunk ending before the last block boundary
    /// an hour behind the newest sample, by reference.
    pub fn next_job(&mut self) -> Result<Option<Job>, EngineError> {
        if self.job_running || self.poisoned {
            return Ok(None);
        }
        for (name, tenant) in &self.tenants {
            let Some(max_time) = tenant.max_time else {
                continue;
            };
            let before = (max_time - self.lag_ms).div_euclid(self.block_ms) * self.block_ms;
            if before <= tenant.cut_to {
                continue;
            }
            let head = &tenant.head;
            let mut series = vec![];
            for id in head.ids() {
                let Some(s) = head.series(id) else { continue };
                let mut chunks: Vec<ChunkRef> = s
                    .closed()
                    .iter()
                    .filter(|c| c.max_time < before)
                    .map(|c| ChunkRef {
                        min_time: c.min_time,
                        max_time: c.max_time,
                        count: c.count,
                        bytes: c.bytes.clone(),
                    })
                    .collect();
                let open = s.open();
                if !open.is_empty() && open.max_time() < before {
                    chunks.push(ChunkRef {
                        min_time: open.min_time(),
                        max_time: open.max_time(),
                        count: open.len(),
                        bytes: open.bytes().into(),
                    });
                }
                if !chunks.is_empty() {
                    series.push((head.label_ids(id), chunks));
                }
            }
            self.job_running = true;
            return Ok(Some(Job::Cut {
                tenant: name.clone(),
                parent: self.dir.join("blocks").join(name),
                before,
                symbols: head.symbol_table(),
                series,
                out_of_order: None,
            }));
        }
        let now = wall_ms();
        for (name, tenant) in &self.tenants {
            let ooo = &tenant.ooo;
            if ooo.series_count() == 0
                || (ooo.samples() < OOO_FLUSH_SAMPLES
                    && now - tenant.ooo_last_write < self.ooo_idle_ms)
            {
                continue;
            }
            let mut series = vec![];
            for id in ooo.ids() {
                let Some(s) = ooo.series(id) else { continue };
                let mut chunks: Vec<ChunkRef> = s
                    .closed()
                    .iter()
                    .map(|c| ChunkRef {
                        min_time: c.min_time,
                        max_time: c.max_time,
                        count: c.count,
                        bytes: c.bytes.clone(),
                    })
                    .collect();
                let open = s.open();
                if !open.is_empty() {
                    chunks.push(ChunkRef {
                        min_time: open.min_time(),
                        max_time: open.max_time(),
                        count: open.len(),
                        bytes: open.bytes().into(),
                    });
                }
                series.push((ooo.label_ids(id), chunks));
            }
            self.job_running = true;
            return Ok(Some(Job::Cut {
                tenant: name.clone(),
                parent: self.dir.join("blocks").join(name),
                before: i64::MIN,
                symbols: ooo.symbol_table(),
                series,
                out_of_order: Some(ooo.sample_counts()),
            }));
        }
        for (name, tenant) in &self.tenants {
            let mut days: BTreeMap<i64, Vec<PathBuf>> = BTreeMap::new();
            for block in &tenant.blocks {
                let m = block.meta();
                let day = m.max_time.div_euclid(DAY_MS);
                if m.level == 0 && (day + 1) * DAY_MS <= tenant.cut_to {
                    days.entry(day).or_default().push(block.dir().to_path_buf());
                }
            }
            if let Some(sources) = days.into_values().find(|d| d.len() > 1) {
                self.job_running = true;
                return Ok(Some(Job::Compact {
                    tenant: name.clone(),
                    parent: self.dir.join("blocks").join(name),
                    sources,
                }));
            }
        }
        Ok(None)
    }

    /// Applies a finished job and returns the follow-up, if any: a cut is
    /// followed by the WAL checkpoint it makes possible.
    pub fn finish_job(
        &mut self,
        done: Result<Done, EngineError>,
    ) -> Result<Option<Job>, EngineError> {
        let done = match done {
            Ok(done) => done,
            Err(error) => {
                self.job_running = false;
                self.poisoned = true;
                return Err(error);
            }
        };
        match done {
            Done::Cut {
                tenant: name,
                before,
                dir,
                out_of_order,
            } => {
                let tenant = self.tenants.get_mut(&name).expect("tenant");
                if let Some(dir) = dir {
                    match Block::open(dir) {
                        Ok(block) => tenant.blocks.push(Arc::new(block)),
                        Err(error) => {
                            self.job_running = false;
                            self.poisoned = true;
                            return Err(storage(error));
                        }
                    }
                }
                if let Some(flushed) = out_of_order {
                    // The log keeps these samples until the next checkpoint;
                    // replayed after a crash, they are flushed again, and the
                    // overlapping blocks merge by timestamp.
                    tenant.ooo.drop_flushed(&flushed);
                    self.job_running = false;
                    self.generation = self.generation.wrapping_add(1);
                    return Ok(None);
                }
                // Chunks that closed while the block was written end after
                // `before`, so truncating drops exactly what was written.
                tenant.head.truncate_before(before);
                tenant.cut_to = before;
                tenant.head_bytes = tenant.head.heap_bytes();
                self.generation = self.generation.wrapping_add(1);
                match self.checkpoint_job() {
                    Ok(job) => Ok(Some(job)),
                    Err(error) => {
                        self.job_running = false;
                        Err(error)
                    }
                }
            }
            Done::Checkpoint => {
                self.job_running = false;
                Ok(None)
            }
            Done::Compact {
                tenant: name,
                sources,
                dir,
            } => {
                self.job_running = false;
                let tenant = self.tenants.get_mut(&name).expect("tenant");
                let present = sources
                    .iter()
                    .all(|s| tenant.blocks.iter().any(|b| b.dir() == s));
                let Some(dir) = dir else { return Ok(None) };
                if !present {
                    // Retention removed a source meanwhile; the next round
                    // compacts what is left.
                    fs::remove_dir_all(&dir).map_err(storage)?;
                    return Ok(None);
                }
                let block = Block::open(&dir).map_err(storage)?;
                tenant
                    .blocks
                    .retain(|b| !sources.iter().any(|s| b.dir() == s));
                tenant.blocks.push(Arc::new(block));
                tenant
                    .blocks
                    .sort_by_key(|b| (b.meta().min_time, b.meta().max_time));
                for source in &sources {
                    fs::remove_dir_all(source).map_err(storage)?;
                }
                self.generation = self.generation.wrapping_add(1);
                Ok(None)
            }
        }
    }

    /// Starts a new WAL segment and takes the head as checkpoint records,
    /// sharing chunk bytes; the job writes them while writes go on.
    fn checkpoint_job(&mut self) -> Result<Job, EngineError> {
        let seq = self.wal.cut().map_err(|e| {
            self.poisoned = true;
            storage(e)
        })?;
        let heads = self
            .tenants
            .values()
            .flat_map(|t| {
                let ooo =
                    (t.ooo.series_count() > 0).then(|| t.ooo.snapshot(t.index | OOO_TENANT_BIT));
                std::iter::once(t.head.snapshot(t.index)).chain(ooo)
            })
            .collect();
        Ok(Job::Checkpoint {
            dir: self.wal.dir().to_path_buf(),
            seq,
            heads,
        })
    }

    /// Adds the TSDB to an online snapshot under `tsdb/`: state, the
    /// write-ahead log and every live block, linked. Returns false, adding
    /// nothing, while a background cut, checkpoint or compaction runs: those
    /// delete files outside the lock, so the caller retries after it ends.
    pub fn backup_into(
        &self,
        snapshot: &mut artemis_storage::snapshot::Snapshot,
    ) -> Result<bool, StorageError> {
        if self.poisoned {
            return Err(StorageError::Poisoned);
        }
        if self.job_running {
            return Ok(false);
        }
        let state = self.dir.join("state.json");
        if state.try_exists()? {
            snapshot.link(&state, "tsdb/state.json")?;
        }
        self.wal.backup_into(snapshot, "tsdb/wal")?;
        for (name, tenant) in &self.tenants {
            for block in &tenant.blocks {
                let dir = block.dir();
                let Some(block_name) = dir.file_name().and_then(|n| n.to_str()) else {
                    return Err(StorageError::Corrupt("block directory name"));
                };
                let mut files: Vec<_> = fs::read_dir(dir)?
                    .filter_map(Result::ok)
                    .map(|e| e.path())
                    .collect();
                files.sort();
                for file in files {
                    let Some(file_name) = file.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    snapshot.link(
                        &file,
                        &format!("tsdb/blocks/{name}/{block_name}/{file_name}"),
                    )?;
                }
            }
        }
        Ok(true)
    }

    /// Starts a new WAL segment and checkpoints the head into it, here.
    pub fn checkpoint(&mut self) -> Result<(), EngineError> {
        let job = self.checkpoint_job()?;
        if let Err(error) = job.run() {
            self.poisoned = true;
            return Err(error);
        }
        Ok(())
    }

    pub fn retain_from(&mut self, floor: Timestamp) -> Result<(), EngineError> {
        if floor.sub_millis_ns >= 1_000_000 || self.floor.is_some_and(|old| floor < old) {
            return Err(EngineError::Invalid("retention floor must advance"));
        }
        let state = StateFile {
            tenants: {
                let mut names: Vec<(u8, String)> = self
                    .tenants
                    .iter()
                    .map(|(n, t)| (t.index, n.clone()))
                    .collect();
                names.sort();
                names.into_iter().map(|(_, n)| n).collect()
            },
            floor: Some((floor.millis, floor.sub_millis_ns)),
        };
        write_atomic(
            &self.dir.join("state.json"),
            &serde_json::to_vec(&state).expect("state json"),
        )?;
        self.floor = Some(floor);
        let mut head_changed = false;
        for tenant in self.tenants.values_mut() {
            let mut kept = vec![];
            for block in std::mem::take(&mut tenant.blocks) {
                if block.meta().max_time < floor.millis {
                    fs::remove_dir_all(block.dir()).map_err(storage)?;
                } else {
                    kept.push(block);
                }
            }
            tenant.blocks = kept;
            // The floor moves every maintenance tick; truncating rebuilds
            // the head and needs a checkpoint, so only when it drops data.
            if tenant.head.any_before(floor.millis) {
                tenant.head.truncate_before(floor.millis);
                tenant.head_bytes = tenant.head.heap_bytes();
                head_changed = true;
            }
        }
        self.generation = self.generation.wrapping_add(1);
        if head_changed {
            self.checkpoint()?;
        }
        Ok(())
    }

    pub fn select_rows(
        &self,
        name: &str,
        matchers: &[Matcher],
        start: Timestamp,
        end: Timestamp,
        limits: (usize, usize, usize),
        first_evaluation: Option<(Timestamp, usize)>,
    ) -> Result<Vec<Series>, EngineError> {
        self.prepare_select(name, matchers, start, end, limits, first_evaluation, None)?
            .run()
    }

    /// Takes what a selection needs from the store: the in-memory heads'
    /// samples copied, the overlapping blocks shared. The caller can then
    /// drop the engine lock before [`Selection::run`] reads the blocks, so a
    /// long read never holds back writes, nor the reads queued behind them.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_select(
        &self,
        name: &str,
        matchers: &[Matcher],
        start: Timestamp,
        end: Timestamp,
        limits: (usize, usize, usize),
        first_evaluation: Option<(Timestamp, usize)>,
        thin: Option<crate::thin::Cut>,
    ) -> Result<Selection, EngineError> {
        let tenant = self.tenant(name)?;
        let low = match self.floor {
            Some(floor) if floor > start => floor,
            _ => start,
        };
        let ms = |t: Timestamp| t.millis + i64::from(t.sub_millis_ns > 0);
        let (lo, hi) = (ms(low), end.millis);
        let mut memory = Rows::new();
        let mut blocks = Vec::new();
        if lo <= hi {
            blocks = tenant
                .blocks
                .iter()
                .filter(|b| b.meta().max_time >= lo && b.meta().min_time <= hi)
                .cloned()
                .collect();
            let head = &tenant.head;
            memory = head_rows(
                head,
                &head.matching(matchers),
                |id| match first_evaluation {
                    Some((first, keep)) => head.latest_samples_in(id, (lo, hi), first.millis, keep),
                    None => head.samples_in(id, lo, hi),
                },
            );
            let ooo = &tenant.ooo;
            for (labels, mut samples) in head_rows(ooo, &ooo.matching(matchers), |id| {
                ooo.samples_in(id, lo, hi)
            }) {
                let held = memory.entry(labels).or_default();
                // The head wins a timestamp both hold.
                overlay(&mut samples, std::mem::take(held));
                *held = samples;
            }
        }
        Ok(Selection {
            matchers: matchers.to_vec(),
            blocks,
            memory,
            range: (lo, hi),
            limits,
            first_evaluation,
            thin,
        })
    }
}

impl Store {
    /// The label sets of the series matching `matchers` with a chunk in
    /// `[start, end]`, from the head's chunk bounds and the blocks' chunk
    /// indexes: no sample is decoded. For `/api/v1/labels`, `/label/…/values`
    /// and `/series`, which only ask which series there are.
    pub fn series(
        &self,
        name: &str,
        matchers: &[Matcher],
        start: Timestamp,
        end: Timestamp,
        projection: &crate::query::Projection,
        max_series: usize,
    ) -> Result<Vec<Vec<Label>>, EngineError> {
        use crate::query::Projection;
        let tenant = self.tenant(name)?;
        let low = match self.floor {
            Some(floor) if floor > start => floor,
            _ => start,
        };
        let ms = |t: Timestamp| t.millis + i64::from(t.sub_millis_ns > 0);
        let (lo, hi) = (ms(low), end.millis);
        let mut found = std::collections::BTreeSet::new();
        if lo > hi {
            return Ok(Vec::new());
        }
        // Kept as projected, so a listing of names holds a few hundred
        // entries, not every series.
        let mut add = |labels: Vec<Label>| {
            match projection {
                Projection::All => {
                    found.insert(labels);
                }
                Projection::Names => {
                    for label in labels {
                        found.insert(vec![Label {
                            name: label.name,
                            value: String::new(),
                        }]);
                    }
                }
                Projection::Values(wanted) => {
                    if let Some(label) = labels.into_iter().find(|l| &l.name == wanted) {
                        found.insert(vec![label]);
                    }
                }
            }
            if found.len() > max_series {
                Err(EngineError::Limit("query series"))
            } else {
                Ok(())
            }
        };
        for id in tenant.head.matching(matchers) {
            if tenant.head.overlaps(id, lo, hi) {
                add(tenant.head.labels(id))?;
            }
        }
        for id in tenant.ooo.matching(matchers) {
            if !tenant.ooo.samples_in(id, lo, hi).is_empty() {
                add(tenant.ooo.labels(id))?;
            }
        }
        let blocks: Vec<_> = tenant
            .blocks
            .iter()
            .filter(|b| b.meta().max_time >= lo && b.meta().min_time <= hi)
            .collect();
        for group in blocks.chunks(PARALLEL_BLOCK_READS) {
            let read = std::thread::scope(|scope| {
                let workers: Vec<_> = group
                    .iter()
                    .map(|block| {
                        scope.spawn(move || {
                            let meta = block.meta();
                            let covered = meta.min_time >= lo && meta.max_time <= hi;
                            match projection {
                                // Every series of a block inside the range
                                // has a sample in it, so without matchers
                                // its postings table answers: reading each
                                // series entry took a day of names 16 s on
                                // one ingester (2026-12-07). A block reaching
                                // past the range reads, per value, series
                                // only until one has a chunk in it.
                                Projection::Names if matchers.is_empty() => match covered {
                                    true => block.label_names(),
                                    false => block.label_names_in((lo, hi)),
                                }
                                .map(|names| {
                                    names
                                        .into_iter()
                                        .map(|name| {
                                            (
                                                vec![Label {
                                                    name,
                                                    value: String::new(),
                                                }],
                                                (lo, hi),
                                            )
                                        })
                                        .collect()
                                })
                                .map_err(storage),
                                Projection::Values(wanted) if matchers.is_empty() => {
                                    match covered {
                                        true => block.label_values(wanted),
                                        false => block.label_values_in(wanted, (lo, hi)),
                                    }
                                    .map(|values| {
                                        values
                                            .into_iter()
                                            .map(|value| {
                                                (
                                                    vec![Label {
                                                        name: wanted.clone(),
                                                        value,
                                                    }],
                                                    (lo, hi),
                                                )
                                            })
                                            .collect()
                                    })
                                    .map_err(storage)
                                }
                                _ => block_spans(block, matchers, (lo, hi)),
                            }
                        })
                    })
                    .collect();
                workers
                    .into_iter()
                    .map(|w| {
                        w.join()
                            .unwrap_or(Err(EngineError::Unavailable("block read")))
                    })
                    .collect::<Vec<_>>()
            });
            for spans in read {
                for (labels, _) in spans? {
                    add(labels)?;
                }
            }
        }
        Ok(found.into_iter().collect())
    }
}

/// Selected samples by label set, each series' in strictly increasing time.
type Rows = BTreeMap<Vec<Label>, Vec<(i64, f64)>>;

/// Samples worth a thread of their own when read from memory.
const PARALLEL_SAMPLES: usize = 32_768;

/// The labels and samples (`read`) of the series `ids` of a head, without
/// those that have none.
fn head_rows(
    head: &super::head::Head,
    ids: &[u32],
    read: impl Fn(u32) -> Vec<(i64, f64)> + Sync,
) -> Rows {
    let average = head.samples() as usize / head.series_count().max(1);
    let parts = crate::parallel::ranges(
        ids.len(),
        ids.len() * average.max(16),
        PARALLEL_SAMPLES,
        |range| {
            let mut rows = ids[range]
                .iter()
                .filter_map(|id| {
                    let samples = read(*id);
                    (!samples.is_empty()).then(|| (head.labels(*id), samples))
                })
                .collect::<Vec<_>>();
            rows.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
            rows
        },
    );
    // Built from the whole list, which merges the sorted parts.
    parts.into_iter().flatten().collect()
}

/// Puts `newer` over `samples`, both in strictly increasing time: `newer`
/// wins a timestamp both hold. Parts seldom overlap, so most calls append.
fn overlay(samples: &mut Vec<(i64, f64)>, mut newer: Vec<(i64, f64)>) {
    let (Some(last), Some(first)) = (samples.last(), newer.first()) else {
        if samples.is_empty() {
            *samples = newer;
        }
        return;
    };
    if last.0 < first.0 {
        samples.append(&mut newer);
        return;
    }
    if newer[newer.len() - 1].0 < samples[0].0 {
        newer.append(samples);
        *samples = newer;
        return;
    }
    let mut merged = Vec::with_capacity(samples.len() + newer.len());
    let mut older = samples.iter().copied().peekable();
    for sample in newer {
        while let Some(earlier) = older.next_if(|(t, _)| *t < sample.0) {
            merged.push(earlier);
        }
        older.next_if(|(t, _)| *t == sample.0);
        merged.push(sample);
    }
    merged.extend(older);
    *samples = merged;
}

/// Puts samples read from chunks that overlap in time in order, the last
/// read of a timestamp kept.
fn in_order(samples: &mut Vec<(i64, f64)>) {
    if samples.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
        let ordered: BTreeMap<i64, f64> = samples.drain(..).collect();
        samples.extend(ordered);
    }
}

/// Blocks one selection reads at once.
const PARALLEL_BLOCK_READS: usize = 4;

/// The series of one block matching `matchers`, with samples in `[lo, hi]`.
#[allow(clippy::type_complexity)]
fn read_block(
    block: &Block,
    matchers: &[Matcher],
    (lo, hi): (i64, i64),
    (budget, max_bytes): (&std::sync::atomic::AtomicUsize, usize),
    latest: Option<(i64, usize)>,
    cut: Option<(
        &crate::thin::Cut,
        Option<&std::collections::HashSet<Vec<Label>>>,
    )>,
) -> Result<Vec<(Vec<Label>, Vec<(i64, f64)>)>, EngineError> {
    let mut symbols = std::collections::HashMap::new();
    let mut rows = Vec::new();
    for offset in block.candidates(matchers).map_err(storage)? {
        let (labels, metas) = block.series_with(offset, &mut symbols).map_err(storage)?;
        if !matchers.iter().all(|m| super::block::matches(m, &labels)) {
            continue;
        }
        let mut samples = match latest {
            Some((split, keep)) => {
                latest_chunk_samples(block, &metas, (lo, hi), split, keep).map_err(storage)?
            }
            None => block.samples(&metas, lo, hi).map_err(storage)?,
        };
        in_order(&mut samples);
        if let Some((split, keep)) = latest {
            latest_samples(&mut samples, split, keep);
        }
        if let Some((windows, only)) = cut
            && only.is_none_or(|only| only.contains(&labels))
        {
            windows.apply(&mut samples);
        }
        if !samples.is_empty() {
            let charge = crate::engine::series_charge(&labels) + 128 * samples.len();
            let used = budget.fetch_add(charge, std::sync::atomic::Ordering::Relaxed) + charge;
            if used > max_bytes {
                return Err(EngineError::Limit("query bytes"));
            }
            rows.push((labels, samples));
        }
    }
    Ok(rows)
}

/// The samples of `metas` in `[lo, hi]` that a latest-only select keeps
/// (`latest_samples`), decoding only the chunks it needs: every chunk after
/// `split`, and from the last chunk at or before it back until `keep` real
/// samples are found. `last_over_time(x[7d])` decoded each series' whole
/// week to keep one sample: 6k pod series took 1.1 s and 51k span series
/// 2.7 s (2026-12-07). Chunks that are not in time order are all decoded.
fn latest_chunk_samples(
    block: &Block,
    metas: &[super::block::ChunkMeta],
    (lo, hi): (i64, i64),
    split: i64,
    keep: usize,
) -> Result<Vec<(i64, f64)>, super::block::BlockError> {
    let metas: Vec<super::block::ChunkMeta> = metas
        .iter()
        .filter(|m| m.max_time >= lo && m.min_time <= hi)
        .cloned()
        .collect();
    if metas.windows(2).any(|w| w[0].max_time >= w[1].min_time) {
        return block.samples(&metas, lo, hi);
    }
    let after = metas.partition_point(|m| m.min_time <= split);
    let mut before: Vec<Vec<(i64, f64)>> = Vec::new();
    let mut real = 0;
    for m in metas[..after].iter().rev() {
        let samples = block.samples(std::slice::from_ref(m), lo, hi)?;
        real += samples
            .iter()
            .filter(|(t, v)| *t <= split && v.to_bits() != crate::engine::STALE_NAN_BITS)
            .count();
        before.push(samples);
        if real >= keep {
            break;
        }
    }
    let mut out: Vec<(i64, f64)> = before.into_iter().rev().flatten().collect();
    out.extend(block.samples(&metas[after..], lo, hi)?);
    Ok(out)
}

/// The series of one block matching `matchers` and the time each spans in
/// `[lo, hi]`, from its chunk index alone (no samples are decoded).
#[allow(clippy::type_complexity)]
fn block_spans(
    block: &Block,
    matchers: &[Matcher],
    (lo, hi): (i64, i64),
) -> Result<Vec<(Vec<Label>, (i64, i64))>, EngineError> {
    let mut symbols = std::collections::HashMap::new();
    let mut spans = Vec::new();
    for offset in block.candidates(matchers).map_err(storage)? {
        let (labels, metas) = block.series_with(offset, &mut symbols).map_err(storage)?;
        if !matchers.iter().all(|m| super::block::matches(m, &labels)) {
            continue;
        }
        let span = metas
            .iter()
            .filter(|m| m.max_time >= lo && m.min_time <= hi)
            .fold(None, |span: Option<(i64, i64)>, m| {
                let (a, b) = (m.min_time.max(lo), m.max_time.min(hi));
                Some(span.map_or((a, b), |(x, y)| (x.min(a), y.max(b))))
            });
        if let Some(span) = span {
            spans.push((labels, span));
        }
    }
    Ok(spans)
}

/// Cuts time-sorted `samples` to the latest `keep` real (non-stale) samples at
/// or before `split`, the staleness markers between them, and every sample
/// after `split`. Merging cut blocks and choosing again gives what choosing
/// from the uncut samples gives.
pub(crate) fn latest_samples(samples: &mut Vec<(i64, f64)>, split: i64, keep: usize) {
    let end = samples.partition_point(|(t, _)| *t <= split);
    let mut start = end;
    let mut real = 0;
    while start > 0 && real < keep {
        start -= 1;
        if samples[start].1.to_bits() != crate::engine::STALE_NAN_BITS {
            real += 1;
        }
    }
    samples.drain(..start);
}

/// A selection prepared under the engine lock; see [`Store::prepare_select`].
/// Blocks are immutable and keep their files open, so reading them after a
/// compaction or retention removed their directory still works.
pub struct Selection {
    matchers: Vec<Matcher>,
    blocks: Vec<Arc<Block>>,
    memory: Rows,
    range: (i64, i64),
    limits: (usize, usize, usize),
    first_evaluation: Option<(Timestamp, usize)>,
    /// How to cut each series (`crate::thin`).
    thin: Option<crate::thin::Cut>,
}

impl Selection {
    pub fn run(self) -> Result<Vec<Series>, EngineError> {
        let rows = self.run_samples()?;
        let samples = rows.iter().map(|(_, samples)| samples.len()).sum();
        Ok(crate::parallel::map(
            rows,
            samples,
            PARALLEL_SAMPLES,
            |(labels, samples)| Series {
                labels,
                points: samples
                    .into_iter()
                    .map(|(t, v)| {
                        Point::new(Timestamp::milliseconds(t), Value::FloatBits(v.to_bits()))
                    })
                    .collect(),
            },
        ))
    }

    /// [`Self::run`], with each series' samples in milliseconds.
    #[allow(clippy::type_complexity)]
    pub fn run_samples(self) -> Result<Vec<(Vec<Label>, Vec<(i64, f64)>)>, EngineError> {
        let Self {
            matchers,
            blocks,
            mut memory,
            range: (lo, hi),
            limits: (max_series, max_points, max_bytes),
            first_evaluation,
            thin,
        } = self;
        // A latest-only select (last_over_time pushdown) needs, per series,
        // the latest `keep` real samples up to the first evaluation and all
        // after it. Each block and the head are cut to that before they are
        // charged: a 24 h window of dense span series otherwise charged every
        // sample and was refused (2026-12-02).
        let latest = first_evaluation.map(|(first, keep)| (first.millis, keep));
        if let Some((split, keep)) = latest {
            for samples in memory.values_mut() {
                latest_samples(samples, split, keep);
            }
        }
        // The budget is charged as blocks are read, as the result is charged
        // below: a select past it stops before it holds all it found.
        let budget = std::sync::atomic::AtomicUsize::new(
            memory
                .iter()
                .map(|(labels, samples)| crate::engine::series_charge(labels) + 128 * samples.len())
                .sum(),
        );
        if budget.load(std::sync::atomic::Ordering::Relaxed) > max_bytes {
            return Err(EngineError::Limit("query bytes"));
        }
        // A block is cut on its own only when no other source of the
        // selection overlaps it in time: cutting interleaved parts could drop
        // a sample between two others and change a reset. The merge is cut
        // again below either way.
        let memory_from = memory
            .values()
            .filter_map(|samples| samples.first().map(|(t, _)| *t))
            .min()
            .unwrap_or(i64::MAX);
        let alone: Vec<bool> = blocks
            .iter()
            .enumerate()
            .map(|(i, block)| {
                let (a, b) = (block.meta().min_time.max(lo), block.meta().max_time.min(hi));
                thin.is_some_and(|cut| cut.overlap_safe())
                    || thin.is_some()
                        && !block.meta().out_of_order
                        && b < memory_from
                        && blocks.iter().enumerate().all(|(j, other)| {
                            j == i
                                || other.meta().max_time.min(hi) < a
                                || other.meta().min_time.max(lo) > b
                        })
            })
            .collect();
        // Blocks whose ranges overlap may still hold a series in parts that
        // do not: a few late samples stretch a day block's range back to
        // days before, so on 2026-12-06 every block of an ingester overlapped
        // every other and no 7 d select was cut. Each series of such a block
        // is cut on its own when no other source holds it in the same time;
        // the chunk index says that without decoding a sample.
        let only: Vec<Option<std::collections::HashSet<Vec<Label>>>> =
            if thin.is_some() && alone.iter().any(|a| !a) {
                let mut spans: std::collections::HashMap<Vec<Label>, Vec<(usize, i64, i64)>> =
                    std::collections::HashMap::new();
                for (labels, samples) in &memory {
                    if let (Some((a, _)), Some((b, _))) = (samples.first(), samples.last()) {
                        spans
                            .entry(labels.clone())
                            .or_default()
                            .push((usize::MAX, *a, *b));
                    }
                }
                let matchers_ref = &matchers;
                for (group_index, group) in blocks.chunks(PARALLEL_BLOCK_READS).enumerate() {
                    let read = std::thread::scope(|scope| {
                        let workers: Vec<_> = group
                            .iter()
                            .map(|block| {
                                scope.spawn(move || block_spans(block, matchers_ref, (lo, hi)))
                            })
                            .collect();
                        workers
                            .into_iter()
                            .map(|w| {
                                w.join()
                                    .unwrap_or(Err(EngineError::Unavailable("block read")))
                            })
                            .collect::<Vec<_>>()
                    });
                    for (offset, found) in read.into_iter().enumerate() {
                        let source = group_index * PARALLEL_BLOCK_READS + offset;
                        for (labels, (a, b)) in found? {
                            spans.entry(labels).or_default().push((source, a, b));
                        }
                    }
                }
                let mut only: Vec<Option<std::collections::HashSet<Vec<Label>>>> = alone
                    .iter()
                    .map(|a| (!a).then(std::collections::HashSet::new))
                    .collect();
                for (labels, parts) in spans {
                    for &(source, a, b) in &parts {
                        let Some(Some(set)) = only.get_mut(source) else {
                            continue;
                        };
                        if parts
                            .iter()
                            .all(|&(other, x, y)| other == source || y < a || x > b)
                        {
                            set.insert(labels.clone());
                        }
                    }
                }
                only
            } else {
                alone.iter().map(|_| None).collect()
            };
        let mut merged = Rows::new();
        // Block reads wait on the disk, so a few run at once; they merge in
        // block order, so a later block still wins a shared timestamp.
        let (matchers_ref, budget_ref) = (&matchers, &budget);
        for ((group, alone), only) in blocks
            .chunks(PARALLEL_BLOCK_READS)
            .zip(alone.chunks(PARALLEL_BLOCK_READS))
            .zip(only.chunks(PARALLEL_BLOCK_READS))
        {
            let read = std::thread::scope(|scope| {
                let workers: Vec<_> = group
                    .iter()
                    .zip(alone.iter().zip(only))
                    .map(|(block, (alone, only))| {
                        let cut = thin.as_ref().and_then(|thin| {
                            if *alone {
                                Some((thin, None))
                            } else {
                                only.as_ref().map(|only| (thin, Some(only)))
                            }
                        });
                        scope.spawn(move || {
                            read_block(
                                block,
                                matchers_ref,
                                (lo, hi),
                                (budget_ref, max_bytes),
                                latest,
                                cut,
                            )
                        })
                    })
                    .collect();
                workers
                    .into_iter()
                    .map(|w| {
                        w.join()
                            .unwrap_or(Err(EngineError::Unavailable("block read")))
                    })
                    .collect::<Vec<_>>()
            });
            for rows in read {
                for (labels, samples) in rows? {
                    overlay(merged.entry(labels).or_default(), samples);
                }
            }
        }
        // The heads win a timestamp the blocks also hold, as before.
        if merged.is_empty() {
            merged = memory;
        } else {
            for (labels, samples) in memory {
                overlay(merged.entry(labels).or_default(), samples);
            }
        }
        let mut result = Vec::new();
        let (mut count, mut bytes) = (0usize, 0usize);
        let samples = merged.values().map(Vec::len).sum();
        let rows = crate::parallel::map(
            merged.into_iter().collect(),
            samples,
            PARALLEL_SAMPLES,
            |(labels, mut chosen)| {
                if let Some((split, keep)) = latest {
                    latest_samples(&mut chosen, split, keep);
                }
                if let Some(cut) = thin
                    .as_ref()
                    .filter(|cut| latest.is_none() || cut.overlap_safe())
                {
                    cut.apply(&mut chosen);
                }
                (labels, chosen)
            },
        );
        for (labels, points) in rows {
            count += points.len();
            bytes += 128 * points.len();
            if bytes > max_bytes {
                return Err(EngineError::Limit("query bytes"));
            }
            if count > max_points {
                return Err(EngineError::Limit("query points"));
            }
            if points.is_empty() {
                continue;
            }
            bytes += crate::engine::series_charge(&labels);
            if bytes > max_bytes {
                return Err(EngineError::Limit("query bytes"));
            }
            if result.len() >= max_series {
                return Err(EngineError::Limit("query series"));
            }
            result.push((labels, points));
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn repeated_series_merge_even_when_other_labels_share_their_hash() {
        let label = |value: &str| {
            vec![Label {
                name: "__name__".into(),
                value: value.into(),
            }]
        };
        let one = |hash, name: &str, points: &[(i64, u64)]| PreparedSeries {
            hash,
            labels: label(name),
            points: points.to_vec(),
        };
        let limits = Limits {
            skip_out_of_order: true,
            ..Limits::default()
        };
        let mut series = vec![
            one(7, "a", &[(10, 1), (30, 3)]),
            one(7, "b", &[(10, 9)]),
            one(7, "a", &[(5, 0), (10, 2), (20, 2)]),
            one(8, "c", &[(1, 1)]),
            one(7, "b", &[(11, 9)]),
        ];
        merge_repeated(&mut series, &limits).unwrap();
        let kept: Vec<_> = series
            .iter()
            .map(|s| (s.labels[0].value.as_str(), s.points.clone()))
            .collect();
        assert_eq!(
            kept,
            [
                // The first value of time 10 stays.
                ("a", vec![(5, 0), (10, 1), (20, 2), (30, 3)]),
                ("b", vec![(10, 9), (11, 9)]),
                ("c", vec![(1, 1)]),
            ]
        );
        let mut series = vec![one(7, "a", &[(10, 1)]), one(7, "a", &[(10, 2)])];
        let strict = Limits {
            skip_out_of_order: false,
            ..Limits::default()
        };
        assert!(matches!(
            merge_repeated(&mut series, &strict),
            Err(EngineError::Conflict)
        ));
    }

    #[test]
    fn latest_samples_keeps_what_a_latest_choice_needs() {
        let stale = f64::from_bits(crate::engine::STALE_NAN_BITS);
        let mut samples = vec![(1, 1.0), (2, 2.0), (3, stale), (4, 4.0), (5, 5.0), (9, 9.0)];
        super::latest_samples(&mut samples, 5, 1);
        assert_eq!(samples.iter().map(|s| s.0).collect::<Vec<_>>(), vec![5, 9]);
        let mut samples = vec![(1, 1.0), (2, 2.0), (3, stale), (4, 4.0)];
        super::latest_samples(&mut samples, 3, 2);
        assert_eq!(
            samples.iter().map(|s| s.0).collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        let mut samples = vec![(6, 6.0)];
        super::latest_samples(&mut samples, 5, 1);
        assert_eq!(samples, vec![(6, 6.0)]);
    }

    #[test]
    fn latest_chunk_samples_choose_as_a_full_decode() {
        use super::super::block::{Block, SeriesData};
        let stale = f64::from_bits(crate::engine::STALE_NAN_BITS);
        let parent = tempfile::tempdir().unwrap();
        // 600 samples, five chunks of 120; chunk 3 is all staleness markers
        // and chunk 2 ends in a run of them.
        let samples: Vec<(i64, f64)> = (0..600)
            .map(|i| {
                let v = if (360..480).contains(&i) || (350..360).contains(&i) {
                    stale
                } else {
                    i as f64
                };
                (i * 1000, v)
            })
            .collect();
        let labels = vec![Label {
            name: "__name__".into(),
            value: "up".into(),
        }];
        let dir = super::super::block::write(
            parent.path(),
            "hub",
            0,
            vec![SeriesData {
                labels: labels.clone(),
                samples,
            }],
        )
        .unwrap()
        .unwrap();
        let block = Block::open(&dir).unwrap();
        let (_, metas) = block.series(block.all_series().unwrap()[0]).unwrap();
        assert_eq!(metas.len(), 5);
        let bits = |v: Vec<(i64, f64)>| {
            v.into_iter()
                .map(|(t, v)| (t, v.to_bits()))
                .collect::<Vec<_>>()
        };
        for (lo, hi) in [(0, 599_000), (100_000, 500_000), (250_000, 599_000)] {
            for split in [
                0, 119_000, 120_000, 300_000, 400_000, 479_000, 500_000, 599_000,
            ] {
                for keep in [1, 2, 130] {
                    let mut full = block.samples(&metas, lo, hi).unwrap();
                    super::latest_samples(&mut full, split, keep);
                    let mut cut =
                        super::latest_chunk_samples(&block, &metas, (lo, hi), split, keep).unwrap();
                    super::latest_samples(&mut cut, split, keep);
                    assert_eq!(bits(cut), bits(full), "{lo} {hi} {split} {keep}");
                }
            }
        }
        // The last chunk alone answers a latest-only select at the end.
        let read = super::latest_chunk_samples(&block, &metas, (0, 599_000), 599_000, 1).unwrap();
        assert_eq!(read.len(), 120);
    }
    use super::*;

    fn batch(t0: i64, n: i64, step: i64) -> Batch {
        Batch {
            tenant: "hub".into(),
            series: (0..3)
                .map(|s| Series {
                    labels: vec![
                        Label {
                            name: "__name__".into(),
                            value: "up".into(),
                        },
                        Label {
                            name: "job".into(),
                            value: format!("j{s}"),
                        },
                    ],
                    points: (0..n)
                        .map(|i| {
                            Point::new(
                                Timestamp::milliseconds(t0 + i * step),
                                Value::float((t0 + i * step) as f64),
                            )
                        })
                        .collect(),
                })
                .collect(),
            metadata: vec![],
        }
    }

    fn all(store: &Store) -> Vec<Series> {
        store
            .select_rows(
                "hub",
                &[Matcher::Equal("__name__".into(), "up".into())],
                Timestamp::milliseconds(i64::MIN / 2),
                Timestamp::milliseconds(i64::MAX / 2),
                (100, 1_000_000, 1 << 30),
                None,
            )
            .unwrap()
    }

    #[test]
    fn queries_span_blocks_and_head_across_reopen_and_retention() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            storage: crate::engine::StorageKind::Tsdb,
            max_batch_points: 100_000,
            ..Limits::default()
        };
        let step = 15_000;
        let per_batch = 240; // an hour
        {
            let mut store = Store::open(dir.path(), &["hub".into()]).unwrap();
            for hour in 0..6 {
                let t0 = hour * HOUR_MS;
                store.ingest(batch(t0, per_batch, step), &limits).unwrap();
            }
            assert!(!store.tenants["hub"].blocks.is_empty(), "a block was cut");
            let rows = all(&store);
            assert_eq!(rows.len(), 3);
            assert!(rows.iter().all(|r| r.points.len() == 6 * 240));
            // A retry of data already in a block is refused as out of
            // order or accepted as duplicate, never stored twice.
            let _ = store.ingest(batch(0, 10, step), &limits);
            assert!(all(&store).iter().all(|r| r.points.len() == 6 * 240));
        }
        let mut store = Store::open(dir.path(), &["hub".into()]).unwrap();
        let rows = all(&store);
        assert!(rows.iter().all(|r| r.points.len() == 6 * 240));
        let times: Vec<i64> = rows[0]
            .points
            .iter()
            .map(|p| p.timestamp.unwrap().millis)
            .collect();
        assert!(times.windows(2).all(|w| w[0] < w[1]));
        let blocks_before = store.tenants["hub"].blocks.len();
        store
            .retain_from(Timestamp::milliseconds(2 * HOUR_MS))
            .unwrap();
        assert!(store.tenants["hub"].blocks.len() < blocks_before);
        let rows = all(&store);
        assert!(rows.iter().all(|r| r.points.len() == 4 * 240));
        assert!(rows[0].points[0].timestamp.unwrap().millis >= 2 * HOUR_MS);
        drop(store);
        let store = Store::open(dir.path(), &["hub".into()]).unwrap();
        assert!(all(&store).iter().all(|r| r.points.len() == 4 * 240));
        assert!(Store::open(dir.path(), &["other".into()]).is_err());
    }

    /// `series` answers from chunk bounds what a selection of the samples
    /// answers, over blocks and the head, and keeps to its budget.
    #[test]
    fn series_from_the_index_answer_as_a_selection_does() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            storage: crate::engine::StorageKind::Tsdb,
            max_batch_points: 100_000,
            ..Limits::default()
        };
        let step = 15_000;
        let mut store = Store::open(dir.path(), &["hub".into()]).unwrap();
        // A series of the first hour only, so it is in a block alone.
        let mut first = batch(0, 240, step);
        for series in &mut first.series {
            series.labels[1].value.push_str("-early");
        }
        store.ingest(first, &limits).unwrap();
        for hour in 0..6 {
            store
                .ingest(batch(hour * HOUR_MS, 240, step), &limits)
                .unwrap();
        }
        assert!(!store.tenants["hub"].blocks.is_empty(), "a block was cut");
        let up = [Matcher::Equal("__name__".into(), "up".into())];
        let early = [Matcher::Regex(
            "job".into(),
            regex::Regex::new("^(?:.*-early)$").unwrap(),
            false,
        )];
        for matchers in [&up[..], &early[..]] {
            for (from, to) in [
                (0, 6 * HOUR_MS),
                (0, HOUR_MS / 2),
                (2 * HOUR_MS, 3 * HOUR_MS),
                (5 * HOUR_MS + 1, 7 * HOUR_MS),
                (9 * HOUR_MS, 10 * HOUR_MS),
            ] {
                let (from, to) = (Timestamp::milliseconds(from), Timestamp::milliseconds(to));
                let selected: Vec<Vec<Label>> = store
                    .select_rows("hub", matchers, from, to, (100, 1_000_000, 1 << 30), None)
                    .unwrap()
                    .into_iter()
                    .map(|row| row.labels)
                    .collect();
                let found = store
                    .series(
                        "hub",
                        matchers,
                        from,
                        to,
                        &crate::query::Projection::All,
                        100,
                    )
                    .unwrap();
                assert_eq!(found, selected, "{from:?}..{to:?}");
            }
        }
        let all = (
            Timestamp::milliseconds(0),
            Timestamp::milliseconds(6 * HOUR_MS),
        );
        let every = crate::query::Projection::All;
        assert_eq!(
            store
                .series("hub", &up, all.0, all.1, &every, 100)
                .unwrap()
                .len(),
            6
        );
        assert!(matches!(
            store.series("hub", &up, all.0, all.1, &every, 5),
            Err(EngineError::Limit(_))
        ));
        // Projected while kept: two names, six jobs, within a budget of six.
        let names = crate::query::Projection::Names;
        assert_eq!(
            store.series("hub", &up, all.0, all.1, &names, 2).unwrap(),
            vec![
                vec![Label {
                    name: "__name__".into(),
                    value: String::new()
                }],
                vec![Label {
                    name: "job".into(),
                    value: String::new()
                }],
            ]
        );
        let jobs = crate::query::Projection::Values("job".into());
        assert_eq!(
            store
                .series("hub", &up, all.0, all.1, &jobs, 6)
                .unwrap()
                .len(),
            6
        );
        // Without matchers, blocks inside the range answer from their
        // postings table: as projecting every series read does.
        for (from, to) in [
            (0, 6 * HOUR_MS),
            (0, 10 * HOUR_MS),
            (HOUR_MS / 2, 4 * HOUR_MS + 1),
            (2 * HOUR_MS, 3 * HOUR_MS),
        ] {
            let (from, to) = (Timestamp::milliseconds(from), Timestamp::milliseconds(to));
            let rows = store.series("hub", &[], from, to, &every, 1000).unwrap();
            for projection in [
                crate::query::Projection::Names,
                crate::query::Projection::Values("job".into()),
                crate::query::Projection::Values("__name__".into()),
                crate::query::Projection::Values("absent".into()),
            ] {
                let projected = projection.apply(rows.clone());
                assert_eq!(
                    store
                        .series("hub", &[], from, to, &projection, 1000)
                        .unwrap(),
                    projected,
                    "{projection:?} {from:?}..{to:?}"
                );
            }
        }
    }

    #[test]
    #[ignore = "timing, run by hand"]
    fn bench_select_wide_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            storage: crate::engine::StorageKind::Tsdb,
            max_batch_points: 10_000_000,
            max_batch_bytes: 1 << 34,
            max_batch_series: 10_000_000,
            max_tenant_series: 10_000_000,
            max_total_series: 10_000_000,
            max_tenant_points: 1 << 40,
            max_total_points: 1 << 40,
            max_tenant_state_bytes: 1 << 40,
            max_total_state_bytes: 1 << 40,
            ..Limits::default()
        };
        let mut store = Store::open(dir.path(), &["hub".into()]).unwrap();
        let wide = |t0: i64| Batch {
            tenant: "hub".into(),
            series: (0..20_000)
                .map(|s| Series {
                    labels: std::iter::once(("__name__".to_string(), "b".to_string()))
                        .chain(
                            (0..11).map(|k| (format!("l{k:02}"), format!("v{}", s % (k * 7 + 3)))),
                        )
                        .chain(std::iter::once(("zid".to_string(), format!("{s}"))))
                        .map(|(name, value)| Label { name, value })
                        .collect(),
                    points: (0..240)
                        .map(|i| {
                            Point::new(Timestamp::milliseconds(t0 + i * 15_000), Value::float(1.0))
                        })
                        .collect(),
                })
                .collect(),
            metadata: vec![],
        };
        for hour in 0..8 {
            store.ingest(wide(hour * HOUR_MS), &limits).unwrap();
            store.run_inline().unwrap();
        }
        let started = std::time::Instant::now();
        let rows = store
            .select_rows(
                "hub",
                &[Matcher::Equal("__name__".into(), "b".into())],
                Timestamp::milliseconds(0),
                Timestamp::milliseconds(5 * HOUR_MS),
                (1_000_000, 100_000_000, 1 << 40),
                None,
            )
            .unwrap();
        eprintln!(
            "BENCH {} series in {:?} blocks={}",
            rows.len(),
            started.elapsed(),
            store.tenants["hub"].blocks.len()
        );
    }

    #[test]
    fn a_block_read_past_the_byte_budget_stops_early() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            storage: crate::engine::StorageKind::Tsdb,
            max_batch_points: 100_000,
            ..Limits::default()
        };
        let mut store = Store::open(dir.path(), &["hub".into()]).unwrap();
        for hour in 0..6 {
            store
                .ingest(batch(hour * HOUR_MS, 240, 15_000), &limits)
                .unwrap();
        }
        assert!(!store.tenants["hub"].blocks.is_empty());
        let select = |max_bytes| {
            store.select_rows(
                "hub",
                &[Matcher::Equal("__name__".into(), "up".into())],
                Timestamp::milliseconds(0),
                Timestamp::milliseconds(2 * HOUR_MS),
                (100, 1_000_000, max_bytes),
                None,
            )
        };
        assert!(matches!(
            select(10_000),
            Err(EngineError::Limit("query bytes"))
        ));
        assert_eq!(select(1 << 30).unwrap().len(), 3);
    }

    #[test]
    fn a_prepared_selection_reads_blocks_retention_removed_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            storage: crate::engine::StorageKind::Tsdb,
            max_batch_points: 100_000,
            ..Limits::default()
        };
        let mut store = Store::open(dir.path(), &["hub".into()]).unwrap();
        for hour in 0..6 {
            store
                .ingest(batch(hour * HOUR_MS, 240, 15_000), &limits)
                .unwrap();
        }
        let expected = all(&store);
        let selection = store
            .prepare_select(
                "hub",
                &[Matcher::Equal("__name__".into(), "up".into())],
                Timestamp::milliseconds(i64::MIN / 2),
                Timestamp::milliseconds(i64::MAX / 2),
                (100, 1_000_000, 1 << 30),
                None,
                None,
            )
            .unwrap();
        // The engine lock is free now: retention deletes the blocks.
        let dirs: Vec<PathBuf> = store.tenants["hub"]
            .blocks
            .iter()
            .map(|b| b.dir().to_path_buf())
            .collect();
        assert!(!dirs.is_empty());
        store
            .retain_from(Timestamp::milliseconds(i64::MAX / 4))
            .unwrap();
        assert!(dirs.iter().all(|d| !d.exists()));
        assert_eq!(selection.run().unwrap(), expected);
    }

    #[test]
    fn a_late_backfill_fills_a_cut_range_and_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            storage: crate::engine::StorageKind::Tsdb,
            skip_out_of_order: true,
            ..Limits::default()
        };
        let open = |idle_ms: i64| {
            let mut store = Store::open(dir.path(), &["hub".into()]).unwrap();
            store.set_head_window(HOUR_MS, HOUR_MS / 2);
            store.set_out_of_order_window(6 * HOUR_MS, idle_ms).unwrap();
            store
        };
        let counts =
            |store: &Store| -> Vec<usize> { all(store).iter().map(|r| r.points.len()).collect() };
        {
            let mut store = open(i64::MAX / 2);
            // Hour 2 is missing; hour 5 makes it older than the head's lag.
            for hour in [0, 1, 3, 4, 5] {
                store
                    .ingest(batch(hour * HOUR_MS, 240, 15_000), &limits)
                    .unwrap();
            }
            assert_eq!(counts(&store), vec![5 * 240; 3]);
            let skipped = SKIPPED_OUT_OF_ORDER.load(std::sync::atomic::Ordering::Relaxed);
            assert_eq!(
                store
                    .ingest(batch(2 * HOUR_MS, 240, 15_000), &limits)
                    .unwrap(),
                3 * 240
            );
            assert_eq!(counts(&store), vec![6 * 240; 3]);
            // A reordered sample within the lag is still dropped.
            assert_eq!(
                store
                    .ingest(batch(6 * HOUR_MS - 600_001, 1, 15_000), &limits)
                    .unwrap(),
                0
            );
            assert!(SKIPPED_OUT_OF_ORDER.load(std::sync::atomic::Ordering::Relaxed) >= skipped + 3);
            assert_eq!(counts(&store), vec![6 * 240; 3]);
        }
        // Not flushed yet: the log brings it back.
        let mut store = open(0);
        assert_eq!(store.tenants["hub"].ooo.samples(), 3 * 240);
        assert_eq!(counts(&store), vec![6 * 240; 3]);
        // Idle: the next job writes it to its own block.
        store.run_inline().unwrap();
        assert_eq!(store.tenants["hub"].ooo.series_count(), 0);
        assert!(
            store.tenants["hub"]
                .blocks
                .iter()
                .any(|b| b.meta().out_of_order)
        );
        assert_eq!(counts(&store), vec![6 * 240; 3]);
        let times: Vec<i64> = all(&store)[0]
            .points
            .iter()
            .map(|p| p.timestamp.unwrap().millis)
            .collect();
        assert!(times.windows(2).all(|w| w[0] < w[1]));
        // A replay of the same range is a duplicate, then reopened twice
        // (once replaying the flushed samples again) nothing is lost or doubled.
        store
            .ingest(batch(2 * HOUR_MS, 240, 15_000), &limits)
            .unwrap();
        drop(store);
        let mut store = open(0);
        store.run_inline().unwrap();
        drop(store);
        let store = open(0);
        assert_eq!(counts(&store), vec![6 * 240; 3]);
    }

    #[test]
    fn blocks_stretched_by_another_series_still_cut_a_counter_select() {
        use super::super::block::{Block, SeriesData, write};
        let dir = tempfile::tempdir().unwrap();
        let label = |name: &str| {
            vec![Label {
                name: "__name__".into(),
                value: name.into(),
            }]
        };
        let up = |from: i64, to: i64| SeriesData {
            labels: label("up"),
            samples: (from * 240..to * 240)
                .map(|i| (i * 15_000, i as f64))
                .collect(),
        };
        // A slow series of another name stretches the first block over the
        // second, which holds the rest of `up` (2026-12-06: every block of an
        // ingester overlapped every other this way).
        let slow = SeriesData {
            labels: label("slow"),
            samples: vec![(0, 1.0), (9 * HOUR_MS, 2.0)],
        };
        let first = write(dir.path(), "hub", 0, vec![slow, up(0, 4)])
            .unwrap()
            .unwrap();
        let second = write(dir.path(), "hub", 0, vec![up(4, 9)])
            .unwrap()
            .unwrap();
        let blocks: Vec<Arc<Block>> = [first, second]
            .iter()
            .map(|path| Arc::new(Block::open(path).unwrap()))
            .collect();
        assert!(blocks[0].meta().max_time >= blocks[1].meta().min_time);
        let matchers = vec![Matcher::Equal("__name__".into(), "up".into())];
        let cut = crate::thin::Cut::Counter(crate::thin::Windows {
            first_ms: 9 * HOUR_MS,
            last_ms: 9 * HOUR_MS,
            step_ms: 60_000,
            range_ms: 9 * HOUR_MS,
        });
        let select = |max_bytes: usize, thin: Option<crate::thin::Cut>| {
            Selection {
                matchers: matchers.clone(),
                blocks: blocks.clone(),
                memory: BTreeMap::new(),
                range: (0, 9 * HOUR_MS),
                limits: (100, 1 << 30, max_bytes),
                first_evaluation: None,
                thin,
            }
            .run()
        };
        let points = |series: &[Series]| -> Vec<(i64, f64)> {
            series[0]
                .points
                .iter()
                .map(|p| (p.timestamp.unwrap().millis, p.value.unwrap().as_f64()))
                .collect()
        };
        let whole = points(&select(1 << 30, None).unwrap());
        assert_eq!(whole.len(), 9 * 240);
        let mut expected = whole.clone();
        cut.apply(&mut expected);
        // A budget far below the whole series: only cut blocks fit.
        assert!(matches!(
            select(40_000, None),
            Err(EngineError::Limit("query bytes"))
        ));
        // Each part keeps what a cut of the whole keeps, and only real
        // samples besides: a counter never drops between kept samples.
        let got = points(&select(40_000, Some(cut)).unwrap());
        assert!(expected.iter().all(|sample| got.contains(sample)));
        assert!(got.iter().all(|sample| whole.contains(sample)));
        assert!(got.len() < 100, "{} samples", got.len());
    }

    #[test]
    fn a_shorter_head_window_cuts_sooner_and_keeps_every_sample() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            storage: crate::engine::StorageKind::Tsdb,
            ..Limits::default()
        };
        let mut store = Store::open(dir.path(), &["hub".into()]).unwrap();
        store.set_head_window(HOUR_MS, HOUR_MS / 2);
        for hour in 0..6 {
            store
                .ingest(batch(hour * HOUR_MS, 240, 15_000), &limits)
                .unwrap();
        }
        let tenant = &store.tenants["hub"];
        // Newest sample 5:59: 5:29 floored to the hour is 5:00, where the
        // default window (2 h blocks, 1 h lag) would still be at 4:00.
        assert_eq!(tenant.cut_to, 5 * HOUR_MS);
        // One hour plus the open chunk; the default window keeps two.
        let per_series = tenant.head.samples() / tenant.head.series_count() as u64;
        assert!(per_series <= 240 + 120, "head holds {per_series} a series");
        assert!(all(&store).iter().all(|r| r.points.len() == 6 * 240));
    }

    #[test]
    fn thirty_days_compact_to_one_block_a_day_and_retention_drops_days() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            storage: crate::engine::StorageKind::Tsdb,
            max_batch_points: 100_000,
            ..Limits::default()
        };
        let step = 60_000;
        let mut store = Store::open(dir.path(), &["hub".into()]).unwrap();
        for hour in 0..30 * 24 {
            store
                .ingest(batch(hour * HOUR_MS, 60, step), &limits)
                .unwrap();
        }
        let levels: Vec<u32> = store.tenants["hub"]
            .blocks
            .iter()
            .map(|b| b.meta().level)
            .collect();
        let days = levels.iter().filter(|l| **l == 1).count();
        assert!((28..=30).contains(&days), "{levels:?}");
        assert!(
            levels.iter().filter(|l| **l == 0).count() <= 12,
            "{levels:?}"
        );
        let rows = all(&store);
        assert!(rows.iter().all(|r| r.points.len() == 30 * 24 * 60));
        let samples: u64 = store.tenants["hub"]
            .blocks
            .iter()
            .map(|b| b.meta().samples)
            .sum::<u64>()
            + store.tenants["hub"].head.samples();
        assert_eq!(samples, 3 * 30 * 24 * 60);
        store
            .retain_from(Timestamp::milliseconds(23 * DAY_MS))
            .unwrap();
        let rows = all(&store);
        assert!(rows.iter().all(|r| r.points.len() == 7 * 24 * 60));
        let kept = store.tenants["hub"].blocks.len();
        assert!(kept <= 7 + 12, "{kept}");
        drop(store);
        let store = Store::open(dir.path(), &["hub".into()]).unwrap();
        assert_eq!(store.tenants["hub"].blocks.len(), kept);
        assert!(all(&store).iter().all(|r| r.points.len() == 7 * 24 * 60));
    }

    #[test]
    fn background_jobs_lose_nothing_written_while_they_run() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            storage: crate::engine::StorageKind::Tsdb,
            max_batch_points: 100_000,
            ..Limits::default()
        };
        let step = 15_000;
        {
            let mut store = Store::open(dir.path(), &["hub".into()]).unwrap();
            store.set_background(true);
            for hour in 0..6 {
                store
                    .ingest(batch(hour * HOUR_MS, 240, step), &limits)
                    .unwrap();
            }
            assert!(store.tenants["hub"].blocks.is_empty(), "writes never cut");
            let mut job = store.next_job().unwrap().expect("a cut is due");
            assert!(store.next_job().unwrap().is_none(), "one job at a time");
            let mut hour = 6;
            loop {
                let done = job.run();
                // Writes land between a job's run and its finish.
                store
                    .ingest(batch(hour * HOUR_MS, 240, step), &limits)
                    .unwrap();
                hour += 1;
                match store.finish_job(done).unwrap() {
                    Some(next) => job = next,
                    None => break,
                }
            }
            assert!(!store.tenants["hub"].blocks.is_empty());
            let rows = all(&store);
            assert!(
                rows.iter().all(|r| r.points.len() == 8 * 240),
                "{}",
                rows[0].points.len()
            );
        }
        let store = Store::open(dir.path(), &["hub".into()]).unwrap();
        assert!(all(&store).iter().all(|r| r.points.len() == 8 * 240));
    }

    #[test]
    fn leftover_sources_of_a_compaction_are_dropped_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("tsdb").join("blocks").join("hub");
        let series = |t0: i64| {
            vec![block::SeriesData {
                labels: vec![Label {
                    name: "__name__".into(),
                    value: "up".into(),
                }],
                samples: (0..10).map(|i| (t0 + i * 1000, 1.0)).collect(),
            }]
        };
        let a = block::write(&parent, "hub", 0, series(0)).unwrap().unwrap();
        let b = block::write(&parent, "hub", 0, series(HOUR_MS))
            .unwrap()
            .unwrap();
        let sources = [Block::open(&a).unwrap(), Block::open(&b).unwrap()];
        block::compact(&parent, "hub", 1, &sources.iter().collect::<Vec<_>>())
            .unwrap()
            .unwrap();
        let store = Store::open(dir.path(), &["hub".into()]).unwrap();
        assert_eq!(store.tenants["hub"].blocks.len(), 1);
        assert!(!a.exists() && !b.exists());
        assert_eq!(all(&store)[0].points.len(), 20);
    }
}
