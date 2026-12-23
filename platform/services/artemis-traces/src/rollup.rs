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
//! cache: one that is missing or torn is ignored, and the block is decoded
//! as before.
//!
//! Each key's rows are a section of their own, so a query reads the one it
//! asks for: with every key in one message a merged block's file took ~60 ms
//! and 85 MB of memory, a day of one facet 14-19 s, and 4 GiB of cache held
//! few of a day's blocks (2026-12-23). Files of versions 1 to 5, one
//! message, are rewritten in this form when read or by `repack_apart`.
//! Versions before 0.2.219 take a file of this form for a damaged one and
//! decode its block.

use std::{
    collections::{HashMap, hash_map},
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use prost::Message;

use crate::{
    engine::{Scope, TagValue, entry_value},
    model::{Entry, TraceId},
    sealed::Sealed,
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

/// Every facet of a span in one row: a facet under any filter on others (the
/// Traces page's, once something is ticked) read a day of span columns, 44 s
/// of `status=error` by method (2026-12-23). One row per name, and hardly
/// more for the rest: 1 150 a minute for all tenants where `name` has 1 010.
pub(crate) const SPAN_BY: [(Scope, &str); 10] = [
    (Scope::Resource, "service.name"),
    (Scope::Intrinsic, "name"),
    (Scope::Intrinsic, "kind"),
    (Scope::Intrinsic, "status"),
    (Scope::Span, "http.response.status_code"),
    (Scope::Span, "http.status_code"),
    (Scope::Span, "http.method"),
    (Scope::Span, "http.request.method"),
    (Scope::Resource, "deployment.environment.name"),
    (Scope::Resource, "service.version"),
];
pub(crate) const SPAN_KEY: usize = KEYS.len() + 3;

/// A call out, with its operation and how long it took: a service's calls
/// by peer or statement and their quantiles, 8-10 s for a day (2026-12-23).
pub(crate) const CALL_BY: [(Scope, &str); 18] = [
    (Scope::Resource, "service.name"),
    (Scope::Intrinsic, "name"),
    (Scope::Intrinsic, "kind"),
    (Scope::Intrinsic, "status"),
    (Scope::Span, "server.address"),
    (Scope::Span, "server.port"),
    (Scope::Span, "network.peer.address"),
    (Scope::Span, "db.system.name"),
    (Scope::Span, "db.system"),
    (Scope::Span, "db.namespace"),
    (Scope::Span, "db.name"),
    (Scope::Span, "db.operation.name"),
    (Scope::Span, "db.collection.name"),
    (Scope::Span, "messaging.system"),
    (Scope::Span, "messaging.destination.name"),
    (Scope::Span, "rpc.system"),
    (Scope::Span, "artemis.http.host"),
    (Scope::Span, "http.response.status_code"),
];
pub(crate) const CALL_KEY: usize = KEYS.len() + 4;

/// A request served, with who sent it and how long it took: an endpoint's
/// chart and quantiles, and a service's callers.
pub(crate) const REQUEST_BY: [(Scope, &str); 9] = [
    (Scope::Resource, "service.name"),
    (Scope::Intrinsic, "name"),
    (Scope::Intrinsic, "kind"),
    (Scope::Intrinsic, "status"),
    (Scope::Span, "http.response.status_code"),
    (Scope::Span, "http.status_code"),
    (Scope::Span, "client.address"),
    (Scope::Span, "network.peer.address"),
    (Scope::Span, "user_agent.original"),
];
pub(crate) const REQUEST_KEY: usize = KEYS.len() + 5;
const ALL_KEYS: usize = KEYS.len() + 6;

/// The rows of a key that hold several values at once.
pub(crate) struct Compound {
    pub(crate) key: usize,
    /// The intrinsic a span needs, and its values, to have a row.
    pub(crate) only: Option<(&'static str, &'static [&'static str])>,
    pub(crate) by: &'static [(Scope, &'static str)],
    /// The rows are apart by `power` too, their last value.
    pub(crate) power: bool,
    /// The rollup version that added them.
    since: u32,
}

/// Those with fewer rows, and the ones older files have, first.
pub(crate) const COMPOUNDS: [Compound; 6] = [
    Compound {
        key: ERROR_KEY,
        only: Some(("status", &["error"])),
        by: &ERROR_BY,
        power: false,
        since: 4,
    },
    Compound {
        key: CLIENT_KEY,
        only: Some(("kind", &["client"])),
        by: &CLIENT_BY,
        power: false,
        since: 5,
    },
    Compound {
        key: SERVER_KEY,
        only: Some(("kind", &["server"])),
        by: &SERVER_BY,
        power: false,
        since: 5,
    },
    Compound {
        key: SPAN_KEY,
        only: None,
        by: &SPAN_BY,
        power: false,
        since: 7,
    },
    Compound {
        key: CALL_KEY,
        only: Some(("kind", &["client", "producer"])),
        by: &CALL_BY,
        power: true,
        since: 7,
    },
    Compound {
        key: REQUEST_KEY,
        only: Some(("kind", &["server", "consumer"])),
        by: &REQUEST_BY,
        power: true,
        since: 7,
    },
];

/// The power-of-two bucket of a duration or a count: those in (2^p, 2^(p+1)]
/// fall in p, none below 2.
pub(crate) fn power(value: u64) -> Option<u8> {
    (value >= 2).then(|| (value - 1).ilog2() as u8)
}

fn compound(key: usize) -> Option<&'static Compound> {
    COMPOUNDS.iter().find(|compound| compound.key == key)
}

impl Compound {
    /// The values of `entry`'s row; None when it has none.
    fn values(&self, entry: &Entry) -> Option<Vec<Option<Value>>> {
        if let Some((intrinsic, wanted)) = self.only
            && !matches!(
                entry_value(entry, Scope::Intrinsic, intrinsic).map(Value::from_tag),
                Some(Value::Text(value)) if wanted.contains(&value.as_str())
            )
        {
            return None;
        }
        let mut values = Vec::with_capacity(self.by.len() + 1);
        for (scope, key) in self.by {
            values.push(entry_value(entry, *scope, key).map(Value::from_tag));
        }
        if self.power {
            let span = &entry.span;
            let duration = span
                .end_time_unix_nano
                .checked_sub(span.start_time_unix_nano);
            values.push(
                duration
                    .and_then(power)
                    .map(|power| Value::Int(i64::from(power))),
            );
        }
        Some(values)
    }
}

/// The span attributes rows are made of.
pub(crate) fn reads() -> Vec<&'static str> {
    let mut keys: Vec<_> = KEYS
        .iter()
        .chain(COMPOUNDS.iter().flat_map(|compound| compound.by))
        .filter(|(scope, _)| *scope == Scope::Span)
        .map(|(_, key)| *key)
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

/// The resource attributes a rolled-up query may select on with `=`.
pub(crate) const DIMS: [&str; 3] = ["k8s.cluster.name", "artemis.project", "service.name"];

/// Rows of one key in one block before the key is left out. At 50 000 a
/// merged block (an hour or more of minutes, times services, values and
/// the six owner pairs of RF=2) left out nearly every key, so the blocks
/// of one to three hours ago were all decoded (8 of 11 in one hour,
/// 2026-12-05). At 200 000 a block of several hours still left out the
/// likes of `http.method`, and decoding seven such blocks took 7 s of a
/// day's facet (2026-12-23). A row is about 100 bytes while it is counted,
/// and six hours of `CALL_KEY` near two million of them.
const MAX_KEY_ROWS: usize = 3_000_000;
/// Rows of all keys together before the key that would add one is left out.
const MAX_ROWS: usize = 8_000_000;
const MINUTE: u64 = 60_000_000_000;
/// 2 adds each row's trace owners (replication); 3 adds the ninth key
/// (`http.response.status_code`); 4 adds error spans' `ERROR_KEY` rows;
/// 5 adds `CLIENT_KEY` and `SERVER_KEY` rows; 6 keeps each key apart and
/// leaves out fewer; 7 adds `SPAN_KEY`, `CALL_KEY` and `REQUEST_KEY` rows.
/// Older versions are still read, and `repack_apart` counts their blocks
/// again where a key is missing (`Rollup::outdated`).
const VERSION: u32 = 7;
/// The version since which a file has a section per key.
const FIRST_SECTIONED: u32 = 6;
const EXTENSION: &str = "rlp";
/// A dimension that is absent; a non-string value is `NOT_TEXT`, which no
/// `=` on a string matches.
const ABSENT: u32 = 0;
const NOT_TEXT: u32 = u32::MAX;
/// The largest one-message file, or section, read (decoded).
const MAX_BYTES: u64 = 256 << 20;
/// Ends a file of sections, after its footer, the footer's length and its
/// checksum.
const MAGIC: &[u8; 8] = b"spanrol6";
const TRAILER: u64 = 16;
/// Bytes of a row's exemplar: the span's start and its trace ID.
const EXEMPLAR: usize = 24;

/// A group-by value as the metrics code keys it (`metrics::GroupValue`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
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

/// One key's rows while a block's spans are counted.
#[derive(Default)]
struct Counting {
    /// A single key's row has one value; a compound key's one per attribute.
    values: HashMap<Vec<Option<Value>>, u32>,
    /// (minute, dimensions, value, owners) → count, and the first span.
    rows: HashMap<[u32; 4], (u32, u64, TraceId)>,
    left_out: bool,
}

/// Counts a block's spans as the writer adds them.
#[derive(Default)]
pub(crate) struct Builder {
    /// The dimensions' texts and combinations.
    strings: HashMap<String, u32>,
    dims: HashMap<[u32; 3], u32>,
    keys: [Counting; ALL_KEYS],
    rows: usize,
}

impl Builder {
    pub(crate) fn add(&mut self, entry: &Entry) {
        let time = entry.span.start_time_unix_nano;
        let owners = owners_of(&entry.trace_id);
        let mut dims = [ABSENT; 3];
        for (dim, key) in dims.iter_mut().zip(DIMS) {
            *dim = match entry_value(entry, Scope::Resource, key) {
                Some(TagValue::String(text)) => match self.strings.get(text.as_ref()) {
                    Some(id) => *id,
                    None => {
                        // Ids start at 1: 0 is ABSENT.
                        let id = self.strings.len() as u32 + 1;
                        self.strings.insert(text.into_owned(), id);
                        id
                    }
                },
                Some(_) => NOT_TEXT,
                None => ABSENT,
            };
        }
        let next = self.dims.len() as u32;
        let dims = *self.dims.entry(dims).or_insert(next);
        let values = KEYS
            .iter()
            .map(|(scope, key)| Some(vec![entry_value(entry, *scope, key).map(Value::from_tag)]));
        let compounds = COMPOUNDS.iter().map(|compound| compound.values(entry));
        for (counting, value) in self.keys.iter_mut().zip(values.chain(compounds)) {
            let Some(value) = value else {
                continue;
            };
            if counting.left_out {
                continue;
            }
            let next = counting.values.len() as u32;
            let value = *counting.values.entry(value).or_insert(next);
            // A minute since 1970 in `u64` nanoseconds is below 2^29.
            let row = [(time / MINUTE) as u32, dims, value, owners];
            let held = counting.held();
            match counting.rows.entry(row) {
                hash_map::Entry::Occupied(mut row) => {
                    let count = &mut row.get_mut().0;
                    *count = count.saturating_add(1);
                }
                hash_map::Entry::Vacant(row) => {
                    if self.rows < MAX_ROWS && held < MAX_KEY_ROWS {
                        self.rows += 1;
                        row.insert((1, time, entry.trace_id));
                        continue;
                    }
                    self.rows -= held;
                    *counting = Counting {
                        left_out: true,
                        ..Counting::default()
                    };
                }
            }
        }
    }

    fn encode(self) -> Vec<u8> {
        let complete = (0..ALL_KEYS)
            .filter(|index| !self.keys[*index].left_out)
            .fold(0u32, |mask, index| mask | 1 << index);
        let mut strings = vec![String::new(); self.strings.len() + 1];
        for (text, id) in self.strings {
            strings[id as usize] = text;
        }
        let mut dims = vec![[ABSENT; 3]; self.dims.len()];
        for (combination, id) in self.dims {
            dims[id as usize] = combination;
        }
        let mut packer = Packer::new(VERSION, complete, strings, dims);
        for (key, counting) in self.keys.into_iter().enumerate() {
            // Rows in the order of their values, not of the map.
            let mut values: Vec<_> = counting.values.into_iter().collect();
            values.sort_unstable();
            let mut place = vec![0u32; values.len()];
            for (to, (_, from)) in values.iter().enumerate() {
                place[*from as usize] = to as u32;
            }
            let mut rows: Vec<PackedRow> = counting
                .rows
                .into_iter()
                .map(|([minute, dims, value, owners], (count, time, trace))| {
                    (
                        [minute, dims, place[value as usize], owners],
                        count,
                        time,
                        trace,
                    )
                })
                .collect();
            rows.sort_unstable_by_key(|row| row.0);
            packer.add(key, values.into_iter().map(|(value, _)| value), &rows);
        }
        packer.finish()
    }
}

impl Counting {
    fn held(&self) -> usize {
        self.rows.len()
    }
}

/// (minute, dimensions, value, owners), count, and the exemplar.
type PackedRow = ([u32; 4], u32, u64, TraceId);

/// Puts a rollup file together, one key after another.
struct Packer {
    footer: Footer,
    bytes: Vec<u8>,
}

impl Packer {
    fn new(version: u32, complete: u32, strings: Vec<String>, dims: Vec<[u32; 3]>) -> Self {
        Self {
            footer: Footer {
                version,
                complete,
                strings,
                dims: dims.into_iter().flatten().collect(),
                sections: Vec::new(),
            },
            bytes: Vec::new(),
        }
    }

    /// `key`'s section: `rows` in minute order, naming `values` by position.
    fn add(
        &mut self,
        key: usize,
        values: impl Iterator<Item = Vec<Option<Value>>>,
        rows: &[PackedRow],
    ) {
        if rows.is_empty() {
            return;
        }
        let mut strings: HashMap<String, u32> = HashMap::new();
        let mut section = Rows::default();
        for value in values.flatten() {
            let mut part = Part::default();
            (part.kind, part.text, part.number, part.bits) = match value {
                None => (0, 0, 0, 0),
                Some(Value::Text(text)) => {
                    let id = *strings.entry(text).or_insert_with_key(|text| {
                        section.strings.push(text.clone());
                        section.strings.len() as u32 - 1
                    });
                    (1, id, 0, 0)
                }
                Some(Value::Int(value)) => (2, 0, value, 0),
                Some(Value::Float(bits)) => (3, 0, 0, bits),
                Some(Value::Bool(value)) => (4, 0, i64::from(value), 0),
            };
            section.values.push(part);
        }
        for (at, ([minute, dims, value, owners], count, _, _)) in rows.iter().enumerate() {
            if section.minutes.last() != Some(minute) {
                if at > 0 {
                    section.ends.push(at as u32);
                }
                section.minutes.push(*minute);
            }
            section.dims.push(*dims);
            section.value.push(*value);
            section.owners.push(*owners);
            section.counts.push(*count);
        }
        section.ends.push(rows.len() as u32);
        let decoded = section.encode_to_vec();
        let Ok(compressed) = zstd::bulk::compress(&decoded, 3) else {
            self.footer.complete &= !(1 << key);
            return;
        };
        self.footer.sections.push(Section {
            key: key as u32,
            from: self.bytes.len() as u64,
            length: compressed.len() as u32,
            decoded: decoded.len() as u32,
            checksum: crc32fast::hash(&compressed),
            rows: rows.len() as u32,
        });
        self.bytes.extend_from_slice(&compressed);
        for (_, _, time, trace) in rows {
            self.bytes.extend_from_slice(&time.to_le_bytes());
            self.bytes.extend_from_slice(trace.as_ref());
        }
    }

    fn finish(mut self) -> Vec<u8> {
        let footer = self.footer.encode_to_vec();
        self.bytes.extend_from_slice(&footer);
        self.bytes
            .extend_from_slice(&(footer.len() as u32).to_le_bytes());
        self.bytes
            .extend_from_slice(&crc32fast::hash(&footer).to_le_bytes());
        self.bytes.extend_from_slice(MAGIC);
        self.bytes
    }
}

#[derive(Clone, PartialEq, Message)]
struct Footer {
    /// The version that counted the rows, which a file made from an older
    /// one keeps.
    #[prost(uint32, tag = "1")]
    version: u32,
    /// Bit `i` set when key `i` has every row.
    #[prost(uint32, tag = "2")]
    complete: u32,
    /// The dimensions' texts. Index 0 is unused (ABSENT).
    #[prost(string, repeated, tag = "3")]
    strings: Vec<String>,
    /// Three positions in `strings` for each combination rows have.
    #[prost(uint32, repeated, tag = "4")]
    dims: Vec<u32>,
    #[prost(message, repeated, tag = "5")]
    sections: Vec<Section>,
}

/// Where a key's rows are: `length` compressed bytes from `from`, and behind
/// them an exemplar per row, uncompressed.
#[derive(Clone, PartialEq, Message)]
struct Section {
    #[prost(uint32, tag = "1")]
    key: u32,
    #[prost(uint64, tag = "2")]
    from: u64,
    #[prost(uint32, tag = "3")]
    length: u32,
    #[prost(uint32, tag = "4")]
    decoded: u32,
    #[prost(uint32, tag = "5")]
    checksum: u32,
    #[prost(uint32, tag = "6")]
    rows: u32,
}

/// A key's rows, a value per row in each of the last four fields.
#[derive(Clone, PartialEq, Message)]
struct Rows {
    #[prost(string, repeated, tag = "1")]
    strings: Vec<String>,
    /// The values rows name by position; a compound key's take one part per
    /// attribute.
    #[prost(message, repeated, tag = "2")]
    values: Vec<Part>,
    /// The minutes that have rows, and where the rows of each end.
    #[prost(uint32, repeated, tag = "3")]
    minutes: Vec<u32>,
    #[prost(uint32, repeated, tag = "4")]
    ends: Vec<u32>,
    #[prost(uint32, repeated, tag = "5")]
    dims: Vec<u32>,
    #[prost(uint32, repeated, tag = "6")]
    value: Vec<u32>,
    /// The spans' trace owners (`owners_of`); 0: counted by every read.
    #[prost(uint32, repeated, tag = "7")]
    owners: Vec<u32>,
    #[prost(uint32, repeated, tag = "8")]
    counts: Vec<u32>,
}

/// How many values a row of `key` has.
fn width(key: usize) -> usize {
    compound(key).map_or(1, |compound| {
        compound.by.len() + usize::from(compound.power)
    })
}

impl Rows {
    fn valid(&self, key: usize, rows: usize, dims: usize) -> bool {
        let width = width(key);
        self.values.len().is_multiple_of(width)
            && self.values.iter().all(|part| {
                part.kind <= 4 && (part.kind != 1 || (part.text as usize) < self.strings.len())
            })
            && self.minutes.len() == self.ends.len()
            && self.minutes.is_sorted()
            && self.ends.is_sorted()
            && self.ends.last().is_some_and(|end| *end as usize == rows)
            && [&self.dims, &self.value, &self.owners, &self.counts]
                .iter()
                .all(|column| column.len() == rows)
            && self.dims.iter().all(|at| (*at as usize) < dims)
            && self
                .value
                .iter()
                .all(|at| (*at as usize) < self.values.len() / width)
            && self
                .minutes
                .last()
                .is_none_or(|minute| u64::from(*minute).checked_mul(MINUTE).is_some())
    }

    fn part(&self, at: usize) -> Option<Value> {
        let part = &self.values[at];
        match part.kind {
            1 => Some(Value::Text(self.strings[part.text as usize].clone())),
            2 => Some(Value::Int(part.number)),
            3 => Some(Value::Float(part.bits)),
            4 => Some(Value::Bool(part.number != 0)),
            _ => None,
        }
    }

    /// Bytes held in memory, roughly.
    fn size(&self) -> usize {
        self.values.len() * std::mem::size_of::<Part>()
            + self.strings.iter().map(|s| s.len() + 24).sum::<usize>()
            + 8 * self.minutes.len()
            + 16 * self.counts.len()
            + 256
    }
}

/// A file of versions 1 to 5: every key's rows in one compressed message.
#[derive(Clone, PartialEq, Message)]
struct OldFile {
    #[prost(uint32, tag = "1")]
    version: u32,
    /// Index 0 is unused (ABSENT).
    #[prost(string, repeated, tag = "2")]
    strings: Vec<String>,
    #[prost(message, repeated, tag = "3")]
    rows: Vec<OldRow>,
    /// Bit `i` set when `KEYS[i]` has every row.
    #[prost(uint32, tag = "4")]
    complete: u32,
}

#[derive(Clone, PartialEq, Message)]
struct OldRow {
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

/// One value of a row.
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

impl OldFile {
    fn valid(&self) -> bool {
        (1..FIRST_SECTIONED).contains(&self.version)
            && self.rows.iter().all(|row| {
                let text_ok = |kind: u32, text: u32| {
                    kind <= 4 && (kind != 1 || (text as usize) < self.strings.len())
                };
                let shape_ok = match compound(row.key as usize) {
                    Some(compound) => {
                        self.version >= compound.since
                            && row.parts.len() == compound.by.len()
                            && row.parts.iter().all(|part| text_ok(part.kind, part.text))
                    }
                    None => (row.key as usize) < KEYS.len() && row.parts.is_empty(),
                };
                shape_ok
                    && text_ok(row.kind, row.text)
                    && [row.cluster, row.project, row.service]
                        .iter()
                        .all(|dim| *dim == NOT_TEXT || (*dim as usize) < self.strings.len())
                    && row.exemplar_trace.len() == 16
                    && row.minute.checked_mul(MINUTE).is_some()
                    && row.count <= u64::from(u32::MAX)
            })
    }

    /// The same rows as a file of sections.
    fn repack(self) -> Option<Vec<u8>> {
        if !self.valid() {
            return None;
        }
        let value = |kind: u32, text: u32, number: i64, bits: u64| match kind {
            1 => Some(Value::Text(self.strings[text as usize].clone())),
            2 => Some(Value::Int(number)),
            3 => Some(Value::Float(bits)),
            4 => Some(Value::Bool(number != 0)),
            _ => None,
        };
        // The dimensions' texts are few of the file's strings.
        let mut strings = vec![String::new()];
        let mut named: HashMap<u32, u32> = HashMap::from([(ABSENT, ABSENT), (NOT_TEXT, NOT_TEXT)]);
        let mut dims: Vec<[u32; 3]> = Vec::new();
        let mut places: HashMap<[u32; 3], u32> = HashMap::new();
        let mut values: Vec<Vec<Vec<Option<Value>>>> = vec![Vec::new(); ALL_KEYS];
        let mut known: Vec<HashMap<Vec<Option<Value>>, u32>> = vec![HashMap::new(); ALL_KEYS];
        let mut rows: Vec<Vec<PackedRow>> = vec![Vec::new(); ALL_KEYS];
        for row in &self.rows {
            let key = row.key as usize;
            let combination = [row.cluster, row.project, row.service].map(|dim| {
                *named.entry(dim).or_insert_with(|| {
                    strings.push(self.strings[dim as usize].clone());
                    strings.len() as u32 - 1
                })
            });
            let place = *places.entry(combination).or_insert_with(|| {
                dims.push(combination);
                dims.len() as u32 - 1
            });
            let parts = if compound(key).is_some() {
                row.parts
                    .iter()
                    .map(|part| value(part.kind, part.text, part.number, part.bits))
                    .collect()
            } else {
                vec![value(row.kind, row.text, row.number, row.bits)]
            };
            let at = *known[key].entry(parts).or_insert_with_key(|parts| {
                values[key].push(parts.clone());
                values[key].len() as u32 - 1
            });
            rows[key].push((
                [row.minute as u32, place, at, row.owners],
                row.count as u32,
                row.exemplar_time,
                TraceId::try_from(row.exemplar_trace.as_slice()).ok()?,
            ));
        }
        let mut packer = Packer::new(self.version, self.complete, strings, dims);
        for (key, (values, mut rows)) in values.into_iter().zip(rows).enumerate() {
            rows.sort_by_key(|row| row.0[0]);
            packer.add(key, values.into_iter(), &rows);
        }
        Some(packer.finish())
    }
}

/// Puts `bytes` beside `block` as its rollup, whole or not at all.
fn place(block: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let target = path_of(block);
    // The block crate removes `*.writing` files a crash left behind. Two
    // readers may rewrite one old file at once.
    let temporary = PathBuf::from(format!(
        "{}.{}.writing",
        target.display(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let result =
        artemis_vault::write(&temporary, bytes).and_then(|()| std::fs::rename(&temporary, &target));
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// Writes `builder` beside `block`. Best effort: the rollup only saves
/// work, so a failure is logged and the block is decoded instead.
pub(crate) fn write(block: &Path, builder: Builder) {
    if let Err(error) = place(block, &builder.encode()) {
        tracing::warn!(%error, block = %block.display(), "trace rollup not written");
    }
}

/// `write`, as a `version` before 6 wrote it: a rollup an older Artemis left.
#[cfg(test)]
pub(crate) fn write_as(block: &Path, builder: Builder, version: u32) {
    let mut texts: Vec<String> = vec![String::new()];
    let mut intern = |text: &str| {
        texts.iter().skip(1).position(|t| t == text).map_or_else(
            || {
                texts.push(text.into());
                texts.len() as u32 - 1
            },
            |at| at as u32 + 1,
        )
    };
    let mut strings: Vec<_> = builder.strings.into_iter().collect();
    strings.sort_unstable_by_key(|(_, id)| *id);
    for (text, id) in &strings {
        assert_eq!(intern(text), *id);
    }
    let dims: HashMap<u32, [u32; 3]> = builder.dims.into_iter().map(|(a, b)| (b, a)).collect();
    let mut complete = 0;
    let mut rows = Vec::new();
    for (key, counting) in builder.keys.into_iter().enumerate() {
        // Versions before 4 had no error rows, those before 5 no client
        // or server rows.
        if counting.left_out || compound(key).is_some_and(|compound| version < compound.since) {
            continue;
        }
        complete |= 1 << key;
        let values: HashMap<u32, Vec<Option<Value>>> =
            counting.values.into_iter().map(|(a, b)| (b, a)).collect();
        let mut counted: Vec<_> = counting.rows.into_iter().collect();
        counted.sort_by_key(|([minute, at, value, owners], _)| {
            (*minute, dims[at], values[value].clone(), *owners)
        });
        for ([minute, at, value, owners], (count, time, trace)) in counted {
            let parts: Vec<Part> = values[&value]
                .iter()
                .map(|value| {
                    let (kind, text, number, bits) = match value {
                        None => (0, 0, 0, 0),
                        Some(Value::Text(text)) => (1, intern(text), 0, 0),
                        Some(Value::Int(value)) => (2, 0, *value, 0),
                        Some(Value::Float(bits)) => (3, 0, 0, *bits),
                        Some(Value::Bool(value)) => (4, 0, i64::from(*value), 0),
                    };
                    Part {
                        kind,
                        text,
                        number,
                        bits,
                    }
                })
                .collect();
            let [cluster, project, service] = dims[&at];
            let mut row = OldRow {
                minute: u64::from(minute),
                cluster,
                project,
                service,
                key: key as u32,
                count: u64::from(count),
                exemplar_time: time,
                exemplar_trace: trace.to_vec(),
                owners,
                ..OldRow::default()
            };
            if compound(key).is_some() {
                row.parts = parts;
            } else {
                (row.kind, row.text) = (parts[0].kind, parts[0].text);
                (row.number, row.bits) = (parts[0].number, parts[0].bits);
            }
            rows.push(row);
        }
    }
    rows.sort_by_key(|row| (row.minute, row.cluster, row.project, row.service, row.key));
    let file = OldFile {
        version,
        strings: texts,
        rows,
        complete,
    };
    let bytes = zstd::bulk::compress(&file.encode_to_vec(), 3).unwrap();
    std::fs::write(path_of(block), bytes).unwrap();
}

/// Decoded sections and footers kept between queries (`Rollup::cached`).
/// A day of all keys is a few hundred MB; whole files at 4 GiB held part of
/// one (2026-12-23).
const CACHE_BYTES: usize = 1536 << 20;

type Stamp = (u64, Option<std::time::Duration>);

#[derive(Default)]
struct Cache {
    files: HashMap<PathBuf, Arc<Rollup>>,
    /// What each file's footer and sections take, oldest first; a footer
    /// has no key and stays until its block is gone.
    order: std::collections::VecDeque<(PathBuf, usize, usize)>,
    footers: usize,
    bytes: usize,
}

static CACHE: std::sync::LazyLock<Mutex<Cache>> = std::sync::LazyLock::new(Default::default);

fn cache() -> std::sync::MutexGuard<'static, Cache> {
    CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Cache {
    fn drop_file(&mut self, file: &Path) {
        let Some(rollup) = self.files.remove(file) else {
            return;
        };
        self.footers -= rollup.size();
        let bytes = &mut self.bytes;
        self.order.retain(|(kept, _, size)| {
            let stays = kept != file;
            if !stays {
                *bytes -= size;
            }
            stays
        });
    }
}

/// Drops the kept rollup of a deleted block. Merged inputs' rollups
/// stayed until the cache's limit pushed them out: an ingester held 1 078
/// rollups for 835 blocks, 4.3 GB at the limit (2026-12-07).
pub(crate) fn forget(block: &Path) {
    cache().drop_file(&path_of(block));
}

/// Bytes and sections held by the decoded-rollup cache, for `/metrics`.
pub(crate) fn cache_usage() -> (usize, usize) {
    let cache = cache();
    (cache.bytes + cache.footers, cache.order.len())
}

/// A block's rollup: its footer, and the sections queries have asked for.
pub(crate) struct Rollup {
    file: PathBuf,
    stamp: Stamp,
    footer: Footer,
    sections: [Mutex<Option<Arc<Rows>>>; ALL_KEYS],
}

/// Of a compound row's values, those its spans are counted under; None leaves
/// them out.
pub(crate) type GroupOf<'a> = &'a dyn Fn(&[Option<Value>]) -> Option<Vec<Option<Value>>>;

/// Rolled-up spans of one value and slot that a query reads.
pub(crate) struct Count<K> {
    pub(crate) slot: K,
    pub(crate) value: Option<Value>,
    /// A compound row's values, or those `counts` was told to group by.
    pub(crate) parts: Vec<Option<Value>>,
    pub(crate) count: u64,
    /// The first of its rows, for `Rollup::exemplar`.
    pub(crate) row: usize,
}

impl Rollup {
    /// `block`'s rollup, or None when it has none that can be trusted.
    pub(crate) fn read(block: &Path) -> Option<Self> {
        let path = path_of(block);
        if !sectioned(&path) {
            let compressed = artemis_vault::read(&path, MAX_BYTES).ok()??;
            let mut decoder = zstd::stream::read::Decoder::new(compressed.as_slice()).ok()?;
            decoder.window_log_max(27).ok()?;
            let mut bytes = Vec::new();
            decoder.take(MAX_BYTES).read_to_end(&mut bytes).ok()?;
            let packed = OldFile::decode(bytes.as_slice()).ok()?.repack()?;
            // A merge may have replaced the block meanwhile, and its rollup
            // with it.
            if !block.exists() {
                return None;
            }
            place(block, &packed).ok()?;
            if !block.exists() {
                let _ = std::fs::remove_file(&path);
                return None;
            }
        }
        let file = artemis_vault::File::open(&path).ok()?;
        let meta = file.metadata().ok()?;
        let end = file.len().checked_sub(TRAILER)?;
        let mut trailer = [0; TRAILER as usize];
        file.read_exact_at(&mut trailer, end).ok()?;
        let word = |at: usize| u32::from_le_bytes(trailer[at..at + 4].try_into().expect("4 bytes"));
        if &trailer[8..] != MAGIC {
            return None;
        }
        let begin = end.checked_sub(u64::from(word(0)))?;
        let mut footer = vec![0; word(0) as usize];
        file.read_exact_at(&mut footer, begin).ok()?;
        if crc32fast::hash(&footer) != word(4) {
            return None;
        }
        let footer = Footer::decode(footer.as_slice()).ok()?;
        let valid = (1..=VERSION).contains(&footer.version)
            && footer.dims.len().is_multiple_of(3)
            && footer
                .dims
                .iter()
                .all(|dim| *dim == NOT_TEXT || (*dim as usize) < footer.strings.len())
            && footer.sections.iter().all(|section| {
                (section.key as usize) < ALL_KEYS
                    && u64::from(section.decoded) <= MAX_BYTES
                    && section
                        .from
                        .checked_add(u64::from(section.length))
                        .and_then(|at| at.checked_add(u64::from(section.rows) * EXEMPLAR as u64))
                        .is_some_and(|to| to <= begin)
            });
        valid.then(|| Self {
            file: path,
            stamp: stamp(&meta),
            footer,
            sections: Default::default(),
        })
    }

    /// `read`, through a process-wide cache: a block never changes once
    /// written, and every metrics query used to read and decompress each
    /// block's file again (2.5 s for 256 blocks of the last half hour,
    /// 2026-12-05). Keyed by path and the file's length and modification
    /// time.
    pub(crate) fn cached(block: &Path) -> Option<Arc<Self>> {
        let file = path_of(block);
        let now = stamp(&std::fs::metadata(&file).ok()?);
        if let Some(kept) = cache().files.get(&file)
            && kept.stamp == now
        {
            return Some(kept.clone());
        }
        let rollup = Arc::new(Self::read(block)?);
        let mut cache = cache();
        cache.drop_file(&file);
        cache.footers += rollup.size();
        cache.files.insert(file, rollup.clone());
        Some(rollup)
    }

    /// Bytes the footer holds in memory, roughly.
    fn size(&self) -> usize {
        self.footer
            .strings
            .iter()
            .map(|s| s.len() + 24)
            .sum::<usize>()
            + 4 * self.footer.dims.len()
            + self.footer.sections.len() * std::mem::size_of::<Section>()
            + self.file.as_os_str().len()
            + 1024
    }

    /// Counted by a version that lacks a key, or left one out that this
    /// version would keep: the block's spans must be counted again.
    pub(crate) fn outdated(&self) -> bool {
        self.footer.version < VERSION
    }

    pub(crate) fn has(&self, key: usize) -> bool {
        self.footer.complete & (1 << key) != 0
    }

    /// The file the footer came from; None once another took its place
    /// (`repack_apart`), whose sections are elsewhere.
    fn open(&self) -> Option<artemis_vault::File> {
        let file = artemis_vault::File::open(&self.file).ok()?;
        (stamp(&file.metadata().ok()?) == self.stamp).then_some(file)
    }

    fn section(&self, key: usize) -> Option<&Section> {
        self.footer
            .sections
            .iter()
            .find(|section| section.key as usize == key)
    }

    /// `key`'s rows, from the cache or the file; None when they cannot be
    /// read (the file is damaged, or gone with its block).
    fn rows(self: &Arc<Self>, key: usize, section: &Section) -> Option<Arc<Rows>> {
        let mut slot = self.sections[key]
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(rows) = slot.as_ref() {
            return Some(rows.clone());
        }
        let file = self.open()?;
        let mut compressed = vec![0; section.length as usize];
        file.read_exact_at(&mut compressed, section.from).ok()?;
        if crc32fast::hash(&compressed) != section.checksum {
            return None;
        }
        let decoded = zstd::bulk::decompress(&compressed, section.decoded as usize).ok()?;
        let rows = Rows::decode(decoded.as_slice()).ok()?;
        if !rows.valid(key, section.rows as usize, self.footer.dims.len() / 3) {
            return None;
        }
        let rows = Arc::new(rows);
        *slot = Some(rows.clone());
        // `evict` takes other slots' locks under the cache's.
        drop(slot);
        self.keep(key, rows.size());
        Some(rows)
    }

    /// Counts a section just read into the cache, and drops the oldest over
    /// its limit.
    fn keep(self: &Arc<Self>, key: usize, size: usize) {
        let mut cache = cache();
        if !cache
            .files
            .get(&self.file)
            .is_some_and(|kept| Arc::ptr_eq(kept, self))
        {
            return;
        }
        cache.order.push_back((self.file.clone(), key, size));
        cache.bytes += size;
        while cache.bytes > CACHE_BYTES {
            let Some((file, key, size)) = cache.order.pop_front() else {
                break;
            };
            cache.bytes -= size;
            if let Some(rollup) = cache.files.get(&file) {
                rollup.sections[key]
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
            }
        }
    }

    /// The counts of `key` for spans starting in `[from, to)` whose
    /// dimensions equal `dims` (None: any), joined per value and `slot` of
    /// their minute, in the order of their first rows. `group` says, of a
    /// compound row's values, those its spans are counted under, or None to
    /// leave them out; without it, all of them. None when the rows cannot be
    /// read.
    pub(crate) fn counts<K: Copy + Eq + std::hash::Hash>(
        self: &Arc<Self>,
        key: usize,
        dims: &[Option<String>; 3],
        (from, to): (u64, u64),
        share: Option<&crate::cluster::Share>,
        group: Option<GroupOf<'_>>,
        slot: impl Fn(u64) -> K,
    ) -> Option<Vec<Count<K>>> {
        let Some(section) = self.section(key) else {
            return Some(Vec::new());
        };
        // A wanted value the block never saw matches no row.
        let mut wanted = [None; 3];
        for (slot, dim) in wanted.iter_mut().zip(dims) {
            if let Some(text) = dim {
                match self.footer.strings.iter().skip(1).position(|s| s == text) {
                    Some(index) => *slot = Some(index as u32 + 1),
                    None => return Some(Vec::new()),
                }
            }
        }
        let asked: Vec<bool> = self
            .footer
            .dims
            .as_chunks::<3>()
            .0
            .iter()
            .map(|have| {
                have.iter()
                    .zip(&wanted)
                    .all(|(have, want)| want.is_none_or(|want| *have == want))
            })
            .collect();
        if !asked.contains(&true) {
            return Some(Vec::new());
        }
        let rows = self.rows(key, section)?;
        let mut answered: Vec<(u32, bool)> = Vec::new();
        let mut answers = |owners: u32| {
            if owners == 0 {
                return true;
            }
            if let Some((_, answer)) = answered.iter().find(|(known, _)| *known == owners) {
                return *answer;
            }
            let answer = share.is_none_or(|share| share.answers_owners(unpack_owners(owners)));
            answered.push((owners, answer));
            answer
        };
        let width = width(key);
        let parts = |value: u32| -> Vec<Option<Value>> {
            (value as usize * width..(value as usize + 1) * width)
                .map(|at| rows.part(at))
                .collect()
        };
        // Which group each value's rows are counted in, asked once each: a
        // step of a minute meets a value again for every one of them.
        const UNASKED: u32 = u32::MAX;
        const LEFT_OUT: u32 = u32::MAX - 1;
        let mut groups: Vec<Vec<Option<Value>>> = Vec::new();
        let mut known: HashMap<Vec<Option<Value>>, u32> = HashMap::new();
        let mut group_of = vec![UNASKED; group.map_or(0, |_| rows.values.len() / width)];
        let mut out: Vec<Count<K>> = Vec::new();
        let mut places: HashMap<(K, u32), usize> = HashMap::new();
        let first = rows
            .minutes
            .partition_point(|minute| u64::from(*minute) * MINUTE < from);
        for at in first..rows.minutes.len() {
            let time = u64::from(rows.minutes[at]) * MINUTE;
            if time >= to {
                break;
            }
            let slot = slot(time);
            let begin = if at == 0 { 0 } else { rows.ends[at - 1] };
            for row in begin as usize..rows.ends[at] as usize {
                if !asked[rows.dims[row] as usize] || !answers(rows.owners[row]) {
                    continue;
                }
                let mut value = rows.value[row];
                if let Some(group) = group {
                    let kept = &mut group_of[value as usize];
                    if *kept == UNASKED {
                        *kept = group(&parts(value)).map_or(LEFT_OUT, |group| {
                            *known.entry(group).or_insert_with_key(|group| {
                                groups.push(group.clone());
                                groups.len() as u32 - 1
                            })
                        });
                    }
                    if *kept == LEFT_OUT {
                        continue;
                    }
                    value = *kept;
                }
                let count = u64::from(rows.counts[row]);
                match places.entry((slot, value)) {
                    hash_map::Entry::Occupied(place) => out[*place.get()].count += count,
                    hash_map::Entry::Vacant(place) => {
                        place.insert(out.len());
                        let (value, parts) = if group.is_some() {
                            (None, groups[value as usize].clone())
                        } else if compound(key).is_some() {
                            (None, parts(value))
                        } else {
                            (rows.part(value as usize), Vec::new())
                        };
                        out.push(Count {
                            slot,
                            value,
                            parts,
                            count,
                            row,
                        });
                    }
                }
            }
        }
        Some(out)
    }

    /// The first span of a row `counts` named: its start and trace.
    pub(crate) fn exemplar(&self, key: usize, row: usize) -> Option<(u64, TraceId)> {
        let section = self.section(key)?;
        let mut bytes = [0; EXEMPLAR];
        let at = section.from + u64::from(section.length) + (row * EXEMPLAR) as u64;
        self.open()?.read_exact_at(&mut bytes, at).ok()?;
        Some((
            u64::from_le_bytes(bytes[..8].try_into().expect("8 bytes")),
            TraceId::try_from(&bytes[8..]).ok()?,
        ))
    }
}

fn stamp(meta: &std::fs::Metadata) -> Stamp {
    (
        meta.len(),
        meta.modified()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok()),
    )
}

/// Whether the rollup at `path` is a file of sections.
fn sectioned(path: &Path) -> bool {
    let Ok(file) = artemis_vault::File::open(path) else {
        return false;
    };
    let mut magic = [0; 8];
    file.len() >= TRAILER
        && file.read_exact_at(&mut magic, file.len() - 8).is_ok()
        && &magic == MAGIC
}

/// Threads that read the rollups of one query's blocks.
const READ_THREADS: usize = 4;

/// `read` for each of `blocks`, a few at a time, answers in their order.
pub(crate) fn each<T: Send>(
    blocks: &[Arc<Sealed>],
    read: impl Fn(&Arc<Sealed>) -> T + Sync,
) -> Vec<T> {
    let threads = READ_THREADS.min(blocks.len().div_ceil(8));
    if threads <= 1 {
        return blocks.iter().map(read).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || {
        let mut found = Vec::new();
        loop {
            let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some(block) = blocks.get(at) else {
                return found;
            };
            found.push((at, read(block)));
        }
    };
    let mut found: Vec<(usize, T)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("trace rollup read panicked"))
            .collect()
    });
    found.sort_unstable_by_key(|(at, _)| *at);
    found.into_iter().map(|(_, answer)| answer).collect()
}

/// On a thread of its own: rewrites the one-message rollups of `blocks` as
/// files of sections, newest first and half of the time, then counts again
/// the blocks whose rollup lacks a key (`Rollup::outdated`).
pub(crate) fn repack_apart(mut blocks: Vec<Arc<Sealed>>) {
    blocks.sort_by_key(|block| block.max_time);
    let spawned = std::thread::Builder::new()
        .name("trace-rollup-repack".into())
        .spawn(move || {
            let mut repacked = 0usize;
            let mut outdated = Vec::new();
            for block in blocks.iter().rev() {
                let began = std::time::Instant::now();
                let old = !sectioned(&path_of(block.path()));
                let Some(rollup) = Rollup::read(block.path()) else {
                    continue;
                };
                if rollup.outdated() {
                    outdated.push(block.clone());
                }
                if old {
                    repacked += 1;
                    std::thread::sleep(began.elapsed());
                    if repacked.is_multiple_of(1000) {
                        tracing::info!(repacked, "trace rollups repacked");
                    }
                }
            }
            if repacked > 0 {
                tracing::info!(
                    repacked,
                    outdated = outdated.len(),
                    "trace rollups repacked, all"
                );
            }
            outdated.reverse();
            crate::sealed::rewrite_outdated(&outdated);
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "trace rollups not repacked");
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

#[cfg(test)]
mod tests {
    use super::*;

    type Answer = (
        u64,
        Option<Value>,
        Vec<Option<Value>>,
        u64,
        Option<(u64, TraceId)>,
    );

    fn answers(rollup: &Arc<Rollup>, key: usize, window: (u64, u64)) -> Vec<Answer> {
        let mut out: Vec<Answer> = rollup
            .counts(key, &Default::default(), window, None, None, |time| time)
            .expect("rows")
            .into_iter()
            .map(|count| {
                let exemplar = rollup.exemplar(key, count.row);
                (count.slot, count.value, count.parts, count.count, exemplar)
            })
            .collect();
        out.sort();
        out
    }

    /// A block's spans, over several minutes, services and kinds.
    fn block(dir: &Path) -> (PathBuf, Vec<Entry>) {
        let mut entries = crate::raw::tests::entries("http.method", "server.address");
        for (at, entry) in entries.iter_mut().enumerate() {
            let start = entry.span.start_time_unix_nano + (at as u64 % 7) * MINUTE;
            entry.span.start_time_unix_nano = start;
            entry.span.end_time_unix_nano = start + 1;
        }
        let mut traces: std::collections::BTreeMap<TraceId, Vec<&Entry>> = Default::default();
        for entry in &entries {
            traces.entry(entry.trace_id).or_default().push(entry);
        }
        let policy = crate::engine::IndexPolicy::default();
        let path = crate::sealed::write(dir, "t", &traces, 1, &policy).unwrap();
        (path, entries)
    }

    fn builder(entries: &[Entry]) -> Builder {
        let mut builder = Builder::default();
        entries.iter().for_each(|entry| builder.add(entry));
        builder
    }

    /// Every key's sections say what the spans do, whole and for some of
    /// the minutes, and a file of an older version says the same once read.
    #[test]
    fn sections_count_as_the_spans_do_from_any_version() {
        let dir = tempfile::tempdir().unwrap();
        let (path, entries) = block(dir.path());
        let first = entries
            .iter()
            .map(|entry| entry.span.start_time_unix_nano)
            .min()
            .unwrap();
        let first = first - first % MINUTE;
        let new = Arc::new(Rollup::read(&path).unwrap());
        assert!(!new.outdated());
        let dir = tempfile::tempdir().unwrap();
        let (path, _) = block(dir.path());
        let replaced = Arc::new(Rollup::read(&path).unwrap());
        write_as(&path, builder(&entries), 5);
        assert!(!sectioned(&path_of(&path)));
        let old = Arc::new(Rollup::read(&path).unwrap());
        assert!(sectioned(&path_of(&path)), "rewritten when read");
        assert!(old.outdated(), "it lacks the wide rows");
        // A footer whose file was rewritten since reads nothing from it.
        let read = replaced.counts(0, &Default::default(), (0, u64::MAX), None, None, |_| ());
        assert!(read.is_none() && replaced.exemplar(0, 0).is_none());
        for window in [(0, u64::MAX), (first + MINUTE, first + 4 * MINUTE)] {
            for (key, (scope, name)) in KEYS.iter().enumerate() {
                let mut wanted: HashMap<(u64, Option<Value>), u64> = HashMap::new();
                for entry in &entries {
                    let time = entry.span.start_time_unix_nano;
                    if time >= window.0 && time < window.1 {
                        let value = entry_value(entry, *scope, name).map(Value::from_tag);
                        *wanted.entry((time - time % MINUTE, value)).or_default() += 1;
                    }
                }
                let found = answers(&new, key, window);
                assert!(!found.is_empty());
                assert_eq!(found.len(), wanted.len(), "{name}");
                for (minute, value, _, count, exemplar) in &found {
                    assert_eq!(wanted[&(*minute, value.clone())], *count, "{name}");
                    let (time, trace) = exemplar.unwrap();
                    assert!(entries.iter().any(|entry| entry.trace_id == trace
                        && entry.span.start_time_unix_nano == time
                        && time - time % MINUTE == *minute
                        && entry_value(entry, *scope, name).map(Value::from_tag) == *value));
                }
                assert_eq!(found, answers(&old, key, window), "{name}");
            }
            for compound in &COMPOUNDS {
                let key = compound.key;
                assert!(new.has(key));
                assert_eq!(old.has(key), compound.since <= 5);
                let found = answers(&new, key, window);
                if old.has(key) {
                    assert_eq!(found, answers(&old, key, window));
                }
                let mut wanted: HashMap<(u64, Vec<Option<Value>>), u64> = HashMap::new();
                for entry in &entries {
                    let time = entry.span.start_time_unix_nano;
                    if time >= window.0
                        && time < window.1
                        && let Some(values) = compound.values(entry)
                    {
                        *wanted.entry((time - time % MINUTE, values)).or_default() += 1;
                    }
                }
                assert_eq!(found.len(), wanted.len());
                for (minute, _, values, count, _) in found {
                    assert_eq!(wanted[&(minute, values)], count);
                }
            }
        }
        // One slot joins the minutes.
        let joined = new
            .counts(0, &Default::default(), (0, u64::MAX), None, None, |_| ())
            .unwrap();
        assert_eq!(
            joined.iter().map(|count| count.count).sum::<u64>(),
            entries.len() as u64
        );
        write_as(&path, builder(&entries), 4);
        assert!(Rollup::read(&path).unwrap().outdated(), "keys it lacks");
    }

    /// A damaged file is no rollup, and a damaged section no answer.
    #[test]
    fn damage_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let (path, entries) = block(dir.path());
        write(&path, builder(&entries));
        let file = path_of(&path);
        let whole = artemis_vault::read(&file, u64::MAX).unwrap().unwrap();
        let section = Rollup::read(&path).unwrap().section(0).unwrap().clone();
        let mut bytes = whole.clone();
        bytes[section.from as usize + 9] ^= 1;
        artemis_vault::write(&file, &bytes).unwrap();
        let rollup = Arc::new(Rollup::read(&path).unwrap());
        let ask = |key| rollup.counts(key, &Default::default(), (0, u64::MAX), None, None, |_| ());
        assert!(ask(0).is_none());
        assert!(ask(1).is_some());
        for at in [whole.len() - TRAILER as usize - 3, whole.len() - 12] {
            let mut bytes = whole.clone();
            bytes[at] ^= 1;
            artemis_vault::write(&file, &bytes).unwrap();
            assert!(Rollup::read(&path).is_none());
        }
        artemis_vault::write(&file, &whole[..whole.len() / 2]).unwrap();
        assert!(Rollup::read(&path).is_none());
    }

    /// The cache counts what it holds, and lets go of a deleted block's.
    #[test]
    fn the_cache_forgets_a_deleted_block() {
        let dir = tempfile::tempdir().unwrap();
        let (path, _) = block(dir.path());
        let rollup = Rollup::cached(&path).unwrap();
        assert!(Arc::ptr_eq(&rollup, &Rollup::cached(&path).unwrap()));
        for key in 0..3 {
            assert!(!answers(&rollup, key, (0, u64::MAX)).is_empty());
            assert!(rollup.sections[key].lock().unwrap().is_some());
        }
        let held = |cache: &Cache| {
            cache
                .order
                .iter()
                .filter(|(file, _, _)| *file == path_of(&path))
                .count()
        };
        assert_eq!(held(&cache()), 3);
        forget(&path);
        assert_eq!(held(&cache()), 0);
        assert!(!cache().files.contains_key(&path_of(&path)));
    }
}
