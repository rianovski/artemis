use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use artemis_storage::{Compression, Journal, Options, SnapshotBlock, Source, StorageError};
use prost::Message;
use serde::Deserialize;

use crate::{
    model::{self, Event, HOUR_NS, Label, MAX_BATCH_BYTES, MAX_TIME_NS, Stream},
    query::{
        Direction, MetricExpr, MetricGrouping, MetricQuery, PARSER_QUERY_BYTES, Query, RangeOp,
    },
    sealed::{self, Coverage, Sealed},
    tallies::{self, BlockTally, FrameCount, FrameTally, Tallies},
};

const MAX_METRIC_POINTS_PER_SERIES: u64 = 11_001;
const MAX_METRIC_WORK_BYTES: usize = 8 << 20;
const MAX_METRIC_RESPONSE_BYTES: usize = 8 << 20;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Model(#[from] model::Error),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("unknown log tenant")]
    Tenant,
    #[error("log resource limit: {0}")]
    Limit(&'static str),
    #[error("invalid log configuration: {0}")]
    Config(&'static str),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub max_tenant_events: usize,
    pub max_total_events: usize,
    pub max_tenant_bytes: usize,
    pub max_total_bytes: usize,
    pub max_tenant_streams: usize,
    pub max_total_streams: usize,
    pub max_tenant_partitions: usize,
    pub max_total_tenant_partitions: usize,
    pub max_wal_bytes: u64,
    pub max_visited_events: usize,
    pub index_labels: Vec<String>,
    /// Seal the in-memory head into a block file once it holds this many
    /// accounted bytes; 0 keeps everything in memory (the head limits are
    /// then the retention's).
    pub seal_bytes: usize,
    /// …or once its oldest event is this much older than its newest.
    pub seal_age_secs: u64,
    /// A seal leaves the newest this-many seconds in the head, for late
    /// events of the same streams.
    pub seal_grace_secs: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_tenant_events: 50_000,
            max_total_events: 100_000,
            max_tenant_bytes: 64 << 20,
            max_total_bytes: 128 << 20,
            max_tenant_streams: 2048,
            max_total_streams: 4096,
            max_tenant_partitions: 256,
            max_total_tenant_partitions: 1024,
            max_wal_bytes: 64 << 20,
            max_visited_events: 100_000,
            index_labels: vec!["service_name".into(), "app".into(), "namespace".into()],
            seal_bytes: 0,
            seal_age_secs: 900,
            seal_grace_secs: 60,
        }
    }
}

impl Limits {
    /// Line bytes one query may run through its parsers (regexp, json,
    /// logfmt, line_format). Each event's parse is dropped once it is
    /// matched or counted, so this bounds work, not memory, and
    /// `max_visited_events` already bounds that: a query may parse 1 KiB per
    /// event it may visit on average, and never less than
    /// `PARSER_QUERY_BYTES`. A fixed 64 MiB refused an hour of one busy
    /// project's logs counted through a regexp stage with 429 (2026-12-07).
    pub fn max_parsed_bytes(&self) -> usize {
        self.max_visited_events
            .saturating_mul(1024)
            .max(PARSER_QUERY_BYTES)
    }

    pub fn validate(&self) -> Result<(), Error> {
        let distinct: BTreeSet<_> = self.index_labels.iter().collect();
        if !(1..=200_000).contains(&self.max_tenant_events)
            || !(self.max_tenant_events..=400_000).contains(&self.max_total_events)
            || !(1024..=128 << 20).contains(&self.max_tenant_bytes)
            || !(self.max_tenant_bytes..=256 << 20).contains(&self.max_total_bytes)
            || !(1..=65_536).contains(&self.max_tenant_streams)
            || !(self.max_tenant_streams..=131_072).contains(&self.max_total_streams)
            || !(1..=1024).contains(&self.max_tenant_partitions)
            || !(self.max_tenant_partitions..=2048).contains(&self.max_total_tenant_partitions)
            || !(MAX_BATCH_BYTES as u64 + 52..=256 << 20).contains(&self.max_wal_bytes)
            || !(1..=50_000_000).contains(&self.max_visited_events)
            || (self.seal_bytes != 0 && !(1024..=self.max_total_bytes).contains(&self.seal_bytes))
            || !(1..=86_400).contains(&self.seal_age_secs)
            || self.seal_grace_secs >= self.seal_age_secs
            || self.index_labels.len() > 16
            || self.index_labels.len() != distinct.len()
            || self
                .index_labels
                .iter()
                .any(|label| !model::valid_name(label) || label.starts_with("__"))
        {
            return Err(Error::Config("resource bounds or index labels"));
        }
        Ok(())
    }
}

pub(crate) type Labels = Arc<[Label]>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Accounting {
    pub events: usize,
    pub streams: usize,
    pub bytes: usize,
}

#[derive(Default)]
struct Series {
    events: BTreeMap<u64, Vec<Event>>,
    /// In a volume snapshot: the entries and bytes of the copied range,
    /// whose events are not copied (only the first).
    tally: Option<(u64, u64)>,
}

/// One stream's share of a range (`Snapshot::volume`): its entries, their
/// encoded bytes (line and metadata, before compression) and the chunks
/// (head series and sealed frames) they were found in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamVolume {
    pub entries: u64,
    pub bytes: u64,
    pub chunks: u64,
}

/// The most streams one volume read sums.
const MAX_VOLUME_STREAMS: usize = 200_000;
/// The most steps and group-step cells of one volume range read.
const MAX_VOLUME_STEPS: u64 = 11_000;
const MAX_VOLUME_CELLS: usize = 2_000_000;

/// What `Engine::snapshot` copies of each head stream.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeadCopy {
    All,
    First,
    Tally,
}

fn tally<'a>(events: impl Iterator<Item = &'a Event>) -> (u64, u64) {
    events.fold((0, 0), |(entries, bytes), event| {
        // As a sealed frame holds it (`Stream.events`: tag, length, event),
        // so a frame's decoded size is the sum over its events.
        let length = event.encoded_len();
        let held = 1 + prost::encoding::encoded_len_varint(length as u64) + length;
        (entries + 1, bytes + held as u64)
    })
}

#[derive(Default)]
struct Tenant {
    streams: BTreeMap<Labels, Series>,
    postings: BTreeMap<(String, String), BTreeSet<Labels>>,
    partitions: BTreeSet<u64>,
    accounting: Accounting,
}

fn labels_bytes(labels: &[Label]) -> usize {
    labels
        .iter()
        .map(|label| 64 + label.name.len() + label.value.len())
        .sum()
}

fn event_bytes(event: &Event) -> usize {
    256 + event.line.len() + labels_bytes(&event.metadata)
}

fn stream_bytes(labels: &[Label], limits: &Limits) -> usize {
    let indexed = labels
        .iter()
        .filter(|label| limits.index_labels.contains(&label.name));
    512 + labels_bytes(labels)
        + indexed
            .map(|label| 256 + label.name.len() + label.value.len())
            .sum::<usize>()
}

impl Tenant {
    fn add_index(&mut self, labels: &Labels, limits: &Limits) {
        for label in labels
            .iter()
            .filter(|label| limits.index_labels.contains(&label.name))
        {
            self.postings
                .entry((label.name.clone(), label.value.clone()))
                .or_default()
                .insert(labels.clone());
        }
    }

    fn matching<'a>(
        &'a self,
        query: Option<&'a Query>,
        limits: &Limits,
    ) -> Vec<(&'a Labels, &'a Series)> {
        let smallest = query.and_then(|query| {
            query
                .exact_labels()
                .filter(|(name, _)| limits.index_labels.iter().any(|indexed| indexed == name))
                .map(|(name, value)| self.postings.get(&(name.into(), value.into())))
                .min_by_key(|posting| posting.map_or(0, BTreeSet::len))
        });
        let candidates: Box<dyn Iterator<Item = (&Labels, &Series)> + '_> = match smallest {
            Some(None) => return Vec::new(),
            Some(Some(posting)) => Box::new(
                posting
                    .iter()
                    .filter_map(|labels| self.streams.get_key_value(labels)),
            ),
            None => Box::new(self.streams.iter()),
        };
        candidates
            .filter(|(labels, _)| query.is_none_or(|query| query.matches_labels(labels)))
            .collect()
    }
}

struct State {
    floor: u64,
    /// The newest event time the head has held.
    newest: u64,
    tenants: BTreeMap<String, Tenant>,
    accounting: Accounting,
    tenant_partitions: usize,
}

impl State {
    fn prepare(&self, tenant: &str, streams: &[Stream], limits: &Limits) -> Result<(), Error> {
        let target = self.tenants.get(tenant).ok_or(Error::Tenant)?;
        let mut add = Accounting::default();
        let mut new_partitions = BTreeSet::new();
        for stream in streams {
            if !target.streams.contains_key(stream.labels.as_slice()) {
                add.streams += 1;
                add.bytes += stream_bytes(&stream.labels, limits);
            }
            add.events += stream.events.len();
            for event in &stream.events {
                if event.timestamp_ns < self.floor {
                    return Err(model::Error::Invalid("event precedes retained time floor").into());
                }
                add.bytes += event_bytes(event);
                let partition = event.timestamp_ns / HOUR_NS;
                if !target.partitions.contains(&partition) {
                    new_partitions.insert(partition);
                }
            }
        }
        if target.accounting.events + add.events > limits.max_tenant_events
            || self.accounting.events + add.events > limits.max_total_events
            || target.accounting.bytes + add.bytes > limits.max_tenant_bytes
            || self.accounting.bytes + add.bytes > limits.max_total_bytes
        {
            return Err(Error::Limit("events or accounted bytes"));
        }
        if target.accounting.streams + add.streams > limits.max_tenant_streams
            || self.accounting.streams + add.streams > limits.max_total_streams
            || target.partitions.len() + new_partitions.len() > limits.max_tenant_partitions
            || self.tenant_partitions + new_partitions.len() > limits.max_total_tenant_partitions
        {
            return Err(Error::Limit("stream or partition cardinality"));
        }
        Ok(())
    }

    fn apply(&mut self, tenant: &str, streams: Vec<Stream>, limits: &Limits) -> usize {
        let target = self.tenants.get_mut(tenant).expect("prepared tenant");
        let mut add = Accounting::default();
        for Stream { labels, events } in streams {
            let labels: Labels = labels.into();
            if !target.streams.contains_key(&labels) {
                add.streams += 1;
                add.bytes += stream_bytes(&labels, limits);
                target.add_index(&labels, limits);
            }
            let stream = target.streams.entry(labels).or_default();
            add.events += events.len();
            for event in events {
                add.bytes += event_bytes(&event);
                self.newest = self.newest.max(event.timestamp_ns);
                if target.partitions.insert(event.timestamp_ns / HOUR_NS) {
                    self.tenant_partitions += 1;
                }
                stream
                    .events
                    .entry(event.timestamp_ns)
                    .or_default()
                    .push(event);
            }
        }
        accumulate(&mut target.accounting, add);
        accumulate(&mut self.accounting, add);
        add.events
    }

    fn prune(&mut self, floor: u64, limits: &Limits) {
        self.floor = floor;
        self.drop_before(floor, limits);
    }

    /// Drops head events before `cut` and rebuilds the head's index and
    /// accounting.
    fn drop_before(&mut self, cut: u64, limits: &Limits) {
        let floor = cut;
        self.accounting = Accounting::default();
        self.tenant_partitions = 0;
        for tenant in self.tenants.values_mut() {
            tenant.streams.retain(|_, series| {
                series.events = series.events.split_off(&floor);
                !series.events.is_empty()
            });
            tenant.postings.clear();
            tenant.partitions.clear();
            tenant.accounting = Accounting {
                streams: tenant.streams.len(),
                ..Default::default()
            };
            let keys: Vec<_> = tenant.streams.keys().cloned().collect();
            for labels in keys {
                tenant.add_index(&labels, limits);
                tenant.accounting.bytes += stream_bytes(&labels, limits);
                for (&time, events) in &tenant.streams[&labels].events {
                    tenant.partitions.insert(time / HOUR_NS);
                    tenant.accounting.events += events.len();
                    tenant.accounting.bytes += events.iter().map(event_bytes).sum::<usize>();
                }
            }
            accumulate(&mut self.accounting, tenant.accounting);
            self.tenant_partitions += tenant.partitions.len();
        }
    }
}

fn accumulate(target: &mut Accounting, add: Accounting) {
    target.events += add.events;
    target.streams += add.streams;
    target.bytes += add.bytes;
}

#[derive(Clone, PartialEq, Message)]
struct Record {
    #[prost(uint32, tag = "1")]
    version: u32,
    #[prost(string, tag = "2")]
    tenant: String,
    #[prost(message, repeated, tag = "3")]
    streams: Vec<Stream>,
    #[prost(uint64, optional, tag = "4")]
    floor: Option<u64>,
}

pub struct Engine {
    journal: Journal,
    state: State,
    limits: Limits,
    root: PathBuf,
    /// Sealed blocks per tenant, oldest seal first.
    sealed: BTreeMap<String, Vec<Arc<Sealed>>>,
    /// A parsed field replaces same-named structured metadata (Loki 3.6)
    /// instead of becoming `<name>_extracted` (Loki 3.7).
    replace_metadata: bool,
    /// What reads counted in merged blocks.
    tallies: Arc<Tallies>,
    /// The newest event's time when the head was last sealed for its age.
    aged_at: u64,
}

