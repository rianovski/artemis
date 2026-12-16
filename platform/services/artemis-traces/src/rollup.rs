//! Per-block facet rollups: span counts per minute for the Traces page's
//! facet attributes, written beside each sealed block as `<block>.rlp`.
//!
//! The page's facets are eight `{ cluster && project } | count_over_time()
//! by (key)` queries; a cold hour decoded millions of spans for them (8.7 s
//! on the hub's local disk, 26-40 s on Longhorn, 2026-12-02). A block's
//! rollup answers those queries for its spans without decoding a frame.
//!
//! A row is (minute, cluster, project, service, key, value) → count and the
//! first span seen as exemplar. A key with more than `MAX_KEY_ROWS` rows in
//! one block is left out (the block is decoded for it). The file is a
//! cache: one that is missing, torn or of another version is ignored, and
//! the block is decoded as before. Versions before 0.2.100 ignore `.rlp`
//! files, so a rollback reads blocks as it always did.

use std::{
    collections::{BTreeMap, btree_map},
    io::Read,
    path::{Path, PathBuf},
};

use prost::Message;

use crate::{
    engine::{Scope, TagValue, entry_value},
    model::{Entry, TraceId},
};

/// The facet attributes rolled up, in the order of a row's `key`.
pub(crate) const KEYS: [(Scope, &str); 9] = [
    (Scope::Resource, "service.name"),
    (Scope::Intrinsic, "name"),
    (Scope::Intrinsic, "status"),
    (Scope::Span, "http.status_code"),
    (Scope::Span, "http.method"),
    (Scope::Resource, "deployment.environment.name"),
    (Scope::Resource, "service.version"),
    (Scope::Intrinsic, "kind"),
    // The current semantic conventions' status code, which Artemis Insight's
    // Traces facets and error groups count by; without it the facets were
    // never rolled up and a cold hour took 10-16 s (2026-12-06). Appended,
    // so older files keep their indexes and simply lack it (`has`).
    (Scope::Span, "http.response.status_code"),
];

/// The attributes of an error span kept together in one row under
/// `ERROR_KEY`: Artemis Insight' Error Tracking counts `status=error` spans by all
/// five at once, which no single-key row answers, so every block of the
/// hour was decoded (5-10 s per ingester, 2026-12-06). Any of them, in any
/// order, groups from these rows.
pub(crate) const ERROR_BY: [(Scope, &str); 5] = [
    (Scope::Resource, "service.name"),
    (Scope::Intrinsic, "name"),
    (Scope::Intrinsic, "statusMessage"),
    (Scope::Span, "http.response.status_code"),
    (Scope::Span, "http.status_code"),
];

/// The row key of error spans' `ERROR_BY` values (after `KEYS`).
pub(crate) const ERROR_KEY: usize = KEYS.len();

/// A client span's peer, kept together in one row under `CLIENT_KEY`:
/// Artemis Insight's dependency and external-host tables count a project's
/// `kind=client` spans by three to five of these at once, which no
/// single-key row answers; every block was decoded, ~0.4 s per minute
/// on each ingester and 4-9 s per poll (2026-12-07).
pub(crate) const CLIENT_BY: [(Scope, &str); 11] = [
    (Scope::Resource, "service.name"),
    (Scope::Span, "server.address"),
    (Scope::Span, "server.port"),
    (Scope::Span, "network.peer.address"),
    (Scope::Span, "db.system.name"),
    (Scope::Span, "db.system"),
    (Scope::Span, "db.namespace"),
    (Scope::Span, "db.name"),
    (Scope::Span, "messaging.system"),
    (Scope::Span, "rpc.system"),
    (Scope::Span, "artemis.http.host"),
];
pub(crate) const CLIENT_KEY: usize = KEYS.len() + 1;

/// A server span's service and HTTP host (`SERVER_KEY`): the hosts table.
pub(crate) const SERVER_BY: [(Scope, &str); 2] = [
    (Scope::Resource, "service.name"),
    (Scope::Span, "artemis.http.host"),
];
pub(crate) const SERVER_KEY: usize = KEYS.len() + 2;
const ALL_KEYS: usize = KEYS.len() + 3;

