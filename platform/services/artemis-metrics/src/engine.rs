use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

use artemis_protocol::remote_write::{Label, MetricMetadata, WriteRequest};
use artemis_storage::{Journal, Options, SnapshotBlock, Source, StorageError};
use prost::Message;
use serde::Deserialize;
use thiserror::Error;

pub const STALE_NAN_BITS: u64 = 0x7ff0000000000002;
const HOUR_MS: i64 = 3_600_000;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Message)]
pub struct Timestamp {
    #[prost(sint64, tag = "1")]
    pub millis: i64,
    #[prost(uint32, tag = "2")]
    pub sub_millis_ns: u32,
}

impl Timestamp {
    pub fn milliseconds(millis: i64) -> Self {
        Self {
            millis,
            sub_millis_ns: 0,
        }
    }

    pub fn nanoseconds(nanos: u64) -> Self {
        Self {
            millis: (nanos / 1_000_000) as i64,
            sub_millis_ns: (nanos % 1_000_000) as u32,
        }
    }

    pub fn partition(self) -> i64 {
        self.millis.div_euclid(HOUR_MS)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, prost::Oneof)]
pub enum Value {
    #[prost(fixed64, tag = "2")]
    FloatBits(u64),
    #[prost(sint64, tag = "3")]
    Integer(i64),
}