impl Engine {
    pub fn open(path: &Path, tenants: &[String], limits: Limits) -> Result<Self, Error> {
        limits.validate()?;
        if tenants.is_empty()
            || tenants.len() > 32
            || tenants.iter().collect::<BTreeSet<_>>().len() != tenants.len()
            || tenants.iter().any(|tenant| {
                tenant.is_empty()
                    || tenant.len() > 64
                    || !tenant
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
            })
        {
            return Err(Error::Config("tenant identities"));
        }
        let mut interned = BTreeSet::new();
        let mut sealed = BTreeMap::new();
        let mut coverage: Vec<Coverage> = Vec::new();
        for tenant in tenants {
            let blocks = sealed::open_all(path, tenant, &mut interned)?;
            coverage.extend(
                blocks
                    .iter()
                    .flat_map(|block| block.coverage().iter().copied()),
            );
            sealed.insert(
                tenant.clone(),
                blocks.into_iter().map(Arc::new).collect::<Vec<_>>(),
            );
        }
        let tallies = Tallies::open(
            path,
            &tenants
                .iter()
                .map(|tenant| sealed::directory(path, tenant))
                .collect::<Vec<_>>(),
            &sealed
                .values()
                .flatten()
                .map(|block| block.path().to_owned())
                .collect(),
        );
        let mut state = State {
            floor: 0,
            newest: 0,
            tenants: tenants
                .iter()
                .map(|name| (name.clone(), Tenant::default()))
                .collect(),
            accounting: Accounting::default(),
            tenant_partitions: 0,
        };
        let mut checkpoint_control = false;
        let journal = Journal::open(
            path.into(),
            "logs",
            Options {
                max_record_bytes: MAX_BATCH_BYTES,
                max_wal_bytes: limits.max_wal_bytes,
                max_segment_bytes: MAX_BATCH_BYTES,
                max_segments: 16_384,
                compression: Compression::Zstd,
            },
            |replay| {
                let record = Record::decode(replay.payload)
                    .map_err(|_| StorageError::Corrupt("log record protobuf"))?;
                if record.version != 1 {
                    return Err(StorageError::Corrupt("log record version"));
                }
                if let Some(floor) = record.floor {
                    if checkpoint_control
                        || !record.tenant.is_empty()
                        || !record.streams.is_empty()
                        || !(state.floor..=MAX_TIME_NS).contains(&floor)
                        || !matches!(replay.source, Source::Snapshot { partition: 0, .. })
                    {
                        return Err(StorageError::Corrupt("invalid log retention control"));
                    }
                    checkpoint_control = true;
                    state.floor = floor;
                    return Ok(());
                }
                let mut streams = model::normalize(record.streams)
                    .map_err(|_| StorageError::Corrupt("invalid stored log entries"))?;
                if streams.is_empty() {
                    return Err(StorageError::Corrupt("empty stored log batch"));
                }
                // A crash after a seal wrote its block and before the journal
                // checkpoint: those events are in the block already.
                let sequence = match replay.source {
                    Source::Snapshot {
                        through_sequence, ..
                    } => through_sequence,
                    Source::Wal { sequence } => sequence,
                };
                if !coverage.is_empty() {
                    for stream in &mut streams {
                        stream.events.retain(|event| {
                            !sealed::covered(&coverage, sequence, event.timestamp_ns)
                        });
                    }
                    streams.retain(|stream| !stream.events.is_empty());
                    if streams.is_empty() {
                        return Ok(());
                    }
                }
                if let Source::Snapshot { partition, .. } = replay.source
                    && (!checkpoint_control
                        || streams
                            .iter()
                            .flat_map(|stream| &stream.events)
                            .any(|event| event.timestamp_ns / HOUR_NS != partition as u64))
                {
                    return Err(StorageError::Corrupt("log checkpoint partition or control"));
                }
                state
                    .prepare(&record.tenant, &streams, &limits)
                    .map_err(|_| StorageError::Corrupt("stored logs exceed policy"))?;
                state.apply(&record.tenant, streams, &limits);
                Ok(())
            },
        )?;
        let mut engine = Self {
            journal,
            state,
            limits,
            root: path.into(),
            sealed,
            replace_metadata: false,
            tallies: Arc::new(tallies),
            aged_at: 0,
        };
        // A head replayed at its limits refuses every push, and only a push
        // that is applied seals; seal it here so a restart cannot keep it so.
        engine.maybe_seal()?;
        Ok(engine)
    }

    /// Chooses Loki 3.6's rule (a parsed field replaces same-named
    /// structured metadata) over Loki 3.7's `<name>_extracted`.
    pub fn set_replace_metadata(&mut self, replace: bool) {
        self.replace_metadata = replace;
    }

    pub fn ingest(&mut self, tenant: &str, streams: Vec<Stream>) -> Result<usize, Error> {
        if self.journal.is_poisoned() {
            return Err(StorageError::Poisoned.into());
        }
        let streams = model::normalize(streams)?;
        match self.state.prepare(tenant, &streams, &self.limits) {
            Ok(()) => {}
            Err(Error::Limit(_)) => {
                // A full head seals here as well as after an applied push, so
                // a head left at a limit makes room instead of refusing for good.
                self.maybe_seal()?;
                self.state.prepare(tenant, &streams, &self.limits)?;
            }
            Err(error) => return Err(error),
        }
        if streams.is_empty() {
            return Ok(0);
        }
        let record = Record {
            version: 1,
            tenant: tenant.into(),
            streams,
            floor: None,
        };
        if record.encoded_len() > MAX_BATCH_BYTES {
            return Err(model::Error::Limit("canonical record bytes").into());
        }
        let payload = record.encode_to_vec();
        if self.journal.needs_checkpoint(payload.len()) {
            self.checkpoint(self.state.floor)?;
        }
        self.journal.append(&payload)?;
        let added = self.state.apply(tenant, record.streams, &self.limits);
        self.maybe_seal()?;
        Ok(added)
    }

    /// Seals the head into block files. A full head (`seal_bytes`, or three
    /// quarters of an event limit) is sealed whole; a head spanning more than
    /// `seal_age_secs` seals every event older than the newest minus
    /// `seal_grace_secs`, and not again before the newest has moved on by
    /// that grace. One block per tenant, then the journal is checkpointed
    /// with what stays.
    fn maybe_seal(&mut self) -> Result<(), Error> {
        if self.limits.seal_bytes == 0 {
            return Ok(());
        }
        let oldest = self
            .state
            .tenants
            .values()
            .flat_map(|tenant| tenant.streams.values())
            .filter_map(|series| series.events.keys().next().copied())
            .min();
        let Some(oldest) = oldest else {
            return Ok(());
        };
        let newest = self.state.newest;
        // The head is full when it reaches `seal_bytes`, or three quarters of
        // an event or byte limit: a push past those limits is refused before
        // it is applied, so a head left at one never seals again (`seal_bytes`
        // set to `max_tenant_bytes` locked the hub's logs this way in M2).
        let limits = &self.limits;
        // Streams count too: with pod and container as labels (Loki's
        // otlp_config at the hub) a head reached its stream limit and refused
        // pushes without ever sealing.
        let full = self.state.accounting.bytes >= limits.seal_bytes
            || self.state.accounting.events >= limits.max_total_events / 4 * 3
            || self.state.accounting.bytes >= limits.max_total_bytes / 4 * 3
            || self.state.accounting.streams >= limits.max_total_streams / 4 * 3
            || self.state.tenants.values().any(|tenant| {
                tenant.accounting.events >= limits.max_tenant_events / 4 * 3
                    || tenant.accounting.bytes >= limits.max_tenant_bytes / 4 * 3
                    || tenant.accounting.streams >= limits.max_tenant_streams / 4 * 3
            });
        if full {
            // Seal all of it. Keeping a grace window here would leave most of
            // the head behind and seal again on the next push.
            return self.seal(newest + 1);
        }
        if newest - oldest < self.limits.seal_age_secs * 1_000_000_000 {
            return Ok(());
        }
        // An ingester catching up takes hours-old events from one distributor
        // and live ones from another: each old push makes the head too old
        // again. It sealed for every one of them, four blocks a second of a
        // few events each, and never caught up (2026-12-23).
        if newest.saturating_sub(self.aged_at) < self.limits.seal_grace_secs * 1_000_000_000 {
            return Ok(());
        }
        let boundary = newest.saturating_sub(self.limits.seal_grace_secs * 1_000_000_000);
        if boundary <= oldest {
            return Ok(());
        }
        self.seal(boundary)?;
        self.aged_at = newest;
        Ok(())
    }

    /// Moves head events before `boundary` into a new block per tenant.
    pub fn seal(&mut self, boundary: u64) -> Result<(), Error> {
        let through = self.journal.sequence();
        if self
            .sealed
            .values()
            .flatten()
            .any(|block| block.through >= through)
        {
            // Nothing was written since the last seal.
            return Ok(());
        }
        let began = std::time::Instant::now();
        let mut written = Vec::new();
        let mut events_sealed = 0;
        for (tenant, state) in &self.state.tenants {
            let streams: Vec<(&[Label], Vec<&Event>)> = state
                .streams
                .iter()
                .map(|(labels, series)| {
                    (
                        labels.as_ref(),
                        series
                            .events
                            .range(..boundary)
                            .flat_map(|(_, events)| events)
                            .collect::<Vec<_>>(),
                    )
                })
                .filter(|(_, events)| !events.is_empty())
                .collect();
            if streams.is_empty() {
                continue;
            }
            events_sealed += streams
                .iter()
                .map(|(_, events)| events.len())
                .sum::<usize>();
            let path = sealed::write(&self.root, tenant, &streams, (through, boundary))?;
            written.push((tenant.clone(), path));
        }
        let mut interned: BTreeSet<Labels> = self
            .state
            .tenants
            .values()
            .flat_map(|tenant| tenant.streams.keys().cloned())
            .collect();
        for (tenant, path) in written {
            let block = sealed::open_one(&path, &tenant, &mut interned)?;
            self.sealed.entry(tenant).or_default().push(Arc::new(block));
        }
        self.state
            .drop_before(boundary.max(self.state.floor), &self.limits);
        let written_at = began.elapsed();
        // Raising nothing: the floor stays, the checkpoint holds the rest.
        let floor = self.state.floor;
        self.checkpoint(floor)?;
        tracing::info!(
            events = events_sealed,
            write_ms = written_at.as_millis() as u64,
            total_ms = began.elapsed().as_millis() as u64,
            "sealed log head"
        );
        Ok(())
    }

    /// The next merge of sealed blocks, if one is due: every block whose
    /// earliest event falls in the oldest hour that ended at least an hour
    /// before the newest event and still has more than one block (a late
    /// seal into a compacted hour merges with it again). Taken under the
    /// lock; `Compaction::run` does the work without it.
    pub fn compaction(&self) -> Option<Compaction> {
        let settled = (self.state.newest / HOUR_NS).checked_sub(1)?;
        for (tenant, blocks) in &self.sealed {
            let mut hours = BTreeMap::<u64, Vec<Arc<Sealed>>>::new();
            for block in blocks {
                let hour = block.min_time / HOUR_NS;
                if hour < settled {
                    hours.entry(hour).or_default().push(block.clone());
                }
            }
            if let Some((_, inputs)) = hours
                .into_iter()
                .find(|(_, inputs)| inputs.len() > 1 && inputs.iter().any(|block| block.level == 0))
            {
                return Some(Compaction {
                    root: self.root.clone(),
                    tenant: tenant.clone(),
                    inputs,
                });
            }
        }
        None
    }

    /// Puts a finished merge in place of its inputs and deletes their files.
    pub fn finish_compaction(&mut self, job: Compaction, path: &Path) -> Result<(), Error> {
        let mut interned: BTreeSet<Labels> = self
            .state
            .tenants
            .values()
            .flat_map(|tenant| tenant.streams.keys().cloned())
            .collect();
        let merged = Arc::new(sealed::open_one(path, &job.tenant, &mut interned)?);
        self.tallies.due(merged.path());
        let blocks = self.sealed.entry(job.tenant.clone()).or_default();
        blocks.retain(|block| !job.inputs.iter().any(|input| Arc::ptr_eq(block, input)));
        blocks.push(merged);
        blocks.sort_by_key(|block| block.through);
        for input in &job.inputs {
            sealed::remove(input.path())?;
            self.tallies.forget(input.path());
        }
        tracing::info!(
            tenant = job.tenant,
            inputs = job.inputs.len(),
            "merged sealed log blocks"
        );
        Ok(())
    }

    /// Adds this store's files to an online snapshot: the journal, and the
    /// sealed blocks linked as they are. Call it with the engine locked, so
    /// no seal or merge swaps blocks and journal meanwhile.
    pub fn backup_into(
        &self,
        snapshot: &mut artemis_storage::snapshot::Snapshot,
    ) -> Result<(), artemis_storage::StorageError> {
        self.journal.snapshot(snapshot, "")?;
        for block in self.sealed.values().flatten() {
            let path = block.path();
            let relative = path.strip_prefix(&self.root).map_err(|_| {
                artemis_storage::StorageError::Corrupt(
                    "a sealed block is outside the data directory",
                )
            })?;
            snapshot.link(path, &relative.to_string_lossy())?;
        }
        Ok(())
    }

    /// The number and disk-independent footprint of sealed blocks.
    pub fn sealed_blocks(&self) -> (usize, usize) {
        let blocks = self.sealed.values().flatten();
        (
            self.sealed.values().map(Vec::len).sum(),
            blocks.map(|block| block.heap_bytes()).sum(),
        )
    }

    pub fn retention_floor(&self) -> u64 {
        self.state.floor
    }

    pub fn sequence(&self) -> u64 {
        self.journal.sequence()
    }

    pub fn is_poisoned(&self) -> bool {
        self.journal.is_poisoned()
    }

    pub fn accounting(&self, tenant: &str) -> Result<Accounting, Error> {
        Ok(self
            .state
            .tenants
            .get(tenant)
            .ok_or(Error::Tenant)?
            .accounting)
    }

    pub fn retain_from(&mut self, floor: u64) -> Result<(), Error> {
        if !(self.state.floor..=MAX_TIME_NS).contains(&floor) {
            return Err(model::Error::Invalid(
                "retention floor cannot regress or exceed supported time",
            )
            .into());
        }
        // Rewriting the head costs a checkpoint; skip it when the new floor
        // cuts nothing there (the usual case once sealing keeps the head to
        // the last minutes). The floor is then held in memory only: after a
        // restart the next maintenance raises it again, and nothing below it
        // was in the head.
        let cuts_head = self.state.tenants.values().any(|tenant| {
            tenant.streams.values().any(|series| {
                series
                    .events
                    .keys()
                    .next()
                    .is_some_and(|&time| time < floor)
            })
        });
        if cuts_head {
            let began = std::time::Instant::now();
            self.checkpoint(floor)?;
            tracing::debug!(
                checkpoint_ms = began.elapsed().as_millis() as u64,
                "applied log retention"
            );
        } else {
            self.state.floor = floor;
        }
        for blocks in self.sealed.values_mut() {
            let mut kept = Vec::with_capacity(blocks.len());
            for block in blocks.drain(..) {
                if block.max_time < floor {
                    sealed::remove(block.path())?;
                    self.tallies.forget(block.path());
                } else {
                    kept.push(block);
                }
            }
            *blocks = kept;
        }
        Ok(())
    }

    /// Writes the head above `floor` as the journal's checkpoint and prunes
    /// the head to it.
    fn checkpoint(&mut self, floor: u64) -> Result<(), Error> {
        let control = Record {
            version: 1,
            tenant: String::new(),
            streams: vec![],
            floor: Some(floor),
        };
        let mut blocks = vec![SnapshotBlock {
            partition: 0,
            payload: control.encode_to_vec(),
        }];
        for (tenant, state) in &self.state.tenants {
            let mut partitions = BTreeMap::<u64, Vec<(&[Label], &Event)>>::new();
            for (labels, series) in &state.streams {
                for (&timestamp, events) in series.events.range(floor..) {
                    partitions
                        .entry(timestamp / HOUR_NS)
                        .or_default()
                        .extend(events.iter().map(|event| (labels.as_ref(), event)));
                }
            }
            for (partition, rows) in partitions {
                // Each segment is its own fsynced file: pack them close to
                // the record limit (`snapshot` halves a chunk that is over).
                for chunk in rows.chunks(4096) {
                    snapshot(tenant, partition, chunk, &mut blocks)?;
                }
            }
        }
        self.journal.checkpoint(&blocks)?;
        self.state.prune(floor, &self.limits);
        Ok(())
    }

