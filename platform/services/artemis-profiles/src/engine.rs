//! The profile store: a bounded in-memory head behind a journal, sealed into
//! immutable block files (`sealed`) that are merged per hour and deleted by
//! retention. Design: docs/development/profiles-on-disk.md.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use artemis_storage::{Compression, Journal, Options, SnapshotBlock, Source, StorageError};
use bytes::Bytes;
use prost::Message;
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{
    pprof::{Profile, ValidatedProfile},
    sealed::{self, Coverage, Sealed},
    symbols::Samples,
};

/// A push's decoded body. Pyroscope's distributor has no smaller cap; a
/// profile alone may be 4 MiB decoded.
pub const MAX_BATCH_BYTES: usize = 16 << 20;
/// Profiles in one push (one per profiled target of a node, from Alloy or
/// artemis-sensor). The byte limit bounds a batch as well.
pub const MAX_BATCH_PROFILES: usize = 1024;
const HOUR_NS: i64 = 3_600_000_000_000;
// Head limits. Sealing keeps the head far below them (three quarters of a
// count, `seal_bytes`, or `seal_age_secs`); a push past them gets 429.
const MAX_TENANT_PROFILES: usize = 32_768;
const MAX_TOTAL_PROFILES: usize = 65_536;
const MAX_TENANT_BYTES: usize = 96 << 20;
const MAX_TOTAL_BYTES: usize = 128 << 20;
const MAX_WAL_BYTES: u64 = 64 << 20;
/// Seals of one hour merged before the hour settles.
const EAGER_MERGE: usize = 32;

// Pyroscope 1.18.1's label limits (`pkg/validation/limits.go`).
/// `validation.max-label-names-per-series`.
pub const MAX_LABEL_NAMES: usize = 30;
/// `validation.max-length-label-name`.
pub const MAX_LABEL_NAME_BYTES: usize = 1024;
/// `validation.max-length-label-value`.
pub const MAX_LABEL_VALUE_BYTES: usize = 2048;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid profile: {0}")]
    Invalid(&'static str),
    #[error("profile resource limit: {0}")]
    Limit(&'static str),
    #[error("unknown profile tenant")]
    Tenant,
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// When the head is sealed into a block.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Seal the whole head once it holds this many bytes.
    pub seal_bytes: usize,
    /// Seal once the head spans this long (profile time) ...
    pub seal_age_secs: u64,
    /// ... keeping the newest this-many seconds for late profiles.
    pub seal_grace_secs: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            seal_bytes: 32 << 20,
            seal_age_secs: 300,
            seal_grace_secs: 30,
        }
    }
}

impl Limits {
    pub fn validate(&self) -> Result<(), Error> {
        if !(1 << 20..=MAX_TOTAL_BYTES / 2).contains(&self.seal_bytes)
            || !(1..=3600).contains(&self.seal_age_secs)
            || self.seal_grace_secs >= self.seal_age_secs
        {
            return Err(Error::Invalid("profile seal limits"));
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Message, Serialize, serde::Deserialize)]
pub struct Label {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub value: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct ProfileData {
    #[prost(message, repeated, tag = "1")]
    pub labels: Vec<Label>,
    #[prost(bytes = "bytes", tag = "2")]
    pub pprof: Bytes,
}

#[derive(Clone, PartialEq, Message)]
struct Record {
    #[prost(uint32, tag = "1")]
    version: u32,
    #[prost(string, tag = "2")]
    tenant: String,
    #[prost(message, repeated, tag = "3")]
    profiles: Vec<ProfileData>,
    #[prost(int64, optional, tag = "4")]
    floor: Option<i64>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Message, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileType {
    #[prost(string, tag = "1")]
    #[serde(rename = "ID")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, tag = "4")]
    pub sample_type: String,
    #[prost(string, tag = "5")]
    pub sample_unit: String,
    #[prost(string, tag = "6")]
    pub period_type: String,
    #[prost(string, tag = "7")]
    pub period_unit: String,
}

/// A series: a label set and the profile types its profiles carry. Head and
/// blocks group profiles by it; discovery reads only these.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Message)]
pub struct SeriesKey {
    #[prost(message, repeated, tag = "1")]
    pub labels: Vec<Label>,
    #[prost(message, repeated, tag = "2")]
    pub types: Vec<ProfileType>,
}

impl SeriesKey {
    pub fn type_index(&self, id: &str) -> Option<usize> {
        self.types.iter().position(|kind| kind.id == id)
    }
}

/// One stored profile of a series.
#[derive(Clone, Debug)]
pub struct Entry {
    /// The profile time (8 bytes, big-endian) and the first 24 bytes of the
    /// SHA-256 of its labels and pprof: unique, and it locates its block.
    pub id: [u8; 32],
    pub time_nanos: i64,
    pub duration_nanos: i64,
    /// The sum of the sample values of each of the series' types.
    pub totals: Vec<i64>,
    /// The size of the decoded pprof as pushed.
    pub protobuf_bytes: usize,
    pub body: Body,
}

/// A head profile keeps its pprof; a sealed one its samples as stack IDs of
/// its frame's tables (`symbols`).
#[derive(Clone, Debug)]
pub enum Body {
    Raw(Bytes),
    Sealed { period: i64, samples: Samples },
}

impl Entry {
    /// The pprof of a head profile (the journal and checkpoints hold these).
    pub fn raw(&self) -> &Bytes {
        match &self.body {
            Body::Raw(pprof) => pprof,
            Body::Sealed { .. } => unreachable!("only head profiles are journaled"),
        }
    }