impl Value {
    pub fn float(value: f64) -> Self {
        Self::FloatBits(value.to_bits())
    }
    pub fn as_f64(self) -> f64 {
        match self {
            Self::FloatBits(bits) => f64::from_bits(bits),
            Self::Integer(value) => value as f64,
        }
    }
    pub fn is_stale(self) -> bool {
        self == Self::FloatBits(STALE_NAN_BITS)
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct Point {
    #[prost(message, optional, tag = "1")]
    pub timestamp: Option<Timestamp>,
    #[prost(oneof = "Value", tags = "2, 3")]
    pub value: Option<Value>,
}

impl Point {
    pub fn new(timestamp: Timestamp, value: Value) -> Self {
        Self {
            timestamp: Some(timestamp),
            value: Some(value),
        }
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct Series {
    #[prost(message, repeated, tag = "1")]
    pub labels: Vec<Label>,
    #[prost(message, repeated, tag = "2")]
    pub points: Vec<Point>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Batch {
    #[prost(string, tag = "1")]
    pub tenant: String,
    #[prost(message, repeated, tag = "2")]
    pub series: Vec<Series>,
    #[prost(message, repeated, tag = "3")]
    pub metadata: Vec<MetricMetadata>,
}

#[derive(Clone, PartialEq, Message)]
struct Record {
    #[prost(uint32, tag = "1")]
    version: u32,
    #[prost(message, repeated, tag = "2")]
    batches: Vec<Batch>,
    #[prost(message, optional, tag = "3")]
    retention_floor: Option<Timestamp>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub max_batch_bytes: usize,
    pub max_batch_series: usize,
    pub max_batch_points: usize,
    pub max_tenant_series: usize,
    pub max_tenant_points: usize,
    pub max_total_series: usize,
    pub max_total_points: usize,
    pub max_tenant_state_bytes: usize,
    pub max_total_state_bytes: usize,
    pub max_metadata: usize,
    pub max_wal_bytes: u64,
    pub snapshot_compression: artemis_storage::Compression,
    /// `journal` (default) keeps every sample in memory behind the journal;
    /// `tsdb` keeps active series in a head and older data in blocks on disk.
    pub storage: StorageKind,
    /// TSDB only: width of a block cut from the head (divides a day), and
    /// how long after a block's end it is cut, for late samples. The head
    /// holds up to their sum, so they bound its memory.
    pub head_block_secs: u64,
    pub head_lag_secs: u64,
    /// TSDB only: drop a sample older than its series' newest one (counted
    /// in `out_of_order_samples_total`) instead of refusing the whole write,
    /// as Prometheus' receiver does. For senders that reorder on retry.
    pub skip_out_of_order: bool,
    /// TSDB only: take a sample the head refuses as out of order when it is
    /// older than `head_lag_secs` and at most this far behind the newest
    /// sample, into a separate head written to its own block (a backfill,
    /// such as a rule replay). 0 (default) turns it off.
    pub out_of_order_window_secs: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StorageKind {
    #[default]
    Journal,
    Tsdb,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_batch_bytes: 1_048_576,
            max_batch_series: 4_096,
            max_batch_points: 16_384,
            max_tenant_series: 10_000,
            max_tenant_points: 100_000,
            max_total_series: 100_000,
            max_total_points: 1_000_000,
            max_tenant_state_bytes: 33_554_432,
            max_total_state_bytes: 134_217_728,
            max_metadata: 4_096,
            max_wal_bytes: 16_777_216,
            snapshot_compression: artemis_storage::Compression::Zstd,
            storage: StorageKind::Journal,
            head_block_secs: 7_200,
            head_lag_secs: 3_600,
            skip_out_of_order: false,
            out_of_order_window_secs: 0,
        }
    }
}

/// A write applied but not yet durable (`Engine::remote_write_deferred`).
pub struct Pending {
    handle: crate::tsdb::wal::SyncHandle,
    token: u64,
}

impl Pending {
    /// Waits for the log sync that covers this write.
    pub fn sync(self) -> Result<(), EngineError> {
        self.handle.sync(self.token).map_err(|error| {
            EngineError::Storage(StorageError::Io(std::io::Error::other(error.to_string())))
        })
    }
}

/// Splits one remote-write request into batches within the batch limits.
///
/// Senders put up to a few hundred thousand samples in one request (the hub's
/// agent pushes 850 KB of Snappy RW 2.0), and VictoriaMetrics takes them
/// whole. A batch carries every label of every series, so such a request
/// passes the batch limits; it is written as several batches instead. A
/// retry after a later batch failed is harmless: identical samples at an
/// existing timestamp are skipped as duplicates.
/// A remote write as engine series and its metadata.
fn write_series(request: WriteRequest) -> Result<(Vec<MetricMetadata>, Vec<Series>), EngineError> {
    if request
        .timeseries
        .iter()
        .any(|series| !series.exemplars.is_empty() || !series.histograms.is_empty())
    {
        return Err(EngineError::Invalid(
            "exemplars and native histograms are unsupported",
        ));
    }
    let series = request
        .timeseries
        .into_iter()
        .map(|series| Series {
            labels: series.labels,
            points: series
                .samples
                .into_iter()
                .map(|sample| {
                    Point::new(
                        Timestamp::milliseconds(sample.timestamp),
                        Value::float(sample.value.unwrap_or(0.0)),
                    )
                })
                .collect(),
        })
        .collect();
    Ok((request.metadata, series))
}

/// A TSDB write checked and canonicalized without the engine
/// (`Engine::prepare_write`), applied under its lock (`apply_prepared`).
pub struct PreparedWrite(Vec<crate::tsdb::store::Prepared>);

fn split_batch(
    tenant: &str,
    metadata: Vec<MetricMetadata>,
    series: Vec<Series>,
    limits: &Limits,
) -> Vec<Batch> {
    // Room for the tenant, field tags and the metadata a batch may carry.
    let metadata_bytes: usize = metadata.iter().map(|one| one.encoded_len() + 8).sum();
    let budget = limits
        .max_batch_bytes
        .saturating_sub(tenant.len() + 64 + metadata_bytes)
        .max(1_024);
    let mut batches = vec![];
    let mut current: Vec<Series> = vec![];
    let (mut bytes, mut points) = (0usize, 0usize);
    for one in series {
        let size = one.encoded_len() + 8;
        let count = one.points.len();
        if !current.is_empty()
            && (current.len() + 1 > limits.max_batch_series
                || points + count > limits.max_batch_points
                || bytes + size > budget)
        {
            batches.push(std::mem::take(&mut current));
            bytes = 0;
            points = 0;
        }
        bytes += size;
        points += count;
        current.push(one);
    }
    if !current.is_empty() || batches.is_empty() {
        batches.push(current);
    }
    let mut metadata = metadata.into_iter();
    let chunk = limits.max_metadata.max(1);
    let mut out: Vec<Batch> = batches
        .into_iter()
        .map(|series| Batch {
            tenant: tenant.into(),
            series,
            metadata: metadata.by_ref().take(chunk).collect(),
        })
        .collect();
    // Metadata left over after every series batch has some goes alone.
    loop {
        let rest: Vec<MetricMetadata> = metadata.by_ref().take(chunk).collect();
        if rest.is_empty() {
            break;
        }
        out.push(Batch {
            tenant: tenant.into(),
            series: vec![],
            metadata: rest,
        });
    }
    out
}

impl Limits {
    pub fn validate(&self) -> Result<(), EngineError> {
        // The TSDB keeps only active series in memory, so it allows the
        // hub's scale; the journal engine keeps its original bounds.
        let (series, points, bytes) = match self.storage {
            StorageKind::Journal => (100_000, 1_000_000, 268_435_456),
            StorageKind::Tsdb => (20_000_000, 2_000_000_000, 68_719_476_736),
        };
        // 32 MiB: VictoriaMetrics' default -maxInsertRequestSize.
        if !(1_024..=33_554_432).contains(&self.max_batch_bytes)
            || !(1..=100_000).contains(&self.max_batch_series)
            || !(1..=100_000).contains(&self.max_batch_points)
            || !(1..=series).contains(&self.max_tenant_series)
            || !(1..=points).contains(&self.max_tenant_points)
            || !(self.max_tenant_series..=series).contains(&self.max_total_series)
            || !(self.max_tenant_points..=points).contains(&self.max_total_points)
            || !(1_024..=bytes / 2).contains(&self.max_tenant_state_bytes)
            || !(self.max_tenant_state_bytes..=bytes).contains(&self.max_total_state_bytes)
            || !(1..=16_384).contains(&self.max_metadata)
            || !(self.max_batch_bytes as u64 + 52..=268_435_456).contains(&self.max_wal_bytes)
            || !(600..=7_200).contains(&self.head_block_secs)
            || 86_400 % self.head_block_secs != 0
            || !(300..=self.head_block_secs).contains(&self.head_lag_secs)
            || self.out_of_order_window_secs > 30 * 86_400
            || (self.out_of_order_window_secs > 0
                && self.out_of_order_window_secs <= self.head_lag_secs)
        {
            return Err(EngineError::Invalid("invalid engine resource limits"));
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("invalid metrics: {0}")]
    Invalid(&'static str),
    #[error("tenant is not configured")]
    Tenant,
    #[error("conflicting value at an existing timestamp")]
    Conflict,
    #[error("metrics capacity exhausted: {0}")]
    Limit(&'static str),
    #[error("metrics cluster unavailable: {0}")]
    Unavailable(&'static str),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Accounting {
    pub series: usize,
    pub points: usize,
    pub state_bytes: usize,
    pub metadata: usize,
}

#[derive(Default)]
struct TenantIndex {
    catalog: BTreeMap<Arc<[Label]>, u64>,
    rows: BTreeMap<u64, Row>,
    inverted: BTreeMap<(String, String), BTreeSet<u64>>,
    metadata: BTreeMap<String, MetricMetadata>,
    next_id: u64,
    accounting: Accounting,
}

struct Row {
    labels: Arc<[Label]>,
    points: BTreeMap<Timestamp, Value>,
}

struct Prepared {
    batch: Batch,
    delta: Accounting,
}

/// What [`Engine::prepare_select`] took under the lock.
pub enum Selection {
    Ready(Vec<Series>),
    Stored(crate::tsdb::store::Selection),
}

impl Selection {
    /// Finishes the selection; call it with the engine lock dropped.
    pub fn run(self) -> Result<Vec<Series>, EngineError> {
        match self {
            Self::Ready(series) => Ok(series),
            Self::Stored(selection) => selection.run(),
        }
    }

    /// [`Self::run`], with the samples as a query evaluates them.
    pub fn run_rows(self) -> Result<Vec<crate::query::Row>, EngineError> {
        match self {
            Self::Ready(series) => Ok(series.into_iter().map(Into::into).collect()),
            Self::Stored(selection) => Ok(selection
                .run_samples()?
                .into_iter()
                .map(|(labels, samples)| crate::query::Row {
                    labels,
                    samples: samples.into(),
                })
                .collect()),
        }
    }
}

#[derive(Clone)]
pub enum Matcher {
    Equal(String, String),
    NotEqual(String, String),
    Regex(String, regex::Regex, bool),
}

impl Matcher {
    fn matches(&self, labels: &[Label]) -> bool {
        let name = match self {
            Self::Equal(name, _) | Self::NotEqual(name, _) | Self::Regex(name, _, _) => name,
        };
        let actual = labels
            .binary_search_by(|label| label.name.cmp(name))
            .map(|index| labels[index].value.as_str())
            .unwrap_or("");
        match self {
            Self::Equal(_, expected) => actual == expected,
            Self::NotEqual(_, expected) => actual != expected,
            Self::Regex(_, regex, negate) => regex.is_match(actual) != *negate,
        }
    }
}

#[derive(Default)]
struct State {
    tenants: BTreeMap<String, TenantIndex>,
    floor: Option<Timestamp>,
    generation: u64,
}

pub struct Engine {
    tsdb: Option<crate::tsdb::store::Store>,
    journal: Journal,
    state: State,
    limits: Limits,
    dialect: crate::query::Dialect,
    query_limits: crate::query::QueryLimits,
}

pub fn valid_name(name: &str, metric: bool) -> bool {
    let mut bytes = name.bytes();
    let first = |byte: u8| byte.is_ascii_alphabetic() || byte == b'_' || (metric && byte == b':');
    bytes.next().is_some_and(first) && bytes.all(|byte| first(byte) || byte.is_ascii_digit())
}

pub(crate) fn canonical_labels(mut labels: Vec<Label>) -> Result<Vec<Label>, EngineError> {
    if labels.len() > 128 {
        return Err(EngineError::Limit("labels per series"));
    }
    labels.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    if labels.windows(2).any(|pair| pair[0].name == pair[1].name)
        || labels.iter().any(|label| {
            !valid_name(&label.name, false) || label.name.len() > 256 || label.value.len() > 4_096
        })
        || !labels.iter().any(|label| {
            label.name == "__name__" && valid_name(&label.value, true) && label.value.len() <= 256
        })
    {
        return Err(EngineError::Invalid(
            "invalid, duplicate or missing metric labels",
        ));
    }
    labels.retain(|label| !label.value.is_empty());
    Ok(labels)
}

pub(crate) fn series_charge(labels: &[Label]) -> usize {
    512 + labels
        .iter()
        .map(|label| 256 + 4 * (label.name.len() + label.value.len()))
        .sum::<usize>()
}

pub(crate) fn metadata_charge(metadata: &MetricMetadata) -> usize {
    256 + 2 * metadata.metric_family_name.len() + metadata.help.len() + metadata.unit.len()
}

pub(crate) fn validate_metadata(metadata: &MetricMetadata) -> Result<(), EngineError> {
    if !(0..=7).contains(&metadata.r#type)
        || !valid_name(&metadata.metric_family_name, true)
        || metadata.metric_family_name.len() > 256
        || metadata.help.len() > 4_096
        || metadata.unit.len() > 256
    {
        return Err(EngineError::Invalid("invalid metric metadata"));
    }
    Ok(())
}

impl State {
    fn prepare(
        &self,
        batch: Batch,
        limits: &Limits,
        replay: bool,
    ) -> Result<Prepared, EngineError> {
        let tenant = self.tenants.get(&batch.tenant).ok_or(EngineError::Tenant)?;
        if batch.series.len() > limits.max_batch_series
            || batch.metadata.len() > limits.max_metadata
            || batch.encoded_len() > limits.max_batch_bytes
        {
            return Err(EngineError::Limit("batch size"));
        }
        let mut canonical: BTreeMap<Vec<Label>, BTreeMap<Timestamp, Value>> = BTreeMap::new();
        let mut raw_count = 0usize;
        for series in batch.series {
            raw_count = raw_count
                .checked_add(series.points.len())
                .ok_or(EngineError::Limit("batch points"))?;
            if raw_count > limits.max_batch_points {
                return Err(EngineError::Limit("batch points"));
            }
            let labels = canonical_labels(series.labels)?;
            let points = canonical.entry(labels).or_default();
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
                if self.floor.is_some_and(|floor| time < floor) {
                    if replay {
                        continue;
                    }
                    return Err(EngineError::Invalid("sample precedes retention floor"));
                }
                if points
                    .insert(time, value)
                    .is_some_and(|previous| previous != value)
                {
                    return Err(EngineError::Conflict);
                }
            }
        }
        let mut delta = Accounting::default();
        let mut series = Vec::new();
        for (labels, points) in canonical {
            let existing = tenant
                .catalog
                .get(labels.as_slice())
                .and_then(|id| tenant.rows.get(id));
            let mut pending = Vec::new();
            for (timestamp, value) in points {
                match existing.and_then(|row| row.points.get(&timestamp)) {
                    Some(previous) if *previous != value => return Err(EngineError::Conflict),
                    Some(_) => (),
                    None => pending.push(Point::new(timestamp, value)),
                }
            }
            if !pending.is_empty() {
                if existing.is_none() {
                    delta.series += 1;
                    delta.state_bytes += series_charge(&labels);
                }
                delta.points += pending.len();
                delta.state_bytes += 128 * pending.len();
                series.push(Series {
                    labels,
                    points: pending,
                });
            }
        }
        let mut metadata = BTreeMap::new();
        for entry in batch.metadata {
            validate_metadata(&entry)?;
            // Senders merge families from several targets whose HELP or
            // TYPE differ (vmagent); the last one wins, as in Prometheus.
            metadata.insert(entry.metric_family_name.clone(), entry);
        }
        let mut pending_metadata = Vec::new();
        for (name, entry) in metadata {
            if tenant.metadata.get(&name) != Some(&entry) {
                if let Some(previous) = tenant.metadata.get(&name) {
                    // Count replacements conservatively during admission; apply recomputes retained bytes.
                    delta.state_bytes +=
                        metadata_charge(&entry).saturating_sub(metadata_charge(previous));
                } else {
                    delta.metadata += 1;
                    delta.state_bytes += metadata_charge(&entry);
                }
                pending_metadata.push(entry);
            }
        }
        let current = tenant.accounting;
        let totals = self.accounting();
        if current.series + delta.series > limits.max_tenant_series
            || totals.series + delta.series > limits.max_total_series
        {
            return Err(EngineError::Limit("series"));
        }
        if current.points + delta.points > limits.max_tenant_points
            || totals.points + delta.points > limits.max_total_points
        {
            return Err(EngineError::Limit("points"));
        }
        if current.state_bytes + delta.state_bytes > limits.max_tenant_state_bytes
            || totals.state_bytes + delta.state_bytes > limits.max_total_state_bytes
        {
            return Err(EngineError::Limit("state bytes"));
        }
        if current.metadata + delta.metadata > limits.max_metadata {
            return Err(EngineError::Limit("metadata"));
        }
        Ok(Prepared {
            batch: Batch {
                tenant: batch.tenant,
                series,
                metadata: pending_metadata,
            },
            delta,
        })
    }

    fn accounting(&self) -> Accounting {
        self.tenants
            .values()
            .fold(Accounting::default(), |mut total, tenant| {
                total.series += tenant.accounting.series;
                total.points += tenant.accounting.points;
                total.state_bytes += tenant.accounting.state_bytes;
                total.metadata += tenant.accounting.metadata;
                total
            })
    }

    fn apply(&mut self, prepared: Prepared) {
        let tenant = self
            .tenants
            .get_mut(&prepared.batch.tenant)
            .expect("prepared tenant");
        for series in prepared.batch.series {
            let id = if let Some(id) = tenant.catalog.get(series.labels.as_slice()) {
                *id
            } else {
                let id = tenant.next_id;
                tenant.next_id = tenant
                    .next_id
                    .checked_add(1)
                    .expect("series id space exhausted");
                let labels: Arc<[Label]> = series.labels.into();
                for label in labels.iter() {
                    tenant
                        .inverted
                        .entry((label.name.clone(), label.value.clone()))
                        .or_default()
                        .insert(id);
                }
                tenant.catalog.insert(labels.clone(), id);
                tenant.rows.insert(
                    id,
                    Row {
                        labels,
                        points: BTreeMap::new(),
                    },
                );
                id
            };
            let row = tenant.rows.get_mut(&id).expect("catalog row");
            for point in series.points {
                row.points.insert(
                    point.timestamp.expect("prepared timestamp"),
                    point.value.expect("prepared value"),
                );
            }
        }
        tenant.accounting.series += prepared.delta.series;
        tenant.accounting.points += prepared.delta.points;
        tenant.accounting.state_bytes += prepared.delta.state_bytes;
        tenant.accounting.metadata += prepared.delta.metadata;
        for entry in prepared.batch.metadata {
            if let Some(previous) = tenant.metadata.get(&entry.metric_family_name) {
                tenant.accounting.state_bytes -=
                    metadata_charge(previous).saturating_sub(metadata_charge(&entry));
            }
            tenant
                .metadata
                .insert(entry.metric_family_name.clone(), entry);
        }
        self.generation = self.generation.wrapping_add(1);
    }
}

impl Engine {
    pub fn open(
        path: impl AsRef<Path>,
        tenants: &[String],
        limits: Limits,
    ) -> Result<Self, EngineError> {
        limits.validate()?;
        let mut state = State::default();
        if tenants.is_empty() || tenants.len() > 32 {
            return Err(EngineError::Invalid("configure 1..32 tenants"));
        }
        for tenant in tenants {
            if tenant.is_empty()
                || tenant.len() > 64
                || !tenant
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
                || state
                    .tenants
                    .insert(tenant.clone(), TenantIndex::default())
                    .is_some()
            {
                return Err(EngineError::Invalid("invalid or duplicate tenant"));
            }
        }
        let options = Options {
            max_record_bytes: limits.max_batch_bytes + 256,
            max_segment_bytes: limits.max_batch_bytes + 256,
            max_wal_bytes: limits.max_wal_bytes,
            compression: limits.snapshot_compression,
            ..Options::default()
        };
        // Record envelopes need space in addition to the admitted application batch.
        if limits.max_wal_bytes < options.max_record_bytes as u64 + 52 {
            return Err(EngineError::Invalid("WAL too small for envelope"));
        }
        let journal = Journal::open(path.as_ref().to_path_buf(), "metrics", options, |replay| {
            let record = Record::decode(replay.payload)
                .map_err(|_| StorageError::Corrupt("metrics protobuf"))?;
            if record.version != 1 {
                return Err(StorageError::Corrupt("metrics version"));
            }
            if let Some(floor) = record.retention_floor {
                if floor.sub_millis_ns >= 1_000_000 || state.floor.is_some_and(|old| old != floor) {
                    return Err(StorageError::Corrupt("retention floor"));
                }
                state.floor = Some(floor);
            }
            for batch in record.batches {
                if let Source::Snapshot { partition, .. } = replay.source
                    && batch
                        .series
                        .iter()
                        .flat_map(|series| &series.points)
                        .any(|point| {
                            point
                                .timestamp
                                .is_none_or(|time| time.partition() != partition)
                        })
                {
                    return Err(StorageError::Corrupt("metrics snapshot partition"));
                }
                let prepared = state.prepare(batch, &limits, false).map_err(|_| {
                    StorageError::Corrupt("invalid metrics record or configured capacity")
                })?;
                state.apply(prepared);
            }
            Ok(())
        })?;
        let tsdb = match limits.storage {
            StorageKind::Journal => None,
            StorageKind::Tsdb => {
                if state.tenants.values().any(|t| !t.rows.is_empty()) {
                    return Err(EngineError::Invalid(
                        "journal holds data; tsdb storage needs an empty journal",
                    ));
                }
                let mut store = crate::tsdb::store::Store::open(
                    path.as_ref(),
                    &state.tenants.keys().cloned().collect::<Vec<_>>(),
                )?;
                store.set_head_window(
                    limits.head_block_secs as i64 * 1000,
                    limits.head_lag_secs as i64 * 1000,
                );
                store.set_out_of_order_window(
                    limits.out_of_order_window_secs as i64 * 1000,
                    120_000,
                )?;
                Some(store)
            }
        };
        Ok(Self {
            tsdb,
            journal,
            state,
            limits,
            dialect: crate::query::Dialect::default(),
            query_limits: crate::query::QueryLimits::default(),
        })
    }

    /// With the TSDB, hands cuts, checkpoints and compaction to the caller
    /// (`next_job` / `Job::run` / `finish_job`) instead of running them in
    /// the write that makes them due. No effect on the journal engine.
    pub fn set_background_maintenance(&mut self, background: bool) {
        if let Some(store) = &mut self.tsdb {
            store.set_background(background);
        }
    }

    /// Adds this store's files to an online snapshot: the journal and, with
    /// the TSDB, its state, write-ahead log and blocks. Call it with the
    /// engine locked. Returns false, adding nothing, while a TSDB background
    /// job runs; retry once it has finished.
    pub fn backup_into(
        &self,
        snapshot: &mut artemis_storage::snapshot::Snapshot,
    ) -> Result<bool, StorageError> {
        if let Some(store) = &self.tsdb
            && !store.backup_into(snapshot)?
        {
            return Ok(false);
        }
        self.journal.snapshot(snapshot, "")?;
        Ok(true)
    }

    /// The next storage job to run without the engine lock, if any is due.
    pub fn next_job(&mut self) -> Result<Option<crate::tsdb::store::Job>, EngineError> {
        match &mut self.tsdb {
            Some(store) => store.next_job(),
            None => Ok(None),
        }
    }

    /// Applies a job's result; returns its follow-up job, if any.
    pub fn finish_job(
        &mut self,
        done: Result<crate::tsdb::store::Done, EngineError>,
    ) -> Result<Option<crate::tsdb::store::Job>, EngineError> {
        match &mut self.tsdb {
            Some(store) => store.finish_job(done),
            None => Ok(None),
        }
    }

    pub fn set_query_limits(&mut self, limits: crate::query::QueryLimits) {
        self.query_limits = limits;
    }

    pub fn query_limits(&self) -> crate::query::QueryLimits {
        self.query_limits
    }

    pub fn set_dialect(&mut self, dialect: crate::query::Dialect) {
        self.dialect = dialect;
    }

    pub fn dialect(&self) -> crate::query::Dialect {
        self.dialect
    }

    pub fn remote_write(
        &mut self,
        tenant: &str,
        request: WriteRequest,
    ) -> Result<usize, EngineError> {
        let (written, pending) = self.remote_write_deferred(tenant, request)?;
        if let Some(pending) = pending {
            pending.sync()?;
        }
        Ok(written)
    }

    /// Whether writes can be prepared outside the engine lock.
    pub fn uses_tsdb(&self) -> bool {
        self.tsdb.is_some()
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    /// The work of a TSDB write that needs no engine state: conversion,
    /// batch splitting, limits, canonical labels, sorting, conflicts within
    /// the write. Done before taking the engine lock, it no longer blocks
    /// queries and other writes (an ingester catching up spent most of its
    /// write lock here, 2026-12-01).
    pub fn prepare_write(
        limits: &Limits,
        tenant: &str,
        request: WriteRequest,
    ) -> Result<PreparedWrite, EngineError> {
        let (metadata, series) = write_series(request)?;
        split_batch(tenant, metadata, series, limits)
            .into_iter()
            .map(|batch| crate::tsdb::store::Store::prepare(batch, limits))
            .collect::<Result<Vec<_>, _>>()
            .map(PreparedWrite)
    }

    /// `remote_write_deferred` for a write from `prepare_write`.
    pub fn apply_prepared(
        &mut self,
        prepared: PreparedWrite,
    ) -> Result<(usize, Option<Pending>), EngineError> {
        let Some(store) = &mut self.tsdb else {
            return Err(EngineError::Invalid("prepared writes need tsdb storage"));
        };
        let mut written = 0;
        let mut last = None;
        for batch in prepared.0 {
            let (count, token) = store.ingest_prepared(batch, &self.limits)?;
            written += count;
            last = token.or(last);
        }
        let pending = last.map(|token| Pending {
            handle: store.sync_handle(),
            token,
        });
        Ok((written, pending))
    }

    /// `remote_write` with the TSDB log's sync left to the caller: the
    /// samples are applied and written; call `Pending::sync` after releasing
    /// the engine lock, and acknowledge the write only once it returns.
    pub fn remote_write_deferred(
        &mut self,
        tenant: &str,
        request: WriteRequest,
    ) -> Result<(usize, Option<Pending>), EngineError> {
        let (metadata, series) = write_series(request)?;
        let mut written = 0;
        let mut last = None;
        for batch in split_batch(tenant, metadata, series, &self.limits) {
            if let Some(store) = &mut self.tsdb {
                let (count, token) = store.ingest_deferred(batch, &self.limits)?;
                written += count;
                last = token.or(last);
            } else {
                written += self.ingest(batch)?;
            }
        }
        let pending = match (&self.tsdb, last) {
            (Some(store), Some(token)) => Some(Pending {
                handle: store.sync_handle(),
                token,
            }),
            _ => None,
        };
        Ok((written, pending))
    }

    pub fn ingest(&mut self, batch: Batch) -> Result<usize, EngineError> {
        if let Some(store) = &mut self.tsdb {
            return store.ingest(batch, &self.limits);
        }
        if self.journal.is_poisoned() {
            return Err(StorageError::Poisoned.into());
        }
        let prepared = self.state.prepare(batch, &self.limits, false)?;
        let count = prepared.delta.points;
        if count == 0 && prepared.batch.metadata.is_empty() {
            return Ok(0);
        }
        let payload = Record {
            version: 1,
            batches: vec![prepared.batch.clone()],
            retention_floor: None,
        }
        .encode_to_vec();
        if self.journal.needs_checkpoint(payload.len()) {
            self.checkpoint()?;
        }
        self.journal.append(&payload)?;
        self.state.apply(prepared);
        Ok(count)
    }

    pub fn sequence(&self) -> u64 {
        match &self.tsdb {
            Some(store) => store.sequence(),
            None => self.journal.sequence(),
        }
    }
    pub fn generation(&self) -> u64 {
        match &self.tsdb {
            Some(store) => store.generation(),
            None => self.state.generation,
        }
    }
    pub fn is_poisoned(&self) -> bool {
        match &self.tsdb {
            Some(store) => store.is_poisoned(),
            None => self.journal.is_poisoned(),
        }
    }
    pub fn accounting(&self, tenant: &str) -> Result<Accounting, EngineError> {
        if let Some(store) = &self.tsdb {
            return store.accounting(tenant);
        }
        Ok(self
            .state
            .tenants
            .get(tenant)
            .ok_or(EngineError::Tenant)?
            .accounting)
    }
    pub fn retention_floor(&self) -> Option<Timestamp> {
        if let Some(store) = &self.tsdb {
            return store.retention_floor();
        }
        self.state.floor
    }

    pub fn select(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        start: Timestamp,
        end: Timestamp,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        self.select_rows(
            tenant,
            matchers,
            start,
            end,
            (max_series, max_points),
            None,
            None,
        )
    }

    /// `query::Source::series`: from the TSDB's index when there is one.
    pub fn series(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        range: (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Vec<Label>>, EngineError> {
        self.label_index(
            tenant,
            matchers,
            range,
            &crate::query::Projection::All,
            (max_series, max_points),
        )
    }

    /// `query::Source::label_index`: projected while read from the TSDB's
    /// index when there is one.
    pub fn label_index(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        (start, end): (Timestamp, Timestamp),
        projection: &crate::query::Projection,
        (max_series, max_points): (usize, usize),
    ) -> Result<Vec<Vec<Label>>, EngineError> {
        if start > end {
            return Err(EngineError::Invalid("range start exceeds end"));
        }
        if let Some(store) = &self.tsdb {
            return store.series(tenant, matchers, start, end, projection, max_series);
        }
        Ok(projection.apply(
            self.select_rows(
                tenant,
                matchers,
                start,
                end,
                (max_series, max_points),
                Some(end),
                None,
            )?
            .into_iter()
            .map(|series| series.labels)
            .collect(),
        ))
    }

    pub fn select_latest(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        start: Timestamp,
        end: Timestamp,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        self.select_rows(
            tenant,
            matchers,
            start,
            end,
            (max_series, max_points),
            Some(end),
            None,
        )
    }

    pub fn select_instant_window(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        (first, end): (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        self.select_rows(
            tenant,
            matchers,
            lookback_start,
            end,
            (max_series, max_points),
            Some(first),
            None,
        )
    }

    /// [`Self::select_instant_window`] cut to what a bare selector
    /// evaluated at the steps of `windows` reads (`crate::thin::cut_latest`).
    #[allow(clippy::too_many_arguments)]
    pub fn select_instant_cut(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        (first, end): (Timestamp, Timestamp),
        windows: crate::thin::Windows,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        self.select_rows(
            tenant,
            matchers,
            lookback_start,
            end,
            (max_series, max_points),
            Some(first),
            Some(crate::thin::Cut::Latest(windows)),
        )
    }

    /// [`Self::select`] cut to what the functions over `windows` read
    /// (`crate::thin`).
    #[allow(clippy::too_many_arguments)]
    pub fn select_thinned(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        start: Timestamp,
        end: Timestamp,
        windows: crate::thin::Cut,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        self.select_rows(
            tenant,
            matchers,
            start,
            end,
            (max_series, max_points),
            None,
            Some(windows),
        )
    }

    /// [`Self::select`] or, with `first`, [`Self::select_instant_window`],
    /// in two steps: this one under the engine lock, then
    /// [`Selection::run`] after the lock is dropped.
    pub fn prepare_select(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        (start, end): (Timestamp, Timestamp),
        first: Option<Timestamp>,
        (max_series, max_points): (usize, usize),
        thin: Option<crate::thin::Cut>,
    ) -> Result<Selection, EngineError> {
        self.prepare_rows(
            tenant,
            matchers,
            start,
            end,
            (max_series, max_points),
            first,
            thin,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn select_rows(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        start: Timestamp,
        end: Timestamp,
        limits: (usize, usize),
        first_evaluation: Option<Timestamp>,
        thin: Option<crate::thin::Cut>,
    ) -> Result<Vec<Series>, EngineError> {
        self.prepare_rows(tenant, matchers, start, end, limits, first_evaluation, thin)?
            .run()
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_rows(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        start: Timestamp,
        end: Timestamp,
        (max_series, max_points): (usize, usize),
        first_evaluation: Option<Timestamp>,
        thin: Option<crate::thin::Cut>,
    ) -> Result<Selection, EngineError> {
        // The cuts are proven against MetricsQL's answers only.
        let thin = thin.filter(|cut| {
            cut.windows().valid() && self.dialect() == crate::query::Dialect::VictoriaMetrics
        });
        if start > end {
            return Err(EngineError::Invalid("range start exceeds end"));
        }
        if first_evaluation.is_some_and(|first| first < start || first > end) {
            return Err(EngineError::Invalid(
                "evaluation start outside selection range",
            ));
        }
        // Samples kept before the first evaluation: the latest answers PromQL's
        // lookback; MetricsQL also needs the gap before it to estimate the
        // scrape interval of a series that stopped before the window.
        let keep = if self.dialect() == crate::query::Dialect::VictoriaMetrics {
            2
        } else {
            1
        };
        if let Some(store) = &self.tsdb {
            return store
                .prepare_select(
                    tenant,
                    matchers,
                    start,
                    end,
                    (max_series, max_points, self.query_limits.max_input_bytes),
                    first_evaluation.map(|first| (first, keep)),
                    thin,
                )
                .map(Selection::Stored);
        }
        let tenant = self.state.tenants.get(tenant).ok_or(EngineError::Tenant)?;
        let indexed = matchers
            .iter()
            .filter_map(|matcher| match matcher {
                Matcher::Equal(name, value) if !value.is_empty() => {
                    Some(tenant.inverted.get(&(name.clone(), value.clone())))
                }
                _ => None,
            })
            .min_by_key(|ids| ids.map_or(0, BTreeSet::len));
        let ids: Box<dyn Iterator<Item = &u64> + '_> = match indexed {
            Some(Some(ids)) => Box::new(ids.iter()),
            Some(None) => return Ok(Selection::Ready(Vec::new())),
            None => Box::new(tenant.rows.keys()),
        };
        let mut result = Vec::new();
        let mut count = 0usize;
        let mut result_bytes = 0usize;
        for id in ids {
            let row = &tenant.rows[id];
            if !matchers.iter().all(|matcher| matcher.matches(&row.labels)) {
                continue;
            }
            let mut points = Vec::new();
            let mut add = |(timestamp, value): (&Timestamp, &Value)| {
                count += 1;
                result_bytes += 128;
                if result_bytes > self.query_limits.max_input_bytes {
                    return Err(EngineError::Limit("query bytes"));
                }
                if count > max_points {
                    return Err(EngineError::Limit("query points"));
                }
                points.push(Point::new(*timestamp, *value));
                Ok(())
            };
            if let Some(first) = first_evaluation {
                // The latest `keep` real samples, and any staleness markers
                // after them.
                let mut before = Vec::new();
                let mut real = 0;
                for point in row.points.range(start..=first).rev() {
                    before.push(point);
                    if !point.1.is_stale() {
                        real += 1;
                        if real == keep {
                            break;
                        }
                    }
                }
                before.into_iter().rev().try_for_each(&mut add)?;
                row.points
                    .range((
                        std::ops::Bound::Excluded(first),
                        std::ops::Bound::Included(end),
                    ))
                    .try_for_each(add)?;
            } else {
                row.points.range(start..=end).try_for_each(add)?;
            }
            if !points.is_empty() {
                result_bytes += series_charge(&row.labels);
                if result_bytes > self.query_limits.max_input_bytes {
                    return Err(EngineError::Limit("query bytes"));
                }
                if result.len() >= max_series {
                    return Err(EngineError::Limit("query series"));
                }
                result.push(Series {
                    labels: row.labels.to_vec(),
                    points,
                });
            }
        }
        Ok(Selection::Ready(result))
    }

    pub fn metadata(&self, tenant: &str) -> Result<Vec<MetricMetadata>, EngineError> {
        if let Some(store) = &self.tsdb {
            return store.metadata(tenant);
        }
        Ok(self
            .state
            .tenants
            .get(tenant)
            .ok_or(EngineError::Tenant)?
            .metadata
            .values()
            .cloned()
            .collect())
    }

    fn snapshots(&self, floor: Option<Timestamp>) -> Result<Vec<SnapshotBlock>, EngineError> {
        let mut partitions: BTreeMap<i64, Vec<Batch>> = BTreeMap::new();
        let mut construction_bytes = 0usize;
        let mut add_fragment = |partition: i64, batch: Batch| -> Result<(), EngineError> {
            let charge = 128
                + batch
                    .series
                    .iter()
                    .map(|series| series_charge(&series.labels) + 128 * series.points.len())
                    .sum::<usize>()
                + batch.metadata.iter().map(metadata_charge).sum::<usize>();
            construction_bytes += charge;
            if construction_bytes > self.limits.max_total_state_bytes * 2
                || batch.encoded_len() > self.limits.max_batch_bytes
            {
                return Err(EngineError::Limit("snapshot construction"));
            }
            partitions.entry(partition).or_default().push(batch);
            Ok(())
        };
        for (tenant, index) in &self.state.tenants {
            if !index.metadata.is_empty() {
                for entries in index
                    .metadata
                    .values()
                    .cloned()
                    .collect::<Vec<_>>()
                    .chunks(1)
                {
                    add_fragment(
                        0,
                        Batch {
                            tenant: tenant.clone(),
                            series: vec![],
                            metadata: entries.to_vec(),
                        },
                    )?;
                }
            }
            for row in index.rows.values() {
                let mut fragments: BTreeMap<i64, Vec<Point>> = BTreeMap::new();
                for (timestamp, value) in &row.points {
                    if floor.is_none_or(|floor| *timestamp >= floor) {
                        fragments
                            .entry(timestamp.partition())
                            .or_default()
                            .push(Point::new(*timestamp, *value));
                    }
                }
                for (partition, points) in fragments {
                    let mut offset = 0;
                    while offset < points.len() {
                        let mut length = (points.len() - offset)
                            .min(64)
                            .min(self.limits.max_batch_points);
                        let mut fragment = Batch {
                            tenant: tenant.clone(),
                            series: vec![Series {
                                labels: row.labels.to_vec(),
                                points: points[offset..offset + length].to_vec(),
                            }],
                            metadata: vec![],
                        };
                        while length > 1 && fragment.encoded_len() > self.limits.max_batch_bytes {
                            length /= 2;
                            fragment.series[0].points.truncate(length);
                        }
                        add_fragment(partition, fragment)?;
                        offset += length;
                    }
                }
            }
        }
        let mut blocks = Vec::new();
        let mut bytes = 0usize;
        for (partition, batches) in partitions {
            let mut record = Record {
                version: 1,
                batches: vec![],
                retention_floor: floor,
            };
            let mut size = record.encoded_len();
            let mut points = 0usize;
            for batch in batches {
                let batch_points = batch
                    .series
                    .iter()
                    .map(|series| series.points.len())
                    .sum::<usize>();
                let extra = batch.encoded_len() + 10;
                if !record.batches.is_empty()
                    && (size + extra > self.limits.max_batch_bytes
                        || points + batch_points > self.limits.max_batch_points)
                {
                    Self::push_snapshot(&mut blocks, &mut bytes, partition, &record, &self.limits)?;
                    record.batches.clear();
                    size = record.encoded_len();
                    points = 0;
                }
                if batch.encoded_len() > self.limits.max_batch_bytes
                    || size + extra > self.limits.max_batch_bytes + 256
                {
                    return Err(EngineError::Limit("snapshot fragment"));
                }
                points += batch_points;
                size += extra;
                record.batches.push(batch);
            }
            Self::push_snapshot(&mut blocks, &mut bytes, partition, &record, &self.limits)?;
        }
        if blocks.is_empty() && floor.is_some() {
            Self::push_snapshot(
                &mut blocks,
                &mut bytes,
                0,
                &Record {
                    version: 1,
                    batches: vec![],
                    retention_floor: floor,
                },
                &self.limits,
            )?;
        }
        Ok(blocks)
    }

    fn push_snapshot(
        blocks: &mut Vec<SnapshotBlock>,
        bytes: &mut usize,
        partition: i64,
        record: &Record,
        limits: &Limits,
    ) -> Result<(), EngineError> {
        let payload = record.encode_to_vec();
        *bytes += payload.len();
        if blocks.len() >= 16_384 || *bytes > limits.max_total_state_bytes * 2 {
            return Err(EngineError::Limit("snapshot size"));
        }
        blocks.push(SnapshotBlock { partition, payload });
        Ok(())
    }

    pub fn checkpoint(&mut self) -> Result<(), EngineError> {
        if let Some(store) = &mut self.tsdb {
            return store.checkpoint();
        }
        let blocks = self.snapshots(self.state.floor)?;
        self.journal.checkpoint(&blocks)?;
        Ok(())
    }

    pub fn retain_from(&mut self, floor: Timestamp) -> Result<(), EngineError> {
        if let Some(store) = &mut self.tsdb {
            return store.retain_from(floor);
        }
        if floor.sub_millis_ns >= 1_000_000 || self.state.floor.is_some_and(|old| floor < old) {
            return Err(EngineError::Invalid("retention floor must advance"));
        }
        let blocks = self.snapshots(Some(floor))?;
        self.journal.checkpoint(&blocks)?;
        for tenant in self.state.tenants.values_mut() {
            for row in tenant.rows.values_mut() {
                let previous = row.points.len();
                row.points = row.points.split_off(&floor);
                let removed = previous - row.points.len();
                tenant.accounting.points -= removed;
                tenant.accounting.state_bytes -= removed * 128;
            }
            let empty: Vec<_> = tenant
                .rows
                .iter()
                .filter(|(_, row)| row.points.is_empty())
                .map(|(id, _)| *id)
                .collect();
            for id in empty {
                let row = tenant.rows.remove(&id).expect("existing row");
                tenant.catalog.remove(row.labels.as_ref());
                for label in row.labels.iter() {
                    let key = (label.name.clone(), label.value.clone());
                    if let Some(ids) = tenant.inverted.get_mut(&key) {
                        ids.remove(&id);
                        if ids.is_empty() {
                            tenant.inverted.remove(&key);
                        }
                    }
                }
                tenant.accounting.series -= 1;
                tenant.accounting.state_bytes -= series_charge(&row.labels);
            }
        }
        self.state.floor = Some(floor);
        self.state.generation = self.state.generation.wrapping_add(1);
        Ok(())
    }
}