    pub fn query(
        &self,
        tenant: &str,
        query: &Query,
        start: u64,
        end: u64,
        direction: Direction,
        limit: usize,
    ) -> Result<Vec<Row>, Error> {
        validate_range(start, end)?;
        self.snapshot(tenant, &[Some(query)], (start, end), false)?
            .query(tenant, query, start, end, direction, limit)
    }

    pub fn series(
        &self,
        tenant: &str,
        query: Option<&Query>,
        start: u64,
        end: u64,
    ) -> Result<Vec<Labels>, Error> {
        validate_range(start, end)?;
        self.snapshot(tenant, &[query], (start, end), true)?
            .series(tenant, query, start, end)
    }

    #[cfg(test)]
    pub(crate) fn metric(
        &self,
        tenant: &str,
        query: &MetricQuery,
        start: u64,
        end: u64,
        step: u64,
    ) -> Result<Vec<MetricSeries>, Error> {
        let span = metric_span(query, start, end)?;
        self.snapshot(tenant, &[Some(&query.stream)], span, false)?
            .metric(tenant, query, start, end, step)
    }

    /// What a read needs, taken under the engine's lock: copies of the head
    /// streams `selectors` match (all of them for `None`) with their events
    /// in `[start, end)` (only the first one with `presence`), and shared
    /// handles to the tenant's sealed blocks. Blocks are immutable and an
    /// open block stays readable after retention deletes its file, so the
    /// read itself runs without the lock.
    pub fn snapshot(
        &self,
        tenant: &str,
        selectors: &[Option<&Query>],
        (start, end): (u64, u64),
        presence: bool,
    ) -> Result<Snapshot, Error> {
        let copy = if presence {
            HeadCopy::First
        } else {
            HeadCopy::All
        };
        self.snapshot_as(tenant, selectors, (start, end), copy)
    }

    /// `snapshot`, copying of each head stream what `copy` says.
    pub(crate) fn snapshot_as(
        &self,
        tenant: &str,
        selectors: &[Option<&Query>],
        (start, end): (u64, u64),
        how: HeadCopy,
    ) -> Result<Snapshot, Error> {
        let presence = how != HeadCopy::All;
        let source = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
        let mut copy = Tenant::default();
        for selector in selectors {
            for (labels, series) in source.matching(*selector, &self.limits) {
                if start >= end || copy.streams.contains_key(labels) {
                    continue;
                }
                let range = series.events.range(start..end);
                let events: BTreeMap<u64, Vec<Event>> = if presence {
                    range
                        .take(1)
                        .map(|(&time, events)| (time, events[..1].to_vec()))
                        .collect()
                } else {
                    range
                        .map(|(&time, events)| (time, events.clone()))
                        .collect()
                };
                if events.is_empty() {
                    continue;
                }
                let tally = (how == HeadCopy::Tally).then(|| {
                    tally(
                        series
                            .events
                            .range(start..end)
                            .flat_map(|(_, events)| events),
                    )
                });
                copy.add_index(labels, &self.limits);
                copy.streams
                    .insert(labels.clone(), Series { events, tally });
            }
        }
        Ok(Snapshot {
            state: State {
                floor: self.state.floor,
                newest: self.state.newest,
                tenants: BTreeMap::from([(tenant.to_owned(), copy)]),
                accounting: Accounting::default(),
                tenant_partitions: 0,
            },
            sealed: BTreeMap::from([(
                tenant.to_owned(),
                self.sealed.get(tenant).cloned().unwrap_or_default(),
            )]),
            limits: self.limits.clone(),
            replace_metadata: self.replace_metadata,
            tallies: self.tallies.clone(),
            keep: None,
        })
    }

    pub(crate) fn tallies(&self) -> &Tallies {
        &self.tallies
    }

    /// A merged block not counted yet for the queries that read many hours
    /// (`Snapshot::count_known`).
    pub(crate) fn due_counts(&self) -> Option<Snapshot> {
        let merged = || {
            let mut merged: Vec<&Sealed> = self
                .sealed
                .values()
                .flatten()
                .map(Arc::as_ref)
                .filter(|block| block.level > 0)
                .collect();
            merged.sort_by_key(|block| block.max_time);
            merged.iter().map(|block| block.path().to_owned()).collect()
        };
        while let Some(path) = self.tallies.next_due(merged) {
            for (tenant, blocks) in &self.sealed {
                let Some(block) = blocks.iter().find(|block| block.path() == path) else {
                    continue;
                };
                return Some(Snapshot {
                    state: State {
                        floor: self.state.floor,
                        newest: self.state.newest,
                        tenants: BTreeMap::from([(tenant.clone(), Tenant::default())]),
                        accounting: Accounting::default(),
                        tenant_partitions: 0,
                    },
                    sealed: BTreeMap::from([(tenant.clone(), vec![block.clone()])]),
                    limits: self.limits.clone(),
                    replace_metadata: self.replace_metadata,
                    tallies: self.tallies.clone(),
                    keep: None,
                });
            }
        }
        None
    }
}

/// The time span a metric query reads: its first window to its last step.
pub(crate) fn metric_span(query: &MetricQuery, start: u64, end: u64) -> Result<(u64, u64), Error> {
    if start > end || end > MAX_TIME_NS {
        return Err(model::Error::Invalid("metric query time bounds").into());
    }
    Ok((
        start.saturating_sub(query.window_ns.saturating_sub(1)),
        end + 1,
    ))
}

/// A merge of sealed blocks (`Engine::compaction`), run without the lock.
pub struct Compaction {
    root: PathBuf,
    tenant: String,
    inputs: Vec<Arc<Sealed>>,
}

impl Compaction {
    /// Writes the merged block; `Engine::finish_compaction` swaps it in.
    pub fn run(&self) -> Result<PathBuf, Error> {
        let began = std::time::Instant::now();
        let inputs: Vec<&Sealed> = self.inputs.iter().map(Arc::as_ref).collect();
        let path = sealed::merge(&self.root, &self.tenant, &inputs)?;
        tracing::info!(
            tenant = self.tenant,
            inputs = inputs.len(),
            merge_ms = began.elapsed().as_millis() as u64,
            "wrote merged log block"
        );
        Ok(path)
    }
}

/// A read's view of the engine (`Engine::snapshot`), queried without the
/// engine's lock.
pub struct Snapshot {
    state: State,
    sealed: BTreeMap<String, Vec<Arc<Sealed>>>,
    limits: Limits,
    replace_metadata: bool,
    tallies: Arc<Tallies>,
    /// The streams this read answers for (all without one): with
    /// replication, an ingester answers only the streams it is the first
    /// live owner of, so a querier counts each stream once.
    keep: Option<StreamFilter>,
}

/// Which streams a read answers for (`Snapshot::only`).
pub type StreamFilter = Arc<dyn Fn(&[Label]) -> bool + Send + Sync>;

impl Snapshot {
    /// Answers only for the streams `keep` accepts.
    pub fn only(mut self, keep: StreamFilter) -> Self {
        self.keep = Some(keep);
        self
    }

    fn keeps(&self, labels: &[Label]) -> bool {
        self.keep.as_ref().is_none_or(|keep| keep(labels))
    }