    /// The profile as pprof: as pushed from the head, rebuilt from a block.
    pub fn pprof(&self, key: &SeriesKey) -> Result<Bytes, Error> {
        match &self.body {
            Body::Raw(pprof) => Ok(pprof.clone()),
            Body::Sealed { period, samples } => Ok(crate::symbols::rebuild(
                key,
                self.time_nanos,
                self.duration_nanos,
                *period,
                samples,
            )?
            .into()),
        }
    }
}

pub fn id_time(id: &[u8; 32]) -> i64 {
    i64::from_be_bytes(id[..8].try_into().expect("8 bytes"))
}

pub fn id_hex(id: &[u8; 32]) -> String {
    id.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn parse_id(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.is_ascii() {
        return None;
    }
    let mut id = [0; 32];
    for (index, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(id)
}

#[derive(Serialize)]
pub struct Metadata<'a> {
    pub id: String,
    #[serde(serialize_with = "crate::wire::write_i64")]
    pub time_nanos: i64,
    #[serde(serialize_with = "crate::wire::write_i64")]
    pub duration_nanos: i64,
    pub labels: &'a [Label],
    pub types: &'a [ProfileType],
    pub protobuf_bytes: usize,
}

impl<'a> Metadata<'a> {
    pub fn of(key: &'a SeriesKey, entry: &Entry) -> Self {
        Self {
            id: id_hex(&entry.id),
            time_nanos: entry.time_nanos,
            duration_nanos: entry.duration_nanos,
            labels: &key.labels,
            types: &key.types,
            protobuf_bytes: entry.protobuf_bytes,
        }
    }
}

/// A profile accepted into the head.
pub struct HeadProfile {
    pub key: Arc<SeriesKey>,
    pub entry: Entry,
    bytes: usize,
}

/// A validated profile, before it is interned into the head.
pub struct StoredProfile {
    pub key: SeriesKey,
    pub entry: Entry,
    bytes: usize,
}

impl StoredProfile {
    fn new(row: ProfileData, floor: i64) -> Result<Self, Error> {
        let mut labels = normalize_labels(row.labels)?;
        // Pyroscope validates `__delta__` with the other labels, then its
        // head drops it.
        labels.retain(|label| label.name != "__delta__");
        let name = label_value(&labels, "__name__").expect("validated __name__");
        let (raw, profile) = Profile::parse(&row.pprof).map_err(Error::Invalid)?;
        if profile.time_nanos <= 0 || profile.time_nanos < floor {
            return Err(Error::Invalid(
                "timestamp missing or older than retention floor",
            ));
        }
        let (types, totals) = profile_types(name, &profile)?;
        let mut digest = Sha256::new();
        digest.update(b"artemis-pprof-v1");
        for label in &labels {
            digest.update(label.encode_length_delimited_to_vec());
        }
        digest.update([0]);
        digest.update(&raw);
        let digest: [u8; 32] = digest.finalize().into();
        let mut id = [0; 32];
        id[..8].copy_from_slice(&profile.time_nanos.to_be_bytes());
        id[8..].copy_from_slice(&digest[..24]);
        let key = SeriesKey { labels, types };
        let bytes = key.encoded_len() + raw.len() + 384 + 8 * totals.len();
        Ok(Self {
            key,
            entry: Entry {
                id,
                time_nanos: profile.time_nanos,
                duration_nanos: profile.duration_nanos,
                totals,
                protobuf_bytes: raw.len(),
                body: Body::Raw(raw.into()),
            },
            bytes,
        })
    }
}

/// Pyroscope 1.18.1's label rules, in its order
/// (`pkg/validation/validate.go` `ValidateLabels`, after
/// `pprofsplit.VisitSampleSeries` passed the labels through `LabelsBuilder`):
///
/// 1. a label with an empty value is removed, and with it every label of
///    that name (`LabelsBuilder.Reset` deletes the name);
/// 2. at least one label, at most `MAX_LABEL_NAMES`, sorted by name;
/// 3. non-empty `__name__` (UTF-8 metric names) and `service_name`;
/// 4. per label: name ≤ 1024 bytes, value ≤ 2048, name of `[A-Za-z0-9_.]`
///    not starting with a digit, `.` rewritten to `_`
///    (`SanitizeLegacyLabelName`). A rewritten name that meets an existing
///    one with the same value is dropped, with another value refused
///    (`handleSanitizedLabel`); a name sent twice is refused.
pub fn normalize_labels(mut labels: Vec<Label>) -> Result<Vec<Label>, Error> {
    let emptied: BTreeSet<String> = labels
        .iter()
        .filter(|label| label.value.is_empty())
        .map(|label| label.name.clone())
        .collect();
    if !emptied.is_empty() {
        labels.retain(|label| !emptied.contains(&label.name));
    }
    if labels.is_empty() {
        return Err(Error::Invalid("missing profile labels"));
    }
    labels.sort_by(|a, b| a.name.cmp(&b.name));
    if labels.len() > MAX_LABEL_NAMES {
        return Err(Error::Invalid("too many profile label names"));
    }
    if label_value(&labels, "__name__").is_none_or(str::is_empty) {
        return Err(Error::Invalid("missing or invalid __name__"));
    }
    if label_value(&labels, "service_name").is_none_or(str::is_empty) {
        return Err(Error::Invalid("missing service_name"));
    }
    let mut index = 0;
    let mut last = String::new();
    while index < labels.len() {
        let label = &labels[index];
        if label.name.len() > MAX_LABEL_NAME_BYTES {
            return Err(Error::Invalid("label name too long"));
        }
        if label.value.len() > MAX_LABEL_VALUE_BYTES {
            return Err(Error::Invalid("label value too long"));
        }
        let Some(sanitized) = sanitize_label_name(&label.name) else {
            return Err(Error::Invalid("invalid label name"));
        };
        if let Cow::Owned(name) = sanitized {
            let original = labels.remove(index);
            match labels.binary_search_by(|label| label.name.as_str().cmp(&name)) {
                Ok(found) if labels[found].value == original.value => {}
                Ok(_) => {
                    return Err(Error::Invalid("duplicate label names after sanitization"));
                }
                Err(at) => {
                    labels.insert(
                        at,
                        Label {
                            name,
                            value: original.value,
                        },
                    );
                    index = index.min(at);
                }
            }
            last = index
                .checked_sub(1)
                .map(|previous| labels[previous].name.clone())
                .unwrap_or_default();
            continue;
        }
        if last == label.name {
            return Err(Error::Invalid("duplicate label names"));
        }
        last.clone_from(&label.name);
        index += 1;
    }
    Ok(labels)
}

/// `SanitizeLegacyLabelName`: `None` for a name outside `[A-Za-z0-9_.]` or
/// starting with a digit; dots become underscores.
pub fn sanitize_label_name(name: &str) -> Option<Cow<'_, str>> {
    if name.is_empty() {
        return None;
    }
    let mut dots = false;
    for (index, char) in name.char_indices() {
        if !(char.is_ascii_alphabetic() || char == '_' || (char.is_ascii_digit() && index != 0)) {
            if char == '.' {
                dots = true;
            } else {
                return None;
            }
        }
    }
    Some(if dots {
        Cow::Owned(name.replace('.', "_"))
    } else {
        Cow::Borrowed(name)
    })
}

/// A legacy (sanitized) label name, as matchers and grouping use.
pub fn label_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= MAX_LABEL_NAME_BYTES
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub fn label_value<'a>(labels: &'a [Label], name: &str) -> Option<&'a str> {
    let index = labels
        .binary_search_by(|label| label.name.as_str().cmp(name))
        .ok()?;
    Some(&labels[index].value)
}

/// The profile's known types and, for each, the sum of its sample values
/// (clamped to `i64`; SelectSeries reads these instead of the pprof).
fn profile_types(
    name: &str,
    profile: &ValidatedProfile,
) -> Result<(Vec<ProfileType>, Vec<i64>), Error> {
    let period = profile
        .period_type
        .as_ref()
        .map(|kind| profile.value_type(kind))
        .transpose()
        .map_err(Error::Invalid)?
        .unwrap_or_default();
    if ![period.0, period.1]
        .iter()
        .all(|field| field.is_empty() || label_name(field))
    {
        return Err(Error::Invalid("unsupported period type or unit"));
    }
    let mut types = Vec::new();
    let mut totals = Vec::new();
    for (index, value) in profile.sample_type.iter().enumerate() {
        let (sample, unit) = profile.value_type(value).map_err(Error::Invalid)?;
        if matches!(
            (sample, unit),
            // `delay`/`contentions`: Go block and mutex profiles; `wall`
            // and `offcpu`: the wall-clock and off-CPU profilers the hub's
            // SDKs send.
            (
                "cpu" | "off_cpu" | "offcpu" | "wall" | "delay",
                "nanoseconds"
            ) | (
                "samples"
                    | "alloc_objects"
                    | "inuse_objects"
                    | "goroutine"
                    | "threadcreate"
                    | "contentions",
                "count"
            ) | ("alloc_space" | "inuse_space", "bytes")
        ) {
            types.push(ProfileType {
                id: format!("{name}:{sample}:{unit}:{}:{}", period.0, period.1),
                name: name.into(),
                sample_type: sample.into(),
                sample_unit: unit.into(),
                period_type: period.0.into(),
                period_unit: period.1.into(),
            });
            let total: i128 = profile
                .sample
                .iter()
                .map(|sample| i128::from(sample.value[index]))
                .sum();
            totals.push(total.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64);
        }
    }
    if types.is_empty() {
        return Err(Error::Invalid(
            "expected CPU, off-CPU, wall, memory, goroutine, thread creation, block or mutex sample types",
        ));
    }
    Ok((types, totals))
}

#[derive(Default)]
struct Tenant {
    by_time: BTreeMap<(i64, [u8; 32]), Arc<HeadProfile>>,
    /// The head's series, shared by its profiles.
    keys: BTreeSet<Arc<SeriesKey>>,
    bytes: usize,
}

struct State {
    floor: i64,
    /// The newest profile time ever accepted.
    newest: i64,
    tenants: BTreeMap<String, Tenant>,
    total_profiles: usize,
    total_bytes: usize,
}

impl State {
    /// Validates `rows`, drops duplicates (in the batch and of the head) and,
    /// unless `replay`, checks the head limits.
    fn prepare(
        &self,
        tenant: &str,
        rows: Vec<ProfileData>,
        latest: i64,
        replay: bool,
    ) -> Result<Vec<StoredProfile>, Error> {
        if rows.len() > MAX_BATCH_PROFILES {
            return Err(Error::Limit("profiles per batch"));
        }
        let state = self.tenants.get(tenant).ok_or(Error::Tenant)?;
        let mut accepted = BTreeMap::new();
        for row in rows {
            let profile = StoredProfile::new(row, self.floor)?;
            if profile.entry.time_nanos > latest {
                return Err(Error::Invalid("profile timestamp exceeds future skew"));
            }
            let key = (profile.entry.time_nanos, profile.entry.id);
            if !state.by_time.contains_key(&key) {
                accepted.entry(key).or_insert(profile);
            }
        }
        let bytes = accepted
            .values()
            .map(|profile| profile.bytes)
            .sum::<usize>();
        if !replay
            && (state.by_time.len() + accepted.len() > MAX_TENANT_PROFILES
                || self.total_profiles + accepted.len() > MAX_TOTAL_PROFILES
                || state.bytes + bytes > MAX_TENANT_BYTES
                || self.total_bytes + bytes > MAX_TOTAL_BYTES)
        {
            return Err(Error::Limit("profile head full: sealing is behind"));
        }
        Ok(accepted.into_values().collect())
    }