/// The rows that hold several values at once: their key, the intrinsic
/// value a span needs to have one, the attributes held, and the rollup
/// version that added them.
pub(crate) type Compound = (
    usize,
    &'static str,
    &'static str,
    &'static [(Scope, &'static str)],
    u32,
);
pub(crate) const COMPOUNDS: [Compound; 3] = [
    (ERROR_KEY, "status", "error", &ERROR_BY, 4),
    (CLIENT_KEY, "kind", "client", &CLIENT_BY, 5),
    (SERVER_KEY, "kind", "server", &SERVER_BY, 5),
];

/// The attributes a compound row of `key` holds.
fn compound(key: usize) -> Option<(&'static [(Scope, &'static str)], u32)> {
    COMPOUNDS
        .iter()
        .find(|compound| compound.0 == key)
        .map(|compound| (compound.3, compound.4))
}

/// The resource attributes a rolled-up query may select on with `=`.
pub(crate) const DIMS: [&str; 3] = ["k8s.cluster.name", "artemis.project", "service.name"];

/// Rows of one key in one block before the key is left out. At 50 000 a
/// merged block (an hour or more of minutes, times services, values and
/// the six owner pairs of RF=2) left out nearly every key, so the blocks
/// of one to three hours ago were all decoded (8 of 11 in one hour,
/// 2026-12-05). 200 000 rows of all eight keys are ~1.6M rows, a few tens
/// of MB written and read; the ingester runs at ~260 MiB of 10 GiB.
const MAX_KEY_ROWS: usize = 200_000;
const MINUTE: u64 = 60_000_000_000;
/// 2 adds each row's trace owners (replication); 3 adds the ninth key
/// (`http.response.status_code`); 4 adds error spans' `ERROR_KEY` rows;
/// 5 adds `CLIENT_KEY` and `SERVER_KEY` rows.
/// Older versions are still read, and `sealed::warm` rewrites them
/// (`Rollup::outdated`).
const VERSION: u32 = 5;
const EXTENSION: &str = "rlp";
/// A dimension that is absent; a non-string value is `NOT_TEXT`, which no
/// `=` on a string matches.
const ABSENT: u32 = 0;
const NOT_TEXT: u32 = u32::MAX;
/// The largest rollup file read (decoded).
const MAX_BYTES: u64 = 256 << 20;

/// A group-by value as the metrics code keys it (`metrics::GroupValue`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Value {
    Text(String),
    Int(i64),
    /// `f64::to_bits`, 0 for both zeros.
    Float(u64),
    Bool(bool),
}

impl Value {
    pub(crate) fn from_tag(value: TagValue<'_>) -> Self {
        match value {
            TagValue::String(value) => Self::Text(value.into_owned()),
            TagValue::Int(value) => Self::Int(value),
            TagValue::Float(value) => Self::Float(if value == 0.0 { 0 } else { value.to_bits() }),
            TagValue::Bool(value) => Self::Bool(value),
            TagValue::Duration(value) => Self::Text(format!("{value}ns")),
            TagValue::Status(value) | TagValue::Kind(value) => Self::Text(value.into()),
        }
    }
}

/// A single key's row holds one value; an `ERROR_KEY` row one per `ERROR_BY`.
type RowKey = (u64, [u32; 3], u8, Vec<Option<Value>>, u32);

/// With replication, the ring whose trace owners rows record (set once by
/// an ingester at start; blocks of every tenant use it).
static RING: std::sync::OnceLock<std::sync::Arc<artemis_cluster::ring::Ring>> =
    std::sync::OnceLock::new();

pub(crate) fn set_ring(ring: std::sync::Arc<artemis_cluster::ring::Ring>) {
    let _ = RING.set(ring);
}

/// A trace's owners, packed one byte each (index + 1), first owner lowest;
/// 0 when no ring is set (counted by every read).
fn owners_of(trace: &TraceId) -> u32 {
    let Some(ring) = RING.get() else {
        return 0;
    };
    ring.owners(crate::cluster::trace_key(trace))
        .into_iter()
        .take(4)
        .enumerate()
        .fold(0, |packed, (position, owner)| {
            packed | ((owner as u32 + 1) & 0xff) << (8 * position)
        })
}

/// The owners `owners_of` packed, in ring order.
pub(crate) fn unpack_owners(packed: u32) -> impl Iterator<Item = usize> {
    (0..4)
        .map(move |position| (packed >> (8 * position)) & 0xff)
        .take_while(|byte| *byte != 0)
        .map(|byte| byte as usize - 1)
}