    pub(crate) fn replaces_metadata(&self) -> bool {
        self.replace_metadata
    }
    pub fn query(
        &self,
        tenant: &str,
        query: &Query,
        start: u64,
        end: u64,
        direction: Direction,
        limit: usize,
    ) -> Result<Vec<Row>, Error> {
        validate_range(start, end)?;
        if !(1..=5000).contains(&limit) {
            return Err(model::Error::Invalid("query limit").into());
        }
        let name = tenant;
        let tenant = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
        let mut cursors = Vec::new();
        let mut heap = BinaryHeap::new();
        let mut remaining = self.limits.max_visited_events;
        let mut parser_bytes = self.limits.max_parsed_bytes();
        for (labels, series) in tenant.matching(Some(query), &self.limits) {
            if !self.keeps(labels) {
                continue;
            }
            let range = series.events.range(start..end);
            let events: Box<dyn Iterator<Item = Cow<'_, Event>>> = match direction {
                Direction::Forward => {
                    Box::new(range.flat_map(|(_, events)| events.iter().map(Cow::Borrowed)))
                }
                Direction::Backward => Box::new(
                    range
                        .rev()
                        .flat_map(|(_, events)| events.iter().rev().map(Cow::Borrowed)),
                ),
            };
            let mut cursor = Cursor {
                labels,
                events,
                pending: None,
                replace_metadata: self.replace_metadata,
            };
            if let Some((event, parsed)) = cursor.next(query, &mut remaining, &mut parser_bytes)? {
                let index = cursors.len();
                heap.push(HeapItem::new(index, Some(event), parsed, direction));
                cursors.push(cursor);
            }
        }
        // Sealed streams join the merge as placeholders keyed by the frame's
        // nearest possible time, decoded only when the merge reaches them.
        let start = start.max(self.state.floor);
        for block in self.blocks(name, start, end) {
            for id in block.matching(Some(query), start, end) {
                if !self.keeps(&block.labels[id as usize]) {
                    continue;
                }
                let (first, last) = block.frame_span(id);
                let index = cursors.len();
                cursors.push(Cursor {
                    labels: &block.labels[id as usize],
                    events: Box::new(std::iter::empty()),
                    pending: Some((block, id)),
                    replace_metadata: self.replace_metadata,
                });
                let at = match direction {
                    Direction::Forward => first.max(start),
                    Direction::Backward => last.min(end - 1),
                };
                heap.push(HeapItem::placeholder(index, at, direction));
            }
        }
        let mut output = Vec::new();
        let mut bytes = 0;
        while let Some(item) = heap.pop() {
            let cursor = &mut cursors[item.index];
            let Some(event) = item.event else {
                cursor.decode(start, end, direction)?;
                if let Some((event, parsed)) =
                    cursor.next(query, &mut remaining, &mut parser_bytes)?
                {
                    heap.push(HeapItem::new(item.index, Some(event), parsed, direction));
                }
                continue;
            };
            bytes += event_bytes(&event) + labels_bytes(cursor.labels) + labels_bytes(&item.parsed);
            if bytes > 8 << 20 {
                return Err(Error::Limit("query response bytes"));
            }
            output.push(Row {
                labels: cursor.labels.clone(),
                event: event.into_owned(),
                parsed: item.parsed,
            });
            if output.len() == limit {
                break;
            }
            if let Some((event, parsed)) = cursor.next(query, &mut remaining, &mut parser_bytes)? {
                heap.push(HeapItem::new(item.index, Some(event), parsed, direction));
            }
        }
        Ok(output)
    }

    /// The tenant's sealed blocks that may hold events in `[start, end)`.
    fn blocks<'a>(
        &'a self,
        tenant: &str,
        start: u64,
        end: u64,
    ) -> impl Iterator<Item = &'a Sealed> {
        self.sealed
            .get(tenant)
            .into_iter()
            .flatten()
            .map(Arc::as_ref)
            .filter(move |block| block.overlaps(start, end))
    }

    pub fn series(
        &self,
        tenant: &str,
        query: Option<&Query>,
        start: u64,
        end: u64,
    ) -> Result<Vec<Labels>, Error> {
        self.discover(tenant, query, start, end, &crate::api::Discovery::Streams)
    }

    /// `series`, kept as `kind` projects it: a listing of names or of one
    /// label's values holds those, not every stream, so a week of label
    /// names no longer ran into the 8 MiB stream budget (429, 2026-12-07),
    /// and a stream whose projection is already found is not read again.
    pub fn discover(
        &self,
        tenant: &str,
        query: Option<&Query>,
        start: u64,
        end: u64,
        kind: &crate::api::Discovery,
    ) -> Result<Vec<Labels>, Error> {
        use crate::api::Discovery;
        validate_range(start, end)?;
        if query.is_some_and(|query| !query.is_selector()) {
            return Err(model::Error::Invalid("series discovery accepts stream selectors").into());
        }
        let name = tenant;
        let tenant = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
        let project = |labels: &Labels| -> Vec<Labels> {
            match kind {
                Discovery::Streams => vec![labels.clone()],
                Discovery::Names => labels
                    .iter()
                    .map(|label| {
                        Labels::from(vec![Label {
                            name: label.name.clone(),
                            value: String::new(),
                        }])
                    })
                    .collect(),
                Discovery::Values(name) => labels
                    .iter()
                    .filter(|label| &label.name == name)
                    .map(|label| Labels::from(vec![label.clone()]))
                    .collect(),
            }
        };
        let mut found: BTreeSet<Labels> = BTreeSet::new();
        // Whether every projection of `labels` is found already.
        let known = |found: &BTreeSet<Labels>, labels: &Labels| {
            project(labels).iter().all(|item| found.contains(item))
        };
        let mut bytes = 0;
        let mut add = |found: &mut BTreeSet<Labels>, labels: &Labels| {
            for item in project(labels) {
                if !found.contains(&item) {
                    bytes += labels_bytes(&item);
                    if bytes > 8 << 20 {
                        return Err(Error::Limit("series response bytes"));
                    }
                    found.insert(item);
                }
            }
            Ok(())
        };
        for (labels, series) in tenant.matching(query, &self.limits) {
            if self.keeps(labels)
                && !known(&found, labels)
                && series.events.range(start..end).next().is_some()
            {
                add(&mut found, labels)?;
            }
        }
        let start = start.max(self.state.floor);
        for block in self.blocks(name, start, end) {
            for id in block.matching(query, start, end) {
                if !self.keeps(&block.labels[id as usize])
                    || known(&found, &block.labels[id as usize])
                {
                    continue;
                }
                let (first, last) = block.frame_span(id);
                // A frame only partly in the range may have a gap there.
                if (first < start || last >= end)
                    && !block
                        .events(id)?
                        .iter()
                        .any(|event| (start..end).contains(&event.timestamp_ns))
                {
                    continue;
                }
                add(&mut found, &block.labels[id as usize])?;
            }
        }
        Ok(found.into_iter().collect())
    }

    /// Bytes per group and step over `[start, end)`: each stream's events
    /// counted in the groups `group` puts it in (the same for all of its
    /// events), in the step `start + k * step` that holds them. Needs a
    /// snapshot that copied the head's events (`HeadCopy::All`).
    pub fn volume_steps(
        &self,
        tenant: &str,
        query: Option<&Query>,
        (start, end, step): (u64, u64, u64),
        group: &dyn Fn(&Labels) -> Vec<Labels>,
    ) -> Result<BTreeMap<Labels, BTreeMap<u64, u64>>, Error> {
        validate_range(start, end)?;
        if query.is_some_and(|query| !query.is_selector()) {
            return Err(model::Error::Invalid("index reads accept stream selectors").into());
        }
        if step == 0 || (end - start).div_ceil(step) > MAX_VOLUME_STEPS {
            return Err(model::Error::Invalid("volume step exceeds resolution limit").into());
        }
        let name = tenant;
        let tenant = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
        let mut groups: BTreeMap<Labels, Vec<Labels>> = BTreeMap::new();
        let mut found: BTreeMap<Labels, BTreeMap<u64, u64>> = BTreeMap::new();
        let mut cells = 0usize;
        let mut add = |labels: &Labels, time: u64, bytes: u64| -> Result<(), Error> {
            if bytes == 0 {
                return Ok(());
            }
            let at = start + (time - start) / step * step;
            let targets = groups
                .entry(labels.clone())
                .or_insert_with(|| group(labels));
            for target in targets.iter() {
                let steps = found.entry(target.clone()).or_default();
                let cell = steps.entry(at).or_insert_with(|| {
                    cells += 1;
                    0
                });
                *cell += bytes;
            }
            if cells > MAX_VOLUME_CELLS {
                return Err(Error::Limit("index volume groups and steps"));
            }
            Ok(())
        };
        for (labels, series) in tenant.matching(query, &self.limits) {
            if !self.keeps(labels) {
                continue;
            }
            if series.tally.is_some() {
                return Err(model::Error::Invalid("volume steps need the head's events").into());
            }
            let mut steps = BTreeMap::<u64, u64>::new();
            for (&time, events) in series.events.range(start..end) {
                *steps.entry((time - start) / step).or_default() += tally(events.iter()).1;
            }
            for (index, bytes) in steps {
                add(labels, start + index * step, bytes)?;
            }
        }
        let start_read = start.max(self.state.floor);
        for block in self.blocks(name, start_read, end) {
            for id in block.matching(query, start_read, end) {
                let labels = &block.labels[id as usize];
                if !self.keeps(labels) {
                    continue;
                }
                let (first, last) = block.frame_span(id);
                // A frame inside the range and one step counts whole.
                if start_read <= first
                    && last < end
                    && (first - start) / step == (last - start) / step
                {
                    add(labels, first, block.frame_bytes(id))?;
                    continue;
                }
                // Summed per step first: one group lookup per step, not per event.
                let mut steps = BTreeMap::<u64, u64>::new();
                for event in block.events(id)? {
                    if (start_read..end).contains(&event.timestamp_ns) {
                        *steps
                            .entry((event.timestamp_ns - start) / step)
                            .or_default() += tally(std::iter::once(&event)).1;
                    }
                }
                for (index, bytes) in steps {
                    add(labels, start + index * step, bytes)?;
                }
            }
        }
        Ok(found)
    }

    /// Per stream `query` selects (every stream without one): its entries
    /// and bytes in `[start, end)`, head and sealed blocks alike. A snapshot
    /// taken with `HeadCopy::Tally` over the same range counts head streams
    /// without their events.
    pub fn volume(
        &self,
        tenant: &str,
        query: Option<&Query>,
        start: u64,
        end: u64,
    ) -> Result<BTreeMap<Labels, StreamVolume>, Error> {
        validate_range(start, end)?;
        if query.is_some_and(|query| !query.is_selector()) {
            return Err(model::Error::Invalid("index reads accept stream selectors").into());
        }
        let name = tenant;
        let tenant = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
        let mut found: BTreeMap<Labels, StreamVolume> = BTreeMap::new();
        let mut add = |labels: &Labels, (entries, bytes): (u64, u64)| {
            if entries == 0 {
                return Ok(());
            }
            if found.len() >= MAX_VOLUME_STREAMS && !found.contains_key(labels) {
                return Err(Error::Limit("index volume streams"));
            }
            let volume = found.entry(labels.clone()).or_default();
            volume.entries += entries;
            volume.bytes += bytes;
            volume.chunks += 1;
            Ok(())
        };
        for (labels, series) in tenant.matching(query, &self.limits) {
            if self.keeps(labels) {
                add(
                    labels,
                    series.tally.unwrap_or_else(|| {
                        tally(
                            series
                                .events
                                .range(start..end)
                                .flat_map(|(_, events)| events),
                        )
                    }),
                )?;
            }
        }
        let start = start.max(self.state.floor);
        for block in self.blocks(name, start, end) {
            for id in block.matching(query, start, end) {
                let labels = &block.labels[id as usize];
                if !self.keeps(labels) {
                    continue;
                }
                let (first, last) = block.frame_span(id);
                let counted = if start <= first && last < end {
                    (block.frame_count(id) as u64, block.frame_bytes(id))
                } else {
                    // Only partly in the range: count its events there.
                    tally(
                        block
                            .events(id)?
                            .iter()
                            .filter(|event| (start..end).contains(&event.timestamp_ns)),
                    )
                };
                add(labels, counted)?;
            }
        }
        Ok(found)
    }

    pub(crate) fn metric(
        &self,
        tenant: &str,
        query: &MetricQuery,
        start: u64,
        end: u64,
        step: u64,
    ) -> Result<Vec<MetricSeries>, Error> {
        let parts = self.metric_parts(tenant, query, start, end, step)?;
        let mut output = finish_values(query, start, end, step, parts.values)?;
        output.extend(parts.counts);
        Ok(output)
    }

    /// A range aggregation in two halves, so a querier can merge ingesters'
    /// halves exactly: count-like series (summed per step across ingesters,
    /// whose streams are disjoint) and, for the operations that need
    /// values, each group's unwrapped samples (windowed by `finish_values`
    /// once every ingester's samples are together).
    pub(crate) fn metric_parts(
        &self,
        tenant: &str,
        query: &MetricQuery,
        start: u64,
        end: u64,
        step: u64,
    ) -> Result<MetricParts, Error> {
        self.count(tenant, query, (start, end, step), Asked::Read)
    }

    /// `metric_parts`: the head here, the sealed blocks by several threads.
    /// The frames of merged blocks are added up from what an earlier read of
    /// the same pipeline kept of them (`tallies`), and otherwise read and,
    /// for a read of many hours, kept.
    fn count(
        &self,
        tenant: &str,
        query: &MetricQuery,
        (start, end, step): (u64, u64, u64),
        asked: Asked,
    ) -> Result<MetricParts, Error> {
        if start > end || end > MAX_TIME_NS || step < 1_000_000 {
            return Err(model::Error::Invalid("metric query time bounds").into());
        }
        let points = (end - start) / step + 1;
        if points > MAX_METRIC_POINTS_PER_SERIES {
            return Err(model::Error::Invalid("metric query step exceeds resolution limit").into());
        }
        let last = start + (points - 1) * step;
        let from = start.saturating_sub(query.window_ns - 1);
        let until = last.saturating_add(1);
        let scope = Scope {
            query,
            start,
            step,
            points,
            unwrapped: query.stream.unwrapped(),
            bytes: matches!(query.op, RangeOp::Bytes | RangeOp::BytesRate),
            // A plain selector counted per event (not by bytes) needs no
            // event of a frame whose group the stream labels decide.
            whole_frames: query.stream.is_selector()
                && matches!(query.op, RangeOp::Count | RangeOp::Rate),
            replace_metadata: self.replace_metadata,
            visits: AtomicUsize::new(self.limits.max_visited_events),
            parses: AtomicUsize::new(self.limits.max_parsed_bytes()),
        };
        let state = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
        let mut head = Count::default();
        let mut parses = scope.parses.load(Ordering::Relaxed);
        for (labels, series) in state.matching(Some(&query.stream), &self.limits) {
            if !self.keeps(labels) {
                continue;
            }
            for (_, events) in series.events.range(from..until) {
                scope.visit(events.len())?;
                for event in events {
                    head.event(&scope, labels, event, &mut parses, None)?;
                }
            }
        }
        scope.parses.store(parses, Ordering::Relaxed);

        let from = from.max(self.state.floor);
        let keep = asked == Asked::Merged || until.saturating_sub(from) >= KEPT_FROM_NS;
        let reads: Vec<BlockRead<'_>> = self
            .blocks(tenant, from, until)
            .map(|block| {
                let mut frames = block.matching(Some(&query.stream), from, until);
                frames.retain(|id| self.keeps(&block.labels[*id as usize]));
                BlockRead::new(block, frames)
            })
            .collect();
        let units: Vec<(&BlockRead<'_>, &[u32])> = reads
            .iter()
            .flat_map(|read| read.units().into_iter().map(move |frames| (read, frames)))
            .collect();
        let key = query.tally_key(self.replace_metadata);
        let next = AtomicUsize::new(0);
        let failed = std::sync::atomic::AtomicBool::new(false);
        let work = || -> Result<Count, Error> {
            let mut count = Count::default();
            while !failed.load(Ordering::Relaxed)
                && let Some((read, frames)) = units.get(next.fetch_add(1, Ordering::Relaxed))
            {
                let result =
                    self.count_frames(&scope, read, frames, (from, until), &key, keep, &mut count);
                read.finish_unit(&self.tallies, &key);
                if result.is_err() {
                    failed.store(true, Ordering::Relaxed);
                    return result.map(|()| count);
                }
            }
            Ok(count)
        };
        // The store's own counting takes one core beside the reads'.
        let running = (asked == Asked::Read).then(Running::begin);
        let threads = running
            .as_ref()
            .map_or(1, |running| running.threads().min(units.len()));
        let done: Vec<Result<Count, Error>> = if threads <= 1 {
            vec![work()]
        } else {
            std::thread::scope(|scope| {
                let workers: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
                workers
                    .into_iter()
                    .map(|worker| {
                        worker
                            .join()
                            .unwrap_or(Err(Error::Limit("metric worker failed")))
                    })
                    .collect()
            })
        };
        let remember = || {
            if asked == Asked::Read && keep && reads.iter().any(BlockRead::was_read) {
                self.tallies.remember(&query.source);
            }
        };
        let mut counts = vec![head];
        for count in done {
            match count {
                Ok(count) => counts.push(count),
                Err(error) => {
                    // What was counted before is kept: asked again, the read
                    // goes on from there.
                    for read in &reads {
                        read.keep(&self.tallies, &key);
                    }
                    // Refused for its size, it is not once it is counted.
                    if matches!(error, Error::Limit(_)) {
                        remember();
                    }
                    return Err(error);
                }
            }
        }
        drop(running);
        remember();
        let (groups, values) = Count::merge(counts)?;
        let mut response_bytes = MAX_METRIC_RESPONSE_BYTES;
        let mut counts = Vec::with_capacity(groups.len());
        for (labels, changes) in groups {
            metric_budget(&mut response_bytes, 96 + labels_bytes(&labels))?;
            let mut samples = Vec::new();
            let mut count = 0;
            let mut value = 0;
            let mut previous = 0;
            for (next, change) in changes {
                if count > 0 {
                    metric_budget(&mut response_bytes, 64 * (next - previous) as usize)?;
                    let sample = if matches!(query.op, RangeOp::Rate | RangeOp::BytesRate) {
                        value as f64 / (query.window_ns as f64 / 1e9)
                    } else {
                        value as f64
                    };
                    samples.extend(
                        (previous..next).map(|index| ((start + index * step) / 1_000_000, sample)),
                    );
                }
                previous = next;
                count += change.count;
                value += change.value;
            }
            counts.push(MetricSeries { labels, samples });
        }
        Ok(MetricParts {
            counts,
            values: values.into_iter().collect(),
        })
    }

    /// Counts `frames` of one block.
    #[allow(clippy::too_many_arguments)]
    fn count_frames(
        &self,
        scope: &Scope<'_>,
        read: &BlockRead<'_>,
        frames: &[u32],
        (from, until): (u64, u64),
        key: &str,
        keep: bool,
        count: &mut Count,
    ) -> Result<(), Error> {
        let block = read.block;
        let merged = block.level > 0;
        let mut built = Vec::new();
        let mut result = Ok(());
        for &id in frames {
            let labels = &block.labels[id as usize];
            let span = block.frame_span(id);
            let inside = from <= span.0 && span.1 < until;
            // Counted whole, a frame costs one visit: its events are neither
            // decoded nor read.
            if inside && count.whole(scope, labels, span, block.frame_count(id))? {
                scope.visit(1)?;
                continue;
            }
            read.touched.store(true, Ordering::Relaxed);
            // Samples keep their times; counts only their slots.
            if merged
                && (inside || !scope.query.op.counts())
                && let Some(kept) = read.kept(&self.tallies, key)
                && let Some(frame) = kept.frames.get(&id)
                && count.kept(scope, kept, frame, span, (from, until))?
            {
                scope.visit(1)?;
                self.tallies.kept.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            self.tallies.read.fetch_add(1, Ordering::Relaxed);
            let events = block.events(id)?;
            let within = |event: &&Event| (from..until).contains(&event.timestamp_ns);
            result = scope.visit(events.iter().filter(within).count());
            if result.is_err() {
                break;
            }
            let mut frame = (keep && merged && inside).then(FrameCount::default);
            let before = scope.parses.load(Ordering::Relaxed);
            let mut parses = before;
            for event in events.iter().filter(within) {
                count.event(scope, labels, event, &mut parses, frame.as_mut())?;
            }
            scope.parsed(before - parses);
            if let Some(tally) = frame.and_then(FrameCount::finish) {
                built.push((id, tally));
            }
        }
        if !built.is_empty() {
            read.built
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((built, count.names.clone()));
        }
        result
    }

    /// Counts this snapshot's block (`Engine::due_counts`) for the queries
    /// that read many hours lately, so the next one adds them up.
    pub(crate) fn count_known(&self) {
        let began = std::time::Instant::now();
        let mut counted = 0;
        for (tenant, blocks) in &self.sealed {
            let (Some(first), Some(last)) = (
                blocks.iter().map(|block| block.min_time).min(),
                blocks.iter().map(|block| block.max_time).max(),
            ) else {
                continue;
            };
            for source in self.tallies.known() {
                if began.elapsed() > COUNT_KNOWN_FOR {
                    // The rest of it next time: what is kept is not read again.
                    for block in blocks {
                        self.tallies.due(block.path());
                    }
                    break;
                }
                let Ok(mut expression) = MetricExpr::parse(&source) else {
                    continue;
                };
                let query = expression.range_mut();
                query.window_ns = last - first + 1;
                match self.count(tenant, query, (last, last, 1_000_000), Asked::Merged) {
                    Ok(_) => counted += 1,
                    Err(error) => tracing::debug!(%error, source, "known log query not counted"),
                }
            }
        }
        if counted > 0 {
            tracing::info!(
                queries = counted,
                count_ms = began.elapsed().as_millis() as u64,
                "counted merged log block"
            );
        }
    }
}

/// A read over at least this long keeps what it counts in merged blocks.
const KEPT_FROM_NS: u64 = if cfg!(test) { 1 } else { 6 * HOUR_NS };
/// How long one merged block is counted for the known queries at a time.
const COUNT_KNOWN_FOR: std::time::Duration = std::time::Duration::from_secs(30);
/// Threads one count may use.
const MAX_THREADS: usize = 8;
/// Events and frames one thread takes at a time.
const UNIT_EVENTS: usize = if cfg!(test) { 8 } else { 64 << 10 };
const UNIT_FRAMES: usize = 512;

/// Who counts: a read, or the store itself for a block it just merged.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    Read,
    Merged,
}