    fn apply(&mut self, tenant: &str, profiles: Vec<StoredProfile>) {
        let target = self.tenants.get_mut(tenant).expect("validated tenant");
        for profile in profiles {
            let key = sealed::intern(&mut target.keys, profile.key);
            let time = profile.entry.time_nanos;
            self.newest = self.newest.max(time);
            self.total_profiles += 1;
            self.total_bytes += profile.bytes;
            target.bytes += profile.bytes;
            target.by_time.insert(
                (time, profile.entry.id),
                Arc::new(HeadProfile {
                    key,
                    entry: profile.entry,
                    bytes: profile.bytes,
                }),
            );
        }
    }

    /// Drops head profiles before `cut`.
    fn drop_before(&mut self, cut: i64) {
        for tenant in self.tenants.values_mut() {
            let kept = tenant.by_time.split_off(&(cut, [0; 32]));
            for (_, profile) in std::mem::replace(&mut tenant.by_time, kept) {
                tenant.bytes -= profile.bytes;
                self.total_profiles -= 1;
                self.total_bytes -= profile.bytes;
            }
            tenant.keys.retain(|key| Arc::strong_count(key) > 1);
        }
    }

    fn oldest(&self) -> Option<i64> {
        self.tenants
            .values()
            .filter_map(|tenant| tenant.by_time.keys().next().map(|(time, _)| *time))
            .min()
    }
}

pub struct Engine {
    journal: Journal,
    state: State,
    limits: Limits,
    root: PathBuf,
    /// Sealed blocks per tenant, oldest seal first.
    sealed: BTreeMap<String, Vec<Arc<Sealed>>>,
    /// The blocks' series, each held once.
    interned: BTreeSet<Arc<SeriesKey>>,
    /// The floor of the last checkpoint.
    saved_floor: i64,
}

/// Head and block sizes, for `/metrics`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Footprint {
    pub head_profiles: usize,
    pub head_bytes: usize,
    pub blocks: usize,
    pub block_heap_bytes: usize,
}