/// Counts a block's spans as the writer adds them.
#[derive(Default)]
pub(crate) struct Builder {
    strings: BTreeMap<String, u32>,
    rows: BTreeMap<RowKey, (u64, u64, TraceId)>,
    key_rows: [usize; ALL_KEYS],
    left_out: [bool; ALL_KEYS],
}

impl Builder {
    fn intern(&mut self, text: &str) -> u32 {
        if let Some(id) = self.strings.get(text) {
            return *id;
        }
        // Ids start at 1: 0 is ABSENT.
        let id = self.strings.len() as u32 + 1;
        self.strings.insert(text.to_owned(), id);
        id
    }

    pub(crate) fn add(&mut self, entry: &Entry) {
        let time = entry.span.start_time_unix_nano;
        let minute = time / MINUTE;
        let owners = owners_of(&entry.trace_id);
        let mut dims = [ABSENT; 3];
        for (dim, key) in dims.iter_mut().zip(DIMS) {
            *dim = match entry_value(entry, Scope::Resource, key) {
                Some(TagValue::String(text)) => self.intern(&text),
                Some(_) => NOT_TEXT,
                None => ABSENT,
            };
        }
        let values = KEYS
            .iter()
            .map(|(scope, key)| Some(vec![entry_value(entry, *scope, key).map(Value::from_tag)]));
        let compounds = COMPOUNDS.iter().map(|(_, intrinsic, wanted, by, _)| {
            matches!(
                entry_value(entry, Scope::Intrinsic, intrinsic).map(Value::from_tag),
                Some(Value::Text(value)) if value == *wanted
            )
            .then(|| {
                by.iter()
                    .map(|(scope, key)| entry_value(entry, *scope, key).map(Value::from_tag))
                    .collect::<Vec<_>>()
            })
        });
        for (index, value) in values.chain(compounds).enumerate() {
            let Some(value) = value else {
                continue;
            };
            if self.left_out[index] {
                continue;
            }
            match self.rows.entry((minute, dims, index as u8, value, owners)) {
                btree_map::Entry::Occupied(mut row) => row.get_mut().0 += 1,
                btree_map::Entry::Vacant(row) => {
                    if self.key_rows[index] >= MAX_KEY_ROWS {
                        self.left_out[index] = true;
                        continue;
                    }
                    self.key_rows[index] += 1;
                    row.insert((1, time, entry.trace_id));
                }
            }
        }
    }

    /// (kind, text, number, bits) as `Row` and `Part` hold a value.
    fn encode_value(&mut self, value: Option<Value>) -> (u32, u32, i64, u64) {
        match value {
            None => (0, 0, 0, 0),
            Some(Value::Text(text)) => (1, self.intern(&text), 0, 0),
            Some(Value::Int(value)) => (2, 0, value, 0),
            Some(Value::Float(bits)) => (3, 0, 0, bits),
            Some(Value::Bool(value)) => (4, 0, i64::from(value), 0),
        }
    }

    fn encode(mut self) -> File {
        let complete = (0..ALL_KEYS)
            .filter(|index| !self.left_out[*index])
            .fold(0u32, |mask, index| mask | 1 << index);
        let rows: Vec<RowKey> = self.rows.keys().cloned().collect();
        let mut encoded = Vec::with_capacity(rows.len());
        for key in rows {
            let (minute, dims, index, mut values, owners) = key.clone();
            if self.left_out[index as usize] {
                continue;
            }
            let (count, time, trace) = self.rows[&key];
            let mut row = Row {
                minute,
                cluster: dims[0],
                project: dims[1],
                service: dims[2],
                key: u32::from(index),
                count,
                exemplar_time: time,
                exemplar_trace: trace.to_vec(),
                owners,
                ..Row::default()
            };
            if compound(usize::from(index)).is_some() {
                row.parts = values
                    .into_iter()
                    .map(|value| {
                        let mut part = Part::default();
                        (part.kind, part.text, part.number, part.bits) = self.encode_value(value);
                        part
                    })
                    .collect();
            } else {
                (row.kind, row.text, row.number, row.bits) =
                    self.encode_value(values.pop().flatten());
            }
            encoded.push(row);
        }
        let mut strings = vec![String::new(); self.strings.len() + 1];
        for (text, id) in self.strings {
            strings[id as usize] = text;
        }
        File {
            version: VERSION,
            strings,
            rows: encoded,
            complete,
        }
    }
}