/// Counts at work now, which share the cores.
struct Running(usize);

static RUNNING: AtomicUsize = AtomicUsize::new(0);

impl Running {
    fn begin() -> Self {
        Self(RUNNING.fetch_add(1, Ordering::Relaxed) + 1)
    }

    fn threads(&self) -> usize {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MAX_THREADS)
            .div_ceil(self.0)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A range aggregation being counted, shared by its threads.
struct Scope<'q> {
    query: &'q MetricQuery,
    start: u64,
    step: u64,
    points: u64,
    unwrapped: Option<&'q str>,
    bytes: bool,
    whole_frames: bool,
    replace_metadata: bool,
    /// Events left to visit, and line bytes left to parse.
    visits: AtomicUsize,
    parses: AtomicUsize,
}

impl Scope<'_> {
    /// The steps an event at `time` counts for: those in
    /// `[time, time + window)`.
    fn steps(&self, time: u64) -> (u64, u64) {
        (
            time.saturating_sub(self.start).div_ceil(self.step),
            (time + self.query.window_ns - self.start)
                .div_ceil(self.step)
                .min(self.points),
        )
    }

    fn visit(&self, events: usize) -> Result<(), Error> {
        self.visits
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(events)
            })
            .map(|_| ())
            .map_err(|_| Error::Limit("visited events"))
    }

    fn parsed(&self, bytes: usize) {
        let _ = self
            .parses
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                Some(left.saturating_sub(bytes))
            });
    }
}

/// The frames of one block a count reads.
struct BlockRead<'a> {
    block: &'a Sealed,
    frames: Vec<u32>,
    /// Units not finished yet.
    left: AtomicUsize,
    kept: std::sync::OnceLock<Option<BlockTally>>,
    /// Frames counted to be kept, with the groups that number them.
    built: Mutex<Vec<tallies::Counted>>,
    /// Whether some frame needed more than its header.
    touched: std::sync::atomic::AtomicBool,
}

impl<'a> BlockRead<'a> {
    fn new(block: &'a Sealed, frames: Vec<u32>) -> Self {
        Self {
            block,
            frames,
            left: AtomicUsize::new(0),
            kept: std::sync::OnceLock::new(),
            built: Mutex::new(Vec::new()),
            touched: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn units(&self) -> Vec<&[u32]> {
        let mut units = Vec::new();
        let (mut begin, mut events) = (0, 0);
        for (index, id) in self.frames.iter().enumerate() {
            events += self.block.frame_count(*id);
            if events >= UNIT_EVENTS || index + 1 - begin == UNIT_FRAMES {
                units.push(&self.frames[begin..=index]);
                (begin, events) = (index + 1, 0);
            }
        }
        if begin < self.frames.len() {
            units.push(&self.frames[begin..]);
        }
        self.left.store(units.len(), Ordering::Relaxed);
        units
    }

    fn kept(&self, tallies: &Tallies, key: &str) -> Option<&BlockTally> {
        self.kept
            .get_or_init(|| tallies.of(self.block.path(), key))
            .as_ref()
    }

    fn was_read(&self) -> bool {
        self.touched.load(Ordering::Relaxed)
    }

    /// The last unit of the block keeps what all of them counted.
    fn finish_unit(&self, tallies: &Tallies, key: &str) {
        if self.left.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.keep(tallies, key);
        }
    }

    fn keep(&self, tallies: &Tallies, key: &str) {
        let built = std::mem::take(
            &mut *self
                .built
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        tallies.keep(self.block.path(), key, built);
    }
}

/// What one thread counted.
struct Count {
    index: HashMap<Labels, u32>,
    names: Vec<Labels>,
    changes: Vec<BTreeMap<u64, MetricDelta>>,
    /// Unwrapped samples per group, for the operations that need values.
    values: Vec<Vec<(u64, f64)>>,
    /// The group a stream's labels alone decide, if they do.
    streams: HashMap<Labels, Option<u32>>,
    /// Events of one group and the same steps in a row, not added yet.
    run: Option<Run>,
    work_bytes: usize,
}

struct Run {
    group: u32,
    steps: (u64, u64),
    count: i64,
    value: i64,
}

impl Default for Count {
    fn default() -> Self {
        Self {
            index: HashMap::new(),
            names: Vec::new(),
            changes: Vec::new(),
            values: Vec::new(),
            streams: HashMap::new(),
            run: None,
            work_bytes: MAX_METRIC_WORK_BYTES,
        }
    }
}

type Groups = BTreeMap<Labels, BTreeMap<u64, MetricDelta>>;
type Values = BTreeMap<Labels, Vec<(u64, f64)>>;

impl Count {
    fn group(&mut self, labels: &[Label]) -> Result<u32, Error> {
        if let Some(&group) = self.index.get(labels) {
            return Ok(group);
        }
        metric_budget(&mut self.work_bytes, 256 + labels_bytes(labels))?;
        let group = self.names.len() as u32;
        let labels: Labels = labels.into();
        self.names.push(labels.clone());
        self.changes.push(BTreeMap::new());
        self.values.push(Vec::new());
        self.index.insert(labels, group);
        Ok(group)
    }

    fn add(&mut self, group: u32, steps: (u64, u64), count: i64, value: i64) -> Result<(), Error> {
        if let Some(run) = &mut self.run
            && run.group == group
            && run.steps == steps
        {
            run.count += count;
            run.value += value;
            return Ok(());
        }
        self.flush()?;
        self.run = Some(Run {
            group,
            steps,
            count,
            value,
        });
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Error> {
        if let Some(run) = self.run.take() {
            let changes = &mut self.changes[run.group as usize];
            metric_delta(
                changes,
                run.steps.0,
                run.count,
                run.value,
                &mut self.work_bytes,
            )?;
            metric_delta(
                changes,
                run.steps.1,
                -run.count,
                -run.value,
                &mut self.work_bytes,
            )?;
        }
        Ok(())
    }

    fn sample(&mut self, group: u32, time: u64, value: f64) -> Result<(), Error> {
        metric_budget(&mut self.work_bytes, 16)?;
        self.values[group as usize].push((time, value));
        Ok(())
    }

    /// Counts one event, and notes it in `frame` when its frame is kept.
    fn event(
        &mut self,
        scope: &Scope<'_>,
        labels: &Labels,
        event: &Event,
        parses: &mut usize,
        mut frame: Option<&mut FrameCount>,
    ) -> Result<(), Error> {
        let query = scope.query;
        let steps = scope.steps(event.timestamp_ns);
        let counted = steps.0 < steps.1;
        if !counted && frame.is_none() {
            return Ok(());
        }
        // Between the windows of a step longer than them: only noted, so
        // what fails there fails no read.
        let parsed = query
            .stream
            .filter_sample(labels, event, parses, scope.replace_metadata);
        let parsed = match parsed {
            Ok(parsed) => parsed,
            Err(limit) if counted => return Err(Error::Limit(limit)),
            Err(_) => {
                if let Some(frame) = frame {
                    frame.refuse();
                }
                return Ok(());
            }
        };
        let Some((parsed, sample)) = parsed else {
            return Ok(());
        };
        if !model::label_value(&parsed, "__error__").is_empty()
            || !model::label_value(&event.metadata, "__error__").is_empty()
        {
            if counted {
                return Err(model::Error::Invalid("LogQL metric pipeline error").into());
            }
            if let Some(frame) = frame {
                frame.refuse();
            }
            return Ok(());
        }
        let group = metric_labels(
            &query.grouping,
            labels,
            &event.metadata,
            &parsed,
            scope.unwrapped,
        );
        if !query.op.counts() {
            let Some(sample) = sample else {
                return Ok(());
            };
            let group = self.group(&group)?;
            if let Some(frame) = &mut frame {
                frame.sample(group, event.timestamp_ns, sample);
            }
            return if counted {
                self.sample(group, event.timestamp_ns, sample)
            } else {
                Ok(())
            };
        }
        let group = self.group(&group)?;
        let bytes = event.line.len() as i64;
        if let Some(frame) = &mut frame {
            frame.count(group, event.timestamp_ns, bytes);
        }
        if counted {
            self.add(group, steps, 1, if scope.bytes { bytes } else { 1 })?;
        }
        Ok(())
    }

    /// Counts a frame by its header alone, when every event in it lands in
    /// the same steps and its group is the stream's; false when it cannot.
    fn whole(
        &mut self,
        scope: &Scope<'_>,
        labels: &Labels,
        (first, last): (u64, u64),
        count: usize,
    ) -> Result<bool, Error> {
        let steps = scope.steps(first);
        if !scope.whole_frames || steps != scope.steps(last) {
            return Ok(false);
        }
        if steps.0 >= steps.1 {
            return Ok(true);
        }
        let group = match self.streams.get(labels) {
            Some(group) => *group,
            None => {
                let group = match stream_group(&scope.query.grouping, labels) {
                    Some(group) => Some(self.group(&group)?),
                    None => None,
                };
                self.streams.insert(labels.clone(), group);
                group
            }
        };
        let Some(group) = group else {
            return Ok(false);
        };
        self.add(group, steps, count as i64, count as i64)?;
        Ok(true)
    }

    /// Adds up what a frame was found to hold; false when some slot's events
    /// may land in different steps.
    fn kept(
        &mut self,
        scope: &Scope<'_>,
        kept: &BlockTally,
        frame: &FrameTally,
        span: (u64, u64),
        (from, until): (u64, u64),
    ) -> Result<bool, Error> {
        if !scope.query.op.counts() {
            for &(group, time, value) in &frame.samples {
                let steps = scope.steps(time.max(from));
                if (from..until).contains(&time) && steps.0 < steps.1 {
                    let group = self.group(&kept.groups[group as usize])?;
                    self.sample(group, time, value)?;
                }
            }
            return Ok(true);
        }
        // All events in the same steps: so are those of every slot.
        let whole = scope.steps(span.0);
        let whole = (whole == scope.steps(span.1)).then_some(whole);
        let steps = |cell: &tallies::Cell| {
            whole.or_else(|| {
                let (first, last) = tallies::slot_span(cell.slot, span);
                let steps = scope.steps(first);
                (steps == scope.steps(last)).then_some(steps)
            })
        };
        if !frame.cells.iter().all(|cell| steps(cell).is_some()) {
            return Ok(false);
        }
        for cell in &frame.cells {
            let Some(steps) = steps(cell).filter(|steps| steps.0 < steps.1) else {
                continue;
            };
            let group = self.group(&kept.groups[cell.group as usize])?;
            let value = if scope.bytes { cell.bytes } else { cell.count };
            self.add(group, steps, cell.count, value)?;
        }
        Ok(true)
    }

    /// One answer of what the threads counted, held to the limit one of them
    /// has.
    fn merge(counts: Vec<Self>) -> Result<(Groups, Values), Error> {
        let mut work_bytes = MAX_METRIC_WORK_BYTES;
        let (mut groups, mut values) = (Groups::new(), Values::new());
        for mut count in counts {
            count.flush()?;
            for ((labels, changes), samples) in
                count.names.into_iter().zip(count.changes).zip(count.values)
            {
                if !groups.contains_key(&labels) && !values.contains_key(&labels) {
                    metric_budget(&mut work_bytes, 256 + labels_bytes(&labels))?;
                }
                if !samples.is_empty() {
                    metric_budget(&mut work_bytes, 16 * samples.len())?;
                    values.entry(labels.clone()).or_default().extend(samples);
                }
                if !changes.is_empty() {
                    let into = groups.entry(labels).or_default();
                    for (at, change) in changes {
                        metric_delta(into, at, change.count, change.value, &mut work_bytes)?;
                    }
                }
            }
        }
        Ok((groups, values))
    }
}

/// See `Snapshot::metric_parts`.
pub(crate) struct MetricParts {
    pub(crate) counts: Vec<MetricSeries>,
    pub(crate) values: Vec<(Labels, Vec<(u64, f64)>)>,
}

/// The value operations' series from their groups' samples (any order).
pub(crate) fn finish_values(
    query: &MetricQuery,
    start: u64,
    end: u64,
    step: u64,
    values: Vec<(Labels, Vec<(u64, f64)>)>,
) -> Result<Vec<MetricSeries>, Error> {
    if start > end || step < 1_000_000 {
        return Err(model::Error::Invalid("metric query time bounds").into());
    }
    let points = (end - start) / step + 1;
    let mut response_bytes = MAX_METRIC_RESPONSE_BYTES;
    let mut output = Vec::with_capacity(values.len());
    for (labels, mut samples) in values {
        metric_budget(&mut response_bytes, 96 + labels_bytes(&labels))?;
        // By value too: threads and ingesters hand them over in any order,
        // and a sum of floats depends on it.
        samples.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let mut points_out = Vec::new();
        for index in 0..points {
            let at = start + index * step;
            // Samples in (at - window, at], as count_over_time counts them.
            let low = samples.partition_point(|(time, _)| *time + query.window_ns <= at);
            let high = samples.partition_point(|(time, _)| *time <= at);
            if low >= high {
                continue;
            }
            metric_budget(&mut response_bytes, 64)?;
            let window: Vec<f64> = samples[low..high].iter().map(|(_, v)| *v).collect();
            points_out.push((at / 1_000_000, range_value(query.op, window)));
        }
        if !points_out.is_empty() {
            output.push(MetricSeries {
                labels,
                samples: points_out,
            });
        }
    }
    Ok(output)
}

/// One window's value for an unwrapped range aggregation.
fn range_value(op: RangeOp, mut window: Vec<f64>) -> f64 {
    let count = window.len() as f64;
    match op {
        RangeOp::Sum => window.iter().sum(),
        RangeOp::Average => window.iter().sum::<f64>() / count,
        RangeOp::Min => window.iter().copied().fold(f64::INFINITY, f64::min),
        RangeOp::Max => window.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        RangeOp::Quantile(q) => {
            // Prometheus' quantile: linear interpolation between ranks.
            if q.is_nan() {
                return f64::NAN;
            }
            if q < 0.0 {
                return f64::NEG_INFINITY;
            }
            if q > 1.0 {
                return f64::INFINITY;
            }
            window.sort_unstable_by(f64::total_cmp);
            let rank = q * (count - 1.0);
            let lower = rank.floor() as usize;
            let upper = (lower + 1).min(window.len() - 1);
            let weight = rank - rank.floor();
            window[lower] * (1.0 - weight) + window[upper] * weight
        }
        _ => unreachable!("count-like operations are summed per step"),
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct MetricSeries {
    pub(crate) labels: Labels,
    pub(crate) samples: Vec<(u64, f64)>,
}

#[derive(Default)]
struct MetricDelta {
    count: i64,
    value: i64,
}

/// A stream's group when its labels alone decide it: no grouping, or
/// `by` names all among the stream labels (structured metadata of the same
/// name is then renamed `_extracted` and left out). None when an event's
/// metadata could change it.
fn stream_group(grouping: &MetricGrouping, labels: &[Label]) -> Option<Labels> {
    match grouping {
        MetricGrouping::All => Some(Labels::from(Vec::new())),
        MetricGrouping::By(names)
            if names.iter().all(|name| {
                !name.ends_with("_extracted") && model::find_label(labels, name).is_some()
            }) =>
        {
            Some(
                labels
                    .iter()
                    .filter(|label| names.contains(&label.name))
                    .cloned()
                    .collect::<Vec<_>>()
                    .into(),
            )
        }
        _ => None,
    }
}

fn metric_delta(
    changes: &mut BTreeMap<u64, MetricDelta>,
    point: u64,
    count: i64,
    value: i64,
    budget: &mut usize,
) -> Result<(), Error> {
    use std::collections::btree_map::Entry;

    let change = match changes.entry(point) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            metric_budget(budget, 64)?;
            entry.insert(MetricDelta::default())
        }
    };
    change.count += count;
    change.value += value;
    Ok(())
}

fn metric_budget(remaining: &mut usize, bytes: usize) -> Result<(), Error> {
    *remaining = remaining
        .checked_sub(bytes)
        .ok_or(Error::Limit("metric query state or response bytes"))?;
    Ok(())
}

fn metric_labels<'a>(
    grouping: &MetricGrouping,
    labels: &'a [Label],
    metadata: &[Label],
    parsed: &[Label],
    unwrapped: Option<&str>,
) -> std::borrow::Cow<'a, [Label]> {
    use std::borrow::Cow;

    if matches!(grouping, MetricGrouping::All) {
        return Cow::Borrowed(&[]);
    }
    if matches!(grouping, MetricGrouping::Stream)
        && metadata.is_empty()
        && parsed.is_empty()
        && unwrapped.is_none_or(|name| model::find_label(labels, name).is_none())
    {
        return Cow::Borrowed(labels);
    }
    let mut grouped = BTreeMap::new();
    for label in labels {
        if grouping.keeps(&label.name) && !model::was_dropped(parsed, &label.name) {
            grouped.insert(label.name.clone(), label.value.clone());
        }
    }
    for label in metadata {
        if model::was_dropped(parsed, &label.name) {
            continue;
        }
        let name = if model::find_label(labels, &label.name).is_some() {
            format!("{}_extracted", label.name)
        } else {
            label.name.clone()
        };
        if grouping.keeps(&name) {
            grouped.insert(name, label.value.clone());
        }
    }
    for label in model::parsed_only(parsed) {
        if grouping.keeps(&label.name) {
            grouped.insert(label.name.clone(), label.value.clone());
        }
    }
    // Loki drops the unwrapped label from the sample's labels.
    if let Some(name) = unwrapped {
        grouped.remove(name);
    }
    Cow::Owned(
        grouped
            .into_iter()
            .map(|(name, value)| Label { name, value })
            .collect(),
    )
}

#[cfg(test)]
mod metric_tests {
    use super::*;