impl Engine {
    /// Adds this store's files to an online snapshot: the journal, and the
    /// sealed blocks linked as they are. Call it with the engine locked, so
    /// no seal or merge swaps blocks and journal meanwhile.
    pub fn backup_into(
        &self,
        snapshot: &mut artemis_storage::snapshot::Snapshot,
    ) -> Result<(), StorageError> {
        self.journal.snapshot(snapshot, "")?;
        for block in self.sealed.values().flatten() {
            let path = block.path();
            let relative = path.strip_prefix(&self.root).map_err(|_| {
                StorageError::Corrupt("a sealed block is outside the data directory")
            })?;
            snapshot.link(path, &relative.to_string_lossy())?;
        }
        Ok(())
    }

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
            return Err(Error::Invalid("tenant configuration"));
        }
        let mut interned = BTreeSet::new();
        let mut sealed: BTreeMap<String, Vec<Arc<Sealed>>> = BTreeMap::new();
        let mut coverage: Vec<Coverage> = Vec::new();
        for tenant in tenants {
            let blocks = sealed::open_all(path, tenant, &mut interned)?;
            coverage.extend(
                blocks
                    .iter()
                    .flat_map(|block| block.coverage().iter().copied()),
            );
            sealed.insert(tenant.clone(), blocks.into_iter().map(Arc::new).collect());
        }
        let mut state = State {
            floor: 0,
            newest: 0,
            tenants: tenants
                .iter()
                .cloned()
                .map(|name| (name, Tenant::default()))
                .collect(),
            total_profiles: 0,
            total_bytes: 0,
        };
        let mut control_seen = false;
        let journal = Journal::open(
            path.into(),
            "profiles",
            Options {
                max_record_bytes: MAX_BATCH_BYTES,
                max_wal_bytes: MAX_WAL_BYTES,
                max_segment_bytes: MAX_BATCH_BYTES,
                // Checkpoint segments pack up to MAX_BATCH_PROFILES each.
                max_segments: 16_384,
                compression: Compression::Zstd,
            },
            |replay| {
                let record = Record::decode(replay.payload)
                    .map_err(|_| StorageError::Corrupt("profile record protobuf"))?;
                if record.version != 1 {
                    return Err(StorageError::Corrupt("profile record version"));
                }
                if let Some(floor) = record.floor {
                    if control_seen
                        || floor < 0
                        || !record.profiles.is_empty()
                        || !record.tenant.is_empty()
                        || !matches!(replay.source, Source::Snapshot { partition: 0, .. })
                    {
                        return Err(StorageError::Corrupt("profile retention floor"));
                    }
                    state.floor = floor;
                    control_seen = true;
                    return Ok(());
                }
                let count = record.profiles.len();
                let mut profiles = state
                    .prepare(&record.tenant, record.profiles, i64::MAX, true)
                    .map_err(|_| StorageError::Corrupt("invalid retained profiles"))?;
                if count == 0
                    || count != profiles.len()
                    || matches!(replay.source, Source::Snapshot { partition, .. } if !control_seen
                    || profiles.iter().any(|row| row.entry.time_nanos / HOUR_NS != partition))
                {
                    return Err(StorageError::Corrupt(
                        "profile record identity or partition",
                    ));
                }
                // A crash after a seal wrote its block and before the
                // journal checkpoint: those profiles are in the block.
                let sequence = match replay.source {
                    Source::Snapshot {
                        through_sequence, ..
                    } => through_sequence,
                    Source::Wal { sequence } => sequence,
                };
                profiles.retain(|row| !sealed::covered(&coverage, sequence, row.entry.time_nanos));
                state.apply(&record.tenant, profiles);
                Ok(())
            },
        )?;
        // The newest sealed profile counts for merging and sealing too.
        state.newest = state.newest.max(
            sealed
                .values()
                .flatten()
                .map(|block| block.max_time)
                .max()
                .unwrap_or(0),
        );
        let saved_floor = state.floor;
        let mut engine = Self {
            journal,
            state,
            limits,
            root: path.into(),
            saved_floor,
            sealed,
            interned,
        };
        engine.maybe_seal()?;
        Ok(engine)
    }

    pub fn ingest(
        &mut self,
        tenant: &str,
        rows: Vec<ProfileData>,
        latest: i64,
    ) -> Result<usize, Error> {
        if self.journal.is_poisoned() {
            return Err(StorageError::Poisoned.into());
        }
        let accepted = self.state.prepare(tenant, rows, latest, false)?;
        let count = accepted.len();
        if count == 0 {
            return Ok(0);
        }
        let record = Record {
            version: 1,
            tenant: tenant.into(),
            profiles: accepted
                .iter()
                .map(|profile| ProfileData {
                    labels: profile.key.labels.clone(),
                    pprof: profile.entry.raw().clone(),
                })
                .collect(),
            floor: None,
        };
        if record.encoded_len() > MAX_BATCH_BYTES {
            return Err(Error::Limit("decoded batch bytes"));
        }
        let payload = record.encode_to_vec();
        if self.journal.needs_checkpoint(payload.len()) {
            self.checkpoint(self.state.floor)?;
        }
        self.journal.append(&payload)?;
        self.state.apply(tenant, accepted);
        self.maybe_seal()?;
        Ok(count)
    }

    /// Ingests several requests with one journal sync (group commit): each
    /// is prepared on its own and answered on its own, the accepted ones are
    /// written as consecutive journal frames and synced once. On Longhorn a
    /// sync costs tens of milliseconds, so one sync per push capped the hub
    /// at a few dozen pushes a second.
    pub fn ingest_many(
        &mut self,
        requests: Vec<(String, Vec<ProfileData>)>,
        latest: i64,
    ) -> Vec<Result<usize, Error>> {
        if self.journal.is_poisoned() {
            return requests
                .iter()
                .map(|_| Err(StorageError::Poisoned.into()))
                .collect();
        }
        let mut results: Vec<Result<usize, Error>> = Vec::with_capacity(requests.len());
        let mut ready: Vec<(usize, String, Vec<StoredProfile>, Vec<u8>)> = Vec::new();
        let mut taken: BTreeSet<(String, (i64, [u8; 32]))> = BTreeSet::new();
        for (tenant, rows) in requests {
            let index = results.len();
            let prepared = self
                .state
                .prepare(&tenant, rows, latest, false)
                .and_then(|accepted| {
                    let accepted: Vec<StoredProfile> = accepted
                        .into_iter()
                        .filter(|profile| {
                            taken.insert((
                                tenant.clone(),
                                (profile.entry.time_nanos, profile.entry.id),
                            ))
                        })
                        .collect();
                    let record = Record {
                        version: 1,
                        tenant: tenant.clone(),
                        profiles: accepted
                            .iter()
                            .map(|profile| ProfileData {
                                labels: profile.key.labels.clone(),
                                pprof: profile.entry.raw().clone(),
                            })
                            .collect(),
                        floor: None,
                    };
                    if record.encoded_len() > MAX_BATCH_BYTES {
                        return Err(Error::Limit("decoded batch bytes"));
                    }
                    Ok((accepted, record.encode_to_vec()))
                });
            match prepared {
                Ok((accepted, _)) if accepted.is_empty() => results.push(Ok(0)),
                Ok((accepted, payload)) => {
                    results.push(Ok(accepted.len()));
                    ready.push((index, tenant, accepted, payload));
                }
                Err(error) => results.push(Err(error)),
            }
        }
        if ready.is_empty() {
            return results;
        }
        let payloads: Vec<&[u8]> = ready
            .iter()
            .map(|(.., payload)| payload.as_slice())
            .collect();
        let written = (|| -> Result<(), Error> {
            if self.journal.needs_checkpoint_batch(&payloads) {
                self.checkpoint(self.state.floor)?;
            }
            self.journal.append_batch(&payloads)?;
            Ok(())
        })();
        if let Err(error) = written {
            let message = error.to_string();
            for (index, ..) in &ready {
                results[*index] =
                    Err(StorageError::Io(std::io::Error::other(message.clone())).into());
            }
            return results;
        }
        for (_, tenant, accepted, _) in ready {
            self.state.apply(&tenant, accepted);
        }
        if let Err(error) = self.maybe_seal() {
            let message = error.to_string();
            tracing::error!(%message, "sealing after a group commit failed");
        }
        results
    }

    /// Seals the head into block files. A full head (`seal_bytes`, or three
    /// quarters of a profile limit) is sealed whole; a head spanning more
    /// than `seal_age_secs` seals every profile older than the newest minus
    /// `seal_grace_secs`. One block per tenant, then the journal is
    /// checkpointed with what stays.
    fn maybe_seal(&mut self) -> Result<(), Error> {
        let Some(oldest) = self.state.oldest() else {
            return Ok(());
        };
        let newest = self.state.newest;
        let full = self.state.total_bytes >= self.limits.seal_bytes
            || self.state.total_profiles >= MAX_TOTAL_PROFILES / 4 * 3
            || self.state.tenants.values().any(|tenant| {
                tenant.by_time.len() >= MAX_TENANT_PROFILES / 4 * 3
                    || tenant.bytes >= MAX_TENANT_BYTES / 4 * 3
            });
        if full {
            return self.seal(newest.saturating_add(1));
        }
        let age = self.limits.seal_age_secs as i64 * 1_000_000_000;
        if newest - oldest < age {
            return Ok(());
        }
        let boundary = newest - self.limits.seal_grace_secs as i64 * 1_000_000_000;
        if boundary <= oldest {
            return Ok(());
        }
        self.seal(boundary)
    }

    /// Moves head profiles before `boundary` into a new block per tenant.
    pub fn seal(&mut self, boundary: i64) -> Result<(), Error> {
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
        let mut sealed_profiles = 0;
        for (tenant, state) in &self.state.tenants {
            let mut series = BTreeMap::<Arc<SeriesKey>, Vec<&Entry>>::new();
            for profile in state
                .by_time
                .range(..(boundary, [0; 32]))
                .map(|(_, row)| row)
            {
                series
                    .entry(profile.key.clone())
                    .or_default()
                    .push(&profile.entry);
                sealed_profiles += 1;
            }
            if series.is_empty() {
                continue;
            }
            let path = sealed::write(&self.root, tenant, &series, (through, boundary))?;
            written.push((tenant.clone(), path));
        }
        for (tenant, path) in written {
            let block = sealed::open_one(&path, &tenant, &mut self.interned)?;
            self.sealed.entry(tenant).or_default().push(Arc::new(block));
        }
        self.state.drop_before(boundary.max(self.state.floor));
        let written_at = began.elapsed();
        self.checkpoint(self.state.floor)?;
        tracing::info!(
            profiles = sealed_profiles,
            write_ms = written_at.as_millis() as u64,
            total_ms = began.elapsed().as_millis() as u64,
            "sealed profile head"
        );
        Ok(())
    }

    /// Forgets series no block holds any more.
    fn prune_interned(&mut self) {
        self.interned.retain(|key| Arc::strong_count(key) > 1);
    }

    /// The next merge of sealed blocks, if one is due:
    ///
    /// - every block whose earliest profile falls in the oldest hour that
    ///   ended at least an hour before the newest profile and still has more
    ///   than one block (one block an hour, one or two frames a series);
    /// - else, in any hour, its seals once there are `EAGER_MERGE` of them,
    ///   so an hour still taking profiles holds few blocks (and footers) too.
    ///
    /// Taken under the lock; `Compaction::run` does the work without it.
    pub fn compaction(&self) -> Option<Compaction> {
        self.settled_compaction().or_else(|| {
            self.sealed.iter().find_map(|(tenant, blocks)| {
                let mut hours = BTreeMap::<i64, Vec<Arc<Sealed>>>::new();
                for block in blocks.iter().filter(|block| block.level == 0) {
                    hours
                        .entry(block.min_time / HOUR_NS)
                        .or_default()
                        .push(block.clone());
                }
                hours
                    .into_values()
                    .find(|inputs| inputs.len() >= EAGER_MERGE)
                    .map(|inputs| Compaction {
                        root: self.root.clone(),
                        tenant: tenant.clone(),
                        inputs,
                    })
            })
        })
    }

    fn settled_compaction(&self) -> Option<Compaction> {
        let settled = (self.state.newest / HOUR_NS).checked_sub(1)?;
        for (tenant, blocks) in &self.sealed {
            let mut hours = BTreeMap::<i64, Vec<Arc<Sealed>>>::new();
            for block in blocks {
                let hour = block.min_time / HOUR_NS;
                if hour < settled {
                    hours.entry(hour).or_default().push(block.clone());
                }
            }
            if let Some((_, inputs)) = hours.into_iter().find(|(_, inputs)| inputs.len() > 1) {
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
        let merged = Arc::new(sealed::open_one(path, &job.tenant, &mut self.interned)?);
        let blocks = self.sealed.entry(job.tenant.clone()).or_default();
        blocks.retain(|block| !job.inputs.iter().any(|input| Arc::ptr_eq(block, input)));
        // Retention may have deleted every input meanwhile.
        if merged.max_time >= self.state.floor {
            blocks.push(merged);
            blocks.sort_by_key(|block| block.through);
        } else {
            sealed::remove(merged.path())?;
        }
        for input in &job.inputs {
            sealed::remove(input.path())?;
        }
        let inputs = job.inputs.len();
        drop(job.inputs);
        self.prune_interned();
        tracing::info!(tenant = job.tenant, inputs, "merged sealed profile blocks");
        Ok(())
    }

    pub fn floor(&self) -> i64 {
        self.state.floor
    }

    pub fn is_poisoned(&self) -> bool {
        self.journal.is_poisoned()
    }

    pub fn footprint(&self) -> Footprint {
        Footprint {
            head_profiles: self.state.total_profiles,
            head_bytes: self.state.total_bytes,
            blocks: self.sealed.values().map(Vec::len).sum(),
            block_heap_bytes: self
                .sealed
                .values()
                .flatten()
                .map(|block| block.heap_bytes())
                .sum(),
        }
    }

    pub fn retain_from(&mut self, floor: i64) -> Result<(), Error> {
        if floor < self.state.floor {
            return Err(Error::Invalid("retention floor cannot regress"));
        }
        // Rewriting the head costs a checkpoint; skip it when the new floor
        // cuts nothing there (the usual case once sealing keeps the head to
        // the last minutes) and the saved floor is less than an hour behind.
        // Opening the store applies the retention again, so a restart never
        // sees what lies between.
        if self.state.oldest().is_some_and(|oldest| oldest < floor)
            || floor - self.saved_floor >= HOUR_NS
        {
            self.checkpoint(floor)?;
        } else {
            self.state.floor = floor;
        }
        for blocks in self.sealed.values_mut() {
            let mut kept = Vec::with_capacity(blocks.len());
            for block in blocks.drain(..) {
                if block.max_time < floor {
                    sealed::remove(block.path())?;
                } else {
                    kept.push(block);
                }
            }
            *blocks = kept;
        }
        self.prune_interned();
        Ok(())
    }

    /// Writes the head at or above `floor` as the journal's checkpoint (one
    /// segment per tenant-hour batch) and prunes the head to it.
    fn checkpoint(&mut self, floor: i64) -> Result<(), Error> {
        let control = Record {
            version: 1,
            tenant: String::new(),
            profiles: vec![],
            floor: Some(floor),
        };
        let mut blocks = vec![SnapshotBlock {
            partition: 0,
            payload: control.encode_to_vec(),
        }];
        for (name, tenant) in &self.state.tenants {
            let mut partition = 0;
            let mut record = Record {
                version: 1,
                tenant: name.clone(),
                profiles: vec![],
                floor: None,
            };
            let overhead = record.encoded_len();
            let mut bytes = overhead;
            for (&(timestamp, _), profile) in tenant.by_time.range((floor, [0; 32])..) {
                let next_partition = timestamp / HOUR_NS;
                let data = ProfileData {
                    labels: profile.key.labels.clone(),
                    pprof: profile.entry.raw().clone(),
                };
                let size = data.encoded_len() + 6;
                if !record.profiles.is_empty()
                    && (partition != next_partition
                        || record.profiles.len() == MAX_BATCH_PROFILES
                        || bytes + size > MAX_BATCH_BYTES)
                {
                    blocks.push(SnapshotBlock {
                        partition,
                        payload: record.encode_to_vec(),
                    });
                    record.profiles.clear();
                    bytes = overhead;
                }
                partition = next_partition;
                record.profiles.push(data);
                bytes += size;
            }
            if !record.profiles.is_empty() {
                blocks.push(SnapshotBlock {
                    partition,
                    payload: record.encode_to_vec(),
                });
            }
        }
        self.journal.checkpoint(&blocks)?;
        self.state.drop_before(floor);
        self.state.floor = floor;
        self.saved_floor = floor;
        Ok(())
    }

    /// What a read needs, taken under the engine's lock: the tenant's head
    /// profiles in `[start, end)` (clipped to the retention floor) and
    /// shared handles to its blocks that overlap it. Blocks are immutable
    /// and an open block stays readable after retention deletes its file,
    /// so the read itself runs without the lock.
    pub fn snapshot(&self, tenant: &str, start: i64, end: i64) -> Result<Snapshot, Error> {
        if start < 0 || end <= start {
            return Err(Error::Invalid("invalid time range"));
        }
        let state = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
        let start = start.max(self.state.floor);
        let (head, blocks) = if start < end {
            (
                state
                    .by_time
                    .range((start, [0; 32])..(end, [0; 32]))
                    .map(|(_, row)| row.clone())
                    .collect(),
                self.sealed
                    .get(tenant)
                    .into_iter()
                    .flatten()
                    .filter(|block| block.overlaps(start, end))
                    .cloned()
                    .collect(),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        Ok(Snapshot {
            start,
            end,
            head,
            blocks,
            owned: None,
        })
    }

    /// A profile by ID: the head, or the frames of the blocks covering its
    /// time (the ID begins with it).
    pub fn get(
        &self,
        tenant: &str,
        id: [u8; 32],
    ) -> Result<Option<(Arc<SeriesKey>, Entry)>, Error> {
        let time = id_time(&id);
        if time < 0 || time == i64::MAX {
            return Ok(None);
        }
        self.snapshot(tenant, time, time + 1)?.find(id)
    }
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
            "wrote merged profile block"
        );
        Ok(path)
    }
}

/// A read's view of one tenant (`Engine::snapshot`), used without the
/// engine's lock.
pub struct Snapshot {
    start: i64,
    end: i64,
    head: Vec<Arc<HeadProfile>>,
    blocks: Vec<Arc<Sealed>>,
    /// With replication, the profiles this ingester answers for.
    owned: Option<Owned>,
}

/// An ingester's share of a replicated read: every profile before `since`
/// (written with one owner), and after it those of the series `answers`
/// accepts (the ones whose first live owner it is).
#[derive(Clone)]
pub struct Owned {
    pub since_nanos: i64,
    pub answers: Arc<dyn Fn(&SeriesKey) -> bool + Send + Sync>,
}

impl Owned {
    fn takes(&self, key: &SeriesKey, time: i64, mine: &mut Option<bool>) -> bool {
        time < self.since_nanos || *mine.get_or_insert_with(|| (self.answers)(key))
    }
}

/// Picks series for a read: `exact` are label pairs every wanted series
/// carries (they select block frames by postings), `wants` decides.
pub struct Filter<'a> {
    pub exact: Vec<(&'a str, &'a str)>,
    pub wants: &'a dyn Fn(&SeriesKey) -> bool,
}