#[derive(Clone, PartialEq, Message)]
struct File {
    #[prost(uint32, tag = "1")]
    version: u32,
    /// Index 0 is unused (ABSENT).
    #[prost(string, repeated, tag = "2")]
    strings: Vec<String>,
    #[prost(message, repeated, tag = "3")]
    rows: Vec<Row>,
    /// Bit `i` set when `KEYS[i]` has every row.
    #[prost(uint32, tag = "4")]
    complete: u32,
}

#[derive(Clone, PartialEq, Message)]
struct Row {
    /// Minutes since the epoch, of the spans' start.
    #[prost(uint64, tag = "1")]
    minute: u64,
    #[prost(uint32, tag = "2")]
    cluster: u32,
    #[prost(uint32, tag = "3")]
    project: u32,
    #[prost(uint32, tag = "4")]
    service: u32,
    #[prost(uint32, tag = "5")]
    key: u32,
    /// 0 absent, 1 text, 2 int, 3 float, 4 bool.
    #[prost(uint32, tag = "6")]
    kind: u32,
    #[prost(uint32, tag = "7")]
    text: u32,
    #[prost(int64, tag = "8")]
    number: i64,
    #[prost(fixed64, tag = "9")]
    bits: u64,
    #[prost(uint64, tag = "10")]
    count: u64,
    #[prost(uint64, tag = "11")]
    exemplar_time: u64,
    #[prost(bytes = "vec", tag = "12")]
    exemplar_trace: Vec<u8>,
    /// The spans' trace owners (`owners_of`); 0: counted by every read.
    #[prost(uint32, tag = "13")]
    owners: u32,
    /// An `ERROR_KEY` row's values, one per `ERROR_BY`.
    #[prost(message, repeated, tag = "14")]
    parts: Vec<Part>,
}

/// One value of an `ERROR_KEY` row, held as `Row` holds its value.
#[derive(Clone, PartialEq, Message)]
struct Part {
    #[prost(uint32, tag = "1")]
    kind: u32,
    #[prost(uint32, tag = "2")]
    text: u32,
    #[prost(int64, tag = "3")]
    number: i64,
    #[prost(fixed64, tag = "4")]
    bits: u64,
}

pub(crate) fn path_of(block: &Path) -> PathBuf {
    block.with_extension(EXTENSION)
}

pub(crate) fn is_rollup(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == EXTENSION)
}