    #[test]
    fn overlapping_windows_reuse_each_event_and_keep_zero_byte_samples() {
        let directory = tempfile::tempdir().unwrap();
        let limits = Limits {
            max_visited_events: 2,
            ..Limits::default()
        };
        let mut engine =
            Engine::open(&directory.path().join("data"), &["alpha".into()], limits).unwrap();
        let second = 1_000_000_000;
        let labels = vec![Label {
            name: "app".into(),
            value: "test".into(),
        }];
        engine
            .ingest(
                "alpha",
                vec![Stream {
                    labels: labels.clone(),
                    events: vec![
                        Event {
                            timestamp_ns: second,
                            line: String::new(),
                            metadata: vec![],
                        },
                        Event {
                            timestamp_ns: 3 * second,
                            line: "é".into(),
                            metadata: vec![],
                        },
                    ],
                }],
            )
            .unwrap();
        let crate::query::MetricExpr::Range(query) =
            crate::query::MetricExpr::parse(r#"bytes_over_time({app="test"}[2s])"#).unwrap()
        else {
            panic!("a range aggregation")
        };
        let result = engine
            .metric("alpha", &query, second, 5 * second, second)
            .unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(&*result[0].labels, labels);
        assert_eq!(
            result[0].samples,
            vec![(1000, 0.0), (2000, 0.0), (3000, 2.0), (4000, 2.0)]
        );
    }

    #[test]
    fn a_parsed_count_reads_more_than_64_mib_of_lines_within_the_visit_budget() {
        let directory = tempfile::tempdir().unwrap();
        let limits = Limits {
            max_tenant_bytes: 128 << 20,
            max_total_bytes: 256 << 20,
            max_wal_bytes: 256 << 20,
            ..Limits::default()
        };
        assert!(limits.max_parsed_bytes() > PARSER_QUERY_BYTES);
        let mut engine =
            Engine::open(&directory.path().join("data"), &["alpha".into()], limits).unwrap();
        let second = 1_000_000_000;
        let labels = vec![Label {
            name: "app".into(),
            value: "busy".into(),
        }];
        // 340 lines of 200 KiB: 68 MiB, past the old fixed parser budget.
        let line = format!("status=503 {}", "x".repeat(200 << 10));
        for batch in 0..17u64 {
            let events = (0..20u64)
                .map(|i| Event {
                    timestamp_ns: (batch * 20 + i + 1) * second,
                    line: line.clone(),
                    metadata: vec![],
                })
                .collect();
            engine
                .ingest(
                    "alpha",
                    vec![Stream {
                        labels: labels.clone(),
                        events,
                    }],
                )
                .unwrap();
        }
        let crate::query::MetricExpr::Range(query) = crate::query::MetricExpr::parse(
            r#"count_over_time({app="busy"} | regexp `status=(?P<status_class>[1-5])\d\d` [1h])"#,
        )
        .unwrap() else {
            panic!("a range aggregation")
        };
        let end = 400 * second;
        let result = engine.metric("alpha", &query, end, end, second).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].samples, vec![(400_000, 340.0)]);
    }
}

fn validate_range(start: u64, end: u64) -> Result<(), Error> {
    if start >= end || end > MAX_TIME_NS + 1 {
        return Err(model::Error::Invalid("query time bounds").into());
    }
    Ok(())
}

fn snapshot(
    tenant: &str,
    partition: u64,
    rows: &[(&[Label], &Event)],
    blocks: &mut Vec<SnapshotBlock>,
) -> Result<(), Error> {
    let mut streams: Vec<Stream> = Vec::new();
    for &(labels, event) in rows {
        if let Some(last) = streams.last_mut()
            && last.labels == labels
        {
            last.events.push(event.clone());
        } else {
            streams.push(Stream {
                labels: labels.to_vec(),
                events: vec![event.clone()],
            });
        }
    }
    let record = Record {
        version: 1,
        tenant: tenant.into(),
        streams,
        floor: None,
    };
    if record.encoded_len() > MAX_BATCH_BYTES {
        if rows.len() < 2 {
            return Err(Error::Limit("checkpoint row bytes"));
        }
        let (left, right) = rows.split_at(rows.len() / 2);
        snapshot(tenant, partition, left, blocks)?;
        return snapshot(tenant, partition, right, blocks);
    }
    if blocks.len() >= 16_384 {
        return Err(Error::Limit("checkpoint blocks"));
    }
    blocks.push(SnapshotBlock {
        partition: partition as i64,
        payload: record.encode_to_vec(),
    });
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub labels: Labels,
    pub event: Event,
    pub parsed: Vec<Label>,
}

/// An event that passed the query's filters, with the labels it parsed.
type Matched<'a> = (Cow<'a, Event>, Vec<Label>);

struct Cursor<'a> {
    labels: &'a Labels,
    replace_metadata: bool,
    events: Box<dyn Iterator<Item = Cow<'a, Event>> + 'a>,
    /// A sealed frame not decoded yet.
    pending: Option<(&'a Sealed, u32)>,
}

impl<'a> Cursor<'a> {
    /// Decodes the pending frame's events in `[start, end)`, in `direction`.
    fn decode(&mut self, start: u64, end: u64, direction: Direction) -> Result<(), Error> {
        let Some((block, id)) = self.pending.take() else {
            return Ok(());
        };
        let mut events = block.events(id)?;
        events.retain(|event| (start..end).contains(&event.timestamp_ns));
        if direction == Direction::Backward {
            // Equal times keep their stored order, reversed as the head does.
            events.reverse();
        }
        self.events = Box::new(events.into_iter().map(Cow::Owned));
        Ok(())
    }

    fn next(
        &mut self,
        query: &Query,
        remaining: &mut usize,
        parser_bytes: &mut usize,
    ) -> Result<Option<Matched<'a>>, Error> {
        for event in self.events.by_ref() {
            *remaining = remaining
                .checked_sub(1)
                .ok_or(Error::Limit("visited events"))?;
            if let Some((parsed, line)) = query
                .filter_event(self.labels, &event, parser_bytes, self.replace_metadata)
                .map_err(Error::Limit)?
            {
                let event = match line {
                    Some(line) => Cow::Owned(Event {
                        line,
                        ..event.into_owned()
                    }),
                    None => event,
                };
                return Ok(Some((event, parsed)));
            }
        }
        Ok(None)
    }
}

struct HeapItem<'a> {
    key: (u64, usize),
    index: usize,
    /// None for a sealed frame still to be decoded.
    event: Option<Cow<'a, Event>>,
    parsed: Vec<Label>,
}

impl<'a> HeapItem<'a> {
    fn new(
        index: usize,
        event: Option<Cow<'a, Event>>,
        parsed: Vec<Label>,
        direction: Direction,
    ) -> Self {
        let time = event.as_ref().map_or(0, |event| event.timestamp_ns);
        Self {
            key: Self::key(index, time, direction),
            index,
            event,
            parsed,
        }
    }

    fn placeholder(index: usize, time: u64, direction: Direction) -> Self {
        Self {
            key: Self::key(index, time, direction),
            index,
            event: None,
            parsed: Vec::new(),
        }
    }

    fn key(index: usize, time: u64, direction: Direction) -> (u64, usize) {
        match direction {
            Direction::Forward => (u64::MAX - time, usize::MAX - index),
            Direction::Backward => (time, index),
        }
    }
}
impl PartialEq for HeapItem<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}
impl Eq for HeapItem<'_> {}
impl PartialOrd for HeapItem<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for HeapItem<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key.cmp(&other.key)
    }
}

#[cfg(test)]
mod seal_tests {
    //! A sealing engine answers exactly as one that keeps everything in
    //! memory, before and after reopening, and after a crash between writing
    //! a block and checkpointing the journal.
    use super::*;
    use crate::query::MetricExpr;

    const SECOND: u64 = 1_000_000_000;

    #[test]
    fn metric_groups_leave_out_dropped_labels() {
        let labels = vec![label("app", "checkout"), label("environment", "prod")];
        let metadata = vec![label("level", "info"), label("span_id", "s")];
        let parsed = vec![
            label("\0environment", ""),
            label("\0span_id", ""),
            label("status", "500"),
        ];
        let grouped = metric_labels(&MetricGrouping::Stream, &labels, &metadata, &parsed, None);
        assert_eq!(
            grouped.as_ref(),
            [
                label("app", "checkout"),
                label("level", "info"),
                label("status", "500"),
            ]
        );
    }

    fn label(name: &str, value: &str) -> Label {
        Label {
            name: name.into(),
            value: value.into(),
        }
    }

    /// Three hours of three streams, with equal times, late events and
    /// lines for every parser.
    fn batches() -> Vec<Vec<Stream>> {
        let mut batches = Vec::new();
        let base = 10 * HOUR_NS;
        for minute in 0..180u64 {
            let at = base + minute * 60 * SECOND;
            let mut streams = Vec::new();
            for (app, env) in [("checkout", "prod"), ("api", "prod"), ("api", "stage")] {
                let mut events = Vec::new();
                for i in 0..3u64 {
                    let level = ["info", "error", "warn"][((minute + i) % 3) as usize];
                    let line = if app == "api" {
                        format!(
                            r#"{{"level":"{level}","latency":{},"path":"/v1/{i}"}}"#,
                            minute * 7 % 500 + i
                        )
                    } else {
                        format!(
                            "level={level} latency={} msg=\"order {minute}\"",
                            minute * 3 % 200 + i
                        )
                    };
                    // Two events share a time; one arrives four minutes late.
                    let time = if i == 2 && minute >= 4 {
                        at - 4 * 60 * SECOND + 17
                    } else {
                        at + i.min(1) * SECOND
                    };
                    events.push(Event {
                        timestamp_ns: time,
                        line,
                        metadata: vec![label("level", level)],
                    });
                }
                streams.push(Stream {
                    labels: vec![
                        label("app", app),
                        label("env", env),
                        label("namespace", "shop"),
                    ],
                    events,
                });
            }
            batches.push(streams);
        }
        batches
    }

    fn sealing() -> Limits {
        Limits {
            seal_bytes: 64 << 10,
            seal_age_secs: 600,
            seal_grace_secs: 120,
            ..Limits::default()
        }
    }