fn every(_: &SeriesKey) -> bool {
    true
}

impl Filter<'_> {
    pub fn all() -> Filter<'static> {
        Filter {
            exact: Vec::new(),
            wants: &every,
        }
    }
}

impl Snapshot {
    fn range(&self) -> (i64, i64) {
        (self.start, self.end)
    }

    /// Answers only for `owned`'s share (all without one).
    pub fn only(mut self, owned: Option<Owned>) -> Self {
        self.owned = owned;
        self
    }

    /// Whether a head profile is this read's: its series' answer is cached
    /// per series (head profiles share their key's `Arc`).
    fn takes_head(
        &self,
        profile: &HeadProfile,
        cache: &mut HashMap<*const SeriesKey, bool>,
    ) -> bool {
        let Some(owned) = &self.owned else {
            return true;
        };
        let pointer = Arc::as_ptr(&profile.key);
        let mut mine = cache.get(&pointer).copied();
        let takes = owned.takes(&profile.key, profile.entry.time_nanos, &mut mine);
        if let Some(mine) = mine {
            cache.insert(pointer, mine);
        }
        takes
    }

    /// The distinct series with profiles in the range. Blocks answer from
    /// their footers: a frame that overlaps the range counts.
    pub fn series(&self) -> Vec<Arc<SeriesKey>> {
        let mut out = BTreeSet::new();
        for profile in &self.head {
            out.insert(profile.key.clone());
        }
        for block in &self.blocks {
            for id in block.matching(&[], self.range(), &every) {
                out.insert(block.keys[id as usize].clone());
            }
        }
        out.into_iter().collect()
    }