/// Writes `builder` beside `block`. Best effort: the rollup only saves
/// work, so a failure is logged and the block is decoded instead.
pub(crate) fn write(block: &Path, builder: Builder) {
    let target = path_of(block);
    // The block crate removes `*.writing` files a crash left behind.
    let temporary = PathBuf::from(format!("{}.writing", target.display()));
    let result = (|| -> std::io::Result<()> {
        let bytes = zstd::bulk::compress(&builder.encode().encode_to_vec(), 3)?;
        std::fs::write(&temporary, bytes)?;
        std::fs::rename(&temporary, &target)
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(&temporary);
        tracing::warn!(%error, block = %block.display(), "trace rollup not written");
    }
}

/// `write`, stamped as `version` wrote it: a rollup an older Artemis left.
#[cfg(test)]
pub(crate) fn write_as(block: &Path, builder: Builder, version: u32) {
    let mut file = builder.encode();
    file.version = version;
    if version < 4 {
        // Versions before 4 had no error rows.
        file.rows.retain(|row| row.key as usize != ERROR_KEY);
        file.complete &= !(1 << ERROR_KEY);
    }
    if version < 5 {
        // Nor client or server rows before 5.
        file.rows
            .retain(|row| ![CLIENT_KEY, SERVER_KEY].contains(&(row.key as usize)));
        file.complete &= !(1 << CLIENT_KEY | 1 << SERVER_KEY);
    }
    let bytes = zstd::bulk::compress(&file.encode_to_vec(), 3).unwrap();
    std::fs::write(path_of(block), bytes).unwrap();
}

/// Decoded rollups kept between queries (`Rollup::cached`). 512 MiB held
/// 942 blocks; rollups rewritten with every key held only 64, fewer than
/// an hour's, and each hour's query read them from disk again
/// (2026-12-06). The ingester's own memory is ~1 GiB of its 10 GiB.
/// 1.5 GiB held 425 rollups, less than a day's: every cold 24 h query
/// (Error Tracking) read them all from disk again, 5-7 s (2026-12-06).
const CACHE_BYTES: usize = 4 << 30;

type Stamp = (u64, Option<std::time::Duration>);

#[derive(Default)]
struct Cache {
    entries: std::collections::HashMap<PathBuf, (Stamp, std::sync::Arc<Rollup>, usize)>,
    order: std::collections::VecDeque<PathBuf>,
    bytes: usize,
}

static CACHE: std::sync::LazyLock<std::sync::Mutex<Cache>> =
    std::sync::LazyLock::new(Default::default);

/// Drops the kept rollup of a deleted block. Merged inputs' rollups
/// stayed until the cache's limit pushed them out: an ingester held 1 078
/// rollups for 835 blocks, 4.3 GB at the limit (2026-12-07).
pub(crate) fn forget(block: &Path) {
    let file = path_of(block);
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((_, _, gone)) = cache.entries.remove(&file) {
        cache.bytes -= gone;
        cache.order.retain(|kept| *kept != file);
    }
}

/// Bytes and entries held by the decoded-rollup cache, for `/metrics`.
pub(crate) fn cache_usage() -> (usize, usize) {
    let cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (cache.bytes, cache.entries.len())
}

/// A block's rollup, read for one query.
pub(crate) struct Rollup {
    version: u32,
    strings: Vec<String>,
    rows: Vec<Row>,
    complete: u32,
    /// Rows in minute order (as `Builder::encode` writes them), so a
    /// minute's rows are found by search rather than by reading them all:
    /// each minute of a scan read every row of every merged block of the
    /// hour (2026-12-07).
    by_minute: bool,
}

/// One rolled-up count a query reads.
pub(crate) struct Count {
    pub(crate) time: u64,
    pub(crate) value: Option<Value>,
    /// A compound row's values, one per attribute it holds (`COMPOUNDS`).
    pub(crate) parts: Vec<Option<Value>>,
    pub(crate) count: u64,
    pub(crate) exemplar: (u64, TraceId),
}

impl Rollup {
    /// `block`'s rollup, or None when it has none that can be trusted.
    pub(crate) fn read(block: &Path) -> Option<Self> {
        let file = std::fs::File::open(path_of(block)).ok()?;
        let mut compressed = Vec::new();
        file.take(MAX_BYTES).read_to_end(&mut compressed).ok()?;
        let mut decoder = zstd::stream::read::Decoder::new(compressed.as_slice()).ok()?;
        decoder.window_log_max(27).ok()?;
        let mut bytes = Vec::new();
        decoder.take(MAX_BYTES).read_to_end(&mut bytes).ok()?;
        let file = File::decode(bytes.as_slice()).ok()?;
        let valid = (1..=VERSION).contains(&file.version)
            && file.rows.iter().all(|row| {
                let text_ok = |kind: u32, text: u32| {
                    kind <= 4 && (kind != 1 || (text as usize) < file.strings.len())
                };
                let shape_ok = match compound(row.key as usize) {
                    Some((by, since)) => {
                        file.version >= since
                            && row.parts.len() == by.len()
                            && row.parts.iter().all(|part| text_ok(part.kind, part.text))
                    }
                    None => (row.key as usize) < KEYS.len() && row.parts.is_empty(),
                };
                shape_ok
                    && text_ok(row.kind, row.text)
                    && [row.cluster, row.project, row.service]
                        .iter()
                        .all(|dim| *dim == NOT_TEXT || (*dim as usize) < file.strings.len())
                    && row.exemplar_trace.len() == 16
                    && row.minute.checked_mul(MINUTE).is_some()
            });
        let by_minute = file
            .rows
            .windows(2)
            .all(|pair| pair[0].minute <= pair[1].minute);
        valid.then_some(Self {
            version: file.version,
            strings: file.strings,
            rows: file.rows,
            complete: file.complete,
            by_minute,
        })
    }

    /// `read`, through a process-wide cache of decoded rollups: a block
    /// never changes once written, and every metrics query used to read
    /// and decompress each block's file again (2.5 s for 256 blocks of the
    /// last half hour, 2026-12-05). Keyed by path and the file's length and
    /// modification time; at most `CACHE_BYTES`, oldest out first.
    pub(crate) fn cached(block: &Path) -> Option<std::sync::Arc<Self>> {
        let file = path_of(block);
        let meta = std::fs::metadata(&file).ok()?;
        let stamp = (
            meta.len(),
            meta.modified()
                .ok()
                .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok()),
        );
        {
            let cache = CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((kept_stamp, rollup, _)) = cache.entries.get(&file)
                && *kept_stamp == stamp
            {
                return Some(rollup.clone());
            }
        }
        let rollup = std::sync::Arc::new(Self::read(block)?);
        let size = rollup.size();
        if size <= CACHE_BYTES / 4 {
            let mut cache = CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((_, _, old)) = cache
                .entries
                .insert(file.clone(), (stamp, rollup.clone(), size))
            {
                cache.bytes -= old;
            } else {
                cache.order.push_back(file);
            }
            cache.bytes += size;
            while cache.bytes > CACHE_BYTES {
                let Some(oldest) = cache.order.pop_front() else {
                    break;
                };
                if let Some((_, _, gone)) = cache.entries.remove(&oldest) {
                    cache.bytes -= gone;
                }
            }
        }
        Some(rollup)
    }

    /// Bytes this rollup holds in memory, roughly.
    fn size(&self) -> usize {
        self.rows.len() * (std::mem::size_of::<Row>() + 16)
            + self
                .rows
                .iter()
                .map(|row| row.parts.len() * std::mem::size_of::<Part>())
                .sum::<usize>()
            + self.strings.iter().map(|s| s.len() + 24).sum::<usize>()
            + 64
    }

    fn value(&self, kind: u32, text: u32, number: i64, bits: u64) -> Option<Value> {
        match kind {
            1 => Some(Value::Text(self.strings[text as usize].clone())),
            2 => Some(Value::Int(number)),
            3 => Some(Value::Float(bits)),
            4 => Some(Value::Bool(number != 0)),
            _ => None,
        }
    }

    /// Written before the current version: a key added since is missing.
    pub(crate) fn outdated(&self) -> bool {
        self.version < VERSION
    }

    pub(crate) fn has(&self, key: usize) -> bool {
        self.complete & (1 << key) != 0
    }

    /// The counts of `key` for spans starting in `[from, to)` whose
    /// dimensions equal `dims` (None: any).
    pub(crate) fn counts(
        &self,
        key: usize,
        dims: &[Option<String>; 3],
        (from, to): (u64, u64),
        share: Option<&crate::cluster::Share>,
    ) -> Vec<Count> {
        // A wanted value the block never saw matches no row.
        let mut wanted = [None; 3];
        for (slot, dim) in wanted.iter_mut().zip(dims) {
            if let Some(text) = dim {
                match self.strings.iter().skip(1).position(|s| s == text) {
                    Some(index) => *slot = Some(index as u32 + 1),
                    None => return Vec::new(),
                }
            }
        }
        let rows = if self.by_minute {
            let first = self.rows.partition_point(|row| row.minute * MINUTE < from);
            let last = first + self.rows[first..].partition_point(|row| row.minute * MINUTE < to);
            &self.rows[first..last]
        } else {
            &self.rows[..]
        };
        rows.iter()
            .filter(|row| row.key as usize == key)
            .filter(|row| {
                row.owners == 0
                    || share.is_none_or(|share| share.answers_owners(unpack_owners(row.owners)))
            })
            .filter(|row| {
                let time = row.minute * MINUTE;
                time >= from && time < to
            })
            .filter(|row| {
                [row.cluster, row.project, row.service]
                    .iter()
                    .zip(&wanted)
                    .all(|(have, want)| want.is_none_or(|want| *have == want))
            })
            .map(|row| Count {
                time: row.minute * MINUTE,
                value: self.value(row.kind, row.text, row.number, row.bits),
                parts: row
                    .parts
                    .iter()
                    .map(|part| self.value(part.kind, part.text, part.number, part.bits))
                    .collect(),
                count: row.count,
                exemplar: (
                    row.exemplar_time,
                    TraceId::try_from(row.exemplar_trace.as_slice()).expect("checked on read"),
                ),
            })
            .collect()
    }
}

/// Whether a block holding spans from `min_time` to `max_time` (latest
/// end, so every start is at or before it) can be answered from minutes
/// for `[from, to)`: no span may start in a minute cut by either edge.
pub(crate) fn whole_minutes(min_time: u64, max_time: u64, (from, to): (u64, u64)) -> bool {
    let from_cut = !from.is_multiple_of(MINUTE) && min_time < from.next_multiple_of(MINUTE);
    let to_cut = !to.is_multiple_of(MINUTE) && max_time >= to - to % MINUTE;
    !from_cut && !to_cut
}