    #[test]
    fn a_head_near_its_event_limit_seals_instead_of_refusing() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            max_tenant_events: 100,
            max_total_events: 100,
            seal_bytes: Limits::default().max_total_bytes,
            ..sealing()
        };
        let mut engine = Engine::open(&dir.path().join("logs"), &["alpha".into()], limits).unwrap();
        // 1,620 events through a head that holds 100.
        for batch in batches() {
            engine.ingest("alpha", batch).unwrap();
        }
        assert!(engine.sealed_blocks().0 > 10);
        assert!(engine.state.accounting.events < 100);
    }

    #[test]
    fn old_events_among_live_ones_do_not_seal_the_head_at_every_push() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs");
        let limits = Limits {
            seal_bytes: Limits::default().max_total_bytes,
            ..sealing()
        };
        let push = |timestamp_ns: u64, app: &str| {
            vec![Stream {
                labels: vec![label("app", app)],
                events: vec![Event {
                    timestamp_ns,
                    line: "level=info".into(),
                    metadata: vec![],
                }],
            }]
        };
        let mut engine = Engine::open(&path, &["alpha".into()], limits.clone()).unwrap();
        // Ten minutes of live events, one in five seconds, with a backlog from ten
        // hours earlier between them.
        let live = 20 * HOUR_NS;
        for step in 0..120u64 {
            let at = step * 5 * SECOND;
            engine.ingest("alpha", push(live + at, "live")).unwrap();
            engine
                .ingest("alpha", push(live - 10 * HOUR_NS + at, "backlog"))
                .unwrap();
        }
        // Once per grace of 120 s, not once per old event.
        let blocks = engine.sealed_blocks().0;
        assert!((1..=6).contains(&blocks), "{blocks} blocks");
        let held = |engine: &Engine| {
            let sealed: usize = engine.sealed["alpha"]
                .iter()
                .flat_map(|block| {
                    let frames = block.matching(None, 0, u64::MAX);
                    frames.into_iter().map(|id| block.frame_count(id))
                })
                .sum();
            sealed + engine.state.accounting.events
        };
        assert_eq!(held(&engine), 240);
        drop(engine);
        let engine = Engine::open(&path, &["alpha".into()], limits).unwrap();
        assert_eq!(held(&engine), 240);
    }

    #[test]
    fn a_head_near_its_stream_limit_seals_instead_of_refusing() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            max_tenant_streams: 8,
            max_total_streams: 8,
            seal_bytes: Limits::default().max_total_bytes,
            ..sealing()
        };
        let mut engine = Engine::open(&dir.path().join("logs"), &["alpha".into()], limits).unwrap();
        // Every minute brings three streams no earlier minute had (a new pod).
        for (minute, mut batch) in batches().into_iter().enumerate() {
            for stream in &mut batch {
                stream.labels.push(label("pod", &format!("p{minute}")));
            }
            engine.ingest("alpha", batch).unwrap();
        }
        assert!(engine.sealed_blocks().0 > 10);
        assert!(engine.state.accounting.streams < 8);
    }

    #[test]
    fn a_head_near_its_byte_limit_seals_even_when_seal_bytes_equals_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits {
            max_tenant_bytes: 256 << 10,
            max_total_bytes: 256 << 10,
            seal_bytes: 256 << 10,
            // No age seal: only the byte limit can make room, as at the hub,
            // where the head fills in minutes and seals by age after fifteen.
            seal_age_secs: 86_400,
            seal_grace_secs: 60,
            ..Limits::default()
        };
        let mut engine = Engine::open(&dir.path().join("logs"), &["alpha".into()], limits).unwrap();
        for batch in batches() {
            engine.ingest("alpha", batch).unwrap();
        }
        assert!(engine.sealed_blocks().0 > 1);
        assert!(engine.state.accounting.bytes < 256 << 10);
    }

    #[test]
    fn a_head_replayed_at_its_byte_limit_seals_on_open_and_takes_pushes_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs");
        // seal_bytes 0: nothing seals, so the head fills to the byte limit.
        let full = Limits {
            max_tenant_bytes: 256 << 10,
            max_total_bytes: 256 << 10,
            seal_bytes: 0,
            ..Limits::default()
        };
        let mut engine = Engine::open(&path, &["alpha".into()], full.clone()).unwrap();
        let mut refused = false;
        for batch in batches() {
            if engine.ingest("alpha", batch).is_err() {
                refused = true;
                break;
            }
        }
        assert!(refused, "the head must reach its byte limit");
        drop(engine);
        // Reopened with sealing on and seal_bytes at the limit, as on the hub.
        let sealing = Limits {
            seal_bytes: 256 << 10,
            seal_age_secs: 86_400,
            seal_grace_secs: 60,
            ..full
        };
        let mut engine = Engine::open(&path, &["alpha".into()], sealing).unwrap();
        assert!(engine.sealed_blocks().0 > 0);
        for batch in batches().into_iter().rev().take(20) {
            engine.ingest("alpha", batch).unwrap();
        }
    }

    fn load(path: &Path, limits: Limits, manual_seals: bool) -> Engine {
        let mut engine = Engine::open(path, &["alpha".into()], limits).unwrap();
        for (index, batch) in batches().into_iter().enumerate() {
            engine.ingest("alpha", batch).unwrap();
            if manual_seals && index % 37 == 36 {
                let boundary = engine.state.newest - 90 * SECOND;
                engine.seal(boundary).unwrap();
            }
        }
        engine
    }

    type Answers = Vec<String>;

    fn answers(engine: &Engine) -> Answers {
        let base = 10 * HOUR_NS;
        let ranges = [
            (base - HOUR_NS, base + 4 * HOUR_NS),
            (base + 17 * 60 * SECOND, base + 95 * 60 * SECOND + 1),
            (base + 179 * 60 * SECOND, base + 180 * 60 * SECOND),
        ];
        let mut out = Vec::new();
        for source in [
            r#"{app="checkout"}"#,
            r#"{namespace="shop"} |= "error""#,
            r#"{app="api"} | json | level="error""#,
            r#"{app=~"api|checkout", env!="stage"} | logfmt | latency > 100"#,
            r#"{env="nowhere"}"#,
        ] {
            let query = Query::parse(source).unwrap();
            for &(start, end) in &ranges {
                for direction in [Direction::Forward, Direction::Backward] {
                    for limit in [1, 7, 5000] {
                        let rows = engine
                            .query("alpha", &query, start, end, direction, limit)
                            .unwrap();
                        out.push(format!(
                            "{source} {start} {end} {direction:?} {limit} {rows:?}"
                        ));
                    }
                }
                if query.is_selector() {
                    let series = engine.series("alpha", Some(&query), start, end).unwrap();
                    out.push(format!("series {source} {start} {end} {series:?}"));
                    // Projected while read, as projecting the streams does.
                    for selector in [Some(&query), None] {
                        let streams = engine.series("alpha", selector, start, end).unwrap();
                        let names: BTreeSet<String> = streams
                            .iter()
                            .flat_map(|labels| labels.iter().map(|l| l.name.clone()))
                            .collect();
                        let apps: BTreeSet<String> = streams
                            .iter()
                            .filter_map(|labels| model::find_label(labels, "app"))
                            .map(str::to_owned)
                            .collect();
                        let snapshot = engine
                            .snapshot("alpha", &[selector], (start, end), true)
                            .unwrap();
                        let named: BTreeSet<String> = snapshot
                            .discover("alpha", selector, start, end, &crate::api::Discovery::Names)
                            .unwrap()
                            .iter()
                            .map(|labels| labels[0].name.clone())
                            .collect();
                        let valued: BTreeSet<String> = snapshot
                            .discover(
                                "alpha",
                                selector,
                                start,
                                end,
                                &crate::api::Discovery::Values("app".into()),
                            )
                            .unwrap()
                            .iter()
                            .map(|labels| labels[0].value.clone())
                            .collect();
                        assert_eq!(
                            (&named, &valued),
                            (&names, &apps),
                            "{source} {start}..{end}"
                        );
                        out.push(format!("names {source} {start} {end} {named:?} {valued:?}"));
                    }
                }
            }
        }
        for source in [
            r#"count_over_time({namespace="shop"}[5m])"#,
            r#"sum by (app) (count_over_time({namespace="shop"}[5m]))"#,
            r#"sum by (app, env) (count_over_time({namespace="shop"}[1m]))"#,
            r#"sum(rate({namespace="shop"}[2m]))"#,
            r#"sum by (level) (count_over_time({namespace="shop"}[5m]))"#,
            r#"sum by (app, level) (rate({namespace="shop"}[1m]))"#,
            r#"sum by (nowhere) (count_over_time({namespace="shop"}[5m]))"#,
            r#"sum by (level) (rate({app="api"} | json [10m]))"#,
            r#"bytes_over_time({app="checkout"}[1m])"#,
            r#"avg_over_time({app="api"} | json | unwrap latency [15m])"#,
            r#"quantile_over_time(0.9, {app="checkout"} | logfmt | unwrap latency [30m])"#,
        ] {
            let MetricExpr::Range(query) = MetricExpr::parse(source).unwrap() else {
                panic!("a range aggregation");
            };
            for &(start, end) in &ranges[..2] {
                let mut series = engine
                    .metric("alpha", &query, start, end, 60 * SECOND)
                    .unwrap()
                    .into_iter()
                    .map(|series| format!("{:?} {:?}", series.labels, series.samples))
                    .collect::<Vec<_>>();
                series.sort();
                out.push(format!("{source} {start} {end} {series:?}"));
            }
        }
        out
    }

    fn assert_same(expected: &Answers, actual: &Answers) {
        assert_eq!(expected.len(), actual.len());
        for (expected, actual) in expected.iter().zip(actual) {
            assert_eq!(expected, actual);
        }
    }

    #[test]
    fn a_plain_count_of_sealed_frames_costs_one_visit_a_frame() {
        let directory = tempfile::tempdir().unwrap();
        let count = |engine: &Engine, source: &str| {
            let crate::query::MetricExpr::Range(query) =
                crate::query::MetricExpr::parse(source).unwrap()
            else {
                panic!("a range aggregation")
            };
            // Two hours that end before the head's recent minutes.
            let at = 10 * HOUR_NS + 150 * 60 * SECOND;
            // Every stream's count at the one step, in stream order.
            engine
                .metric("alpha", &query, at, at, SECOND)
                .map(|series| {
                    series
                        .into_iter()
                        .map(|series| series.samples)
                        .collect::<Vec<_>>()
                })
        };
        // Summed, as Artemis Insight asks: the group is the stream's alone.
        let plain = r#"sum(count_over_time({app=~".+"} [2h]))"#;
        let memory = load(&directory.path().join("memory"), Limits::default(), false);
        let expected = count(&memory, plain).unwrap();
        let events: f64 = expected.iter().flatten().map(|(_, n)| n).sum();
        assert!(events > 1000.0, "{expected:?}");
        // A visit budget of a quarter of the events the two hours hold.
        let limits = Limits {
            max_visited_events: events as usize / 4,
            ..sealing()
        };
        let sealed = load(&directory.path().join("sealed"), limits, true);
        assert!(sealed.sealed_blocks().0 >= 5);
        assert_eq!(count(&sealed, plain).unwrap(), expected);
        // A line filter reads every event, and the budget still holds it.
        assert!(matches!(
            count(&sealed, r#"sum(count_over_time({app=~".+"} |= "l" [2h]))"#),
            Err(Error::Limit("visited events"))
        ));
    }

    #[test]
    fn sealed_blocks_answer_as_memory_does() {
        let directory = tempfile::tempdir().unwrap();
        let memory = load(&directory.path().join("memory"), Limits::default(), false);
        let expected = answers(&memory);
        let path = directory.path().join("sealed");
        let sealed = load(&path, sealing(), true);
        let (blocks, _) = sealed.sealed_blocks();
        assert!(blocks >= 5, "only {blocks} blocks were sealed");
        // The head keeps only the recent minutes.
        assert!(sealed.state.accounting.events < memory.state.accounting.events / 4);
        assert_same(&expected, &answers(&sealed));
        drop(sealed);
        let reopened = Engine::open(&path, &["alpha".into()], sealing()).unwrap();
        assert_eq!(reopened.sealed_blocks().0, blocks);
        assert_same(&expected, &answers(&reopened));
    }

    #[test]
    fn volume_is_the_same_before_and_after_sealing() {
        let directory = tempfile::tempdir().unwrap();
        let mut engine = load(&directory.path().join("sealed"), Limits::default(), false);
        let (start, end) = (0, engine.state.newest + 1);
        let volume = |engine: &Engine, start: u64, end: u64| {
            engine
                .snapshot_as("alpha", &[None], (start, end), HeadCopy::Tally)
                .unwrap()
                .volume("alpha", None, start, end)
                .unwrap()
                .into_iter()
                .map(|(labels, volume)| (labels, volume.entries, volume.bytes))
                .collect::<Vec<_>>()
        };
        let steps = |engine: &Engine, start: u64, end: u64, step: u64| {
            engine
                .snapshot_as("alpha", &[None], (start, end), HeadCopy::All)
                .unwrap()
                .volume_steps("alpha", None, (start, end, step), &|labels| {
                    vec![labels.clone()]
                })
                .unwrap()
        };
        let middle = engine.state.newest - 600 * SECOND;
        let wide = (middle - 3 * 3600 * SECOND, end, 60 * SECOND);
        let narrow = (middle - 300 * SECOND, middle + 1, 7 * SECOND);
        let stepped = (
            steps(&engine, wide.0, wide.1, wide.2),
            steps(&engine, narrow.0, narrow.1, narrow.2),
        );
        assert!(stepped.0.values().any(|steps| steps.len() > 1));
        assert!(!stepped.1.is_empty());
        let before = (
            volume(&engine, start, end),
            volume(&engine, middle - 300 * SECOND, middle + 1),
        );
        assert!(!before.0.is_empty() && !before.1.is_empty());
        engine.seal(middle).unwrap();
        assert!(engine.sealed_blocks().0 > 0);
        // Whole frames, and a window that cuts frames (decoded in part).
        assert_eq!(volume(&engine, start, end), before.0);
        assert_eq!(volume(&engine, middle - 300 * SECOND, middle + 1), before.1);
        assert_eq!(steps(&engine, wide.0, wide.1, wide.2), stepped.0);
        assert_eq!(steps(&engine, narrow.0, narrow.1, narrow.2), stepped.1);
    }

    #[test]
    fn a_crash_between_block_and_checkpoint_counts_nothing_twice() {
        let directory = tempfile::tempdir().unwrap();
        let memory = load(&directory.path().join("memory"), Limits::default(), false);
        let expected = answers(&memory);
        // Everything in the journal, nothing sealed yet.
        let path = directory.path().join("sealed");
        let mut engine = load(&path, Limits::default(), false);
        let crashed = directory.path().join("crashed");
        copy_dir(&path, &crashed);
        engine.seal(engine.state.newest - 600 * SECOND).unwrap();
        drop(engine);
        // The crashed copy has the block but not the checkpoint after it.
        copy_dir(&path.join("blocks"), &crashed.join("blocks"));
        let recovered = Engine::open(&crashed, &["alpha".into()], Limits::default()).unwrap();
        assert_eq!(recovered.sealed_blocks().0, 1);
        assert_same(&expected, &answers(&recovered));
    }

    #[test]
    fn retention_deletes_whole_blocks_and_filters_the_one_it_cuts() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sealed");
        let mut sealed = load(&path, sealing(), false);
        let mut memory = load(&directory.path().join("memory"), Limits::default(), false);
        let before = sealed.sealed_blocks().0;
        let floor = 10 * HOUR_NS + 70 * 60 * SECOND + 5;
        sealed.retain_from(floor).unwrap();
        memory.retain_from(floor).unwrap();
        assert!(sealed.sealed_blocks().0 < before);
        let files = std::fs::read_dir(sealed::directory(&path, "alpha"))
            .unwrap()
            .count();
        assert_eq!(files, sealed.sealed_blocks().0);
        assert_same(&answers(&memory), &answers(&sealed));
    }

    #[test]
    fn a_snapshot_reads_blocks_that_retention_deleted_after_it_was_taken() {
        let directory = tempfile::tempdir().unwrap();
        let mut sealed = load(&directory.path().join("sealed"), sealing(), false);
        let memory = load(&directory.path().join("memory"), Limits::default(), false);
        let query = Query::parse(r#"{namespace="shop"} |= "error""#).unwrap();
        let (start, end) = (10 * HOUR_NS, 13 * HOUR_NS);
        let snapshot = sealed
            .snapshot("alpha", &[Some(&query)], (start, end), false)
            .unwrap();
        let before = sealed.sealed_blocks().0;
        sealed.retain_from(12 * HOUR_NS).unwrap();
        assert!(sealed.sealed_blocks().0 < before);
        let read = |direction| {
            snapshot
                .query("alpha", &query, start, end, direction, 5000)
                .unwrap()
        };
        for direction in [Direction::Forward, Direction::Backward] {
            let expected = memory
                .query("alpha", &query, start, end, direction, 5000)
                .unwrap();
            assert_eq!(read(direction), expected);
        }
    }

    fn compact_all(engine: &mut Engine) -> usize {
        let mut merges = 0;
        while let Some(job) = engine.compaction() {
            let path = job.run().unwrap();
            engine.finish_compaction(job, &path).unwrap();
            merges += 1;
        }
        merges
    }

    #[test]
    fn merged_blocks_answer_as_memory_does_and_survive_reopening() {
        let directory = tempfile::tempdir().unwrap();
        let memory = load(&directory.path().join("memory"), Limits::default(), false);
        let expected = answers(&memory);
        let path = directory.path().join("sealed");
        let mut sealed = load(&path, sealing(), true);
        let before = sealed.sealed_blocks().0;
        assert!(compact_all(&mut sealed) > 0);
        let after = sealed.sealed_blocks().0;
        assert!(after < before, "{before} blocks became {after}");
        assert_eq!(
            std::fs::read_dir(sealed::directory(&path, "alpha"))
                .unwrap()
                .count(),
            after
        );
        assert_same(&expected, &answers(&sealed));
        drop(sealed);
        let reopened = Engine::open(&path, &["alpha".into()], sealing()).unwrap();
        assert_eq!(reopened.sealed_blocks().0, after);
        assert_same(&expected, &answers(&reopened));
    }

    /// Every kind of range aggregation, over windows that fall on the kept
    /// counts' slots, between them, apart from each other, and off a frame's
    /// ends.
    fn counted(engine: &Engine) -> Answers {
        let base = 10 * HOUR_NS;
        let minute = 60 * SECOND;
        let mut out = Vec::new();
        for selector in [
            r#"{namespace="shop"} |= "error" [W]"#,
            r#"{app=~"api|checkout", env!="stage"} | logfmt [W]"#,
            r#"{namespace="shop"} | regexp `(?P<word>error|warn|ok)` [W]"#,
            r#"{namespace="shop"} [W]"#,
        ] {
            for (window, start, end, step) in [
                ("5m", base, base + 3 * HOUR_NS, 5 * minute),
                ("1h", base, base + 3 * HOUR_NS, HOUR_NS),
                ("3h", base + 3 * HOUR_NS, base + 3 * HOUR_NS, minute),
                ("10m", base + 7, base + 3 * HOUR_NS, 20 * minute),
                ("7m", base + 11 * minute + 3, base + 2 * HOUR_NS, 3 * minute),
                ("30s", base, base + 2 * HOUR_NS, 10 * minute),
            ] {
                let selector = selector.replace('W', window);
                for source in [
                    format!("count_over_time({selector})"),
                    format!("sum by (app) (rate({selector}))"),
                    format!("sum(bytes_over_time({selector}))"),
                    format!("sum by (level, word) (count_over_time({selector}))"),
                ] {
                    let found = MetricExpr::parse(&source)
                        .map_err(|error| error.to_string())
                        .and_then(|query| {
                            engine
                                .metric("alpha", query.range(), start, end, step)
                                .map_err(|error| error.to_string())
                        });
                    out.push(format!("{source} {start} {end} {step} {found:?}"));
                }
            }
        }
        for op in ["sum_over_time", "max_over_time", "quantile_over_time"] {
            let q = if op == "quantile_over_time" {
                "0.9, "
            } else {
                ""
            };
            let source = format!(
                r#"{op}({q}{{app=~"api|checkout"}} | logfmt | unwrap latency | __error__="" [7m]) by (app)"#
            );
            let query = MetricExpr::parse(&source).unwrap();
            let found = engine.metric(
                "alpha",
                query.range(),
                base + 5,
                base + 3 * HOUR_NS,
                4 * minute,
            );
            out.push(format!("{source} {found:?}"));
        }
        out
    }

    #[test]
    fn kept_counts_answer_as_reading_every_line_does() {
        let directory = tempfile::tempdir().unwrap();
        let memory = load(&directory.path().join("memory"), Limits::default(), false);
        let expected = counted(&memory);
        assert!(
            expected
                .iter()
                .filter(|a| a.contains("samples: [("))
                .count()
                > 60
        );
        let path = directory.path().join("sealed");
        let mut sealed = load(&path, sealing(), true);
        assert!(compact_all(&mut sealed) > 0);
        let used = |engine: &Engine| {
            (
                engine.tallies.kept.load(Ordering::Relaxed),
                engine.tallies.read.load(Ordering::Relaxed),
            )
        };
        assert_same(&expected, &counted(&sealed));
        let first = used(&sealed);
        assert!(sealed.tallies.files() > 0);
        assert_same(&expected, &counted(&sealed));
        let second = used(&sealed);
        assert!(second.0 - first.0 > first.0, "{first:?} then {second:?}");
        assert!(
            second.1 - first.1 < first.1,
            "{first:?} then {second:?}: read again"
        );
        // And after a restart, from the files.
        drop(sealed);
        let reopened = Engine::open(&path, &["alpha".into()], sealing()).unwrap();
        assert!(reopened.tallies.files() > 0);
        assert_same(&expected, &counted(&reopened));
        assert_eq!(used(&reopened).1, second.1 - first.1);
        // Damaged ones are read past.
        for file in std::fs::read_dir(sealed::directory(&path, "alpha")).unwrap() {
            let file = file.unwrap().path();
            if file.extension().is_some_and(|extension| extension == "tly") {
                std::fs::write(&file, b"not a tally").unwrap();
            }
        }
        assert_same(&expected, &counted(&reopened));
    }

    fn engine_answer(engine: &Engine, query: &MetricExpr, at: u64) -> Vec<MetricSeries> {
        engine
            .metric("alpha", query.range(), at, at, SECOND)
            .unwrap()
    }

    #[test]
    fn a_merged_block_is_counted_for_the_queries_asked_and_forgotten_with_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sealed");
        let mut sealed = load(&path, sealing(), true);
        let source = r#"sum by (level) (count_over_time({namespace="shop"} | logfmt [3h]))"#;
        let query = MetricExpr::parse(source).unwrap();
        let at = 13 * HOUR_NS;
        let ask = |engine: &Engine| {
            engine
                .metric("alpha", query.range(), at, at, SECOND)
                .unwrap()
        };
        let expected = ask(&sealed);
        assert_eq!(sealed.tallies.known(), [source]);
        assert!(compact_all(&mut sealed) > 0);
        while let Some(merged) = sealed.due_counts() {
            merged.count_known();
        }
        assert!(sealed.tallies.files() > 0);
        // A new query is counted in every block already merged.
        let other = r#"sum by (app) (count_over_time({namespace="shop"} |= "error" [3h]))"#;
        let new = MetricExpr::parse(other).unwrap();
        let first = engine_answer(&sealed, &new, at);
        while let Some(merged) = sealed.due_counts() {
            merged.count_known();
        }
        let lines = sealed.tallies.read.load(Ordering::Relaxed);
        assert_eq!(engine_answer(&sealed, &new, at), first);
        let unmerged = sealed.tallies.read.load(Ordering::Relaxed) - lines;
        assert_eq!(engine_answer(&sealed, &new, at), first);
        assert_eq!(
            sealed.tallies.read.load(Ordering::Relaxed) - lines,
            2 * unmerged
        );
        let read = || sealed.tallies.read.load(Ordering::Relaxed);
        // Frames the range cuts are read: a count keeps slots, not times.
        let (from, until) = (at - 3 * HOUR_NS + 1, at + 1);
        let merged_frames = |engine: &Engine| {
            engine
                .sealed
                .values()
                .flatten()
                .filter(|block| block.level > 0)
                .map(|block| {
                    let mut frames = block.matching(Some(&query.range().stream), from, until);
                    frames.retain(|id| {
                        let span = block.frame_span(*id);
                        from <= span.0 && span.1 < until
                    });
                    frames.len() as u64
                })
                .sum::<u64>()
        };
        assert!(merged_frames(&sealed) > 0);
        let (before, kept) = (read(), sealed.tallies.kept.load(Ordering::Relaxed));
        assert_eq!(ask(&sealed), expected);
        assert_eq!(
            sealed.tallies.kept.load(Ordering::Relaxed) - kept,
            merged_frames(&sealed)
        );
        let unmerged = read() - before;
        assert_eq!(ask(&sealed), expected);
        assert_eq!(read() - before, 2 * unmerged);
        // Known again after a restart.
        drop(sealed);
        let mut reopened = Engine::open(&path, &["alpha".into()], sealing()).unwrap();
        assert_eq!(reopened.tallies.known().len(), 2);
        // Retention takes a block's counts with it.
        reopened.retain_from(20 * HOUR_NS).unwrap();
        assert_eq!(reopened.tallies.files(), 0);
        assert_eq!(
            std::fs::read_dir(sealed::directory(&path, "alpha"))
                .unwrap()
                .count(),
            reopened.sealed_blocks().0
        );
    }

    #[test]
    fn a_frame_far_behind_its_hour_does_not_hold_the_merge_back() {
        // An event 50 minutes late arrives in a seal near the hour's end: the
        // watermark stays at its time while every earlier frame is merged.
        let late = |batches: &mut Vec<Vec<Stream>>| {
            batches[52][0].events.push(Event {
                timestamp_ns: 10 * HOUR_NS + 2 * 60 * SECOND + 5,
                line: "level=info latency=1 msg=\"replayed\"".into(),
                metadata: vec![],
            });
        };
        let ingest = |path: &Path, limits: Limits, manual_seals: bool| {
            let mut engine = Engine::open(path, &["alpha".into()], limits).unwrap();
            let mut all = batches();
            late(&mut all);
            for (index, batch) in all.into_iter().enumerate() {
                engine.ingest("alpha", batch).unwrap();
                if manual_seals && index % 13 == 12 {
                    let boundary = engine.state.newest - 90 * SECOND;
                    engine.seal(boundary).unwrap();
                }
            }
            engine
        };
        let directory = tempfile::tempdir().unwrap();
        let memory = ingest(&directory.path().join("memory"), Limits::default(), false);
        let path = directory.path().join("sealed");
        let mut sealed = ingest(&path, sealing(), true);
        sealed::CAPPED_MERGES.with(|count| count.set(0));
        assert!(compact_all(&mut sealed) > 0);
        assert!(sealed::CAPPED_MERGES.with(|count| count.get()) > 0);
        assert_same(&answers(&memory), &answers(&sealed));
        drop(sealed);
        let reopened = Engine::open(&path, &["alpha".into()], sealing()).unwrap();
        assert_same(&answers(&memory), &answers(&reopened));
    }

    #[test]
    fn a_crash_after_writing_a_merge_drops_its_inputs_on_open() {
        let directory = tempfile::tempdir().unwrap();
        let memory = load(&directory.path().join("memory"), Limits::default(), false);
        let path = directory.path().join("sealed");
        let sealed = load(&path, sealing(), true);
        let before = sealed.sealed_blocks().0;
        let job = sealed.compaction().unwrap();
        let inputs = job.inputs.len();
        job.run().unwrap();
        drop(job);
        drop(sealed);
        // The merged file is in place, its inputs still on disk.
        let reopened = Engine::open(&path, &["alpha".into()], sealing()).unwrap();
        assert_eq!(reopened.sealed_blocks().0, before - inputs + 1);
        assert_same(&answers(&memory), &answers(&reopened));
    }

    #[test]
    fn an_online_snapshot_restores_what_was_stored_when_it_began() {
        let directory = tempfile::tempdir().unwrap();
        let ingest = |engine: &mut Engine, from: usize, to: usize, seal: bool| {
            for (index, batch) in batches().into_iter().enumerate().take(to).skip(from) {
                engine.ingest("alpha", batch).unwrap();
                if seal && index % 37 == 36 {
                    let boundary = engine.state.newest - 90 * SECOND;
                    engine.seal(boundary).unwrap();
                }
            }
        };
        let mut memory = Engine::open(
            &directory.path().join("memory"),
            &["alpha".into()],
            Limits::default(),
        )
        .unwrap();
        ingest(&mut memory, 0, 120, false);
        let expected = answers(&memory);

        let path = directory.path().join("sealed");
        let mut engine = Engine::open(&path, &["alpha".into()], sealing()).unwrap();
        ingest(&mut engine, 0, 120, true);
        assert!(engine.sealed_blocks().0 >= 3);
        let mut snapshot = artemis_storage::snapshot::Snapshot::begin(&path, "logs").unwrap();
        engine.backup_into(&mut snapshot).unwrap();
        // The store goes on before the snapshot is copied: more lines, more
        // seals, and retention deleting blocks the snapshot linked.
        ingest(&mut engine, 120, 180, true);
        engine.retain_from(10 * HOUR_NS + 70 * 60 * SECOND).unwrap();
        let manifest = snapshot.finish().unwrap();
        drop(engine);

        let restored = directory.path().join("restored");
        copy_dir(
            &path
                .join(artemis_storage::snapshot::DIRECTORY)
                .join(&manifest.name),
            &restored,
        );
        std::fs::remove_file(restored.join(artemis_storage::snapshot::MANIFEST)).unwrap();
        let reopened = Engine::open(&restored, &["alpha".into()], sealing()).unwrap();
        assert_same(&expected, &answers(&reopened));
    }

    fn copy_dir(from: &Path, to: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(to).unwrap();
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o700)).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir(&entry.path(), &target);
            } else if entry.file_name() != "LOCK" {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }
}