    /// Calls `visit` for every profile in the range whose series `filter`
    /// wants, each ID once (a retry that crossed a seal is stored twice).
    pub fn visit(
        &self,
        filter: &Filter<'_>,
        mut visit: impl FnMut(&SeriesKey, &Entry) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut seen = HashSet::new();
        let mut cache = HashMap::new();
        for profile in &self.head {
            if (filter.wants)(&profile.key)
                && self.takes_head(profile, &mut cache)
                && seen.insert(profile.entry.id)
            {
                visit(&profile.key, &profile.entry)?;
            }
        }
        for block in &self.blocks {
            for id in block.matching(&filter.exact, self.range(), filter.wants) {
                let key = &block.keys[id as usize];
                let mut mine = None;
                for entry in block.entries(id)? {
                    if (self.start..self.end).contains(&entry.time_nanos)
                        && self
                            .owned
                            .as_ref()
                            .is_none_or(|owned| owned.takes(key, entry.time_nanos, &mut mine))
                        && seen.insert(entry.id)
                    {
                        visit(key, &entry)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// The first `limit` profiles in time order (then ID). Frames are
    /// decoded in the order they start, and only while one could still hold
    /// an earlier profile than those found.
    pub fn list(
        &self,
        filter: &Filter<'_>,
        limit: usize,
    ) -> Result<Vec<(Arc<SeriesKey>, Entry)>, Error> {
        struct Pending(i64, [u8; 32], Arc<SeriesKey>, Entry);
        impl PartialEq for Pending {
            fn eq(&self, other: &Self) -> bool {
                (self.0, self.1) == (other.0, other.1)
            }
        }
        impl Eq for Pending {}
        impl PartialOrd for Pending {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }
        impl Ord for Pending {
            // Reversed: `BinaryHeap` pops the earliest first.
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                (other.0, other.1).cmp(&(self.0, self.1))
            }
        }
        let mut heap = BinaryHeap::new();
        for profile in &self.head {
            if (filter.wants)(&profile.key) {
                heap.push(Pending(
                    profile.entry.time_nanos,
                    profile.entry.id,
                    profile.key.clone(),
                    profile.entry.clone(),
                ));
            }
        }
        let mut frames: Vec<(i64, &Sealed, u32)> = self
            .blocks
            .iter()
            .flat_map(|block| {
                block
                    .matching(&filter.exact, self.range(), filter.wants)
                    .into_iter()
                    .map(move |id| (block.frame_span(id).0, block.as_ref(), id))
            })
            .collect();
        frames.sort_by_key(|(first, ..)| *first);
        let mut frames = frames.into_iter().peekable();
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        while out.len() < limit {
            let next_frame = frames.peek().map_or(i64::MAX, |(first, ..)| *first);
            if heap.peek().is_some_and(|top| top.0 < next_frame)
                || (frames.peek().is_none() && !heap.is_empty())
            {
                let Pending(_, id, key, entry) = heap.pop().expect("peeked");
                if seen.insert(id) {
                    out.push((key, entry));
                }
                continue;
            }
            let Some((_, block, id)) = frames.next() else {
                break;
            };
            let key = &block.keys[id as usize];
            for entry in block.entries(id)? {
                if (self.start..self.end).contains(&entry.time_nanos) {
                    heap.push(Pending(entry.time_nanos, entry.id, key.clone(), entry));
                }
            }
        }
        Ok(out)
    }

    /// The profile with `id`, if it is in the range.
    pub fn find(&self, id: [u8; 32]) -> Result<Option<(Arc<SeriesKey>, Entry)>, Error> {
        if let Some(profile) = self.head.iter().find(|profile| profile.entry.id == id) {
            return Ok(Some((profile.key.clone(), profile.entry.clone())));
        }
        for block in &self.blocks {
            for frame in block.matching(&[], self.range(), &every) {
                if let Some(entry) = block
                    .entries(frame)?
                    .into_iter()
                    .find(|entry| entry.id == id)
                {
                    return Ok(Some((block.keys[frame as usize].clone(), entry)));
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        pprof::{Sample, ValueType},
        stacks::{Stack, Stacks},
    };

    /// A pprof's stacks and values per sample type.
    fn pprof_content(pprof: &[u8]) -> Vec<BTreeMap<Stack, i64>> {
        let (_, profile) = Profile::parse(pprof).unwrap();
        (0..profile.sample_type.len())
            .map(|index| {
                let mut stacks = Stacks::default();
                stacks.add(&profile, index).unwrap();
                stacks.values
            })
            .collect()
    }

    /// What a stored profile holds, whether in the head or sealed: the same
    /// for both, as a pprof is rebuilt from a block, not kept byte for byte.
    type Content = (
        [u8; 32],
        i64,
        i64,
        Vec<i64>,
        usize,
        Vec<BTreeMap<Stack, i64>>,
    );

    fn content(entry: &Entry) -> Content {
        let stacks = match &entry.body {
            Body::Raw(pprof) => pprof_content(pprof),
            Body::Sealed { samples, .. } => {
                let tables = samples.tables.get().unwrap();
                let types = entry.totals.len();
                (0..types)
                    .map(|index| {
                        let mut stacks = Stacks::default();
                        for (row, &stack) in samples.stacks.iter().enumerate() {
                            let value = samples.values[row * types + index];
                            if value != 0 {
                                stacks
                                    .add_stack(tables.stack(stack).unwrap(), value)
                                    .unwrap();
                            }
                        }
                        stacks.values
                    })
                    .collect()
            }
        };
        (
            entry.id,
            entry.time_nanos,
            entry.duration_nanos,
            entry.totals.clone(),
            entry.protobuf_bytes,
            stacks,
        )
    }

    fn row(time_nanos: i64) -> ProfileData {
        let sample_type = ValueType { r#type: 1, unit: 2 };
        let profile = Profile {
            string_table: ["", "cpu", "nanoseconds"].map(String::from).into(),
            sample_type: vec![sample_type.clone()],
            sample: vec![Sample {
                value: vec![10],
                ..Default::default()
            }],
            time_nanos,
            period_type: Some(sample_type),
            ..Default::default()
        };
        ProfileData {
            labels: vec![
                Label {
                    name: "service_name".into(),
                    value: "checkout".into(),
                },
                Label {
                    name: "__name__".into(),
                    value: "process_cpu".into(),
                },
            ],
            pprof: profile.encode_to_vec().into(),
        }
    }

    fn range(engine: &Engine, tenant: &str, start: i64, end: i64) -> Vec<Entry> {
        let mut out = Vec::new();
        engine
            .snapshot(tenant, start, end)
            .unwrap()
            .visit(&Filter::all(), |_, entry| {
                out.push(entry.clone());
                Ok(())
            })
            .unwrap();
        out
    }

    #[test]
    fn a_group_commit_answers_each_push_and_replays_as_single_pushes_do() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("profiles");
        let tenants = ["alpha".into(), "beta".into()];
        let first = row(HOUR_NS * 2);
        let second = row(HOUR_NS * 3);
        let mut invalid = second.clone();
        invalid.labels.clear();
        let digest = |data: &ProfileData| StoredProfile::new(data.clone(), 0).unwrap().entry.id;
        let mut engine = Engine::open(&storage, &tenants, Limits::default()).unwrap();
        let results = engine.ingest_many(
            vec![
                ("alpha".into(), vec![first.clone()]),
                ("alpha".into(), vec![second.clone(), invalid]),
                // The same profile in two pushes of one commit is stored once.
                ("alpha".into(), vec![first.clone()]),
                ("beta".into(), vec![second.clone()]),
                ("gamma".into(), vec![first.clone()]),
            ],
            i64::MAX,
        );
        let counts: Vec<_> = results
            .iter()
            .map(|result| result.as_ref().ok().copied())
            .collect();
        assert_eq!(counts, vec![Some(1), None, Some(0), Some(1), None]);
        drop(engine);

        let engine = Engine::open(&storage, &tenants, Limits::default()).unwrap();
        assert!(engine.get("alpha", digest(&first)).unwrap().is_some());
        assert!(engine.get("alpha", digest(&second)).unwrap().is_none());
        assert!(engine.get("beta", digest(&second)).unwrap().is_some());
        assert!(engine.get("beta", digest(&first)).unwrap().is_none());
    }

    #[test]
    fn retries_and_checkpoint_replay_keep_tenant_ranges_and_retention() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("profiles");
        let tenants = ["alpha".into(), "beta".into()];
        let time = HOUR_NS * 2;
        let first = row(time);
        let second = row(time + HOUR_NS);
        let digest = StoredProfile::new(first.clone(), 0).unwrap().entry.id;
        let mut engine = Engine::open(&storage, &tenants, Limits::default()).unwrap();
        let mut invalid = second.clone();
        invalid.labels.clear();
        assert!(
            engine
                .ingest("alpha", vec![first.clone(), invalid], i64::MAX)
                .is_err()
        );
        assert!(engine.get("alpha", digest).unwrap().is_none());
        assert_eq!(
            engine
                .ingest("alpha", vec![first.clone(), first.clone()], i64::MAX)
                .unwrap(),
            1
        );
        assert_eq!(
            engine
                .ingest("alpha", vec![first.clone()], i64::MAX)
                .unwrap(),
            0
        );
        assert!(engine.get("beta", digest).unwrap().is_none());
        assert_eq!(
            engine
                .ingest("beta", vec![second.clone()], i64::MAX)
                .unwrap(),
            1
        );
        drop(engine);

        let mut engine = Engine::open(&storage, &tenants, Limits::default()).unwrap();
        let (key, recovered) = engine.get("alpha", digest).unwrap().unwrap();
        assert_eq!(content(&recovered).5, pprof_content(&first.pprof));
        assert_eq!(recovered.protobuf_bytes, first.pprof.len());
        assert_eq!(
            key.types[0].id,
            "process_cpu:cpu:nanoseconds:cpu:nanoseconds"
        );
        assert_eq!(range(&engine, "alpha", 0, time).len(), 0);
        assert_eq!(range(&engine, "alpha", time, time + 1).len(), 1);
        engine.retain_from(time + 1).unwrap();
        assert!(engine.retain_from(time).is_err());
        drop(engine);

        let mut engine = Engine::open(&storage, &tenants, Limits::default()).unwrap();
        assert_eq!(engine.floor(), time + 1);
        assert!(engine.ingest("alpha", vec![first], i64::MAX).is_err());
        assert!(engine.get("alpha", digest).unwrap().is_none());
        assert_eq!(
            content(&range(&engine, "beta", time + HOUR_NS, time + HOUR_NS + 1)[0]).5,
            pprof_content(&second.pprof)
        );
    }

    fn labels(pairs: &[(&str, &str)]) -> Vec<Label> {
        pairs
            .iter()
            .map(|(name, value)| Label {
                name: (*name).into(),
                value: (*value).into(),
            })
            .collect()
    }

    fn names(labels: &[Label]) -> Vec<(&str, &str)> {
        labels
            .iter()
            .map(|label| (label.name.as_str(), label.value.as_str()))
            .collect()
    }

    #[test]
    fn labels_follow_pyroscope_validate_labels() {
        let base = [("__name__", "process_cpu"), ("service_name", "api")];
        let ok = |extra: &[(&str, &str)]| {
            let mut all = base.to_vec();
            all.extend_from_slice(extra);
            normalize_labels(labels(&all))
        };
        // Dots become underscores; any UTF-8 value up to 2048 bytes.
        let long = "v".repeat(MAX_LABEL_VALUE_BYTES);
        let got = ok(&[
            ("k8s.pod.name", "api-0"),
            ("service.version", "1\t2"),
            ("big", &long),
        ])
        .unwrap();
        assert_eq!(
            names(&got),
            [
                ("__name__", "process_cpu"),
                ("big", long.as_str()),
                ("k8s_pod_name", "api-0"),
                ("service_name", "api"),
                ("service_version", "1\t2"),
            ]
        );
        // A dotted name meeting its underscored twin: same value merges,
        // another value is refused. A name sent twice is refused.
        assert_eq!(
            ok(&[("service.name", "api")]).unwrap().len(),
            2,
            "service.name=api folds into service_name=api"
        );
        assert!(matches!(
            ok(&[("service.name", "other")]),
            Err(Error::Invalid("duplicate label names after sanitization"))
        ));
        assert!(matches!(
            ok(&[("a.b", "1"), ("a.b", "1")]).map(|labels| labels.len()),
            Ok(3)
        ));
        assert!(matches!(
            ok(&[("a", "1"), ("a", "1")]),
            Err(Error::Invalid("duplicate label names"))
        ));
        // Empty values remove every label of their name, before counting.
        assert_eq!(ok(&[("pod", ""), ("pod", "x")]).unwrap().len(), 2);
        assert!(matches!(
            normalize_labels(labels(&[("__name__", "cpu"), ("service_name", "")])),
            Err(Error::Invalid("missing service_name"))
        ));
        // Lengths, names, counts.
        assert!(matches!(
            ok(&[("big", &"v".repeat(MAX_LABEL_VALUE_BYTES + 1))]),
            Err(Error::Invalid("label value too long"))
        ));
        assert!(ok(&[(&"n".repeat(MAX_LABEL_NAME_BYTES), "1")]).is_ok());
        assert!(matches!(
            ok(&[(&"n".repeat(MAX_LABEL_NAME_BYTES + 1), "1")]),
            Err(Error::Invalid("label name too long"))
        ));
        for bad in ["1abc", "a-b", "a/b", "é"] {
            assert!(
                matches!(ok(&[(bad, "1")]), Err(Error::Invalid("invalid label name"))),
                "{bad}"
            );
        }
        assert!(ok(&[(".leading", "1"), ("a1", "1")]).is_ok());
        let many: Vec<(String, &str)> = (0..MAX_LABEL_NAMES - 2)
            .map(|index| (format!("l{index}"), "1"))
            .collect();
        let many: Vec<(&str, &str)> = many
            .iter()
            .map(|(name, value)| (name.as_str(), *value))
            .collect();
        assert!(ok(&many).is_ok());
        let mut over = many.clone();
        over.push(("__delta__", "false"));
        assert!(matches!(
            ok(&over),
            Err(Error::Invalid("too many profile label names"))
        ));
        // `__name__` may be any non-empty UTF-8 (UTF-8 metric names).
        assert!(normalize_labels(labels(&[("__name__", "a.b-c"), ("service_name", "x")])).is_ok());
    }

    #[test]
    fn sealing_moves_the_head_to_blocks_and_replay_skips_what_is_sealed() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("profiles");
        let tenants = ["alpha".into()];
        let limits = Limits {
            seal_bytes: 1 << 20,
            seal_age_secs: 60,
            seal_grace_secs: 10,
        };
        let base = HOUR_NS * 5;
        let mut engine = Engine::open(&storage, &tenants, limits.clone()).unwrap();
        // Two minutes, one profile a second: the 60-second age seals.
        for second in 0..120 {
            let mut data = row(base + second * 1_000_000_000);
            data.labels.push(Label {
                name: "pod".into(),
                value: format!("pod-{}", second % 3),
            });
            engine.ingest("alpha", vec![data], i64::MAX).unwrap();
        }
        let footprint = engine.footprint();
        assert!(footprint.blocks >= 1, "{footprint:?}");
        assert!(footprint.head_profiles < 120, "{footprint:?}");
        let all = range(&engine, "alpha", base, base + HOUR_NS);
        assert_eq!(all.len(), 120);
        // A retry of a sealed profile is stored again but read once.
        engine
            .ingest(
                "alpha",
                vec![{
                    let mut data = row(base);
                    data.labels.push(Label {
                        name: "pod".into(),
                        value: "pod-0".into(),
                    });
                    data
                }],
                i64::MAX,
            )
            .unwrap();
        assert_eq!(range(&engine, "alpha", base, base + HOUR_NS).len(), 120);
        let listed = engine
            .snapshot("alpha", base, base + HOUR_NS)
            .unwrap()
            .list(&Filter::all(), 1000)
            .unwrap();
        assert_eq!(listed.len(), 120);
        assert!(
            listed
                .windows(2)
                .all(|pair| pair[0].1.time_nanos < pair[1].1.time_nanos)
        );
        let sealed_id = all[0].id;
        assert!(engine.get("alpha", sealed_id).unwrap().is_some());
        drop(engine);
        let engine = Engine::open(&storage, &tenants, limits).unwrap();
        assert_eq!(range(&engine, "alpha", base, base + HOUR_NS).len(), 120);
        assert_eq!(
            content(&engine.get("alpha", sealed_id).unwrap().unwrap().1),
            content(&all[0])
        );
    }

    fn pod_row(time_nanos: i64, pod: usize) -> ProfileData {
        let mut data = row(time_nanos);
        data.labels.push(Label {
            name: "pod".into(),
            value: format!("pod-{pod}"),
        });
        data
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
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    #[test]
    fn sealed_profiles_keep_their_stacks_and_values() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("profiles");
        let tenants = ["alpha".into()];
        let base = HOUR_NS * 3;
        let mut engine = Engine::open(&storage, &tenants, Limits::default()).unwrap();
        for second in 0..40i64 {
            let mut data = pod_row(base + second * 1_000_000_000, (second % 2) as usize);
            let (_, profile) = Profile::parse(&data.pprof).unwrap();
            let mut profile = profile.clone();
            profile.string_table.push("main".into());
            profile.function.push(crate::pprof::Function {
                id: 1,
                name: profile.string_table.len() as i64 - 1,
                ..Default::default()
            });
            profile.location.push(crate::pprof::Location {
                id: 1,
                line: vec![crate::pprof::Line {
                    function_id: 1,
                    ..Default::default()
                }],
                ..Default::default()
            });
            profile.location.push(crate::pprof::Location {
                id: 2,
                address: 0x40 + second as u64,
                ..Default::default()
            });
            profile.period = 10;
            // Count x period (stored divided), or not a multiple of it.
            let unit = if second % 3 == 0 { 7 } else { 10 };
            profile.sample = vec![
                Sample {
                    location_id: vec![1],
                    value: vec![unit * (second + 1)],
                    ..Default::default()
                },
                Sample {
                    location_id: vec![2, 1],
                    value: vec![-unit],
                    ..Default::default()
                },
            ];
            data.pprof = profile.encode_to_vec().into();
            engine.ingest("alpha", vec![data], i64::MAX).unwrap();
        }
        let before: Vec<Content> = range(&engine, "alpha", base, base + HOUR_NS)
            .iter()
            .map(content)
            .collect();
        assert_eq!(before.len(), 40);
        engine.seal(base + HOUR_NS).unwrap();
        assert_eq!(engine.footprint().head_profiles, 0);
        let after = range(&engine, "alpha", base, base + HOUR_NS);
        assert!(
            after
                .iter()
                .all(|entry| matches!(entry.body, Body::Sealed { .. }))
        );
        let mut after: Vec<Content> = after.iter().map(content).collect();
        let mut before = before;
        before.sort_by_key(|row| row.0);
        after.sort_by_key(|row| row.0);
        assert_eq!(after, before);
        // A download rebuilds a pprof with the same stacks and values.
        let snapshot = engine.snapshot("alpha", base, base + HOUR_NS).unwrap();
        let (key, entry) = snapshot.find(before[5].0).unwrap().unwrap();
        assert_eq!(pprof_content(&entry.pprof(&key).unwrap()), before[5].5);
    }

    #[test]
    fn a_crash_after_a_seal_wrote_its_block_replays_only_what_is_not_sealed() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("profiles");
        let crashed = dir.path().join("crashed");
        let tenants = ["alpha".into()];
        let base = HOUR_NS * 7;
        let mut engine = Engine::open(&storage, &tenants, Limits::default()).unwrap();
        for second in 0..100 {
            engine
                .ingest(
                    "alpha",
                    vec![pod_row(base + second * 1_000_000_000, 0)],
                    i64::MAX,
                )
                .unwrap();
        }
        assert_eq!(engine.footprint().blocks, 0);
        // The journal as it was before the seal ...
        copy_dir(&storage, &crashed);
        engine.seal(base + 60 * 1_000_000_000).unwrap();
        assert_eq!(engine.footprint().head_profiles, 40);
        // ... plus the block the seal renamed into place: a crash between
        // the rename and the checkpoint.
        copy_dir(&storage.join("blocks"), &crashed.join("blocks"));
        drop(engine);
        let engine = Engine::open(&crashed, &tenants, Limits::default()).unwrap();
        assert_eq!(engine.footprint().blocks, 1);
        assert_eq!(
            engine.footprint().head_profiles,
            40,
            "sealed profiles skipped"
        );
        assert_eq!(range(&engine, "alpha", base, base + HOUR_NS).len(), 100);
    }

    #[test]
    fn hours_merge_into_one_block_and_a_crash_mid_merge_keeps_one_copy() {
        let dir = tempfile::tempdir().unwrap();
        let storage = dir.path().join("profiles");
        let tenants = ["alpha".into()];
        let limits = Limits {
            seal_bytes: 1 << 20,
            seal_age_secs: 120,
            seal_grace_secs: 10,
        };
        let base = HOUR_NS * 10;
        let mut engine = Engine::open(&storage, &tenants, limits.clone()).unwrap();
        // Three hours, a profile every 10 s for each of four pods.
        for step in 0..3 * 360 {
            let time = base + step * 10_000_000_000;
            let rows = (0..4).map(|pod| pod_row(time, pod)).collect();
            engine.ingest("alpha", rows, i64::MAX).unwrap();
        }
        let before = engine.footprint();
        assert!(before.blocks > 20, "{before:?}");
        let expect = range(&engine, "alpha", base, base + 3 * HOUR_NS);
        assert_eq!(expect.len(), 4 * 3 * 360);
        // The first hour is settled (the newest profile is two hours on).
        let job = engine.compaction().expect("a settled hour");
        let path = job.run().unwrap();
        // Crash: the merged block is in place, its inputs not deleted.
        drop(job);
        drop(engine);
        let mut engine = Engine::open(&storage, &tenants, limits).unwrap();
        let after_crash = engine.footprint();
        assert!(path.exists());
        assert!(
            after_crash.blocks < before.blocks,
            "{after_crash:?} {before:?}"
        );
        let mut got = range(&engine, "alpha", base, base + 3 * HOUR_NS);
        got.sort_by_key(|entry| (entry.time_nanos, entry.id));
        let mut want = expect.clone();
        want.sort_by_key(|entry| (entry.time_nanos, entry.id));
        assert_eq!(
            got.iter().map(content).collect::<Vec<_>>(),
            want.iter().map(content).collect::<Vec<_>>()
        );
        // Merging the rest of what is settled leaves one block for the hour.
        while let Some(job) = engine.compaction() {
            let path = job.run().unwrap();
            engine.finish_compaction(job, &path).unwrap();
        }
        let first_hour: Vec<_> = engine.sealed["alpha"]
            .iter()
            .filter(|block| block.min_time / HOUR_NS == base / HOUR_NS)
            .collect();
        assert_eq!(first_hour.len(), 1);
        assert_eq!(first_hour[0].level, 1);
        // One frame per pod: the hour's profiles of a series share a frame.
        assert_eq!(first_hour[0].keys.len(), 4);
        assert_eq!(
            range(&engine, "alpha", base, base + 3 * HOUR_NS).len(),
            want.len()
        );
        // Retention deletes whole blocks and clips the one it cuts.
        engine.retain_from(base + HOUR_NS + 1).unwrap();
        assert!(
            engine.sealed["alpha"]
                .iter()
                .all(|block| block.max_time > base + HOUR_NS)
        );
        assert_eq!(
            range(&engine, "alpha", 0, i64::MAX).len(),
            want.iter()
                .filter(|entry| entry.time_nanos > base + HOUR_NS)
                .count()
        );
    }
}
