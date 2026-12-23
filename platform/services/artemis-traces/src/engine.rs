use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};

use artemis_storage::settings::Thin;
use artemis_storage::{Compression, Journal, Options, SnapshotBlock, Source, StorageError};
use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    common::v1::{KeyValue, any_value},
};
use prost::Message;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::model::{self, Entry, SpanId, TraceId};
use crate::sealed::{self, Sealed};
use crate::service_graph::Graph;

const HOUR_NS: u64 = 3_600_000_000_000;
/// The most blocks one merge reads at once.
const MERGE_INPUTS: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Model(#[from] model::Error),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("unknown trace tenant")]
    Tenant,
    #[error("conflicting span identity")]
    Conflict,
    #[error("trace resource limit: {0}")]
    Limit(&'static str),
    #[error("invalid trace configuration: {0}")]
    Config(&'static str),
}

/// Threads one query decodes block frames with. Three since the data moved
/// to dr-storage2's local disk and the pod to 6 cores (2026-12-02): the one
/// query slot at three threads leaves ingest three cores.
const QUERY_DECODE_THREADS: usize = 6;
/// Frames a query reads at a time, per thread (about 1 MiB each).
const QUERY_BATCH_FRAMES: usize = 4;
/// The same for a query the span columns answer (tens of KB each).
const QUERY_BATCH_COLUMNS: usize = 32;
/// Threads all queries together read frames with. The workers filter what
/// they read, so a scan keeps every one of them busy: without a common limit
/// a few scans at once would use up the pod's 6 cores and ingest would be
/// throttled with them, as on 2026-12-02. Five leave it one.
const ALL_DECODE_THREADS: usize = 5;
static DECODING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Threads one batch of frames may use, given back when it is read.
struct DecodeThreads(usize);

/// A part of a scan that one thread answers.
enum Job<'a> {
    Frame(&'a Sealed, u32),
    /// A group of a block's timeline.
    Group(&'a Sealed, std::sync::Arc<crate::timeline::Plan<'a>>, usize),
    /// All of a block's timeline, for a structural query.
    Traces(&'a Sealed, std::sync::Arc<crate::timeline::Plan<'a>>),
}

impl DecodeThreads {
    /// Up to `most` of those free; one when none is, so a query always goes on.
    fn take(most: usize) -> Self {
        use std::sync::atomic::Ordering::Relaxed;
        let share = |used: usize| {
            ALL_DECODE_THREADS
                .saturating_sub(used)
                .clamp(1, most.max(1))
        };
        let used = DECODING
            .try_update(Relaxed, Relaxed, |used| Some(used + share(used)))
            .unwrap_or_default();
        Self(share(used))
    }
}

impl Drop for DecodeThreads {
    fn drop(&mut self) {
        DECODING.fetch_sub(self.0, std::sync::atomic::Ordering::Relaxed);
    }
}
/// Frames a scan decodes before it asks a block for its frame times. A
/// search for ten traces finds them in its first frames, yet read the times
/// of every block in its window first: 10-47 s for 72 minutes of old, not
/// yet cached blocks (2026-12-22).
const UNTIMED_FRAMES: usize = 24;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub max_batch_bytes: usize,
    pub max_tenant_spans: usize,
    pub max_total_spans: usize,
    pub max_spans_per_trace: usize,
    pub max_tenant_bytes: usize,
    pub max_total_bytes: usize,
    pub max_tenant_partitions: usize,
    pub max_total_partitions: usize,
    pub max_wal_bytes: u64,
    pub max_query_spans: usize,
    pub max_graph_edges: usize,
    /// Seal the head into block files once it holds this many accounted
    /// bytes (or three quarters of a span limit); 0 keeps everything in the
    /// head, as before.
    pub seal_bytes: usize,
    /// Seal a trace once no span newer than this has arrived for it,
    /// measured against the newest span end the head has seen.
    pub seal_idle_secs: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_batch_bytes: 1_048_576,
            max_tenant_spans: 50_000,
            max_total_spans: 100_000,
            max_spans_per_trace: 10_000,
            max_tenant_bytes: 67_108_864,
            max_total_bytes: 134_217_728,
            max_tenant_partitions: 256,
            max_total_partitions: 2048,
            max_wal_bytes: 16_777_216,
            max_query_spans: 100_000,
            max_graph_edges: 256,
            seal_bytes: 0,
            seal_idle_secs: 30,
        }
    }
}
impl Limits {
    pub fn validate(&self) -> Result<(), Error> {
        if !(1024..=16_777_216).contains(&self.max_batch_bytes)
            || !(1..=100_000).contains(&self.max_tenant_spans)
            || !(self.max_tenant_spans..=200_000).contains(&self.max_total_spans)
            || !(1..=10_000).contains(&self.max_spans_per_trace)
            || !(1024..=134_217_728).contains(&self.max_tenant_bytes)
            || !(self.max_tenant_bytes..=268_435_456).contains(&self.max_total_bytes)
            || !(1..=512).contains(&self.max_tenant_partitions)
            || !(self.max_tenant_partitions..=2048).contains(&self.max_total_partitions)
            || !(self.max_batch_bytes as u64 + 52..=268_435_456).contains(&self.max_wal_bytes)
            || !(1..=50_000_000).contains(&self.max_query_spans)
            || !(1..=1024).contains(&self.max_graph_edges)
            || (self.seal_bytes != 0 && !(1024..=self.max_total_bytes).contains(&self.seal_bytes))
            || !(1..=86_400).contains(&self.seal_idle_secs)
        {
            return Err(Error::Config("resource bounds"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IndexPolicy {
    pub resource_attributes: Vec<String>,
    pub span_attributes: Vec<String>,
}
impl Default for IndexPolicy {
    fn default() -> Self {
        Self {
            resource_attributes: vec!["service.name".into()],
            span_attributes: vec![],
        }
    }
}
impl IndexPolicy {
    pub fn validate(&self) -> Result<(), Error> {
        for keys in [&self.resource_attributes, &self.span_attributes] {
            if keys.len() > 16
                || keys.iter().any(|key| key.is_empty() || key.len() > 256)
                || keys.iter().collect::<BTreeSet<_>>().len() != keys.len()
            {
                return Err(Error::Config("index keys"));
            }
        }
        Ok(())
    }
    fn contains(&self, filter: &Filter) -> bool {
        let keys = match filter.scope {
            Scope::Resource => &self.resource_attributes,
            Scope::Span => &self.span_attributes,
            Scope::Intrinsic => return false,
        };
        filter.any.is_empty()
            && filter.all.is_empty()
            && filter.ancestors.is_none()
            && matches!((&filter.value, filter.operator), (TagValue::String(value), Operator::Equal) if value.len() <= 256)
            && keys.contains(&filter.key)
    }
}

/// Ancestor selectors, nearest first, each with whether it must be the
/// direct parent of the span below it.
pub type Ancestry = Vec<(bool, Vec<Filter>)>;

#[derive(Clone, Debug)]
pub struct Filter {
    pub scope: Scope,
    pub key: String,
    pub operator: Operator,
    pub value: TagValue<'static>,
    /// The anchored pattern for `=~` and `!~`.
    pub pattern: Option<std::sync::Arc<regex::Regex>>,
    /// A parenthesised `||` group: the filter matches when any of these
    /// does, and `scope`/`key` are unused.
    pub any: Vec<Filter>,
    /// A parenthesised `&&` group used as one alternative of an `||` group.
    pub all: Vec<Filter>,
    /// Structural `{A} >> {B}` / `{A} > {B}`: the selectors a span's
    /// ancestors must match, nearest first, each with whether it must be the
    /// direct parent (`>`) of the span below it. Checked by `visit`, which
    /// can see the whole trace; `matches` treats it as true.
    pub ancestors: Option<std::sync::Arc<Ancestry>>,
}

impl Filter {
    pub fn new(scope: Scope, key: &str, operator: Operator, value: TagValue<'static>) -> Self {
        Self {
            scope,
            key: key.into(),
            operator,
            value,
            pattern: None,
            any: Vec::new(),
            all: Vec::new(),
            ancestors: None,
        }
    }

    /// Whether the filter reads only resource attributes, so it can be
    /// decided from a span's context alone.
    pub(crate) fn resource_only(&self) -> bool {
        self.ancestors.is_none()
            && self
                .leaves()
                .iter()
                .all(|leaf| leaf.scope == Scope::Resource && leaf.ancestors.is_none())
    }

    /// The single conditions this filter is made of.
    pub fn leaves(&self) -> Vec<&Filter> {
        if self.any.is_empty() && self.all.is_empty() {
            vec![self]
        } else {
            self.any
                .iter()
                .chain(&self.all)
                .flat_map(Filter::leaves)
                .collect()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Scope {
    Resource,
    Span,
    Intrinsic,
}

impl Scope {
    pub fn name(self) -> &'static str {
        match self {
            Self::Resource => "resource",
            Self::Span => "span",
            Self::Intrinsic => "intrinsic",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Operator {
    Equal,
    NotEqual,
    Match,
    NotMatch,
    /// `!= nil`
    Exists,
    /// `= nil`
    Missing,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
}

#[derive(Clone, Debug)]
pub enum TagValue<'a> {
    String(std::borrow::Cow<'a, str>),
    Int(i64),
    Float(f64),
    Bool(bool),
    Duration(u64),
    Status(&'static str),
    Kind(&'static str),
}

impl TagValue<'_> {
    fn cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        match (self, other) {
            (Self::String(a), Self::String(b)) => a.partial_cmp(b),
            (Self::Int(a), Self::Int(b)) => a.partial_cmp(b),
            (Self::Float(a), Self::Float(b)) => a.partial_cmp(b),
            (Self::Int(a), Self::Float(b)) => (*a as f64).partial_cmp(b),
            (Self::Float(a), Self::Int(b)) => a.partial_cmp(&(*b as f64)),
            (Self::Bool(a), Self::Bool(b)) => a.partial_cmp(b),
            (Self::Duration(a), Self::Duration(b)) => a.partial_cmp(b),
            (Self::Status(a), Self::Status(b)) | (Self::Kind(a), Self::Kind(b)) => a.partial_cmp(b),
            _ => None,
        }
    }

    fn wire(self) -> Tag {
        let (kind, value) = match self {
            Self::String(s) => ("string", s.into_owned()),
            Self::Int(i) => ("int", i.to_string()),
            Self::Float(f) => ("float", format!("{f:?}")),
            Self::Bool(b) => ("bool", b.to_string()),
            Self::Duration(ns) => ("duration", format!("{ns}ns")),
            Self::Status(s) | Self::Kind(s) => ("keyword", s.into()),
        };
        Tag { kind, value }
    }
}

/// A rollup's value as `TagValue::wire` gives it: status and kind are
/// keywords, the rest keep their type.
fn rolled_tag(value: crate::rollup::Value, scope: Scope, key: &str) -> Tag {
    use crate::rollup::Value;
    let (kind, value) = match value {
        Value::Text(text) if scope == Scope::Intrinsic && matches!(key, "status" | "kind") => {
            ("keyword", text)
        }
        Value::Text(text) => ("string", text),
        Value::Int(int) => ("int", int.to_string()),
        Value::Float(bits) => ("float", format!("{:?}", f64::from_bits(bits))),
        Value::Bool(bool) => ("bool", bool.to_string()),
    };
    Tag { kind, value }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct Tag {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub value: String,
}

#[derive(serde::Serialize)]
pub struct TagScope {
    pub name: &'static str,
    pub tags: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Accounting {
    pub spans: usize,
    pub traces: usize,
    pub bytes: usize,
    pub partitions: usize,
}

/// What `State::prepare` keeps of a batch.
struct Prepared {
    entries: Vec<Entry>,
    duplicates: usize,
    conflicts: usize,
}

#[derive(Debug, Default)]
pub struct Ingested {
    /// The WAL sequence to sync through before answering (none when the
    /// request wrote nothing).
    pub sequence: Option<u64>,
    pub persisted: usize,
    pub duplicates: usize,
    /// Spans dropped because a stored span of the same identity differs;
    /// the rest of the batch is kept.
    pub conflicts: usize,
    pub sampled_out: usize,
    pub ignored_profile_references: usize,
    pub truncated_values: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphEdge {
    pub client: String,
    pub server: String,
    pub retained_requests: u64,
    pub retained_errors: u64,
    pub retained_duration_ns: u128,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceSummary {
    #[serde(rename = "traceID")]
    pub trace_id: String,
    pub root_service_name: String,
    pub root_trace_name: String,
    pub start_time_unix_nano: String,
    pub duration_ms: u32,
    /// The spans the query matched, as Tempo returns them: at most `spss`
    /// spans with the attributes the query named, and how many matched.
    pub span_set: SpanSet,
    pub span_sets: Vec<SpanSet>,
    /// Spans and error spans in the whole trace, per service.
    pub service_stats: BTreeMap<String, ServiceStats>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SpanSet {
    pub spans: Vec<SpanSummary>,
    pub matched: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpanSummary {
    #[serde(rename = "spanID")]
    pub span_id: String,
    pub name: String,
    pub start_time_unix_nano: String,
    pub duration_nanos: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<serde_json::Value>,
}

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceStats {
    pub span_count: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub error_count: usize,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// An attribute as OTLP JSON (`{"key", "value": {"stringValue": …}}`).
fn otlp_attribute(key: &str, value: &TagValue<'_>) -> serde_json::Value {
    let value = match value {
        TagValue::String(v) => serde_json::json!({"stringValue": v}),
        TagValue::Int(v) => serde_json::json!({"intValue": v.to_string()}),
        TagValue::Float(v) => serde_json::json!({"doubleValue": v}),
        TagValue::Bool(v) => serde_json::json!({"boolValue": v}),
        TagValue::Duration(v) => serde_json::json!({"intValue": v.to_string()}),
        TagValue::Status(v) | TagValue::Kind(v) => serde_json::json!({"stringValue": v}),
    };
    serde_json::json!({"key": key, "value": value})
}

type Key = (TraceId, SpanId);
type IndexKey = (bool, String, String);
#[derive(Default)]
struct Tenant {
    traces: BTreeMap<TraceId, BTreeMap<SpanId, Entry>>,
    index: BTreeMap<IndexKey, BTreeSet<Key>>,
    partitions: BTreeMap<u64, usize>,
    accounting: Accounting,
    graph: Option<Graph>,
}

fn string_attribute<'a>(attrs: &'a [KeyValue], key: &str) -> Option<&'a str> {
    let index = attrs
        .binary_search_by(|attr| attr.key.as_str().cmp(key))
        .ok()?;
    match &attrs[index].value.as_ref()?.value {
        Some(any_value::Value::StringValue(value)) => Some(value),
        _ => None,
    }
}

const INTRINSICS: &[&str] = &["name", "duration", "status", "kind"];

/// The attribute keys a sealed block's spans carry, by scope.
pub(crate) struct BlockTagNames {
    resource: BTreeSet<String>,
    span: BTreeSet<String>,
}

/// Whether a block whose kept keys are `keys` may carry `key`: a set
/// that reached `BLOCK_TAG_NAMES_MOST` is not every key.
trait MayCarry {
    fn may_carry(&self, key: &str) -> bool;
}

impl MayCarry for BTreeSet<String> {
    fn may_carry(&self, key: &str) -> bool {
        self.len() >= BLOCK_TAG_NAMES_MOST || self.contains(key)
    }
}

/// Keys kept per scope of a block: discovery answers at most 1,000.
const BLOCK_TAG_NAMES_MOST: usize = 1000;
/// Blocks whose names are kept, oldest out.
const BLOCK_TAG_NAMES_KEPT: usize = 16_384;

#[derive(Default)]
struct TagNameCache {
    entries: std::collections::HashMap<u64, Arc<BlockTagNames>>,
    order: std::collections::VecDeque<u64>,
}

static TAG_NAME_CACHE: std::sync::LazyLock<std::sync::Mutex<TagNameCache>> =
    std::sync::LazyLock::new(Default::default);

fn keep_tag_names(id: u64, names: BlockTagNames) -> Arc<BlockTagNames> {
    let names = Arc::new(names);
    let mut cache = TAG_NAME_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.entries.insert(id, names.clone()).is_none() {
        cache.order.push_back(id);
    }
    while cache.order.len() > BLOCK_TAG_NAMES_KEPT {
        if let Some(oldest) = cache.order.pop_front() {
            cache.entries.remove(&oldest);
        }
    }
    names
}

/// Reads and keeps `block`'s keys, for the warm-up thread: a day's name
/// discovery read every block itself and ran out of its span budget
/// (2026-12-07).
pub(crate) fn warm_tag_names(block: &Arc<Sealed>) {
    let _ = block_tag_names(std::slice::from_ref(block), usize::MAX);
}

/// Keeps a merged block's keys as the union of its inputs', when every
/// input's are kept, so a merge needs no decode to answer names.
fn inherit_tag_names(merged: u64, inputs: &[Arc<Sealed>]) {
    let mut cache = TAG_NAME_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(kept) = inputs
        .iter()
        .map(|input| cache.entries.get(&input.id).cloned())
        .collect::<Option<Vec<_>>>()
    else {
        return;
    };
    let mut names = BlockTagNames {
        resource: BTreeSet::new(),
        span: BTreeSet::new(),
    };
    for input in &kept {
        for (keys, from) in [
            (&mut names.resource, &input.resource),
            (&mut names.span, &input.span),
        ] {
            keys.extend(from.iter().take(BLOCK_TAG_NAMES_MOST).cloned());
            while keys.len() > BLOCK_TAG_NAMES_MOST {
                keys.pop_last();
            }
        }
    }
    for input in inputs {
        cache.entries.remove(&input.id);
    }
    drop(cache);
    keep_tag_names(merged, names);
}

/// The keys of each of `blocks`, decoding the ones not yet kept a few in
/// parallel. Decoding more than `budget` spans fails as a search would;
/// the blocks read so far stay kept, so a retry goes further.
fn block_tag_names(
    blocks: &[Arc<Sealed>],
    budget: usize,
) -> Result<Vec<Arc<BlockTagNames>>, Error> {
    let mut found = Vec::with_capacity(blocks.len());
    let mut missing = Vec::new();
    {
        let cache = TAG_NAME_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for block in blocks {
            match cache.entries.get(&block.id) {
                Some(names) => found.push(names.clone()),
                None => missing.push(block),
            }
        }
    }
    let read = |block: &Sealed| -> Result<(BlockTagNames, usize), Error> {
        let mut names = BlockTagNames {
            resource: BTreeSet::new(),
            span: BTreeSet::new(),
        };
        let mut spans = 0;
        for frame in 0..block.frame_count() as u32 {
            // Per frame: a context freed with its frame may reappear at the
            // same address in the next.
            let mut contexts = BTreeSet::new();
            for entry in block.entries_once(frame)? {
                spans += 1;
                let mut scopes = vec![(Scope::Span, &mut names.span)];
                if contexts.insert(Arc::as_ptr(&entry.context)) {
                    scopes.push((Scope::Resource, &mut names.resource));
                }
                for (scope, keys) in scopes {
                    for attr in attributes(&entry, scope) {
                        if keys.len() < BLOCK_TAG_NAMES_MOST
                            && !keys.contains(&attr.key)
                            && tag_value(attr).is_some()
                            && crate::tempo::valid_key(&attr.key)
                        {
                            keys.insert(attr.key.clone());
                        }
                    }
                }
            }
        }
        Ok((names, spans))
    };
    let mut spent = 0usize;
    for batch in missing.chunks(QUERY_DECODE_THREADS) {
        let read: Vec<Result<(BlockTagNames, usize), Error>> = std::thread::scope(|scope| {
            let workers: Vec<_> = batch
                .iter()
                .map(|block| scope.spawn(|| read(block)))
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().expect("tag name read panicked"))
                .collect()
        });
        for (block, result) in batch.iter().zip(read) {
            let (names, spans) = result?;
            spent += spans;
            found.push(keep_tag_names(block.id, names));
        }
        if spent > budget {
            return Err(Error::Limit("search visited spans"));
        }
    }
    Ok(found)
}

fn attributes(entry: &Entry, scope: Scope) -> &[KeyValue] {
    match scope {
        Scope::Span => &entry.span.attributes,
        Scope::Resource => entry
            .context
            .value
            .resource
            .as_ref()
            .map_or(&[], |resource| &resource.attributes),
        Scope::Intrinsic => &[],
    }
}

fn tag_value(attr: &KeyValue) -> Option<TagValue<'_>> {
    Some(match attr.value.as_ref()?.value.as_ref()? {
        any_value::Value::StringValue(value) => TagValue::String(value.as_str().into()),
        any_value::Value::IntValue(value) => TagValue::Int(*value),
        any_value::Value::DoubleValue(value) if value.is_finite() => TagValue::Float(*value),
        any_value::Value::BoolValue(value) => TagValue::Bool(*value),
        _ => return None,
    })
}

pub(crate) fn status_name(code: Option<i32>) -> &'static str {
    match code {
        Some(1) => "ok",
        Some(2) => "error",
        _ => "unset",
    }
}

pub(crate) fn kind_name(kind: i32) -> &'static str {
    match kind {
        1 => "internal",
        2 => "server",
        3 => "client",
        4 => "producer",
        5 => "consumer",
        _ => "unspecified",
    }
}

pub(crate) fn entry_value<'a>(entry: &'a Entry, scope: Scope, key: &str) -> Option<TagValue<'a>> {
    if scope == Scope::Intrinsic {
        return Some(match key {
            "name" => TagValue::String(entry.span.name.as_str().into()),
            "duration" => {
                TagValue::Duration(entry.span.end_time_unix_nano - entry.span.start_time_unix_nano)
            }
            "status" => TagValue::Status(status_name(
                entry.span.status.as_ref().map(|status| status.code),
            )),
            "statusMessage" => TagValue::String(
                entry
                    .span
                    .status
                    .as_ref()
                    .map(|status| status.message.as_str())
                    .unwrap_or_default()
                    .into(),
            ),
            "kind" => TagValue::Kind(kind_name(entry.span.kind)),
            _ => return None,
        });
    }
    find_value(attributes(entry, scope), key)
}

/// A resource attribute of `context`, as `entry_value` gives it.
pub(crate) fn resource_value<'a>(
    context: &'a model::SharedContext,
    key: &str,
) -> Option<TagValue<'a>> {
    find_value(&context.value.resource.as_ref()?.attributes, key)
}

fn find_value<'a>(attrs: &'a [KeyValue], key: &str) -> Option<TagValue<'a>> {
    let index = attrs
        .binary_search_by(|attr| attr.key.as_str().cmp(key))
        .ok()?;
    tag_value(&attrs[index])
}

impl Filter {
    pub(crate) fn matches(&self, entry: &Entry) -> bool {
        if self.ancestors.is_some() {
            return true;
        }
        if !self.any.is_empty() {
            return self.any.iter().any(|filter| filter.matches(entry));
        }
        if !self.all.is_empty() {
            return self.all.iter().all(|filter| filter.matches(entry));
        }
        self.accepts(entry_value(entry, self.scope, &self.key))
    }

    /// Whether this single condition holds for `value`, the span's for its key.
    pub(crate) fn accepts(&self, value: Option<TagValue<'_>>) -> bool {
        use std::cmp::Ordering::{Equal, Greater, Less};
        match self.operator {
            Operator::Exists => return value.is_some(),
            Operator::Missing => return value.is_none(),
            Operator::Match | Operator::NotMatch => {
                let Some(TagValue::String(text)) = value else {
                    return false;
                };
                let found = self
                    .pattern
                    .as_ref()
                    .is_some_and(|pattern| pattern.is_match(&text));
                return found == matches!(self.operator, Operator::Match);
            }
            _ => {}
        }
        let Some(value) = value else {
            return false;
        };
        matches!(
            (self.operator, value.cmp(&self.value)),
            (Operator::Equal, Some(Equal))
                | (Operator::NotEqual, Some(Less | Greater))
                | (Operator::Less, Some(Less))
                | (Operator::LessEqual, Some(Less | Equal))
                | (Operator::Greater, Some(Greater))
                | (Operator::GreaterEqual, Some(Greater | Equal))
        )
    }
}

/// Whether `entry`'s ancestors satisfy a structural chain (nearest first).
/// Walks at most 256 parents, which also stops on a parent cycle.
pub(crate) fn ancestors_match(
    spans: &BTreeMap<SpanId, Entry>,
    entry: &Entry,
    chain: &[(bool, Vec<Filter>)],
) -> bool {
    let Some(((direct, filters), rest)) = chain.split_first() else {
        return true;
    };
    let mut current = entry;
    for _ in 0..256 {
        let Some(parent) = <[u8; 8]>::try_from(current.span.parent_span_id.as_slice())
            .ok()
            .and_then(|id| spans.get(&id))
        else {
            return false;
        };
        if filters.iter().all(|filter| filter.matches(parent))
            && ancestors_match(spans, parent, rest)
        {
            return true;
        }
        if *direct {
            return false;
        }
        current = parent;
    }
    false
}

pub fn attribute<'a>(entry: &'a Entry, resource: bool, key: &str) -> Option<&'a str> {
    if resource {
        string_attribute(&entry.context.value.resource.as_ref()?.attributes, key)
    } else {
        string_attribute(&entry.span.attributes, key)
    }
}

pub(crate) fn index_keys(entry: &Entry, policy: &IndexPolicy) -> Vec<IndexKey> {
    let mut keys = Vec::new();
    for (resource, names) in [
        (true, &policy.resource_attributes),
        (false, &policy.span_attributes),
    ] {
        for name in names {
            if let Some(value) = attribute(entry, resource, name)
                && value.len() <= 256
            {
                keys.push((resource, name.clone(), value.into()));
            }
        }
    }
    keys
}

struct State {
    tenants: BTreeMap<String, Tenant>,
    floor: u64,
    /// The latest span end the head has held.
    newest: u64,
    /// The idle cut of the last search for idle traces.
    idle_checked: u64,
    total_spans: usize,
    total_bytes: usize,
    partitions: BTreeMap<u64, usize>,
}
impl State {
    fn new(tenants: &[String]) -> Result<Self, Error> {
        if tenants.is_empty()
            || tenants.len() > 32
            || tenants.iter().collect::<BTreeSet<_>>().len() != tenants.len()
            || tenants.iter().any(|name| {
                name.is_empty()
                    || name.len() > 64
                    || !name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
            })
        {
            return Err(Error::Config("tenant IDs"));
        }
        Ok(Self {
            tenants: tenants
                .iter()
                .map(|tenant| (tenant.clone(), Tenant::default()))
                .collect(),
            floor: 0,
            newest: 0,
            idle_checked: 0,
            total_spans: 0,
            total_bytes: 0,
            partitions: BTreeMap::new(),
        })
    }
    fn prepare(
        &self,
        tenant: &str,
        entries: Vec<Entry>,
        limits: &Limits,
        indexes: &IndexPolicy,
    ) -> Result<Prepared, Error> {
        let target = self.tenants.get(tenant).ok_or(Error::Tenant)?;
        let mut incoming: BTreeMap<Key, Entry> = BTreeMap::new();
        let mut duplicates = 0;
        let mut conflicts = 0;
        let mut trace_additions: BTreeMap<TraceId, usize> = BTreeMap::new();
        let mut new_partitions = BTreeSet::new();
        let mut bytes = 0;
        for mut entry in entries {
            if entry.span.end_time_unix_nano < self.floor {
                return Err(model::Error::Invalid("span precedes retention floor").into());
            }
            let key = (entry.trace_id, entry.span_id);
            let existing = target
                .traces
                .get(&key.0)
                .and_then(|trace| trace.get(&key.1))
                .or_else(|| incoming.get(&key));
            if let Some(existing) = existing {
                if existing.context.encoded != entry.context.encoded
                    || existing.span.encode_to_vec() != entry.span.encode_to_vec()
                {
                    // The first stored version wins; one bad span id (an SDK
                    // reusing ids, a resend with other attributes) no longer
                    // costs the whole batch.
                    conflicts += 1;
                    continue;
                }
                duplicates += 1;
                continue;
            }
            for (_, key, value) in index_keys(&entry, indexes) {
                entry.charge += 512 + key.len() + value.len();
            }
            bytes += entry.charge;
            *trace_additions.entry(key.0).or_default() += 1;
            new_partitions.insert(entry.span.end_time_unix_nano / HOUR_NS);
            incoming.insert(key, entry);
        }
        if target.accounting.spans + incoming.len() > limits.max_tenant_spans
            || self.total_spans + incoming.len() > limits.max_total_spans
            || target.accounting.bytes + bytes > limits.max_tenant_bytes
            || self.total_bytes + bytes > limits.max_total_bytes
        {
            return Err(Error::Limit("span/accounted bytes"));
        }
        for (trace, count) in trace_additions {
            if target.traces.get(&trace).map_or(0, BTreeMap::len) + count
                > limits.max_spans_per_trace
            {
                return Err(Error::Limit("spans per trace"));
            }
        }
        if target.partitions.len()
            + new_partitions
                .iter()
                .filter(|part| !target.partitions.contains_key(part))
                .count()
            > limits.max_tenant_partitions
            || self.partitions.len()
                + new_partitions
                    .iter()
                    .filter(|part| !self.partitions.contains_key(part))
                    .count()
                > limits.max_total_partitions
        {
            return Err(Error::Limit("time partitions"));
        }
        Ok(Prepared {
            entries: incoming.into_values().collect(),
            duplicates,
            conflicts,
        })
    }
    fn apply(
        &mut self,
        tenant: &str,
        entries: Vec<Entry>,
        indexes: &IndexPolicy,
        max_graph_edges: usize,
    ) {
        let target = self.tenants.get_mut(tenant).expect("prepared tenant");
        for entry in entries {
            self.newest = self.newest.max(entry.span.end_time_unix_nano);
            let key = (entry.trace_id, entry.span_id);
            for index in index_keys(&entry, indexes) {
                target.index.entry(index).or_default().insert(key);
            }
            let partition = entry.span.end_time_unix_nano / HOUR_NS;
            *target.partitions.entry(partition).or_default() += 1;
            *self.partitions.entry(partition).or_default() += 1;
            target.accounting.spans += 1;
            self.total_spans += 1;
            target.accounting.bytes += entry.charge;
            self.total_bytes += entry.charge;
            let trace = target.traces.entry(entry.trace_id).or_default();
            if let Some(graph) = &mut target.graph {
                graph.insert(trace, &entry, max_graph_edges);
            }
            trace.insert(entry.span_id, entry);
        }
        target.accounting.traces = target.traces.len();
        target.accounting.partitions = target.partitions.len();
    }
    /// Drops sealed traces from the head, taking back only their own
    /// postings, partitions and charges: a rebuild of the whole head on
    /// every seal held the lock for seconds (5–11 s a seal on the hub,
    /// 2026-12-02).
    fn remove_traces(&mut self, tenant: &str, ids: &[TraceId], indexes: &IndexPolicy) {
        let Some(target) = self.tenants.get_mut(tenant) else {
            return;
        };
        for id in ids {
            let Some(trace) = target.traces.remove(id) else {
                continue;
            };
            for (span_id, entry) in &trace {
                let key = (*id, *span_id);
                for index in index_keys(entry, indexes) {
                    if let std::collections::btree_map::Entry::Occupied(mut postings) =
                        target.index.entry(index)
                    {
                        postings.get_mut().remove(&key);
                        if postings.get().is_empty() {
                            postings.remove();
                        }
                    }
                }
                let part = entry.span.end_time_unix_nano / HOUR_NS;
                for partitions in [&mut target.partitions, &mut self.partitions] {
                    if let std::collections::btree_map::Entry::Occupied(mut count) =
                        partitions.entry(part)
                    {
                        *count.get_mut() -= 1;
                        if *count.get() == 0 {
                            count.remove();
                        }
                    }
                }
                target.accounting.spans -= 1;
                target.accounting.bytes -= entry.charge;
                self.total_spans -= 1;
                self.total_bytes -= entry.charge;
            }
        }
        target.accounting.traces = target.traces.len();
        target.accounting.partitions = target.partitions.len();
        if let Some(graph) = &mut target.graph {
            graph.prune(&target.traces);
        }
    }
    fn prune(&mut self, floor: u64, indexes: &IndexPolicy) {
        self.floor = floor;
        self.total_spans = 0;
        self.total_bytes = 0;
        self.partitions.clear();
        for target in self.tenants.values_mut() {
            target.index.clear();
            target.partitions.clear();
            target.accounting = Accounting::default();
            target.traces.retain(|_, trace| {
                trace.retain(|_, entry| entry.span.end_time_unix_nano >= floor);
                !trace.is_empty()
            });
            if let Some(graph) = &mut target.graph {
                graph.prune(&target.traces);
            }
            for (trace_id, trace) in &target.traces {
                for (span_id, entry) in trace {
                    let key = (*trace_id, *span_id);
                    for index in index_keys(entry, indexes) {
                        target.index.entry(index).or_default().insert(key);
                    }
                    let part = entry.span.end_time_unix_nano / HOUR_NS;
                    *target.partitions.entry(part).or_default() += 1;
                    *self.partitions.entry(part).or_default() += 1;
                    target.accounting.spans += 1;
                    target.accounting.bytes += entry.charge;
                }
            }
            target.accounting.traces = target.traces.len();
            target.accounting.partitions = target.partitions.len();
            self.total_spans += target.accounting.spans;
            self.total_bytes += target.accounting.bytes;
        }
    }
}

#[derive(Clone, PartialEq, Message)]
struct Record {
    #[prost(uint32, tag = "1")]
    version: u32,
    #[prost(string, tag = "2")]
    tenant: String,
    #[prost(message, optional, tag = "3")]
    batch: Option<ExportTraceServiceRequest>,
    #[prost(uint64, optional, tag = "4")]
    floor: Option<u64>,
}

/// A span read from the head (borrowed) or a sealed block (owned).
pub(crate) enum Held<'a> {
    Borrowed(&'a Entry),
    Owned(Box<Entry>),
}

impl std::ops::Deref for Held<'_> {
    type Target = Entry;
    fn deref(&self) -> &Entry {
        match self {
            Self::Borrowed(entry) => entry,
            Self::Owned(entry) => entry,
        }
    }
}

/// Which spans the sealed blocks hold, for replay and seals. Frames' span
/// keys are kept between seals (up to `MAX_FRAMES`, least recently used
/// out): consecutive seals ask about the same recent blocks, and decoding
/// their frames anew was most of a seal's time (2026-12-02).
#[derive(Default)]
struct Covered {
    frames: HashMap<(u64, u32), (u64, Vec<Key>)>,
    tick: u64,
    decoded: usize,
}

impl Covered {
    /// About 40 KiB each: a frame is 1 MiB of encoded spans.
    const MAX_FRAMES: usize = 4096;

    fn contains(
        &mut self,
        blocks: Option<&Vec<Arc<Sealed>>>,
        entry: &Entry,
    ) -> Result<bool, Error> {
        self.tick += 1;
        for block in blocks.into_iter().flatten() {
            // A block holds a span only within its own time span; checking
            // the rest would decode frames for bloom false positives.
            if entry.span.start_time_unix_nano < block.min_time
                || entry.span.end_time_unix_nano > block.max_time
            {
                continue;
            }
            for frame in block.frames_of(&entry.trace_id) {
                let slot = match self.frames.entry((block.id, frame)) {
                    std::collections::hash_map::Entry::Occupied(slot) => slot.into_mut(),
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        self.decoded += 1;
                        slot.insert((0, block.span_keys(frame)?))
                    }
                };
                slot.0 = self.tick;
                if slot
                    .1
                    .binary_search(&(entry.trace_id, entry.span_id))
                    .is_ok()
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Drops the least recently used frames past `MAX_FRAMES`.
    fn trim(&mut self) {
        if self.frames.len() <= Self::MAX_FRAMES {
            return;
        }
        let mut used: Vec<u64> = self.frames.values().map(|(tick, _)| *tick).collect();
        let cut = self.frames.len() - Self::MAX_FRAMES;
        let (_, oldest_kept, _) = used.select_nth_unstable(cut);
        let oldest_kept = *oldest_kept;
        self.frames.retain(|_, (tick, _)| *tick >= oldest_kept);
    }
}

/// What reads need: the head, the sealed blocks and the policies. The
/// engine owns one; `Engine::snapshot` copies the part of the head a read
/// touches with shared handles to the blocks, so the read itself runs
/// without the engine's lock.
pub struct Reader {
    state: State,
    limits: Limits,
    indexes: IndexPolicy,
    /// Sealed blocks per tenant, oldest seal first.
    sealed: BTreeMap<String, Vec<Arc<Sealed>>>,
}

/// Copies taken under the engine lock (`Engine::snapshot_parts`), turned
/// into a `Reader` without it.
pub struct Snapshot {
    tenant: String,
    entries: Vec<Entry>,
    floor: u64,
    newest: u64,
    limits: Limits,
    indexes: IndexPolicy,
    sealed: Vec<Arc<Sealed>>,
}

impl Snapshot {
    pub fn build(self) -> Result<Reader, Error> {
        let mut state = State::new(std::slice::from_ref(&self.tenant))?;
        state.floor = self.floor;
        state.newest = self.newest;
        state.apply(
            &self.tenant,
            self.entries,
            &self.indexes,
            self.limits.max_graph_edges,
        );
        Ok(Reader {
            state,
            limits: self.limits,
            indexes: self.indexes,
            sealed: BTreeMap::from([(self.tenant, self.sealed)]),
        })
    }
}

pub struct Engine {
    journal: Journal,
    covered: Covered,
    view: Reader,
    sampling_ppm: u32,
    root: PathBuf,
    /// Tenant hours whose merge failed, left as they are until a restart:
    /// one that cannot be merged must not keep the others from it.
    unmergeable: BTreeSet<(String, u64)>,
    /// The same for hours that could not be thinned.
    unthinnable: BTreeSet<(String, u64)>,
}

impl std::ops::Deref for Engine {
    type Target = Reader;
    fn deref(&self) -> &Reader {
        &self.view
    }
}

impl std::ops::DerefMut for Engine {
    fn deref_mut(&mut self) -> &mut Reader {
        &mut self.view
    }
}

/// Adds the time `visit` spends on sealed blocks to `ROLL_STATS`, on
/// every return.
struct BlockVisitTimer(std::time::Instant);

impl Drop for BlockVisitTimer {
    fn drop(&mut self) {
        crate::metrics::spent(&crate::metrics::ROLL_STATS.block_visit_us, self.0);
    }
}

impl Reader {
    pub fn trace(
        &self,
        tenant: &str,
        trace: TraceId,
    ) -> Result<Option<ExportTraceServiceRequest>, Error> {
        self.trace_near(tenant, trace, (0, u64::MAX))
    }

    /// `trace`, from the blocks whose time overlaps `near` only.
    pub fn trace_near(
        &self,
        tenant: &str,
        trace: TraceId,
        near: (u64, u64),
    ) -> Result<Option<ExportTraceServiceRequest>, Error> {
        let entries = self.trace_spans_near(tenant, &trace, near)?;
        if entries.is_empty() {
            return Ok(None);
        }
        let estimate: usize = entries
            .values()
            .map(|entry| entry.span.encoded_len() + entry.context.encoded.len() + 128)
            .sum();
        // 8 MiB refused big traces in the trace view (2026-12-03).
        if estimate > 64 << 20 {
            return Err(Error::Limit("trace response construction bytes"));
        }
        Ok(Some(model::pack(entries.values().map(|entry| &**entry))))
    }

    /// A trace's spans from the head and every sealed block that may hold
    /// it; a span held twice (a resend after its trace was sealed) once.
    #[cfg(test)]
    fn trace_spans(
        &self,
        tenant: &str,
        trace: &TraceId,
    ) -> Result<BTreeMap<SpanId, Held<'_>>, Error> {
        self.trace_spans_near(tenant, trace, (0, u64::MAX))
    }

    /// A trace's spans from the head and from the blocks whose time overlaps
    /// `near` (nanoseconds). A search summary asks only near its window: one
    /// lookup across every block (1,117 on the hub) took ~0.8 s, so 50 rows
    /// took 40 s (2026-12-03).
    fn trace_spans_near(
        &self,
        tenant: &str,
        trace: &TraceId,
        near: (u64, u64),
    ) -> Result<BTreeMap<SpanId, Held<'_>>, Error> {
        let target = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
        let mut spans: BTreeMap<SpanId, Held<'_>> = target
            .traces
            .get(trace)
            .into_iter()
            .flatten()
            .map(|(id, entry)| (*id, Held::Borrowed(entry)))
            .collect();
        let frames: Vec<(&Sealed, u32)> = self
            .sealed
            .get(tenant)
            .into_iter()
            .flatten()
            .filter(|block| {
                block.max_time >= self.state.floor
                    && block.max_time >= near.0
                    && block.min_time <= near.1
            })
            .flat_map(|block| block.frames_of(trace).map(move |frame| (&**block, frame)))
            .collect();
        // Most of these frames do not hold the trace (`Sealed::trace_in`).
        let next = std::sync::atomic::AtomicUsize::new(0);
        let work = || -> Vec<(usize, Result<Vec<Entry>, Error>)> {
            let mut found = Vec::new();
            loop {
                let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((block, frame)) = frames.get(at) else {
                    return found;
                };
                found.push((at, block.trace_in(*frame, trace)));
            }
        };
        let threads = QUERY_DECODE_THREADS.min(frames.len().div_ceil(8));
        let mut found = if threads <= 1 {
            work()
        } else {
            std::thread::scope(|scope| {
                let workers: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
                workers
                    .into_iter()
                    .flat_map(|worker| worker.join().expect("trace lookup panicked"))
                    .collect()
            })
        };
        // In block order: of a span held twice the first is kept.
        found.sort_by_key(|(at, _)| *at);
        for (_, entries) in found {
            for entry in entries? {
                if entry.span.end_time_unix_nano >= self.state.floor {
                    spans
                        .entry(entry.span_id)
                        .or_insert(Held::Owned(Box::new(entry)));
                }
            }
        }
        Ok(spans)
    }
    /// Where the last `search_summaries` on this thread spent its time.
    pub fn last_search_split() -> SearchSplit {
        SEARCH_SPLIT.with(std::cell::Cell::get)
    }

    /// What the head and the sealed blocks near `near` know of `traces`,
    /// from the blocks' summary files. A block without one has the frames
    /// holding a wanted trace decoded, each once for all of them; those
    /// spans count against `max_query_spans`.
    fn summaries_near(
        &self,
        tenant: &str,
        traces: &[TraceId],
        near: (u64, u64),
    ) -> Result<BTreeMap<TraceId, crate::summary::Summary>, Error> {
        use crate::summary::{Builder, Summary};
        type Found = Result<(Vec<(TraceId, Summary)>, usize, usize), Error>;
        let target = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
        let floor = self.state.floor;
        let summarize = |entries: &mut dyn Iterator<Item = &Entry>| {
            let mut builders: BTreeMap<TraceId, Builder> = BTreeMap::new();
            for entry in entries {
                builders.entry(entry.trace_id).or_default().add(entry);
            }
            builders
                .into_iter()
                .filter_map(|(trace, builder)| Some((trace, builder.finish(trace)?)))
                .collect::<Vec<_>>()
        };
        let read = |block: &Sealed| -> Found {
            let wanted: Vec<TraceId> = traces
                .iter()
                .filter(|trace| !block.frames_of(trace).is_empty())
                .copied()
                .collect();
            if wanted.is_empty() {
                return Ok((Vec::new(), 0, 0));
            }
            if let Some(found) = crate::summary::read(block.path(), &wanted) {
                return Ok((found, 0, 0));
            }
            let frames: BTreeSet<u32> = wanted
                .iter()
                .flat_map(|trace| block.frames_of(trace))
                .collect();
            let mut entries = Vec::new();
            for &frame in &frames {
                entries.extend(block.entries(frame)?.into_iter().filter(|entry| {
                    wanted.contains(&entry.trace_id) && entry.span.end_time_unix_nano >= floor
                }));
            }
            Ok((summarize(&mut entries.iter()), frames.len(), entries.len()))
        };
        let blocks: Vec<&Sealed> = self
            .sealed
            .get(tenant)
            .into_iter()
            .flatten()
            .map(|block| &**block)
            .filter(|block| {
                block.max_time >= floor && block.max_time >= near.0 && block.min_time <= near.1
            })
            .collect();
        let mut out: BTreeMap<TraceId, Summary> = BTreeMap::new();
        let mut join = |found: Vec<(TraceId, Summary)>| {
            for (trace, summary) in found {
                match out.entry(trace) {
                    std::collections::btree_map::Entry::Occupied(mut kept) => {
                        kept.get_mut().join(summary);
                    }
                    std::collections::btree_map::Entry::Vacant(slot) => {
                        slot.insert(summary);
                    }
                }
            }
        };
        join(summarize(
            &mut traces
                .iter()
                .filter_map(|trace| target.traces.get(trace))
                .flat_map(BTreeMap::values),
        ));
        // A few threads, as `visit_except` decodes (QUERY_DECODE_THREADS).
        let next = std::sync::atomic::AtomicUsize::new(0);
        let work = || -> Vec<Found> {
            let mut found = Vec::new();
            while let Some(block) =
                blocks.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
            {
                found.push(read(block));
            }
            found
        };
        let threads = QUERY_DECODE_THREADS.min(blocks.len().div_ceil(8));
        let results: Vec<Found> = if threads <= 1 {
            work()
        } else {
            std::thread::scope(|scope| {
                let workers: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
                workers
                    .into_iter()
                    .flat_map(|worker| worker.join().expect("trace summary read panicked"))
                    .collect()
            })
        };
        let mut remaining = self.limits.max_query_spans;
        let mut decoded = 0;
        for result in results {
            let (found, frames, spans) = result?;
            decoded += frames;
            remaining = remaining
                .checked_sub(spans)
                .ok_or(Error::Limit("search summary visited spans"))?;
            join(found);
        }
        FETCHED_FRAMES.with(|count| count.set(decoded));
        Ok(out)
    }

    pub fn search(
        &self,
        tenant: &str,
        filters: &[Filter],
        start: u64,
        end: u64,
        limit: usize,
    ) -> Result<Vec<TraceId>, Error> {
        if filters.len() > 16
            || filters.iter().any(|filter| {
                filter.key.len() > 256
                    || matches!(&filter.value, TagValue::String(value) if value.len() > 4096)
            })
            || start > end
            || !(1..=1000).contains(&limit)
        {
            return Err(model::Error::Invalid("search bounds").into());
        }
        let mut traces = BTreeSet::new();
        self.visit(tenant, filters, start, end, Some(&[]), |entry| {
            traces.insert(entry.trace_id);
            traces.len() < limit
        })?;
        Ok(traces.into_iter().collect())
    }

    pub(crate) fn visit(
        &self,
        tenant: &str,
        filters: &[Filter],
        start: u64,
        end: u64,
        reads: Option<&[&str]>,
        visit: impl FnMut(&Entry) -> bool,
    ) -> Result<(), Error> {
        self.visit_except(tenant, filters, start, end, &BTreeSet::new(), reads, visit)
    }

    /// Whether the head may hold a span `block` holds. `visit` skips a
    /// sealed span the head also holds (a resend), which a rollup cannot:
    /// such a block is decoded instead. A block with no more traces than
    /// the head is tested exactly, its span IDs (kept in memory) against
    /// the head, as is every block sealed from the head; asking a block's
    /// bloom for every head trace let false positives mark nearly every
    /// recent block shared, and cost a second a query on its own
    /// (2026-12-05). A larger merged block checks the frames its bloom
    /// points at by span ID, unless that is more than a quarter of them.
    pub(crate) fn head_may_share(&self, tenant: &str, block: &Sealed) -> bool {
        let Some(target) = self.state.tenants.get(tenant) else {
            return false;
        };
        if target.traces.is_empty() {
            return false;
        }
        let holds = |trace: &TraceId, span: &SpanId| {
            target
                .traces
                .get(trace)
                .is_some_and(|head| head.contains_key(span))
        };
        let stats = &crate::metrics::ROLL_STATS;
        let note = |counter: &std::sync::atomic::AtomicU64| {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            true
        };
        // A block sealed from the head (level 0) is small and recent, the
        // ones a head can share; its IDs are read once and kept. 0.2.133
        // tested only blocks with no more traces than the query's head,
        // and the bloom path still marked 177 of 396 recent blocks shared,
        // all by overflow, while the exact test found none (2026-12-05).
        if block.level == 0 || block.traces <= target.traces.len() as u64 {
            return match block.all_span_keys() {
                Ok(keys) => {
                    keys.iter().any(|(trace, span)| holds(trace, span)) && note(&stats.exact_shared)
                }
                Err(_) => note(&stats.exact_error),
            };
        }
        let most = block.frame_count().div_ceil(4);
        let mut frames = BTreeSet::new();
        for trace in target.traces.keys() {
            frames.extend(block.frames_of(trace));
            if frames.len() > most {
                return note(&stats.bloom_overflow);
            }
        }
        frames.into_iter().any(|frame| {
            block.span_keys(frame).map_or(true, |keys| {
                keys.iter().any(|(trace, span)| holds(trace, span))
            })
        }) && note(&stats.bloom_shared)
    }

    /// The sealed blocks `visit` reads for `[start, end]`.
    pub(crate) fn blocks_between(&self, tenant: &str, start: u64, end: u64) -> Vec<Arc<Sealed>> {
        let start = start.max(self.state.floor);
        self.sealed
            .get(tenant)
            .into_iter()
            .flatten()
            .filter(|block| block.overlaps(start, end))
            .cloned()
            .collect()
    }

    /// `visit`, without the sealed blocks whose `Sealed::id` is in `skip`
    /// (their spans were counted from their rollups). `reads` names the span
    /// attributes `visit` takes from an entry, None for any of them: an entry
    /// may come without its others, its events and its links (`columns`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn visit_except(
        &self,
        tenant: &str,
        filters: &[Filter],
        start: u64,
        end: u64,
        skip: &BTreeSet<u64>,
        reads: Option<&[&str]>,
        mut visit: impl FnMut(&Entry) -> bool,
    ) -> Result<(), Error> {
        let target = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
        let indexed = filters
            .iter()
            .filter(|filter| self.indexes.contains(filter))
            .map(|filter| {
                let TagValue::String(value) = &filter.value else {
                    unreachable!()
                };
                target.index.get(&(
                    filter.scope == Scope::Resource,
                    filter.key.clone(),
                    value.to_string(),
                ))
            })
            .min_by_key(|set| set.map_or(0, BTreeSet::len));
        let candidates: Box<dyn Iterator<Item = &Entry> + '_> = match indexed {
            // No head span has the value; sealed blocks may.
            Some(None) => Box::new(std::iter::empty()),
            Some(Some(keys)) => {
                Box::new(keys.iter().map(|(trace, span)| &target.traces[trace][span]))
            }
            None => Box::new(target.traces.values().flat_map(|spans| spans.values())),
        };
        let head_began = std::time::Instant::now();
        for (visited, entry) in candidates.enumerate() {
            if visited >= self.limits.max_query_spans {
                return Err(Error::Limit("search visited spans"));
            }
            if entry.span.start_time_unix_nano <= end
                && entry.span.end_time_unix_nano >= start
                && filters.iter().all(|filter| filter.matches(entry))
                && filters.iter().all(|filter| {
                    filter.ancestors.as_ref().is_none_or(|chain| {
                        target
                            .traces
                            .get(&entry.trace_id)
                            .is_some_and(|spans| ancestors_match(spans, entry, chain))
                    })
                })
                && !visit(entry)
            {
                return Ok(());
            }
        }
        crate::metrics::spent(&crate::metrics::ROLL_STATS.head_visit_us, head_began);
        let _blocks_time = BlockVisitTimer(std::time::Instant::now());
        // Sealed blocks: frames from the smallest posting of the indexed
        // filters, decoded one at a time; a span the head also holds (a
        // resend) is skipped.
        let indexed: Vec<(bool, &str, &str)> = filters
            .iter()
            .filter(|filter| self.indexes.contains(filter))
            .filter_map(|filter| match &filter.value {
                TagValue::String(value) => Some((
                    filter.scope == Scope::Resource,
                    filter.key.as_str(),
                    value.as_ref(),
                )),
                _ => None,
            })
            .collect();
        let start = start.max(self.state.floor);
        // Spans the filters refuse are not decoded where their bytes already
        // say so (`raw`). A structural query needs whole traces, but only
        // those with a span for each selector of its chain.
        let chains: Vec<&Ancestry> = filters
            .iter()
            .filter_map(|filter| filter.ancestors.as_deref())
            .collect();
        let sieve = crate::raw::Sieve::new(filters, (start, end));
        let links: Vec<crate::raw::Sieve> = chains
            .iter()
            .flat_map(|chain| chain.iter())
            .map(|(_, filters)| crate::raw::Sieve::new(filters, (0, u64::MAX)))
            .chain((!chains.is_empty()).then(|| crate::raw::Sieve::new(filters, (start, end))))
            .collect();
        // The span columns answer first, where a block has them.
        let scan = crate::columns::Scan::new(
            if chains.is_empty() {
                vec![(filters, (start, end))]
            } else {
                chains
                    .iter()
                    .flat_map(|chain| chain.iter())
                    .map(|(_, filters)| (filters.as_slice(), (0, u64::MAX)))
                    .chain([(filters, (start, end))])
                    .collect()
            },
            !chains.is_empty(),
            reads,
        );
        let accepts = |entry: &Entry| {
            entry.span.start_time_unix_nano <= end
                && entry.span.end_time_unix_nano >= start
                && filters.iter().all(|filter| filter.matches(entry))
        };
        let mut remaining = self.limits.max_query_spans;
        // Frames are found as they are read: a search that stops early asks
        // nothing of the blocks after it. A block with a timeline is asked a
        // group of it at a time, or whole by a structural query, and for
        // frames only where the timeline cannot say it all.
        let links_direct: Vec<Vec<bool>> = chains
            .iter()
            .map(|chain| chain.iter().map(|(direct, _)| *direct).collect())
            .collect();
        let given = std::cell::Cell::new(0usize);
        let mut jobs = self
            .sealed
            .get(tenant)
            .into_iter()
            .flatten()
            .filter(|block| block.overlaps(start, end) && !skip.contains(&block.id))
            .flat_map(|block| -> Box<dyn Iterator<Item = Job<'_>> + '_> {
                if let Some(plan) = crate::timeline::Plan::new(block, &scan, &links_direct) {
                    let frame = move |frame: u32| Job::Frame(block, frame);
                    if !scan.complete {
                        if let Some(frames) = plan.frames() {
                            return Box::new(frames.into_iter().map(frame));
                        }
                    } else {
                        let plan = std::sync::Arc::new(plan);
                        let whole = plan.whole().to_vec().into_iter().map(frame);
                        if !chains.is_empty() {
                            return Box::new(
                                std::iter::once(Job::Traces(block, plan)).chain(whole),
                            );
                        }
                        let groups = plan.groups().into_iter();
                        return Box::new(
                            groups
                                .map(move |group| Job::Group(block, plan.clone(), group))
                                .chain(whole),
                        );
                    }
                }
                // A window narrower than the block reads only the frames
                // holding a trace that meets it.
                let narrow = block.narrow(start, end);
                let mut times = narrow.then(|| block.cached_times()).flatten().map(Some);
                let given = &given;
                let frames = block
                    .matching(&indexed, start, end)
                    .into_iter()
                    .filter(move |&frame| {
                        if !narrow || (times.is_none() && given.get() < UNTIMED_FRAMES) {
                            return true;
                        }
                        times
                            .get_or_insert_with(|| block.frame_times().ok())
                            .as_ref()
                            .is_none_or(|times| times.meets(frame, start, end))
                    })
                    .inspect(|_| given.set(given.get() + 1))
                    .map(move |frame| Job::Frame(block, frame));
                Box::new(frames)
            });
        // Decoded and filtered in the workers: only spans that match come
        // back, in span-ID order. One thread filtering for six left them
        // waiting: 2 of 6 cores busy through a 16 s query (2026-12-23).
        let read = |block: &Sealed, frame: u32| -> Result<(Vec<Entry>, usize), Error> {
            let columns = match scan.frame(block, frame) {
                Some(crate::columns::Found::Spans(spans, looked)) => Some((spans, looked)),
                Some(crate::columns::Found::Read) | None => None,
            };
            let (mut found, looked) = if chains.is_empty() {
                match columns {
                    // Filtered already.
                    Some(answer) => answer,
                    None => {
                        let (mut found, looked) = block.sifted(frame, &sieve)?;
                        found.retain(accepts);
                        (found, looked)
                    }
                }
            } else {
                let (entries, looked) = match columns {
                    Some(answer) => answer,
                    None => block.sifted_traces(frame, &links)?,
                };
                let mut traces: BTreeMap<TraceId, BTreeMap<SpanId, Entry>> = BTreeMap::new();
                for entry in entries {
                    traces
                        .entry(entry.trace_id)
                        .or_default()
                        .insert(entry.span_id, entry);
                }
                let found = traces
                    .values()
                    .flat_map(|spans| {
                        spans.values().filter(|entry| {
                            accepts(entry)
                                && chains
                                    .iter()
                                    .all(|chain| ancestors_match(spans, entry, chain))
                        })
                    })
                    .cloned()
                    .collect();
                (found, looked)
            };
            found.sort_by_key(|entry| (entry.span_id, entry.trace_id));
            Ok((found, looked))
        };
        // Rows a timeline refuses cost little, so only the spans it gives
        // count as visited. One that cannot be read gives way to the frames.
        let decode = |job: &Job<'_>| -> Result<(Vec<Entry>, usize), Error> {
            let (block, whole, found, starts) = match job {
                Job::Frame(block, frame) => return read(block, *frame),
                Job::Group(block, plan, group) => {
                    (block, plan.whole(), plan.spans(*group), plan.starts(*group))
                }
                Job::Traces(block, plan) => (block, plan.whole(), plan.traces(), (0, u64::MAX)),
            };
            let mut found = match found {
                Some(found) => found,
                None => {
                    let mut found = Vec::new();
                    for frame in 0..block.frame_count() as u32 {
                        if !whole.contains(&frame) {
                            found.extend(read(block, frame)?.0);
                        }
                    }
                    found.retain(|entry| {
                        (starts.0..=starts.1).contains(&entry.span.start_time_unix_nano)
                    });
                    found
                }
            };
            found.sort_by_key(|entry| (entry.span_id, entry.trace_id));
            let looked = found.len();
            Ok((found, looked))
        };
        // Frames are read in parallel, a batch at a time, and visited in
        // order. Batches start at one frame and double, so a search that
        // stops early reads little more than it returns. Within a batch a
        // free thread takes the next frame.
        // At 8, two Traces-page queries took the 4-core pod's whole CPU
        // quota and throttled ingest to a stop (2026-12-02); see
        // QUERY_DECODE_THREADS. server::QUERY_THREADS bounds the queries.
        let threads = QUERY_DECODE_THREADS;
        let most = if scan.complete {
            QUERY_BATCH_COLUMNS
        } else {
            QUERY_BATCH_FRAMES
        };
        let mut batch = 1;
        loop {
            let now: Vec<Job<'_>> = jobs.by_ref().take(batch).collect();
            if now.is_empty() {
                break;
            }
            batch = (batch * 2).min(threads * most);
            let next = std::sync::atomic::AtomicUsize::new(0);
            let work = || {
                let mut done = Vec::new();
                loop {
                    let at = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(job) = now.get(at) else {
                        return done;
                    };
                    done.push((at, decode(job)));
                }
            };
            let workers = DecodeThreads::take(threads.min(now.len()));
            let mut decoded = if workers.0 == 1 {
                work()
            } else {
                std::thread::scope(|scope| {
                    let workers: Vec<_> = (0..workers.0).map(|_| scope.spawn(work)).collect();
                    workers
                        .into_iter()
                        .flat_map(|worker| worker.join().expect("frame decode panicked"))
                        .collect()
                })
            };
            drop(workers);
            decoded.sort_by_key(|(at, _)| *at);
            for (_, entries) in decoded {
                let (entries, looked) = entries?;
                remaining = remaining
                    .checked_sub(looked)
                    .ok_or(Error::Limit("search visited spans"))?;
                for entry in &entries {
                    if !target
                        .traces
                        .get(&entry.trace_id)
                        .is_some_and(|head| head.contains_key(&entry.span_id))
                        && !visit(entry)
                    {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn tag_names(
        &self,
        tenant: &str,
        discovery: &crate::tempo::Discovery,
        scopes: &[Scope],
    ) -> Result<Vec<TagScope>, Error> {
        let mut names: Vec<_> = scopes
            .iter()
            .map(|scope| TagScope {
                name: scope.name(),
                tags: BTreeSet::new(),
            })
            .collect();
        let mut resource_contexts = BTreeSet::new();
        let mut stale = 0;
        // Without filters, a sealed block answers from the keys it carries,
        // read once per block: an hour of span names decoded every span
        // each time (18 s, 2026-12-07). Only the head is visited.
        let mut skip = BTreeSet::new();
        if discovery.filters.is_empty() {
            let blocks = self.blocks_between(tenant, discovery.start, discovery.end);
            for block_names in block_tag_names(&blocks, self.limits.max_query_spans)? {
                for (&scope, result) in scopes.iter().zip(&mut names) {
                    let keys = match scope {
                        Scope::Resource => &block_names.resource,
                        Scope::Span => &block_names.span,
                        _ => continue,
                    };
                    for key in keys {
                        if result.tags.len() >= discovery.limit {
                            break;
                        }
                        result.tags.insert(key.clone());
                    }
                }
            }
            skip.extend(blocks.iter().map(|block| block.id));
        }
        self.visit_except(
            tenant,
            &discovery.filters,
            discovery.start,
            discovery.end,
            &skip,
            None,
            |entry| {
                let mut added = false;
                for (&scope, result) in scopes.iter().zip(&mut names) {
                    if result.tags.len() >= discovery.limit {
                        continue;
                    }
                    if scope == Scope::Intrinsic {
                        let previous = result.tags.len();
                        result.tags.extend(
                            INTRINSICS
                                .iter()
                                .take(discovery.limit)
                                .map(|key| (*key).into()),
                        );
                        added |= result.tags.len() > previous;
                    } else {
                        if scope == Scope::Resource
                            && !resource_contexts.insert(std::sync::Arc::as_ptr(&entry.context))
                        {
                            continue;
                        }
                        for attr in attributes(entry, scope) {
                            if !result.tags.contains(&attr.key)
                                && tag_value(attr).is_some()
                                && crate::tempo::valid_key(&attr.key)
                            {
                                added |= result.tags.insert(attr.key.clone());
                                if result.tags.len() == discovery.limit {
                                    break;
                                }
                            }
                        }
                    }
                }
                stale = if added { 0 } else { stale + 1 };
                discovery.max_stale.is_none_or(|limit| stale < limit)
                    && !names
                        .iter()
                        .all(|result| result.tags.len() >= discovery.limit)
            },
        )?;
        Ok(names)
    }

    pub(crate) fn tag_values(
        &self,
        tenant: &str,
        discovery: &crate::tempo::Discovery,
        scopes: &[Scope],
        key: &str,
    ) -> Result<BTreeSet<Tag>, Error> {
        self.tag_values_with(tenant, discovery, scopes, key, true)
    }

    /// `tag_values`, with the values of sealed blocks read from their
    /// rollups when `rolled` and every scope's key is a rollup key: a day's
    /// `resource.service.name` values decoded every span (17 s, 2026-12-07).
    pub(crate) fn tag_values_with(
        &self,
        tenant: &str,
        discovery: &crate::tempo::Discovery,
        scopes: &[Scope],
        key: &str,
        rolled: bool,
    ) -> Result<BTreeSet<Tag>, Error> {
        let mut values = BTreeSet::new();
        // Each scope's rollup key; a scope without one (the span scope of an
        // unscoped `service.name`) is answered from a block's rollup only
        // when the block's kept keys show none of its spans carry `key`:
        // unscoped `service.name` values decoded every span (15 s,
        // 2026-12-07).
        let keys: Option<Vec<Option<usize>>> = (discovery.filters.is_empty()
            && discovery.max_stale.is_none())
        .then(|| {
            scopes
                .iter()
                .map(|scope| {
                    crate::rollup::KEYS
                        .iter()
                        .position(|(s, k)| s == scope && *k == key)
                })
                .collect::<Vec<_>>()
        })
        .filter(|keys| {
            keys.iter().any(Option::is_some)
                && keys.iter().zip(scopes).all(|(index, scope)| {
                    index.is_some() || matches!(scope, Scope::Resource | Scope::Span)
                })
        });
        // Spans starting in `[start, end]`, widened to whole minutes when
        // rollups can answer: a discovery has no use for the seconds, and
        // each edge minute decoded every block that reaches into it, which
        // blocks stretched by late spans all do (7 s of the 7.5, 2026-12-07).
        // The whole minutes answer from the rollups of the blocks they cover.
        const MINUTE: u64 = 60_000_000_000;
        let (start, end) = (discovery.start, discovery.end.saturating_add(1));
        let range = match keys {
            Some(_) => (
                start - start % MINUTE,
                end.checked_next_multiple_of(MINUTE).unwrap_or(end),
            ),
            None => (start, end),
        };
        let keys = keys.filter(|_| rolled);
        // Whole minutes already when widened; one visit otherwise, since
        // each part visits every block it reaches.
        let parts = match keys {
            Some(_) => crate::metrics::minute_parts(range),
            None => vec![range],
        };
        let mut resource_contexts = BTreeSet::new();
        let mut stale = 0;
        let mut stopped = false;
        for (from, to) in parts {
            if stopped {
                break;
            }
            let mut skip = BTreeSet::new();
            if let Some(keys) = &keys {
                let mut blocks = self.blocks_between(tenant, from, to - 1);
                blocks.retain(|block| {
                    crate::rollup::whole_minutes(block.min_time, block.max_time, (from, to))
                });
                let read = |block: &Arc<Sealed>| {
                    let rollup = crate::rollup::Rollup::cached(block.path())?;
                    if !keys.iter().flatten().all(|key| rollup.has(*key)) {
                        return None;
                    }
                    keys.iter()
                        .map(|key| match key {
                            Some(key) => rollup.counts(
                                *key,
                                &Default::default(),
                                (from, to),
                                None,
                                None,
                                |_| (),
                            ),
                            None => Some(Vec::new()),
                        })
                        .collect::<Option<Vec<_>>>()
                };
                for blocks in blocks.chunks(64) {
                    for (block, counts) in blocks.iter().zip(crate::rollup::each(blocks, read)) {
                        let Some(counts) = counts else {
                            continue;
                        };
                        if keys.iter().any(Option::is_none) {
                            let names = block_tag_names(
                                std::slice::from_ref(block),
                                self.limits.max_query_spans,
                            )?;
                            let carries = keys.iter().zip(scopes).any(|(index, scope)| {
                                index.is_none()
                                    && match scope {
                                        Scope::Resource => &names[0].resource,
                                        _ => &names[0].span,
                                    }
                                    .may_carry(key)
                            });
                            if carries {
                                continue;
                            }
                        }
                        for (counts, &scope) in counts.into_iter().zip(scopes) {
                            for value in counts.into_iter().filter_map(|count| count.value) {
                                values.insert(rolled_tag(value, scope, key));
                                if values.len() >= discovery.limit {
                                    return Ok(values);
                                }
                            }
                        }
                        skip.insert(block.id);
                    }
                }
            }
            let reads = [key];
            let reads = Some(reads.as_slice());
            self.visit_except(
                tenant,
                &discovery.filters,
                from,
                to - 1,
                &skip,
                reads,
                |entry| {
                    let time = entry.span.start_time_unix_nano;
                    if time < from || time >= to {
                        return true;
                    }
                    let mut added = false;
                    for &scope in scopes {
                        if scope == Scope::Resource
                            && !resource_contexts.insert(std::sync::Arc::as_ptr(&entry.context))
                        {
                            continue;
                        }
                        if let Some(value) = entry_value(entry, scope, key) {
                            added |= values.insert(value.wire());
                            if values.len() >= discovery.limit {
                                stopped = true;
                                return false;
                            }
                        }
                    }
                    stale = if added { 0 } else { stale + 1 };
                    stopped = discovery.max_stale.is_some_and(|limit| stale >= limit);
                    !stopped
                },
            )?;
        }
        Ok(values)
    }
    pub fn search_summaries(
        &self,
        tenant: &str,
        search: &crate::tempo::Search,
    ) -> Result<Vec<TraceSummary>, Error> {
        let crate::tempo::Search {
            filters,
            start,
            end,
            limit,
            spans_per_span_set,
            select,
        } = search;
        let (start, end, limit, spans_per_span_set) = (*start, *end, *limit, *spans_per_span_set);
        if filters.len() > 16 || start > end || !(1..=1000).contains(&limit) {
            return Err(model::Error::Invalid("search bounds").into());
        }
        // Matched spans per trace, in the order found. The scan stops once
        // `limit` traces are found, as the trace-only search did, so a trace
        // reached through an index may count fewer matches than it has.
        // The attributes returned on matched spans: those the query compared
        // and those it selected, once each, in the order named.
        let mut named: Vec<(Scope, &str)> = Vec::new();
        for (scope, key) in filters
            .iter()
            .flat_map(Filter::leaves)
            .map(|filter| (filter.scope, filter.key.as_str()))
            .chain(select.iter().map(|(scope, key)| (*scope, key.as_str())))
        {
            if scope != Scope::Intrinsic && !named.contains(&(scope, key)) {
                named.push((scope, key));
            }
        }
        let describe = |entry: &Entry| SpanSummary {
            span_id: entry.span_id.iter().map(|b| format!("{b:02x}")).collect(),
            name: entry.span.name.clone(),
            start_time_unix_nano: entry.span.start_time_unix_nano.to_string(),
            duration_nanos: entry
                .span
                .end_time_unix_nano
                .saturating_sub(entry.span.start_time_unix_nano)
                .to_string(),
            attributes: named
                .iter()
                .filter_map(|(scope, key)| {
                    entry_value(entry, *scope, key).map(|value| otlp_attribute(key, &value))
                })
                .collect(),
        };
        let mut matched: BTreeMap<TraceId, SpanSet> = BTreeMap::new();
        let began = std::time::Instant::now();
        let reads: Vec<&str> = named
            .iter()
            .filter(|(scope, _)| *scope == Scope::Span)
            .map(|(_, key)| *key)
            .collect();
        self.visit(tenant, filters, start, end, Some(&reads), |entry| {
            if matched.len() < limit || matched.contains_key(&entry.trace_id) {
                let set = matched.entry(entry.trace_id).or_insert_with(|| SpanSet {
                    spans: Vec::new(),
                    matched: 0,
                });
                set.matched += 1;
                if set.spans.len() < spans_per_span_set {
                    set.spans.push(describe(entry));
                }
            }
            matched.len() < limit
        })?;
        let mut summaries = Vec::with_capacity(matched.len());
        // A trace found in the window rarely reaches an hour past it.
        const NEAR: u64 = 3_600 * 1_000_000_000;
        let near = (start.saturating_sub(NEAR), end.saturating_add(NEAR));
        let ids: Vec<TraceId> = matched.keys().copied().collect();
        let visited = began.elapsed();
        let mut found = self.summaries_near(tenant, &ids, near)?;
        SEARCH_SPLIT.with(|split| {
            split.set(SearchSplit {
                visit: visited,
                fetch: began.elapsed() - visited,
                fetched_frames: FETCHED_FRAMES.with(std::cell::Cell::get),
            })
        });
        for (id, span_set) in matched {
            // A trace whose root span was never sent (its parent is in a
            // browser, a proxy or another system) is named by its earliest
            // span whose parent it lacks: the Traces list showed "-" for
            // every DemoShop trace entering through the gateway
            // (2026-12-07).
            let summary = found.remove(&id).unwrap_or_default();
            let root = summary.named().cloned().unwrap_or_default();
            summaries.push(TraceSummary {
                trace_id: id.iter().map(|byte| format!("{byte:02x}")).collect(),
                root_service_name: root.service,
                root_trace_name: root.name,
                start_time_unix_nano: summary.start.to_string(),
                duration_ms: u32::try_from(summary.end.saturating_sub(summary.start) / 1_000_000)
                    .unwrap_or(u32::MAX),
                span_sets: vec![span_set.clone()],
                span_set,
                service_stats: summary
                    .services
                    .into_iter()
                    .map(|service| {
                        let stats = ServiceStats {
                            span_count: service.spans as usize,
                            error_count: service.errors as usize,
                        };
                        (service.name, stats)
                    })
                    .collect(),
            });
        }
        Ok(summaries)
    }
}

impl Engine {
    /// A read's view, taken under the engine's lock: copies of the head
    /// traces with a span in `[start, end]` (only `trace`, whatever its
    /// time, when given) and shared handles to the tenant's sealed blocks.
    /// Blocks are immutable and an open block stays readable after
    /// retention or a merge deletes its file, so the read runs unlocked.
    pub fn snapshot(
        &self,
        tenant: &str,
        range: (u64, u64),
        trace: Option<TraceId>,
    ) -> Result<Reader, Error> {
        self.snapshot_parts(tenant, range, trace)?.build()
    }

    /// The part of `snapshot` that needs the lock: only the copies. The
    /// caller builds the read's indexes (`Snapshot::build`) after letting
    /// go of it, since indexing a full head takes far longer than copying
    /// it and every write waits on this lock.
    pub fn snapshot_parts(
        &self,
        tenant: &str,
        (start, end): (u64, u64),
        trace: Option<TraceId>,
    ) -> Result<Snapshot, Error> {
        let source = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
        let mut entries = Vec::new();
        match trace {
            Some(id) => entries.extend(
                source
                    .traces
                    .get(&id)
                    .into_iter()
                    .flat_map(|spans| spans.values().cloned()),
            ),
            None => {
                for spans in source.traces.values() {
                    if spans.values().any(|entry| {
                        entry.span.start_time_unix_nano <= end
                            && entry.span.end_time_unix_nano >= start
                    }) {
                        entries.extend(spans.values().cloned());
                    }
                }
            }
        }
        Ok(Snapshot {
            tenant: tenant.to_owned(),
            entries,
            floor: self.state.floor,
            newest: self.state.newest,
            limits: self.limits.clone(),
            indexes: self.indexes.clone(),
            sealed: self.sealed.get(tenant).cloned().unwrap_or_default(),
        })
    }

    pub fn open(
        path: &Path,
        tenants: &[String],
        limits: Limits,
        indexes: IndexPolicy,
        sampling_ppm: u32,
    ) -> Result<Self, Error> {
        limits.validate()?;
        indexes.validate()?;
        if sampling_ppm > 1_000_000 {
            return Err(Error::Config("sampling parts per million"));
        }
        let mut state = State::new(tenants)?;
        let mut checkpoint_control = false;
        let mut sealed = BTreeMap::new();
        for tenant in tenants {
            sealed.insert(tenant.clone(), sealed::open_all(path, tenant)?);
        }
        for blocks in sealed.values() {
            sealed::warm(blocks.clone());
            crate::rollup::repack_apart(blocks.clone());
            crate::columns::fill_apart(blocks.clone());
        }
        let mut covered = Covered::default();
        let journal = Journal::open(
            path.into(),
            "traces",
            Options {
                max_record_bytes: limits.max_batch_bytes,
                max_wal_bytes: limits.max_wal_bytes,
                max_segment_bytes: limits.max_batch_bytes,
                max_segments: 16_384,
                compression: Compression::Zstd,
            },
            |replay| {
                let record = Record::decode(replay.payload)
                    .map_err(|_| StorageError::Corrupt("trace record protobuf"))?;
                if record.version != 1 {
                    return Err(StorageError::Corrupt("trace record version"));
                }
                match (record.batch, record.floor) {
                    (None, Some(floor))
                        if record.tenant.is_empty()
                            && floor >= state.floor
                            && !checkpoint_control
                            && matches!(replay.source, Source::Snapshot { partition: 0, .. }) =>
                    {
                        checkpoint_control = true;
                        state.prune(floor, &indexes)
                    }
                    (Some(batch), None) => {
                        if matches!(replay.source, Source::Snapshot { .. }) && !checkpoint_control {
                            return Err(StorageError::Corrupt("missing trace checkpoint control"));
                        }
                        let normalized = model::normalize_stored(batch)
                            .map_err(|_| StorageError::Corrupt("invalid stored spans"))?;
                        if normalized.entries.is_empty()
                            || normalized.ignored_profile_references != 0
                        {
                            return Err(StorageError::Corrupt("noncanonical stored trace record"));
                        }
                        if let Source::Snapshot { partition, .. } = replay.source
                            && normalized.entries.iter().any(|entry| {
                                entry.span.end_time_unix_nano / HOUR_NS != partition as u64
                            })
                        {
                            return Err(StorageError::Corrupt("trace partition mismatch"));
                        }
                        // Spans a block holds are sealed (seals do not
                        // checkpoint the journal).
                        let held = state.tenants.get(&record.tenant);
                        let mut entries = Vec::with_capacity(normalized.entries.len());
                        for entry in normalized.entries {
                            // Seals do not checkpoint, so the WAL may hold a
                            // span resent after its trace was sealed more
                            // than once: the first copy stands.
                            if held
                                .and_then(|tenant| tenant.traces.get(&entry.trace_id))
                                .is_some_and(|spans| spans.contains_key(&entry.span_id))
                            {
                                continue;
                            }
                            // Any block holding the span sealed it: a resend
                            // after its seal, which the next seal left out,
                            // is newer than that block's `through`.
                            if !covered
                                .contains(sealed.get(&record.tenant), &entry)
                                .map_err(|_| StorageError::Corrupt("sealed trace block"))?
                            {
                                entries.push(entry);
                            }
                        }
                        if entries.is_empty() {
                            return Ok(());
                        }
                        let normalized = model::Normalized {
                            entries,
                            ignored_profile_references: 0,
                            truncated_values: 0,
                        };
                        let Prepared {
                            entries,
                            duplicates,
                            conflicts,
                        } = state
                            .prepare(&record.tenant, normalized.entries, &limits, &indexes)
                            .map_err(|error| {
                                StorageError::Corrupt(match error {
                                    Error::Limit(what) => what,
                                    Error::Conflict => "stored trace conflicts",
                                    _ => "stored trace state exceeds policy or conflicts",
                                })
                            })?;
                        if duplicates != 0 {
                            return Err(StorageError::Corrupt("duplicate stored spans"));
                        }
                        if conflicts != 0 {
                            return Err(StorageError::Corrupt("stored trace conflicts"));
                        }
                        state.apply(&record.tenant, entries, &indexes, limits.max_graph_edges);
                    }
                    _ => return Err(StorageError::Corrupt("invalid trace record operation")),
                }
                Ok(())
            },
        )?;
        covered.trim();
        Ok(Self {
            journal,
            covered,
            view: Reader {
                state,
                limits,
                indexes,
                sealed,
            },
            sampling_ppm,
            root: path.into(),
            unmergeable: BTreeSet::new(),
            unthinnable: BTreeSet::new(),
        })
    }
    /// Ingests and syncs: durable on return.
    pub fn ingest(
        &mut self,
        tenant: &str,
        request: ExportTraceServiceRequest,
    ) -> Result<Ingested, Error> {
        let outcome = self.ingest_unsynced(tenant, request)?;
        if let Some(sequence) = outcome.sequence {
            self.journal.syncer().sync_through(sequence)?;
        }
        Ok(outcome)
    }

    /// The group-commit syncer: `ingest_unsynced` callers sync through
    /// their sequence with it after letting go of the engine.
    pub fn syncer(&self) -> artemis_storage::Syncer {
        self.journal.syncer()
    }

    /// Ingests without waiting for the WAL fsync: the caller syncs through
    /// `Ingested::sequence` before acknowledging. Readers may see the spans
    /// first; a failed sync poisons the journal (restart replays what is
    /// durable).
    pub fn ingest_unsynced(
        &mut self,
        tenant: &str,
        request: ExportTraceServiceRequest,
    ) -> Result<Ingested, Error> {
        if self.journal.is_poisoned() {
            return Err(StorageError::Poisoned.into());
        }
        if !self.state.tenants.contains_key(tenant) {
            return Err(Error::Tenant);
        }
        let normalized = model::normalize(request)?;
        let mut outcome = Ingested {
            ignored_profile_references: normalized.ignored_profile_references,
            truncated_values: normalized.truncated_values,
            ..Default::default()
        };
        let mut retained = Vec::new();
        for entry in normalized.entries {
            let mut digest = Sha256::new();
            digest.update(tenant.as_bytes());
            digest.update([0]);
            digest.update(entry.trace_id);
            let hash: [u8; 32] = digest.finalize().into();
            if u64::from_be_bytes(hash[..8].try_into().expect("hash length")) % 1_000_000
                >= u64::from(self.sampling_ppm)
            {
                outcome.sampled_out += 1;
            } else {
                retained.push(entry);
            }
        }
        // A batch that would push the head past a limit first seals the
        // whole head and is tried once more: the three-quarter rule cannot
        // help a batch larger than the last quarter.
        let prepared =
            match self
                .state
                .prepare(tenant, retained.clone(), &self.limits, &self.indexes)
            {
                Err(Error::Limit("span/accounted bytes"))
                    if self.limits.seal_bytes != 0 && self.state.total_spans > 0 =>
                {
                    self.seal_head()?;
                    self.state
                        .prepare(tenant, retained, &self.limits, &self.indexes)
                }
                other => other,
            };
        let Prepared {
            entries,
            duplicates,
            conflicts,
        } = prepared?;
        outcome.duplicates = duplicates;
        outcome.conflicts = conflicts;
        outcome.persisted = entries.len();
        if entries.is_empty() {
            return Ok(outcome);
        }
        let payload = Record {
            version: 1,
            tenant: tenant.into(),
            batch: Some(model::pack(&entries)),
            floor: None,
        }
        .encode_to_vec();
        if payload.len() > self.limits.max_batch_bytes {
            return Err(Error::Limit("canonical record bytes"));
        }
        if self.journal.needs_checkpoint(payload.len()) {
            self.checkpoint()?;
        }
        outcome.sequence = Some(self.journal.append_unsynced(&payload)?);
        let view = &mut self.view;
        view.state
            .apply(tenant, entries, &view.indexes, view.limits.max_graph_edges);
        self.maybe_seal()?;
        Ok(outcome)
    }

    /// Seals into block files: the whole head once it holds `seal_bytes` or
    /// three quarters of a span limit, otherwise every trace idle for
    /// `seal_idle_secs`.
    fn maybe_seal(&mut self) -> Result<(), Error> {
        let limits = &self.limits;
        if limits.seal_bytes == 0 {
            return Ok(());
        }
        // Three quarters of any head limit seals too, so ingest seals
        // before it would refuse (the byte charge counts every index
        // posting, so bytes can fill before seal_bytes or an idle period).
        let full = self.state.total_bytes >= limits.seal_bytes
            || self.state.total_bytes >= limits.max_total_bytes / 4 * 3
            || self.state.total_spans >= limits.max_total_spans / 4 * 3
            || self.state.tenants.values().any(|tenant| {
                tenant.accounting.spans >= limits.max_tenant_spans / 4 * 3
                    || tenant.accounting.bytes >= limits.max_tenant_bytes / 4 * 3
            });
        let idle = limits.seal_idle_secs * 1_000_000_000;
        let cut = self.state.newest.saturating_sub(idle);
        if !full {
            // Look for idle traces at most every half idle period.
            if cut < self.state.idle_checked + idle / 2 {
                return Ok(());
            }
            self.state.idle_checked = cut;
        }
        let selection: BTreeMap<String, Vec<TraceId>> = self
            .state
            .tenants
            .iter()
            .map(|(name, tenant)| {
                let traces = tenant
                    .traces
                    .iter()
                    .filter(|(_, spans)| {
                        full || spans
                            .values()
                            .all(|entry| entry.span.end_time_unix_nano < cut)
                    })
                    .map(|(id, _)| *id)
                    .collect::<Vec<_>>();
                (name.clone(), traces)
            })
            .filter(|(_, traces)| !traces.is_empty())
            .collect();
        if selection.is_empty() {
            return Ok(());
        }
        self.seal(&selection)
    }

    /// Seals every trace in the head.
    fn seal_head(&mut self) -> Result<(), Error> {
        let selection: BTreeMap<String, Vec<TraceId>> = self
            .state
            .tenants
            .iter()
            .map(|(name, tenant)| {
                (
                    name.clone(),
                    tenant.traces.keys().copied().collect::<Vec<_>>(),
                )
            })
            .filter(|(_, traces)| !traces.is_empty())
            .collect();
        if selection.is_empty() {
            return Ok(());
        }
        self.seal(&selection)
    }

    /// Writes `selection`'s traces to one new block per tenant, drops them
    /// from the head and checkpoints the journal with what stays.
    fn seal(&mut self, selection: &BTreeMap<String, Vec<TraceId>>) -> Result<(), Error> {
        let began = std::time::Instant::now();
        let through = self.journal.sequence();
        let mut spans_sealed = 0;
        // Taken out for the loop (the head is borrowed through `Deref`); an
        // error drops it, which only costs the cache.
        let mut covered = std::mem::take(&mut self.covered);
        let decoded = covered.decoded;
        for (tenant, traces) in selection {
            let target = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
            // A span an older block already holds (a resend after its trace
            // was sealed) stays out, so no span is in two blocks and reads
            // never count it twice.
            let blocks = self.sealed.get(tenant);
            let mut chosen: BTreeMap<TraceId, Vec<&Entry>> = BTreeMap::new();
            for id in traces {
                let Some(spans) = target.traces.get(id) else {
                    continue;
                };
                let mut kept = Vec::with_capacity(spans.len());
                for entry in spans.values() {
                    if !covered.contains(blocks, entry)? {
                        kept.push(entry);
                    }
                }
                if !kept.is_empty() {
                    chosen.insert(*id, kept);
                }
            }
            spans_sealed += chosen.values().map(Vec::len).sum::<usize>();
            if chosen.is_empty() {
                continue;
            }
            let path = sealed::write(&self.root, tenant, &chosen, through, &self.indexes)?;
            let block = Arc::new(sealed::open_one(&path, tenant)?);
            sealed::warm(vec![block.clone()]);
            self.sealed.entry(tenant.clone()).or_default().push(block);
        }
        let written = began.elapsed();
        let frames_read = covered.decoded - decoded;
        covered.trim();
        self.covered = covered;
        // No checkpoint here: replay skips a WAL record's spans that a block
        // through its sequence holds, and the WAL checkpoints once it fills.
        // Rewriting the rest of the head (one fsynced file per 2048 spans)
        // on every idle seal was most of a seal's time.
        let view = &mut self.view;
        for (tenant, traces) in selection {
            view.state.remove_traces(tenant, traces, &view.indexes);
        }
        tracing::info!(
            spans = spans_sealed,
            write_ms = written.as_millis() as u64,
            frames_read,
            blocks = self.sealed.values().map(Vec::len).sum::<usize>(),
            total_ms = began.elapsed().as_millis() as u64,
            "sealed trace head"
        );
        Ok(())
    }

    /// The next hourly merge, if any: up to `MERGE_INPUTS` of the blocks of
    /// the newest settled hour (by block start, before the newest span's
    /// previous hour) that has more than one, seals before merges. A merge
    /// holds one decoded frame per input, so the cap bounds its memory; an
    /// hour of ~200 idle seals takes a few passes.
    pub fn compaction(&self) -> Option<Compaction> {
        let settled = (self.state.newest / HOUR_NS).checked_sub(1)?;
        for (tenant, blocks) in &self.sealed {
            let mut hours = BTreeMap::<u64, Vec<Arc<Sealed>>>::new();
            for block in blocks {
                let hour = block.min_time / HOUR_NS;
                if hour < settled && !block.thinned {
                    hours.entry(hour).or_default().push(block.clone());
                }
            }
            // Newest settled hour first: a backlog must not keep the hours
            // people read in hundreds of seals.
            if let Some((_, inputs)) = hours.into_iter().rev().find(|(hour, inputs)| {
                inputs.len() > 1 && !self.unmergeable.contains(&(tenant.clone(), *hour))
            }) {
                // Seals first, then the merges of seals: each span is
                // rewritten about twice instead of once per pass.
                let (sealed, merged): (Vec<_>, Vec<_>) =
                    inputs.into_iter().partition(|block| block.level == 0);
                let mut inputs = if sealed.len() > 1 {
                    sealed
                } else {
                    merged.into_iter().chain(sealed).collect()
                };
                inputs.truncate(MERGE_INPUTS);
                return Some(Compaction {
                    root: self.root.clone(),
                    tenant: tenant.clone(),
                    inputs,
                    indexes: self.indexes.clone(),
                    thin: None,
                });
            }
        }
        None
    }

    /// The next hour to thin, if any: the oldest whose blocks hold nothing
    /// newer than `before` and are not thinned yet. Blocks go by their
    /// latest span, as retention does: one sealed today with a single span
    /// of that hour waits until all of it is old.
    ///
    /// The journal is checkpointed first: it may still hold spans of these
    /// blocks, and a replay would bring back the ones dropped.
    pub fn thinning(&mut self, before: u64, rules: Thin) -> Result<Option<Compaction>, Error> {
        let job = self.next_thinning(before, rules);
        if job.is_some() {
            self.checkpoint()?;
        }
        Ok(job)
    }

    fn next_thinning(&self, before: u64, rules: Thin) -> Option<Compaction> {
        for (tenant, blocks) in &self.sealed {
            let mut hours = BTreeMap::<u64, Vec<Arc<Sealed>>>::new();
            for block in blocks {
                let hour = block.min_time / HOUR_NS;
                if !block.thinned
                    && block.max_time < before
                    && !self.unthinnable.contains(&(tenant.clone(), hour))
                {
                    hours.entry(hour).or_default().push(block.clone());
                }
            }
            let Some((_, mut inputs)) = hours.pop_first() else {
                continue;
            };
            inputs.truncate(MERGE_INPUTS);
            let start = inputs.iter().map(|block| block.min_time).min()?;
            let end = inputs.iter().map(|block| block.max_time).max()?;
            let neighbours = blocks
                .iter()
                .filter(|block| {
                    block.overlaps(start.saturating_sub(HOUR_NS), end.saturating_add(HOUR_NS))
                        && !inputs.iter().any(|input| Arc::ptr_eq(block, input))
                })
                .cloned()
                .collect();
            return Some(Compaction {
                root: self.root.clone(),
                tenant: tenant.clone(),
                inputs,
                indexes: self.indexes.clone(),
                thin: Some((rules, neighbours)),
            });
        }
        None
    }

    /// Leaves the hour of a failed merge alone from now on.
    pub fn give_up(&mut self, job: &Compaction) {
        if let Some(block) = job.inputs.first() {
            let failed = if job.thin.is_some() {
                &mut self.unthinnable
            } else {
                &mut self.unmergeable
            };
            failed.insert((job.tenant.clone(), block.min_time / HOUR_NS));
        }
    }

    /// Puts a finished merge in place of its inputs and deletes their files.
    pub fn finish_compaction(&mut self, job: Compaction, merged: Merged) -> Result<(), Error> {
        let merged = merged.0;
        inherit_tag_names(merged.id, &job.inputs);
        let blocks = self.sealed.entry(job.tenant.clone()).or_default();
        blocks.retain(|block| !job.inputs.iter().any(|input| Arc::ptr_eq(block, input)));
        blocks.push(merged);
        blocks.sort_by_key(|block| block.through);
        for input in &job.inputs {
            sealed::retire(input)?;
        }
        tracing::info!(
            tenant = job.tenant,
            inputs = job.inputs.len(),
            "merged sealed trace blocks"
        );
        Ok(())
    }

    /// The number and in-memory footprint of sealed blocks.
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

    pub fn sealed_blocks(&self) -> (usize, usize) {
        (
            self.sealed.values().map(Vec::len).sum(),
            self.sealed
                .values()
                .flatten()
                .map(|block| block.heap_bytes())
                .sum(),
        )
    }

    /// Counts edges as spans arrive; with `owner`, only for the traces it
    /// accepts (replication: the ones this ingester first-owns).
    pub(crate) fn enable_service_graph(
        &mut self,
        owner: Option<crate::service_graph::TraceFilter>,
    ) {
        for tenant in self.state.tenants.values_mut() {
            tenant.graph = Some(Graph::from_traces(&tenant.traces, owner.clone()));
        }
    }

    pub(crate) fn service_graph_metrics(
        &self,
        tenant: &str,
    ) -> Result<Option<crate::service_graph::Metrics>, Error> {
        let tenant = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
        Ok(tenant.graph.as_ref().map(Graph::snapshot))
    }
    pub fn accounting(&self, tenant: &str) -> Result<Accounting, Error> {
        Ok(self
            .state
            .tenants
            .get(tenant)
            .ok_or(Error::Tenant)?
            .accounting)
    }
    pub fn sequence(&self) -> u64 {
        self.journal.sequence()
    }
    pub fn retention_floor(&self) -> u64 {
        self.state.floor
    }
    pub fn is_poisoned(&self) -> bool {
        self.journal.is_poisoned()
    }
    pub fn checkpoint(&mut self) -> Result<(), Error> {
        let floor = self.state.floor;
        self.write_checkpoint(floor)
    }
    pub fn service_graph(&self, tenant: &str) -> Result<Vec<GraphEdge>, Error> {
        let target = self.state.tenants.get(tenant).ok_or(Error::Tenant)?;
        let mut edges: BTreeMap<(String, String), GraphEdge> = BTreeMap::new();
        let mut visited = 0;
        let owner = target.graph.as_ref().and_then(Graph::owner);
        for (id, trace) in &target.traces {
            if owner.as_ref().is_some_and(|owner| !owner(id)) {
                continue;
            }
            for server in trace.values() {
                visited += 1;
                if visited > self.limits.max_query_spans {
                    return Err(Error::Limit("graph visited spans"));
                }
                if server.span.kind != 2 || server.span.parent_span_id.is_empty() {
                    continue;
                }
                let parent = model::id::<8>(&server.span.parent_span_id)?;
                let Some(client) = trace.get(&parent).filter(|entry| entry.span.kind == 3) else {
                    continue;
                };
                let (Some(client_name), Some(server_name)) = (
                    attribute(client, true, "service.name"),
                    attribute(server, true, "service.name"),
                ) else {
                    continue;
                };
                if client_name.is_empty() || server_name.is_empty() {
                    continue;
                }
                if client_name.len() > 256 || server_name.len() > 256 {
                    return Err(Error::Limit("graph service name"));
                }
                let key = (client_name.into(), server_name.into());
                if !edges.contains_key(&key) && edges.len() >= self.limits.max_graph_edges {
                    return Err(Error::Limit("graph edges"));
                }
                let edge = edges.entry(key).or_insert_with(|| GraphEdge {
                    client: client_name.into(),
                    server: server_name.into(),
                    retained_requests: 0,
                    retained_errors: 0,
                    retained_duration_ns: 0,
                });
                edge.retained_requests += 1;
                edge.retained_errors += u64::from(
                    server
                        .span
                        .status
                        .as_ref()
                        .is_some_and(|status| status.code == 2),
                );
                edge.retained_duration_ns +=
                    u128::from(server.span.end_time_unix_nano - server.span.start_time_unix_nano);
            }
        }
        Ok(edges.into_values().collect())
    }
    pub fn retain_from(&mut self, floor: u64) -> Result<(), Error> {
        if floor < self.state.floor {
            return Err(model::Error::Invalid("retention floor regression").into());
        }
        // Rewriting the head costs a checkpoint: skip it when sealing keeps
        // the head clear of the floor (the floor then lives in memory; the
        // next maintenance after a restart raises it again).
        let cuts_head = self.state.tenants.values().any(|tenant| {
            tenant.traces.values().any(|spans| {
                spans
                    .values()
                    .any(|entry| entry.span.end_time_unix_nano < floor)
            })
        });
        // Seals no longer checkpoint, so the WAL may still hold spans of a
        // block about to go: checkpoint first, or replay would bring them
        // back into the head.
        let drops_block = self
            .sealed
            .values()
            .flatten()
            .any(|block| block.max_time < floor);
        if cuts_head || drops_block || self.limits.seal_bytes == 0 {
            self.write_checkpoint(floor)?;
        } else {
            self.state.floor = floor;
        }
        for blocks in self.sealed.values_mut() {
            let mut kept = Vec::with_capacity(blocks.len());
            for block in blocks.drain(..) {
                if block.max_time < floor {
                    sealed::retire(&block)?;
                } else {
                    kept.push(block);
                }
            }
            *blocks = kept;
        }
        Ok(())
    }

    /// Writes the head at or above `floor` as the journal's checkpoint and
    /// prunes the head to it.
    fn write_checkpoint(&mut self, floor: u64) -> Result<(), Error> {
        let mut blocks = vec![SnapshotBlock {
            partition: 0,
            payload: Record {
                version: 1,
                tenant: String::new(),
                batch: None,
                floor: Some(floor),
            }
            .encode_to_vec(),
        }];
        for (tenant, state) in &self.state.tenants {
            let mut partitions: BTreeMap<u64, Vec<&Entry>> = BTreeMap::new();
            for trace in state.traces.values() {
                for entry in trace.values() {
                    if entry.span.end_time_unix_nano >= floor {
                        partitions
                            .entry(entry.span.end_time_unix_nano / HOUR_NS)
                            .or_default()
                            .push(entry);
                    }
                }
            }
            for (partition, entries) in partitions {
                // Each segment is its own fsynced file: pack them close to
                // the record limit (`snapshot_chunks` halves one over it).
                for chunk in entries.chunks(2048) {
                    self.snapshot_chunks(tenant, partition, chunk, &mut blocks)?;
                }
            }
        }
        self.journal.checkpoint(&blocks)?;
        let view = &mut self.view;
        view.state.prune(floor, &view.indexes);
        Ok(())
    }
    fn snapshot_chunks(
        &self,
        tenant: &str,
        partition: u64,
        entries: &[&Entry],
        blocks: &mut Vec<SnapshotBlock>,
    ) -> Result<(), Error> {
        let payload = Record {
            version: 1,
            tenant: tenant.into(),
            batch: Some(model::pack(entries.iter().copied())),
            floor: None,
        }
        .encode_to_vec();
        if payload.len() > self.limits.max_batch_bytes {
            if entries.len() < 2 {
                return Err(Error::Limit("snapshot record bytes"));
            }
            let (left, right) = entries.split_at(entries.len() / 2);
            self.snapshot_chunks(tenant, partition, left, blocks)?;
            self.snapshot_chunks(tenant, partition, right, blocks)?;
        } else {
            if blocks.len() >= 16_384 {
                return Err(Error::Limit("snapshot blocks"));
            }
            blocks.push(SnapshotBlock {
                partition: partition as i64,
                payload,
            });
        }
        Ok(())
    }
}

/// One hourly merge, written off the engine's lock by `run`.
pub struct Compaction {
    root: PathBuf,
    tenant: String,
    inputs: Vec<Arc<Sealed>>,
    indexes: IndexPolicy,
    /// Keep only the traces these rules choose, given the blocks around.
    thin: Option<(Thin, Vec<Arc<Sealed>>)>,
}

/// A merge's block, open and ready to be searched.
pub struct Merged(Arc<Sealed>);

impl Compaction {
    /// Writes the merged block; `Engine::finish_compaction` swaps it in.
    /// Its frame times are read here, off the engine's lock: the first
    /// search of a merged hour read them itself, 3-7 s (2026-12-22).
    pub fn run(&self) -> Result<Merged, Error> {
        let began = std::time::Instant::now();
        let inputs: Vec<&Sealed> = self.inputs.iter().map(Arc::as_ref).collect();
        let keep = self
            .thin
            .as_ref()
            .map(|(rules, around)| crate::thin::choose(&self.inputs, around, rules))
            .transpose()?;
        let path = sealed::merge(
            &self.root,
            &self.tenant,
            &inputs,
            &self.indexes,
            keep.as_ref(),
        )?;
        tracing::info!(
            tenant = self.tenant,
            inputs = inputs.len(),
            merge_ms = began.elapsed().as_millis() as u64,
            traces = inputs.iter().map(|block| block.traces).sum::<u64>(),
            kept = keep.as_ref().map(std::collections::HashSet::len),
            "wrote merged trace block"
        );
        let merged = Arc::new(sealed::open_one(&path, &self.tenant)?);
        merged.frame_times()?;
        Ok(Merged(merged))
    }
}

#[cfg(test)]
mod seal_tests {
    use super::*;
    use opentelemetry_proto::tonic::{
        common::v1::{AnyValue, InstrumentationScope},
        resource::v1::Resource,
        trace::v1::{ResourceSpans, ScopeSpans, Span, Status, status::StatusCode},
    };

    const SECOND: u64 = 1_000_000_000;
    const BASE: u64 = 1_760_000_000 * SECOND;
    const TRACES: u64 = 2_160;
    const RESEND: usize = 30;

    fn text(key: &str, value: any_value::Value) -> KeyValue {
        KeyValue {
            key: key.into(),
            value: Some(AnyValue { value: Some(value) }),
            ..Default::default()
        }
    }

    /// Trace `n` starts every five seconds and has four spans spread over
    /// up to 45 s, so many cross the minute batches they arrive in and some
    /// get sealed before their last span comes.
    fn spans(n: u64) -> Vec<(u64, Span)> {
        let start = BASE + n * 5 * SECOND;
        let mut trace = [0u8; 16];
        trace[8..].copy_from_slice(&(n + 1).to_be_bytes());
        (0..4u64)
            .map(|k| {
                let begin = start + k * (n % 4 + 1) * 3 * SECOND;
                let end = begin + (k + 1) * 700_000_000 + (n % 7) * 100_000_000;
                let span = Span {
                    trace_id: trace.to_vec(),
                    span_id: ((n << 8) | (k + 1)).to_be_bytes().to_vec(),
                    parent_span_id: if k == 0 {
                        Vec::new()
                    } else {
                        ((n << 8) | 1).to_be_bytes().to_vec()
                    },
                    name: format!("op-{k}"),
                    start_time_unix_nano: begin,
                    end_time_unix_nano: end,
                    attributes: {
                        let mut attributes = vec![text(
                            "http.status_code",
                            any_value::Value::IntValue(if n.is_multiple_of(9) { 500 } else { 200 }),
                        )];
                        // Peers of the client spans (k 1-2), some without a
                        // port or system; hosts on some server and client spans.
                        if k > 0 && k < 3 {
                            attributes.push(text(
                                "server.address",
                                any_value::Value::StringValue(format!("db-{}", n % 3)),
                            ));
                            if n.is_multiple_of(2) {
                                attributes
                                    .push(text("server.port", any_value::Value::IntValue(5432)));
                                attributes.push(text(
                                    "db.system",
                                    any_value::Value::StringValue("postgresql".into()),
                                ));
                            }
                        }
                        if n.is_multiple_of(4) && k < 2 {
                            attributes.push(text(
                                "artemis.http.host",
                                any_value::Value::StringValue(format!("h{}.example", n % 3)),
                            ));
                        }
                        attributes
                    },
                    kind: match k {
                        0 => 2,
                        1 | 2 => 3,
                        _ => 0,
                    },
                    status: Some(Status {
                        code: if n.is_multiple_of(11) {
                            StatusCode::Error
                        } else {
                            StatusCode::Ok
                        } as i32,
                        message: if n.is_multiple_of(11) {
                            format!("failed-{}", n % 3 + k % 2)
                        } else {
                            String::new()
                        },
                    }),
                    flags: 0x8000_0301,
                    ..Default::default()
                };
                (n % 3, span)
            })
            .collect()
    }

    /// Every span grouped into one batch per minute of start time.
    fn batches() -> Vec<ExportTraceServiceRequest> {
        let mut minutes: BTreeMap<u64, BTreeMap<u64, Vec<Span>>> = BTreeMap::new();
        for n in 0..TRACES {
            for (service, span) in spans(n) {
                minutes
                    .entry((span.start_time_unix_nano - BASE) / (60 * SECOND))
                    .or_default()
                    .entry(service)
                    .or_default()
                    .push(span);
            }
        }
        minutes
            .into_values()
            .map(|services| ExportTraceServiceRequest {
                resource_spans: services
                    .into_iter()
                    .map(|(service, spans)| ResourceSpans {
                        resource: Some(Resource {
                            attributes: vec![text(
                                "service.name",
                                any_value::Value::StringValue(format!("svc-{service}")),
                            )],
                            ..Default::default()
                        }),
                        scope_spans: vec![ScopeSpans {
                            scope: Some(InstrumentationScope {
                                name: "test".into(),
                                ..Default::default()
                            }),
                            spans,
                            ..Default::default()
                        }],
                        ..Default::default()
                    })
                    .collect(),
            })
            .collect()
    }

    fn memory_limits() -> Limits {
        Limits {
            max_tenant_spans: 50_000,
            max_total_spans: 50_000,
            max_wal_bytes: 268_435_456,
            ..Limits::default()
        }
    }

    fn sealing_limits() -> Limits {
        Limits {
            seal_bytes: 262_144,
            seal_idle_secs: 30,
            ..memory_limits()
        }
    }

    fn open(path: &Path, limits: Limits) -> Engine {
        Engine::open(
            path,
            &["alpha".into()],
            limits,
            IndexPolicy::default(),
            1_000_000,
        )
        .unwrap()
    }

    fn filled(path: &Path, limits: Limits) -> Engine {
        let mut engine = open(path, limits);
        for batch in batches() {
            engine.ingest("alpha", batch).unwrap();
        }
        engine
    }

    fn trace_id(n: u64) -> TraceId {
        let mut trace = [0u8; 16];
        trace[8..].copy_from_slice(&(n + 1).to_be_bytes());
        trace
    }

    /// Everything a reader can ask, as comparable text.
    fn answers(engine: &Engine) -> Vec<String> {
        answers_with(&|_, _| None, engine)
    }

    /// The same answers, each read from `view(range, trace)` when it gives
    /// a snapshot, else from `engine`.
    fn answers_with(
        view: &dyn Fn((u64, u64), Option<TraceId>) -> Option<Reader>,
        engine: &Reader,
    ) -> Vec<String> {
        let read = |range, trace| view(range, trace);
        let mut out = Vec::new();
        let (from, to) = (BASE / SECOND + 1800, BASE / SECOND + 3600);
        for query in [
            "{}",
            "{ resource.service.name = \"svc-1\" }",
            "{ span.http.status_code = 500 }",
            "{ status = error }",
            "{ name = \"op-3\" && resource.service.name = \"svc-2\" }",
            "{ name =~ \"op-[12]\" && span.http.status_code >= 500 }",
            "{ span.http.status_code != 500 && (kind = server || status = error) }",
            "{ span.nothing = \"x\" }",
        ] {
            let raw = format!(
                "q={}&start={from}&end={to}&limit=1000&spss=10",
                url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>()
            );
            let search = crate::tempo::search(&raw).unwrap();
            let snapshot = read((search.start, search.end), None);
            let engine = snapshot.as_ref().unwrap_or(engine);
            let mut summaries = engine.search_summaries("alpha", &search).unwrap();
            summaries.sort_by(|a, b| a.trace_id.cmp(&b.trace_id));
            out.push(format!(
                "{query}: {}",
                serde_json::to_string(&summaries).unwrap()
            ));
            let ids = engine
                .search("alpha", &search.filters, search.start, search.end, 1000)
                .unwrap();
            out.push(format!("{query}: {ids:?}"));
        }
        for n in 0..TRACES {
            let snapshot = read((0, u64::MAX), Some(trace_id(n)));
            let engine = snapshot.as_ref().unwrap_or(engine);
            let trace = engine.trace("alpha", trace_id(n)).unwrap();
            out.push(format!("{n}: {:?}", trace.map(|t| t.encode_to_vec())));
        }
        for query in [
            "{ } | count_over_time() by (resource.service.name)",
            "{ span.http.status_code = 500 } | rate()",
            "{ } | quantile_over_time(duration, .5, .9) by (name)",
            "{ name = \"op-3\" && kind = server } | rate() by (span.http.status_code)",
        ] {
            let raw = format!(
                "q={}&start={}&end={}&step=300&exemplars=0",
                url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>(),
                BASE / SECOND,
                BASE / SECOND + 3 * 3600,
            );
            let parsed = crate::metrics::Query::parse(&raw, false).unwrap();
            let snapshot = read(parsed.range(), None);
            let engine = snapshot.as_ref().unwrap_or(engine);
            let response = parsed.run(engine, "alpha").unwrap();
            out.push(format!(
                "{query}: {}",
                serde_json::to_string(&response).unwrap()
            ));
        }
        out
    }

    fn assert_same(expected: &[String], actual: &[String]) {
        assert_eq!(expected.len(), actual.len());
        for (expected, actual) in expected.iter().zip(actual) {
            assert!(
                expected == actual,
                "sealed answer differs:\n memory: {:.300}\n sealed: {:.300}",
                expected,
                actual
            );
        }
    }

    #[test]
    fn a_sealing_engine_answers_as_memory_does_and_after_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let memory = filled(&dir.path().join("memory"), memory_limits());
        let expected = answers(&memory);
        let path = dir.path().join("sealed");
        let sealed = filled(&path, sealing_limits());
        let (blocks, _) = sealed.sealed_blocks();
        assert!(blocks > 3, "expected several sealed blocks, got {blocks}");
        assert_same(&expected, &answers(&sealed));
        drop(sealed);
        let reopened = open(&path, sealing_limits());
        assert_eq!(reopened.sealed_blocks().0, blocks);
        assert_same(&expected, &answers(&reopened));
    }

    #[test]
    fn a_crash_between_sealing_and_checkpointing_keeps_each_span_once() {
        let dir = tempfile::tempdir().unwrap();
        let expected = answers(&filled(&dir.path().join("memory"), memory_limits()));
        // Everything is in the journal; write the first hour's traces as a
        // block the way a seal would, then stop before any checkpoint.
        let path = dir.path().join("crashed");
        let engine = filled(&path, memory_limits());
        let through = engine.sequence();
        let tenant = &engine.state.tenants["alpha"];
        let selection: BTreeMap<TraceId, Vec<&Entry>> = (0..720)
            .map(trace_id)
            .filter_map(|id| {
                tenant
                    .traces
                    .get(&id)
                    .map(|spans| (id, spans.values().collect()))
            })
            .collect();
        assert_eq!(selection.len(), 720);
        sealed::write(&path, "alpha", &selection, through, &engine.indexes).unwrap();
        let ids: Vec<TraceId> = selection.into_keys().collect();
        drop(engine);
        let reopened = open(&path, sealing_limits());
        assert_eq!(reopened.sealed_blocks().0, 1);
        for id in &ids {
            assert!(
                !reopened.state.tenants["alpha"].traces.contains_key(id),
                "a sealed trace was replayed into the head"
            );
        }
        assert_same(&expected, &answers(&reopened));
    }

    /// Head bookkeeping as a rebuild from scratch would leave it.
    fn head_books(engine: &Engine) -> String {
        let state = &engine.state;
        format!(
            "{:?}",
            (
                state.total_spans,
                state.total_bytes,
                state.partitions.clone(),
                state
                    .tenants
                    .values()
                    .map(|t| (t.accounting, t.index.clone(), t.partitions.clone()))
                    .collect::<Vec<_>>(),
            )
        )
    }

    #[test]
    fn a_seal_takes_back_only_what_it_sealed_and_reopens_without_a_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sealed");
        let mut engine = filled(&path, sealing_limits());
        assert!(engine.sealed_blocks().0 > 1);
        assert!(engine.state.total_spans > 0, "the last seal left a head");
        let incremental = head_books(&engine);
        let before = answers(&engine);
        let floor = engine.state.floor;
        let view = &mut engine.view;
        view.state.prune(floor, &view.indexes);
        assert_eq!(head_books(&engine), incremental);
        drop(engine);
        let reopened = open(&path, sealing_limits());
        assert_eq!(head_books(&reopened), incremental);
        assert_eq!(answers(&reopened), before);
    }

    #[test]
    fn resends_after_a_seal_neither_duplicate_nor_break_the_replay() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sealed");
        let mut engine = open(&path, sealing_limits());
        let first = batches().remove(0);
        engine.ingest("alpha", first.clone()).unwrap();
        engine.seal_head().unwrap();
        // The buffer's retries: each lands in the head, the next seal
        // leaves it out of its block (an older one holds it) and drops it.
        for _ in 0..3 {
            engine.ingest("alpha", first.clone()).unwrap();
            engine.seal_head().unwrap();
        }
        engine.ingest("alpha", first.clone()).unwrap();
        let before = answers(&engine);
        drop(engine);
        let reopened = open(&path, sealing_limits());
        assert_eq!(answers(&reopened), before);
    }

    #[test]
    fn retention_drops_sealed_blocks_below_the_floor() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sealed");
        let mut engine = filled(&path, sealing_limits());
        let before = engine.sealed_blocks().0;
        let floor = BASE + 2 * 3600 * SECOND;
        engine.retain_from(floor).unwrap();
        assert!(engine.sealed_blocks().0 < before);
        for n in 0..TRACES {
            let early = n * 5 * SECOND + 60 * SECOND < 2 * 3600 * SECOND;
            let found = engine.trace("alpha", trace_id(n)).unwrap();
            if early {
                assert!(found.is_none(), "trace {n} survived retention");
            }
        }
        drop(engine);
        let reopened = open(&path, sealing_limits());
        assert!(reopened.trace("alpha", trace_id(0)).unwrap().is_none());
        assert!(
            reopened
                .trace("alpha", trace_id(TRACES - 1))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn an_online_snapshot_restores_what_was_stored_when_it_began() {
        fn copy_dir(from: &Path, to: &Path) {
            use std::{fs, os::unix::fs::PermissionsExt};
            fs::create_dir_all(to).unwrap();
            fs::set_permissions(to, fs::Permissions::from_mode(0o700)).unwrap();
            for entry in fs::read_dir(from).unwrap() {
                let entry = entry.unwrap();
                let target = to.join(entry.file_name());
                if entry.file_type().unwrap().is_dir() {
                    copy_dir(&entry.path(), &target);
                } else if entry.file_name() != artemis_storage::snapshot::MANIFEST {
                    fs::copy(entry.path(), target).unwrap();
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let all = batches();
        let half = all.len() / 2;
        let mut memory = open(&dir.path().join("memory"), memory_limits());
        for batch in all.iter().take(half) {
            memory.ingest("alpha", batch.clone()).unwrap();
        }
        let expected = answers(&memory);

        let path = dir.path().join("sealed");
        let mut engine = open(&path, sealing_limits());
        for batch in all.iter().take(half) {
            engine.ingest("alpha", batch.clone()).unwrap();
        }
        assert!(engine.sealed_blocks().0 > 1);
        let mut snapshot = artemis_storage::snapshot::Snapshot::begin(&path, "traces").unwrap();
        engine.backup_into(&mut snapshot).unwrap();
        // The store goes on before the snapshot is copied: more spans, more
        // seals, merges and retention replacing the blocks it linked.
        for batch in all.iter().skip(half) {
            engine.ingest("alpha", batch.clone()).unwrap();
        }
        compact_all(&mut engine);
        engine.retain_from(BASE + 3600 * SECOND).unwrap();
        let manifest = snapshot.finish().unwrap();
        drop(engine);

        let restored = dir.path().join("restored");
        copy_dir(
            &path
                .join(artemis_storage::snapshot::DIRECTORY)
                .join(&manifest.name),
            &restored,
        );
        assert_same(&expected, &answers(&open(&restored, sealing_limits())));
    }

    fn compact_all(engine: &mut Engine) -> usize {
        let mut merges = 0;
        while let Some(job) = engine.compaction() {
            let merged = job.run().unwrap();
            engine.finish_compaction(job, merged).unwrap();
            merges += 1;
        }
        merges
    }

    #[test]
    fn queries_share_the_decode_threads_and_always_get_one() {
        // Other tests query at the same time: only bounds hold here.
        let held: Vec<DecodeThreads> = (0..8).map(|_| DecodeThreads::take(6)).collect();
        assert!(held.iter().all(|threads| (1..=5).contains(&threads.0)));
        assert_eq!(held.last().unwrap().0, 1);
        assert!(held.iter().map(|threads| threads.0).sum::<usize>() <= 5 + held.len());
        assert_eq!(DecodeThreads::take(0).0, 1);
    }

    /// What `visit` finds in sealed blocks is what decoding every span and
    /// filtering afterwards finds. Structural queries are compared here and
    /// not in `answers`: parents are followed within a block, so a trace
    /// split between two blocks answers less than one held in memory.
    #[test]
    fn sieved_frames_answer_as_decoded_ones() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = filled(&dir.path().join("sealed"), sealing_limits());
        engine.seal_head().unwrap();
        for merged in [false, true] {
            if merged {
                compact_all(&mut engine);
            }
            let mut matched = 0;
            for query in [
                "{}",
                "{ resource.service.name = \"svc-1\" }",
                "{ name =~ \"op-[12]\" && span.http.status_code >= 500 }",
                "{ span.http.status_code != 500 && (kind = server || status = error) }",
                "{ resource.service.name = \"svc-1\" } >> { status = error }",
                "{ resource.service.name = \"svc-1\" } > { resource.service.name = \"svc-1\" }",
                "{ } > { name = \"op-3\" }",
                "{ span.http.status_code = 500 } >> { }",
                "{ name = \"op-0\" } >> { name = \"op-1\" } >> { duration > 1ms }",
                "{ span.nothing = \"x\" } >> { }",
            ] {
                for (from, to) in [(0, 4 * 3600), (1800, 2400)] {
                    let raw = format!(
                        "q={}&start={}&end={}&limit=1000&spss=10",
                        url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>(),
                        BASE / SECOND + from,
                        BASE / SECOND + to,
                    );
                    let search = crate::tempo::search(&raw).unwrap();
                    let mut expected = BTreeSet::new();
                    for block in engine.sealed.get("alpha").unwrap() {
                        for frame in 0..block.frame_count() as u32 {
                            let mut traces: BTreeMap<TraceId, BTreeMap<SpanId, Entry>> =
                                BTreeMap::new();
                            for entry in block.entries(frame).unwrap() {
                                traces
                                    .entry(entry.trace_id)
                                    .or_default()
                                    .insert(entry.span_id, entry);
                            }
                            for spans in traces.values() {
                                for entry in spans.values() {
                                    if entry.span.start_time_unix_nano <= search.end
                                        && entry.span.end_time_unix_nano >= search.start
                                        && search.filters.iter().all(|f| f.matches(entry))
                                        && search.filters.iter().all(|f| {
                                            f.ancestors.as_ref().is_none_or(|chain| {
                                                ancestors_match(spans, entry, chain)
                                            })
                                        })
                                    {
                                        expected.insert((entry.trace_id, entry.span_id));
                                    }
                                }
                            }
                        }
                    }
                    // From the frames, from the columns, and from the
                    // frames the columns point at.
                    for reads in [None, Some([].as_slice()), Some(["custom"].as_slice())] {
                        let mut found = BTreeSet::new();
                        let visit = |entry: &Entry| {
                            assert!(found.insert((entry.trace_id, entry.span_id)));
                            true
                        };
                        engine
                            .visit(
                                "alpha",
                                &search.filters,
                                search.start,
                                search.end,
                                reads,
                                visit,
                            )
                            .unwrap();
                        assert_eq!(found, expected, "{query} {from}-{to} {merged} {reads:?}");
                    }
                    matched += usize::from(!expected.is_empty());
                }
            }
            assert!(matched >= 14, "{matched} of 20 cases had a match");
        }
    }

    #[test]
    fn a_search_that_fills_early_reads_no_frame_times() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = filled(&dir.path().join("sealed"), sealing_limits());
        compact_all(&mut engine);
        let blocks = engine.sealed.get("alpha").unwrap().clone();
        // A window inside one merged block, as a slice of a day is.
        let block = blocks
            .iter()
            .max_by_key(|block| block.max_time - block.min_time)
            .unwrap();
        let quarter = (block.max_time - block.min_time) / 4;
        let (start, end) = (block.min_time + quarter, block.min_time + 2 * quarter);
        assert!(block.narrow(start, end));
        // A merge leaves them cached; a restart or newer blocks drop them.
        for block in &blocks {
            block.forget_times();
        }
        let mut found = 0;
        engine
            .visit("alpha", &[], start, end, Some(&[]), |_| {
                found += 1;
                found < 10
            })
            .unwrap();
        assert_eq!(found, 10);
        assert!(blocks.iter().all(|block| block.cached_times().is_none()));
    }

    #[test]
    fn a_trace_read_near_its_time_is_whole_and_far_from_it_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = filled(&dir.path().join("sealed"), sealing_limits());
        engine.seal_head().unwrap();
        compact_all(&mut engine);
        let mut absent = 0;
        for n in 0..TRACES {
            let at = BASE + n * 5 * SECOND;
            let whole = engine.trace("alpha", trace_id(n)).unwrap();
            assert!(whole.is_some(), "trace {n}");
            let near = (at - 3_600 * SECOND, at + 3_600 * SECOND);
            assert_eq!(
                engine.trace_near("alpha", trace_id(n), near).unwrap(),
                whole,
                "trace {n}"
            );
            let far = (at + 24 * 3_600 * SECOND, u64::MAX);
            absent += u64::from(
                engine
                    .trace_near("alpha", trace_id(n), far)
                    .unwrap()
                    .is_none(),
            );
        }
        assert_eq!(absent, TRACES);
    }

    #[test]
    fn merged_blocks_answer_as_memory_does_and_survive_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let expected = answers(&filled(&dir.path().join("memory"), memory_limits()));
        let path = dir.path().join("sealed");
        let mut engine = filled(&path, sealing_limits());
        let before = engine.sealed_blocks().0;
        let merges = compact_all(&mut engine);
        let after = engine.sealed_blocks().0;
        assert!(
            merges > 0 && after < before,
            "{merges} merges, {before} -> {after} blocks"
        );
        assert!(engine.compaction().is_none());
        assert_same(&expected, &answers(&engine));
        drop(engine);
        let files: Vec<std::path::PathBuf> = std::fs::read_dir(sealed::directory(&path, "alpha"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        let blocks = files
            .iter()
            .filter(|path| path.extension().is_some_and(|ext| ext == "blk"))
            .count();
        let rollups = files
            .iter()
            .filter(|path| crate::rollup::is_rollup(path))
            .count();
        let summaries = files
            .iter()
            .filter(|path| crate::summary::is_summary(path))
            .count();
        assert_eq!(summaries, after, "every block has its summaries");
        let reopened = open(&path, sealing_limits());
        assert_eq!(reopened.sealed_blocks().0, after);
        assert_eq!(blocks, after, "merged inputs left on disk");
        assert_eq!(
            rollups, after,
            "every block has its rollup, no input's is left"
        );
        let columns = files
            .iter()
            .filter(|path| crate::timeline::is_timeline(path))
            .count();
        assert_eq!(columns, after, "every block has its columns");
        assert_eq!(files.len(), blocks + rollups + summaries + columns);
        assert_same(&expected, &answers(&reopened));
    }

    #[test]
    fn answers_are_the_same_with_and_without_column_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sealed");
        let engine = filled(&path, sealing_limits());
        let blocks: Vec<_> = engine.sealed["alpha"].clone();
        let forget = || {
            blocks
                .iter()
                .for_each(|block| crate::timeline::forget(block.id))
        };
        // Chains too: a block's own spans only, so no engine without blocks
        // says what they are to be.
        let answers = |engine: &Engine| {
            let mut out = answers(engine);
            for query in [
                "{ name = \"op-0\" } >> { kind = client } | rate() by (span.server.address)",
                "{ span.http.status_code = 500 } > { } | quantile_over_time(duration, .5) by (name)",
                "{ kind = server } >> { kind = client && span.server.address = \"db-1\" } | rate()",
            ] {
                let raw = format!(
                    "q={}&start={}&end={}&step=300&exemplars=0",
                    url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>(),
                    BASE / SECOND,
                    BASE / SECOND + 3 * 3600,
                );
                let parsed = crate::metrics::Query::parse(&raw, false).unwrap();
                let response = parsed.run(engine, "alpha").unwrap();
                let response = serde_json::to_string(&response).unwrap();
                assert!(response.contains("samples"), "{query}");
                out.push(response);
            }
            out
        };
        let expected = answers(&engine);
        for block in &blocks {
            std::fs::remove_file(crate::timeline::path_of(block.path())).unwrap();
        }
        forget();
        assert_same(&expected, &answers(&engine));
        // Written again from the blocks or from the columns an earlier
        // version left, or damaged, they change nothing.
        for block in &blocks {
            assert!(crate::columns::write_missing(block).unwrap());
            assert!(!crate::columns::write_missing(block).unwrap());
        }
        assert_same(&expected, &answers(&engine));
        for block in &blocks {
            let file = crate::timeline::path_of(block.path());
            std::fs::remove_file(&file).unwrap();
            crate::columns::Writer::write(block);
            crate::timeline::forget(block.id);
        }
        assert_same(&expected, &answers(&engine));
        let kinds = || {
            let kinds = sealed::walk(&path.join("blocks"));
            (kinds.contains_key("col"), kinds.contains_key("tcl"))
        };
        assert_eq!(kinds(), (true, false));
        for block in &blocks {
            assert!(crate::columns::write_missing(block).unwrap());
        }
        assert_eq!(kinds(), (false, true), "replaced columns are left");
        assert_same(&expected, &answers(&engine));
        let damaged = crate::timeline::usage().3;
        for (at, block) in blocks.iter().enumerate() {
            let file = crate::timeline::path_of(block.path());
            let mut bytes = artemis_vault::read(&file, u64::MAX).unwrap().unwrap();
            // The columns of the first groups; every fifth, the footer.
            let place = if at % 5 == 0 { bytes.len() - 60 } else { 40 };
            for byte in &mut bytes[place..place + 8] {
                *byte ^= 0x55;
            }
            artemis_vault::write(&file, &bytes).unwrap();
        }
        forget();
        assert_same(&expected, &answers(&engine));
        assert!(crate::timeline::usage().3 > damaged, "read and refused");
    }

    #[test]
    fn searches_answer_the_same_with_and_without_summary_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sealed");
        let engine = filled(&path, sealing_limits());
        let expected = answers(&engine);
        let blocks: Vec<_> = engine.sealed["alpha"].clone();
        for block in &blocks {
            std::fs::remove_file(crate::summary::path_of(block.path())).unwrap();
        }
        assert_same(&expected, &answers(&engine));
        // Written again from the blocks, or damaged, they change nothing.
        for block in &blocks {
            assert!(crate::summary::write_missing(block).unwrap());
            assert!(!crate::summary::write_missing(block).unwrap());
        }
        assert_same(&expected, &answers(&engine));
        for block in &blocks {
            std::fs::write(crate::summary::path_of(block.path()), b"torn").unwrap();
        }
        assert_same(&expected, &answers(&engine));
    }

    #[test]
    fn an_hour_that_cannot_merge_does_not_hold_up_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = filled(&dir.path().join("sealed"), sealing_limits());
        let hour = |job: &Compaction| job.inputs[0].min_time / HOUR_NS;
        let first = engine.compaction().unwrap();
        engine.give_up(&first);
        while let Some(job) = engine.compaction() {
            assert!(hour(&job) < hour(&first), "newest hour first");
            let merged = job.run().unwrap();
            engine.finish_compaction(job, merged).unwrap();
        }
    }

    #[test]
    fn thinned_hours_keep_failed_traces_whole_examples_and_the_sample() {
        let dir = tempfile::tempdir().unwrap();
        let full = filled(&dir.path().join("memory"), memory_limits());
        let path = dir.path().join("sealed");
        let mut engine = filled(&path, sealing_limits());
        compact_all(&mut engine);
        let rules = Thin {
            after_secs: 86_400,
            slow_ms: 60_000,
            sample_ppm: 50_000,
        };
        assert!(
            engine.thinning(BASE, rules).unwrap().is_none(),
            "nothing is that old"
        );
        // Up to the second hour: a block newer than that stays whole.
        let before = BASE + 7_200 * SECOND;
        let whole = |engine: &Engine, n: u64| {
            let trace = |engine: &Engine| engine.trace_spans("alpha", &trace_id(n)).unwrap().len();
            (trace(engine), trace(&full))
        };
        let thin = |engine: &mut Engine, before: u64| {
            while let Some(job) = engine.thinning(before, rules).unwrap() {
                let thinned = job.run().unwrap();
                engine.finish_compaction(job, thinned).unwrap();
            }
        };
        thin(&mut engine, before);
        let newer = (0..TRACES)
            .filter(|n| n * 5 > 7_200 + 60)
            .collect::<Vec<_>>();
        assert!(!newer.is_empty());
        for n in newer {
            let (left, all) = whole(&engine, n);
            assert_eq!(left, all, "{n} is newer");
        }
        thin(&mut engine, u64::MAX);
        let mut kept = Vec::new();
        for n in 0..TRACES {
            let (left, all) = whole(&engine, n);
            let sampled = sealed::trace_hash(&trace_id(n)) % 1_000_000 < 50_000;
            if n.is_multiple_of(11) || sampled {
                assert_eq!(left, all, "{n} failed or is sampled");
            }
            if left > 0 {
                kept.push(n);
            }
        }
        let share = kept.len() as f64 / TRACES as f64;
        assert!((0.1..0.25).contains(&share), "{share} kept");
        // Every service has a trace that neither failed nor is slow in each
        // quarter hour.
        for quarter in 1..11 {
            for service in 0..3 {
                assert!(
                    kept.iter()
                        .any(|n| n * 5 / 900 == quarter && n % 3 == service)
                );
            }
        }
        assert!(engine.compaction().is_none());
        assert!(engine.thinning(u64::MAX, rules).unwrap().is_none());
        let expected = answers(&engine);
        let blocks = engine.sealed_blocks().0;
        drop(engine);
        let mut reopened = open(&path, sealing_limits());
        assert_eq!(reopened.sealed_blocks().0, blocks);
        assert!(reopened.thinning(u64::MAX, rules).unwrap().is_none());
        assert_same(&expected, &answers(&reopened));
    }

    #[test]
    fn a_crash_after_writing_a_merge_drops_its_inputs_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let expected = answers(&filled(&dir.path().join("memory"), memory_limits()));
        let path = dir.path().join("sealed");
        let engine = filled(&path, sealing_limits());
        let before = engine.sealed_blocks().0;
        let job = engine.compaction().unwrap();
        let inputs = job.inputs.len();
        job.run().unwrap();
        // Stop before `finish_compaction`: the merged block and its inputs
        // are all on disk.
        drop(engine);
        let reopened = open(&path, sealing_limits());
        assert_eq!(reopened.sealed_blocks().0, before - inputs + 1);
        assert_same(&expected, &answers(&reopened));
    }

    #[test]
    fn a_span_resent_after_its_trace_was_sealed_is_counted_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut memory = filled(&dir.path().join("memory"), memory_limits());
        let mut engine = filled(&dir.path().join("sealed"), sealing_limits());
        // An agent retry: the first half hour again, long after it sealed.
        for batch in batches().into_iter().take(RESEND) {
            memory.ingest("alpha", batch.clone()).unwrap();
            engine.ingest("alpha", batch).unwrap();
        }
        let head: BTreeMap<String, Vec<TraceId>> = engine
            .state
            .tenants
            .iter()
            .map(|(tenant, state)| (tenant.clone(), state.traces.keys().copied().collect()))
            .collect();
        engine.seal(&head).unwrap();
        assert!(engine.state.tenants["alpha"].traces.is_empty());
        assert_same(&answers(&memory), &answers(&engine));
    }

    /// Sums added in another order differ in the last bits.
    fn rounded(value: serde_json::Value) -> serde_json::Value {
        match value {
            serde_json::Value::Number(n) if n.is_f64() => {
                serde_json::json!(format!("{:.9e}", n.as_f64().unwrap()))
            }
            serde_json::Value::Array(items) => items.into_iter().map(rounded).collect(),
            serde_json::Value::Object(map) => {
                map.into_iter().map(|(k, v)| (k, rounded(v))).collect()
            }
            other => other,
        }
    }

    /// RF=2 over three ingesters with sealed blocks and rollups: with every
    /// ingester live and with each one down, the merged TraceQL metrics
    /// equal one store's, so each trace is counted once.
    #[test]
    fn replicated_shards_count_each_trace_once() {
        let members: Vec<String> = (0..3)
            .map(|i| format!("http://artemis-traces-ingester-{i}.artemis-traces-ingester:9011"))
            .collect();
        let ring = Arc::new(artemis_cluster::ring::Ring::new(&members, 2).unwrap());
        crate::rollup::set_ring(ring.clone());
        let dir = tempfile::tempdir().unwrap();
        let mut single = open(&dir.path().join("single"), sealing_limits());
        let mut shards: Vec<Engine> = (0..3)
            .map(|i| open(&dir.path().join(format!("shard{i}")), sealing_limits()))
            .collect();
        for batch in batches() {
            single.ingest("alpha", batch.clone()).unwrap();
            for (member, shard) in shards.iter_mut().enumerate() {
                let mut part = batch.clone();
                for resource in &mut part.resource_spans {
                    for scope in &mut resource.scope_spans {
                        scope.spans.retain(|span| {
                            ring.owners(crate::cluster::trace_key(&span.trace_id))
                                .contains(&member)
                        });
                    }
                }
                if part
                    .resource_spans
                    .iter()
                    .any(|r| r.scope_spans.iter().any(|s| !s.spans.is_empty()))
                {
                    shard.ingest("alpha", part).unwrap();
                }
            }
        }
        let base = BASE / SECOND;
        let series = |value: serde_json::Value| -> Vec<(String, String)> {
            let mut out: Vec<(String, String)> = value["series"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|s| {
                    (
                        s["labels"].to_string(),
                        rounded(s["samples"].clone()).to_string(),
                    )
                })
                .collect();
            out.sort();
            out
        };
        let before = crate::metrics::ROLLED_BLOCKS.load(std::sync::atomic::Ordering::Relaxed);
        for live in [vec![0, 1, 2], vec![1, 2], vec![0, 2], vec![0, 1]] {
            for expression in [
                "{ } | count_over_time() by (resource.service.name)",
                "{ } | count_over_time() by (name)",
                "{ } | rate() by (status)",
                "{ status = error } | count_over_time()",
                "{ span.http.status_code = 500 } | rate()",
                "{ resource.service.name = \"svc-1\" } | count_over_time() by (kind)",
                "{ status = error } | count_over_time() by (resource.service.name, name, statusMessage, span.http.status_code)",
            ] {
                for (start, end, step) in [
                    (base, base + 3 * 3600, 300),
                    (base + 960, base + 2 * 3600, 60),
                ] {
                    let raw = format!(
                        "q={}&start={start}&end={end}&step={step}&exemplars=0",
                        url::form_urlencoded::byte_serialize(expression.as_bytes())
                            .collect::<String>()
                    );
                    let run = |engine: &Engine, share| {
                        let response = crate::metrics::Query::parse(&raw, false)
                            .unwrap()
                            .with_share(share)
                            .run(
                                &engine.snapshot("alpha", (0, u64::MAX), None).unwrap(),
                                "alpha",
                            )
                            .unwrap();
                        serde_json::to_value(&response).unwrap()
                    };
                    let want = series(run(&single, None));
                    let parts: Vec<serde_json::Value> = live
                        .iter()
                        .map(|&me| {
                            let membership = crate::cluster::Membership {
                                ring: ring.clone(),
                                me,
                            };
                            let header = artemis_cluster::live::header(&ring, me, &live);
                            run(
                                &shards[me],
                                Some(Arc::new(membership.share(&header).unwrap())),
                            )
                        })
                        .collect();
                    let got = series(crate::cluster::merge_metrics_answers(
                        expression, &parts, false,
                    ));
                    assert!(!want.is_empty(), "{expression}");
                    if live.len() == 3 {
                        // Without the owner rule the copies count twice.
                        let doubled: Vec<serde_json::Value> =
                            shards.iter().map(|shard| run(shard, None)).collect();
                        assert_ne!(
                            series(crate::cluster::merge_metrics_answers(
                                expression, &doubled, false
                            )),
                            want,
                            "{expression}"
                        );
                    }
                    assert_eq!(
                        got, want,
                        "{expression} live {live:?} {start}..{end}/{step}"
                    );
                }
            }
        }
        assert!(
            crate::metrics::ROLLED_BLOCKS.load(std::sync::atomic::Ordering::Relaxed) > before,
            "rollups answered blocks"
        );
    }

    /// The per-minute cache answers as a full scan does: cold, warm,
    /// and for a later start served from an earlier entry.
    #[test]
    fn cached_metrics_queries_answer_as_a_full_scan() {
        let dir = tempfile::tempdir().unwrap();
        let engine = filled(&dir.path().join("cache"), sealing_limits());
        let base = BASE / SECOND;
        for query in [
            "{ } | count_over_time() by (resource.service.name)",
            "{ span.http.status_code = 500 } | rate()",
            "{ } | sum_over_time(duration) by (name)",
            "{ } | min_over_time(duration)",
            "{ } | max_over_time(duration) by (resource.service.name)",
            "{ } | avg_over_time(duration)",
            // Kept by bucket since 0.2.145, as quantiles are asked of
            // ingesters.
            "{ } | histogram_over_time(duration)",
            "{ } | histogram_over_time(duration) by (resource.service.name, name)",
        ] {
            let q = url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>();
            for (start, step) in [
                (base, 300),
                (base, 3600),
                (base + 900, 300),
                (base + 960, 60),
                (base, 60),
            ] {
                let raw = format!(
                    "q={q}&start={start}&end={}&step={step}&exemplars=0",
                    base + 3 * 3600 + 17
                );
                let full = crate::metrics::Query::parse(&raw, false)
                    .unwrap()
                    .run(
                        &engine.snapshot("alpha", (0, u64::MAX), None).unwrap(),
                        "alpha",
                    )
                    .unwrap();
                let full = rounded(serde_json::to_value(&full).unwrap());
                for round in 0..2 {
                    let prepared = crate::metrics::Query::parse(&raw, false)
                        .unwrap()
                        .prepare("alpha");
                    let reader = engine.snapshot("alpha", prepared.range(), None).unwrap();
                    let cached = prepared.run(&reader, "alpha").unwrap();
                    assert_eq!(
                        full,
                        rounded(serde_json::to_value(&cached).unwrap()),
                        "{query} start={start} step={step} round={round}"
                    );
                }
            }
        }
    }

    /// A head holding other spans of a sealed block's traces keeps the
    /// block's rollup; a head holding one of its very spans (a resend)
    /// does not, and both answer as decoding does.
    #[test]
    fn head_sharing_traces_but_not_spans_keeps_rollups() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = filled(&dir.path().join("share"), sealing_limits());
        let reader = engine.snapshot("alpha", (0, u64::MAX), None).unwrap();
        let blocks = reader.blocks_between("alpha", 0, u64::MAX);
        assert!(blocks.len() > 1, "sealed blocks");
        // The first trace's first span, as the first batch sent it.
        let mut first = batches().remove(0);
        first.resource_spans.truncate(1);
        first.resource_spans[0].scope_spans[0].spans.truncate(1);
        let resend = first.clone();
        let mut later = first;
        {
            let span = &mut later.resource_spans[0].scope_spans[0].spans[0];
            span.span_id = 0xfeed_u64.to_be_bytes().to_vec();
            span.name = "late".into();
        }
        let shared_before = blocks
            .iter()
            .filter(|block| reader.head_may_share("alpha", block))
            .count();
        drop(reader);
        engine.ingest("alpha", later).unwrap();
        let reader = engine.snapshot("alpha", (0, u64::MAX), None).unwrap();
        let shared_after = reader
            .blocks_between("alpha", 0, u64::MAX)
            .iter()
            .filter(|block| reader.head_may_share("alpha", block))
            .count();
        drop(reader);
        assert_eq!(
            shared_after, shared_before,
            "another span of a sealed trace"
        );
        let _ = engine.ingest("alpha", resend);
        let base = BASE / SECOND;
        let raw = |q: &str| {
            format!(
                "q={}&start={base}&end={}&step=60&exemplars=0",
                url::form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>(),
                base + 3 * 3600
            )
        };
        let answer = |engine: &Engine, q: &str| {
            let response = crate::metrics::Query::parse(&raw(q), false)
                .unwrap()
                .run(
                    &engine.snapshot("alpha", (0, u64::MAX), None).unwrap(),
                    "alpha",
                )
                .unwrap();
            rounded(serde_json::to_value(&response).unwrap())
        };
        // The same spans in an engine without rollups.
        let plain_dir = dir.path().join("plain");
        let mut plain = filled(&plain_dir, sealing_limits());
        let mut later = batches().remove(0);
        later.resource_spans.truncate(1);
        later.resource_spans[0].scope_spans[0].spans.truncate(1);
        let resend = later.clone();
        later.resource_spans[0].scope_spans[0].spans[0].span_id = 0xfeed_u64.to_be_bytes().to_vec();
        later.resource_spans[0].scope_spans[0].spans[0].name = "late".into();
        plain.ingest("alpha", later).unwrap();
        let _ = plain.ingest("alpha", resend);
        fn remove_rollups(dir: &Path) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    remove_rollups(&path);
                } else if crate::rollup::is_rollup(&path) {
                    std::fs::remove_file(path).unwrap();
                }
            }
        }
        remove_rollups(&plain_dir);
        // A head of more traces than a block's: tested by the block's span IDs.
        let many = {
            let mut batch = batches().remove(0);
            batch.resource_spans.truncate(1);
            let template = batch.resource_spans[0].scope_spans[0].spans[0].clone();
            batch.resource_spans[0].scope_spans[0].spans = (0..30u64)
                .map(|i| {
                    let mut span = template.clone();
                    span.trace_id = trace_id(100_000 + i).to_vec();
                    span.span_id = (100_000 + i).to_be_bytes().to_vec();
                    span.parent_span_id = Vec::new();
                    span.name = "many".into();
                    // Now, so the head keeps them (older traces seal on ingest).
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos() as u64;
                    span.start_time_unix_nano = now + i;
                    span.end_time_unix_nano = now + i + 1_000;
                    span
                })
                .collect();
            batch
        };
        // One of them sealed first, then sent again: the head holds a span
        // of that block.
        let mut first_of_many = many.clone();
        first_of_many.resource_spans[0].scope_spans[0]
            .spans
            .truncate(1);
        for target in [&mut engine, &mut plain] {
            target.ingest("alpha", first_of_many.clone()).unwrap();
            target.seal_head().unwrap();
            target.ingest("alpha", many.clone()).unwrap();
        }
        let reader = engine.snapshot("alpha", (0, u64::MAX), None).unwrap();
        let head = reader.state.tenants["alpha"].traces.len() as u64;
        let blocks = reader.blocks_between("alpha", 0, u64::MAX);
        assert!(
            blocks.iter().any(|block| block.traces <= head),
            "a block no larger than the head: head {head}, blocks {:?}",
            blocks.iter().map(|block| block.traces).collect::<Vec<_>>()
        );
        // Only the block holding the resent span is shared.
        let resent = (trace_id(100_000), 100_000u64.to_be_bytes());
        let mut checked = 0;
        for block in &blocks {
            let holds = block
                .all_span_keys()
                .unwrap()
                .iter()
                .any(|(trace, span)| (*trace, *span) == resent);
            if block.traces <= head {
                assert_eq!(reader.head_may_share("alpha", block), holds);
                checked += usize::from(holds);
            }
        }
        assert_eq!(checked, 1, "the resent span's block was tested");
        drop(reader);
        for q in [
            "{ } | count_over_time()",
            "{ } | count_over_time() by (name)",
            "{ status = error } | rate()",
        ] {
            assert_eq!(answer(&engine, q), answer(&plain, q), "{q}");
        }
    }

    /// Block rollups answer the Traces page's facet queries as decoding
    /// the blocks does: with every block rolled up, with some, and with
    /// none, for aligned and cut ranges.
    #[test]
    fn outdated_rollups_are_rewritten_and_answer_as_decoded() {
        let dir = tempfile::tempdir().unwrap();
        let engine = filled(&dir.path().join("rewrite"), sealing_limits());
        let blocks: Vec<Arc<Sealed>> = engine.sealed.get("alpha").unwrap().to_vec();
        assert!(blocks.len() > 1);
        for block in &blocks {
            let mut builder = crate::rollup::Builder::default();
            for frame in 0..block.frame_count() as u32 {
                block
                    .entries(frame)
                    .unwrap()
                    .iter()
                    .for_each(|entry| builder.add(entry));
            }
            crate::rollup::write_as(block.path(), builder, 2);
            assert!(
                crate::rollup::Rollup::read(block.path())
                    .unwrap()
                    .outdated()
            );
        }
        crate::sealed::rewrite_outdated(&blocks);
        for block in &blocks {
            assert!(
                !crate::rollup::Rollup::read(block.path())
                    .unwrap()
                    .outdated()
            );
        }
        let base = BASE / SECOND;
        let answer = || {
            let q = url::form_urlencoded::byte_serialize(
                "{ } | count_over_time() by (span.http.response.status_code)".as_bytes(),
            )
            .collect::<String>();
            let raw = format!(
                "q={q}&start={base}&end={}&step=300&exemplars=0",
                base + 3 * 3600
            );
            let response = crate::metrics::Query::parse(&raw, false)
                .unwrap()
                .run(
                    &engine.snapshot("alpha", (0, u64::MAX), None).unwrap(),
                    "alpha",
                )
                .unwrap();
            serde_json::to_value(&response).unwrap()
        };
        let before = crate::metrics::ROLLED_BLOCKS.load(std::sync::atomic::Ordering::Relaxed);
        let rolled = answer();
        assert!(crate::metrics::ROLLED_BLOCKS.load(std::sync::atomic::Ordering::Relaxed) > before);
        for block in &blocks {
            std::fs::remove_file(crate::rollup::path_of(block.path())).unwrap();
        }
        assert_eq!(rolled, answer());
    }

    /// Facets under filters, calls and requests with their quantiles: the
    /// wide rows, counted while a block is written or again from its columns,
    /// answer as decoding the blocks does.
    #[test]
    fn wide_rollups_answer_as_decoded_spans() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = open(&dir.path().join("wide"), sealing_limits());
        let word = |words: &[&str], n: usize| words[n % words.len()].to_owned();
        let string = |key: &str, value: String| text(key, any_value::Value::StringValue(value));
        for batch in 0..12usize {
            let spans = |service: usize| {
                (0..60usize)
                    .map(|n| {
                        let seed = batch * 7919 + service * 104_729 + n * 31;
                        let start = BASE + (batch * 300 + seed % 290) as u64 * SECOND;
                        let mut attributes = vec![
                            string("server.address", word(&["db", "api", "10.0.0.9"], seed / 3)),
                            text(
                                "server.port",
                                any_value::Value::IntValue(80 + (seed % 3) as i64),
                            ),
                            string("client.address", format!("10.1.0.{}", seed % 9)),
                            string("http.method", word(&["GET", "POST"], seed / 5)),
                        ];
                        if n % 3 > 0 {
                            attributes.push(text(
                                "http.response.status_code",
                                any_value::Value::IntValue([200, 404, 500][seed % 3]),
                            ));
                        }
                        if n % 4 == 0 {
                            attributes.push(string(
                                "db.operation.name",
                                word(&["SELECT", "INSERT"], seed),
                            ));
                        }
                        Span {
                            trace_id: trace_id((batch * 1000 + n / 4) as u64).to_vec(),
                            span_id: ((batch * 100_000 + service * 1000 + n + 1) as u64)
                                .to_be_bytes()
                                .to_vec(),
                            name: word(&["GET /a", "GET /b", "poll", "SELECT x"], seed / 2),
                            kind: (seed % 6) as i32,
                            start_time_unix_nano: start,
                            end_time_unix_nano: start
                                + (seed % 13) as u64 * 777_777
                                + (seed % 2) as u64,
                            attributes,
                            status: (!seed.is_multiple_of(4)).then(|| Status {
                                code: (seed % 4) as i32 - 1,
                                message: if seed % 4 == 3 {
                                    "failed".into()
                                } else {
                                    String::new()
                                },
                            }),
                            ..Default::default()
                        }
                    })
                    .collect::<Vec<_>>()
            };
            let request = ExportTraceServiceRequest {
                resource_spans: (0..3)
                    .map(|service| ResourceSpans {
                        resource: Some(Resource {
                            attributes: vec![
                                string("service.name", format!("svc-{service}")),
                                string("k8s.cluster.name", word(&["c1", "c2"], service)),
                                string("artemis.project", "p".into()),
                                string("service.version", format!("v{}", batch % 2)),
                            ],
                            ..Default::default()
                        }),
                        scope_spans: vec![ScopeSpans {
                            spans: spans(service),
                            ..Default::default()
                        }],
                        ..Default::default()
                    })
                    .collect(),
            };
            engine.ingest("alpha", request).unwrap();
            engine.seal_head().unwrap();
        }
        let blocks: Vec<Arc<Sealed>> = engine.sealed["alpha"].clone();
        assert!(blocks.len() > 2);
        let base = BASE / SECOND;
        let rolled = || crate::metrics::ROLLED_BLOCKS.load(std::sync::atomic::Ordering::Relaxed);
        let answers = |expect_rolled: bool| -> Vec<serde_json::Value> {
            let mut out = Vec::new();
            for q in [
                "{ status = error } | count_over_time() by (span.http.method)",
                "{ status = error && resource.k8s.cluster.name = \"c1\" } | count_over_time() by (kind)",
                "{ resource.service.name = \"svc-1\" && name = \"GET /a\" && (kind = server || kind = consumer) } | rate()",
                "{ kind = server && span.http.response.status_code >= 400 && name !~ \"poll.*\" } | rate() by (name, span.http.response.status_code)",
                "{ (status = error || span.http.response.status_code >= 500) && resource.service.version != \"v0\" } | rate() by (resource.service.name, status)",
                "{ kind = client && name =~ \"GET.*\" } | rate() by (name, span.server.address, span.server.port)",
                "{ kind = client && span.db.operation.name != nil } | count_over_time() by (span.db.operation.name)",
                "{ kind = client && name =~ \"GET.*\" } | histogram_over_time(duration) by (name, span.server.address)",
                "{ (kind = client || kind = producer) } | histogram_over_time(duration)",
                "{ kind = server } | rate() by (name, span.client.address)",
                "{ (kind = server || kind = consumer) && status != error } | histogram_over_time(duration) by (name)",
            ] {
                for (start, end, step) in [
                    (base, base + 3600, 3600),
                    (base + 300, base + 2400, 60),
                    (base + 77, base + 3001, 300),
                ] {
                    let raw = format!(
                        "q={}&start={start}&end={end}&step={step}&exemplars=0",
                        url::form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>()
                    );
                    let before = rolled();
                    let response = crate::metrics::Query::parse(&raw, false)
                        .unwrap()
                        .run(&engine, "alpha")
                        .unwrap();
                    assert!(!expect_rolled || rolled() > before, "{q}");
                    out.push(rounded(serde_json::to_value(&response).unwrap()));
                }
            }
            out
        };
        let written = answers(true);
        let series = |answer: &serde_json::Value| answer["series"].as_array().unwrap().len();
        assert!(written.iter().all(|answer| series(answer) > 0));
        for block in &blocks {
            std::fs::remove_file(crate::rollup::path_of(block.path())).unwrap();
        }
        let columns = answers(false);
        assert_eq!(written, columns);
        // Counted again, from the columns: nothing of the frames is read.
        for block in &blocks {
            let mut builder = crate::rollup::Builder::default();
            assert!(crate::columns::every(
                block,
                &crate::rollup::reads(),
                |entry| builder.add(entry)
            ));
            crate::rollup::write(block.path(), builder);
        }
        assert_eq!(written, answers(true));
        for block in &blocks {
            std::fs::remove_file(crate::rollup::path_of(block.path())).unwrap();
            std::fs::remove_file(crate::timeline::path_of(block.path())).unwrap();
            crate::timeline::forget(block.id);
        }
        assert_eq!(written, answers(false));
    }

    /// Tag values of rollup keys read from sealed blocks' rollups answer
    /// as decoding every span does.
    #[test]
    fn rolled_tag_values_answer_as_decoded_spans() {
        let dir = tempfile::tempdir().unwrap();
        let engine = filled(&dir.path().join("tags"), sealing_limits());
        let mut compared = 0;
        for (start, end) in [
            (0, u64::MAX),
            (BASE, BASE + 3 * 3600 * SECOND),
            (BASE + 960 * SECOND, BASE + 2 * 3600 * SECOND + 30 * SECOND),
        ] {
            for (scopes, key) in [
                (vec![Scope::Resource], "service.name"),
                (vec![Scope::Intrinsic], "name"),
                (vec![Scope::Intrinsic], "status"),
                (vec![Scope::Intrinsic], "kind"),
                (vec![Scope::Span], "http.status_code"),
                (vec![Scope::Span], "http.method"),
                (vec![Scope::Resource], "deployment.environment.name"),
                // Not every scope a rollup key: decoded both ways.
                (vec![Scope::Resource, Scope::Span], "service.name"),
            ] {
                let discovery = crate::tempo::Discovery {
                    filters: Vec::new(),
                    start,
                    end,
                    limit: 1000,
                    scopes: Vec::new(),
                    max_stale: None,
                };
                let rolled = engine
                    .tag_values_with("alpha", &discovery, &scopes, key, true)
                    .unwrap();
                let decoded = engine
                    .tag_values_with("alpha", &discovery, &scopes, key, false)
                    .unwrap();
                assert_eq!(rolled, decoded, "{scopes:?} {key} {start}..{end}");
                compared += usize::from(!decoded.is_empty());
            }
        }
        assert!(compared > 10, "{compared}");
    }

    #[test]
    fn kept_block_tag_names_answer_as_decoded_spans() {
        let dir = tempfile::tempdir().unwrap();
        let engine = filled(&dir.path().join("names"), sealing_limits());
        assert!(!engine.blocks_between("alpha", 0, u64::MAX).is_empty());
        let scopes = [Scope::Resource, Scope::Span];
        for (start, end) in [
            (0, u64::MAX),
            (BASE + 960 * SECOND, BASE + 2 * 3600 * SECOND + 30 * SECOND),
        ] {
            let discovery = crate::tempo::Discovery {
                filters: Vec::new(),
                start,
                end,
                limit: 1000,
                scopes: Vec::new(),
                max_stale: None,
            };
            let kept = engine.tag_names("alpha", &discovery, &scopes).unwrap();
            let mut decoded = [BTreeSet::new(), BTreeSet::new()];
            engine
                .visit("alpha", &[], start, end, None, |entry| {
                    for (scope, keys) in scopes.iter().zip(&mut decoded) {
                        for attr in attributes(entry, *scope) {
                            if tag_value(attr).is_some() {
                                keys.insert(attr.key.clone());
                            }
                        }
                    }
                    true
                })
                .unwrap();
            for (result, decoded) in kept.iter().zip(&decoded) {
                assert!(!decoded.is_empty());
                // Whole blocks: a block reaching into the range answers
                // with all its keys, as Tempo's blocks do.
                assert!(result.tags.is_superset(decoded), "{start}..{end}");
                if start == 0 {
                    assert_eq!(&result.tags, decoded);
                }
            }
        }
    }

    #[test]
    fn rolled_up_facets_answer_as_decoded_blocks() {
        fn rollups(dir: &Path) -> Vec<std::path::PathBuf> {
            let mut found = Vec::new();
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    found.extend(rollups(&path));
                } else if crate::rollup::is_rollup(&path) {
                    found.push(path);
                }
            }
            found.sort();
            found
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("rollups");
        let engine = filled(&root, sealing_limits());
        let written = rollups(&root);
        assert!(written.len() > 1, "sealed blocks have rollups");
        let base = BASE / SECOND;
        let mut queries = Vec::new();
        for selector in [
            "{ }",
            "{ resource.service.name = \"svc-1\" }",
            "{ resource.service.name = \"none\" }",
        ] {
            for by in [
                "resource.service.name",
                "name",
                "status",
                "span.http.status_code",
                "span.http.method",
                "resource.deployment.environment.name",
                "resource.service.version",
                "kind",
            ] {
                queries.push(format!("{selector} | count_over_time() by ({by})"));
            }
            queries.push(format!("{selector} | rate() by (name)"));
            // Without `by`, and with `=` on status or kind (2026-12-05).
            queries.push(format!("{selector} | rate()"));
            queries.push(format!("{selector} | count_over_time()"));
        }
        for selector in [
            "{ status = error }",
            "{ kind = server }",
            "{ resource.service.name = \"svc-1\" && status = error }",
            "{ resource.service.name = \"svc-1\" && kind = client }",
        ] {
            queries.push(format!("{selector} | count_over_time()"));
            queries.push(format!("{selector} | rate()"));
        }
        queries.push("{ status = error } | count_over_time() by (status)".to_owned());
        // Error Tracking's counts: several of `rollup::ERROR_BY` at once
        // (2026-12-06), in any order; with another key, decoded both ways.
        const ERRORS_BY: &str = "resource.service.name, name, statusMessage, span.http.response.status_code, span.http.status_code";
        queries.push(format!(
            "{{ status = error }} | count_over_time() by ({ERRORS_BY})"
        ));
        queries.push(format!(
            "{{ resource.service.name = \"svc-1\" && status = error }} | count_over_time() by ({ERRORS_BY})"
        ));
        queries.push("{ status = error } | rate() by (statusMessage, name)".to_owned());
        // One error key with `status = error`: the error rows.
        queries.push("{ status = error } | count_over_time() by (statusMessage)".to_owned());
        queries.push("{ status = error } | rate() by (name)".to_owned());
        queries
            .push("{ status = error } | count_over_time() by (name, span.http.method)".to_owned());
        queries.push("{ kind = server } | rate() by (kind)".to_owned());
        // The dependency and host tables: client and server rows (0.2.183).
        for by in [
            "span.server.address, span.server.port, span.db.system.name, span.db.system, span.db.namespace",
            "span.network.peer.address, span.server.port, span.db.system.name, span.db.system, span.db.namespace",
            "span.server.address, span.server.port, span.messaging.system, span.rpc.system",
            "span.server.address",
        ] {
            queries.push(format!("{{ kind = client }} | rate() by ({by})"));
            queries.push(format!(
                "{{ resource.service.name = \"svc-1\" && kind = client }} | count_over_time() by ({by})"
            ));
        }
        queries.push(
            "{ kind = client && span.artemis.http.host != nil } | rate() by (resource.service.name, span.server.address, span.artemis.http.host)"
                .to_owned(),
        );
        queries.push(
            "{ kind = server && span.artemis.http.host != nil } | rate() by (resource.service.name, span.artemis.http.host)"
                .to_owned(),
        );
        // Not rolled up (decoded both ways): `=` on kind, grouped by another key.
        queries.push("{ kind = server } | rate() by (name)".to_owned());
        let ranges = [
            (base, base + 3 * 3600 + 17, 300),
            (base, base + 3 * 3600, 3600),
            (base + 960, base + 2 * 3600 + 30, 60),
            (base + 17, base + 3600 + 1, 60),
        ];
        let answer = |raw: &str, instant: bool| {
            let response = crate::metrics::Query::parse(raw, instant)
                .unwrap()
                .run(
                    &engine.snapshot("alpha", (0, u64::MAX), None).unwrap(),
                    "alpha",
                )
                .unwrap();
            rounded(serde_json::to_value(&response).unwrap())
        };
        let all = |phase: &str| {
            let mut out = Vec::new();
            for query in &queries {
                let q = url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>();
                for (start, end, step) in ranges {
                    let raw = format!("q={q}&start={start}&end={end}&step={step}&exemplars=0");
                    out.push((
                        format!("{phase} {query} {start}..{end}/{step}"),
                        answer(&raw, false),
                    ));
                }
                let raw = format!("q={q}&start={base}&end={}&exemplars=0", base + 5000);
                out.push((format!("{phase} {query} instant"), answer(&raw, true)));
            }
            out
        };
        {
            let q = url::form_urlencoded::byte_serialize(
                format!("{{ status = error }} | count_over_time() by ({ERRORS_BY})").as_bytes(),
            )
            .collect::<String>();
            let before = crate::metrics::ROLLED_BLOCKS.load(std::sync::atomic::Ordering::Relaxed);
            answer(
                &format!(
                    "q={q}&start={base}&end={}&step=300&exemplars=0",
                    base + 3 * 3600
                ),
                false,
            );
            assert!(
                crate::metrics::ROLLED_BLOCKS.load(std::sync::atomic::Ordering::Relaxed) > before,
                "error rows answered blocks"
            );
        }
        {
            let q = url::form_urlencoded::byte_serialize(
                "{ status = error } | count_over_time() by (statusMessage)".as_bytes(),
            )
            .collect::<String>();
            let before = crate::metrics::ROLLED_BLOCKS.load(std::sync::atomic::Ordering::Relaxed);
            answer(
                &format!(
                    "q={q}&start={base}&end={}&step=300&exemplars=0",
                    base + 3 * 3600
                ),
                false,
            );
            assert!(
                crate::metrics::ROLLED_BLOCKS.load(std::sync::atomic::Ordering::Relaxed) > before,
                "error rows answered one error key"
            );
        }
        for (query, what) in [
            (
                "{ kind = client } | rate() by (span.server.address, span.server.port, span.db.system)",
                "client rows answered blocks",
            ),
            (
                "{ kind = server && span.artemis.http.host != nil } | rate() by (resource.service.name, span.artemis.http.host)",
                "server rows answered blocks",
            ),
        ] {
            let q = url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>();
            let before = crate::metrics::ROLLED_BLOCKS.load(std::sync::atomic::Ordering::Relaxed);
            let answer = answer(
                &format!(
                    "q={q}&start={base}&end={}&step=300&exemplars=0",
                    base + 3 * 3600
                ),
                false,
            );
            assert!(
                crate::metrics::ROLLED_BLOCKS.load(std::sync::atomic::Ordering::Relaxed) > before,
                "{what}"
            );
            assert!(
                answer["series"]
                    .as_array()
                    .is_some_and(|series| series.len() > 1),
                "{what}: {answer}"
            );
        }
        let before = crate::metrics::ROLLED_BLOCKS.load(std::sync::atomic::Ordering::Relaxed);
        let rolled = all("rolled");
        assert!(
            crate::metrics::ROLLED_BLOCKS.load(std::sync::atomic::Ordering::Relaxed) > before,
            "rollups answered blocks"
        );
        // Half the rollups gone: those blocks are decoded.
        for path in written.iter().step_by(2) {
            std::fs::remove_file(path).unwrap();
        }
        let mixed = all("mixed");
        for path in &written {
            let _ = std::fs::remove_file(path);
        }
        let decoded = all("decoded");
        for ((name, a), ((_, b), (_, c))) in decoded.iter().zip(rolled.iter().zip(&mixed)) {
            assert_eq!(a, b, "{name}");
            assert_eq!(a, c, "{name}");
        }
        assert!(
            decoded.iter().any(|(_, answer)| answer["series"]
                .as_array()
                .is_some_and(|series| series.len() > 1)),
            "the queries count spans"
        );
    }

    #[test]
    fn one_scan_answers_the_waiting_queries_of_its_selector() {
        let dir = tempfile::tempdir().unwrap();
        let engine = filled(&dir.path().join("siblings"), sealing_limits());
        let base = BASE / SECOND;
        // Its own selector keeps these cache keys apart from other tests'.
        let raw = |by: &str| {
            let query = format!("{{ span.http.status_code != 999 }} | count_over_time() by ({by})");
            let q = url::form_urlencoded::byte_serialize(query.as_bytes()).collect::<String>();
            format!(
                "q={q}&start={base}&end={}&step=3600&exemplars=0",
                base + 3 * 3600 + 17
            )
        };
        let full = |raw: &str| {
            let answer = crate::metrics::Query::parse(raw, false)
                .unwrap()
                .run(
                    &engine.snapshot("alpha", (0, u64::MAX), None).unwrap(),
                    "alpha",
                )
                .unwrap();
            rounded(serde_json::to_value(&answer).unwrap())
        };
        assert!(
            full(&raw("resource.service.name"))["series"]
                .as_array()
                .is_some_and(|series| series.len() > 1),
            "the selector matches spans"
        );
        let others = ["resource.service.name", "status", "kind"];
        let waiting: Vec<_> = others
            .iter()
            .map(|by| crate::metrics::Waiting::new("alpha", &raw(by)))
            .collect();
        // Another tenant's and another range's waiting queries are left alone.
        let _beta = crate::metrics::Waiting::new("beta", &raw("span.http.method"));
        let leader = crate::metrics::Query::parse(&raw("name"), false)
            .unwrap()
            .prepare("alpha");
        let start = leader.range().0;
        assert_eq!(
            start,
            (base - base % 3600) * SECOND,
            "the leader reads the whole range"
        );
        let reader = engine.snapshot("alpha", leader.range(), None).unwrap();
        let answer = leader.run(&reader, "alpha").unwrap();
        assert_eq!(
            full(&raw("name")),
            rounded(serde_json::to_value(&answer).unwrap())
        );
        drop(waiting);
        for by in others {
            let kept = crate::metrics::take_answer("alpha", &raw(by)).expect("an answer was kept");
            assert_eq!(
                full(&raw(by)),
                rounded(serde_json::to_value(&kept).unwrap()),
                "{by} answer"
            );
            assert!(
                crate::metrics::take_answer("alpha", &raw(by)).is_none(),
                "taken once"
            );
        }
        assert!(crate::metrics::take_answer("beta", &raw("span.http.method")).is_none());
        for by in others {
            let prepared = crate::metrics::Query::parse(&raw(by), false)
                .unwrap()
                .prepare("alpha");
            assert!(
                prepared.range().0 > start,
                "{by} was not counted by the leader's scan"
            );
            let reader = engine.snapshot("alpha", prepared.range(), None).unwrap();
            let cached = prepared.run(&reader, "alpha").unwrap();
            assert_eq!(
                full(&raw(by)),
                rounded(serde_json::to_value(&cached).unwrap()),
                "{by}"
            );
        }
    }

    #[test]
    fn a_head_near_its_byte_limit_seals_instead_of_refusing() {
        let dir = tempfile::tempdir().unwrap();
        // Idle sealing never fires (a day), seal_bytes is the total limit:
        // only the three-quarter rule keeps ingest going.
        let limits = Limits {
            max_tenant_bytes: 4_194_304,
            max_total_bytes: 4_194_304,
            seal_bytes: 4_194_304,
            seal_idle_secs: 86_400,
            ..memory_limits()
        };
        let engine = filled(&dir.path().join("sealed"), limits);
        assert!(engine.sealed_blocks().0 > 0);
        let expected = answers(&filled(&dir.path().join("memory"), memory_limits()));
        assert_same(&expected, &answers(&engine));
    }

    #[test]
    fn a_batch_larger_than_the_head_room_seals_and_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        // A limit so tight that one batch jumps from under three quarters
        // to over the limit: the head seals and the batch is retried.
        let limits = Limits {
            max_tenant_bytes: 196_608,
            max_total_bytes: 196_608,
            seal_bytes: 196_608,
            seal_idle_secs: 86_400,
            ..memory_limits()
        };
        let engine = filled(&dir.path().join("sealed"), limits);
        assert!(engine.sealed_blocks().0 > 0);
        let expected = answers(&filled(&dir.path().join("memory"), memory_limits()));
        assert_same(&expected, &answers(&engine));
    }

    #[test]
    fn a_snapshot_answers_as_the_engine_does_while_the_engine_moves_on() {
        let dir = tempfile::tempdir().unwrap();
        let mut engine = filled(&dir.path().join("sealed"), sealing_limits());
        assert!(!engine.state.tenants["alpha"].traces.is_empty());
        assert!(engine.sealed_blocks().0 > 3);
        let expected = answers(&engine);
        let snapshots = |range, trace| Some(engine.snapshot("alpha", range, trace).unwrap());
        assert_same(&expected, &answers_with(&snapshots, &engine));
        // A snapshot taken before a merge and retention still reads the
        // blocks they deleted.
        let early = engine
            .snapshot("alpha", (0, u64::MAX), Some(trace_id(0)))
            .unwrap();
        compact_all(&mut engine);
        engine.retain_from(BASE + 3600 * SECOND).unwrap();
        assert!(engine.trace("alpha", trace_id(0)).unwrap().is_none());
        assert!(early.trace("alpha", trace_id(0)).unwrap().is_some());
    }

    #[test]
    fn an_hour_of_many_seals_merges_in_passes_into_one_block() {
        let dir = tempfile::tempdir().unwrap();
        let expected = answers(&filled(&dir.path().join("memory"), memory_limits()));
        // A seal every batch: ~60 blocks an hour, more than one merge takes.
        let limits = Limits {
            seal_bytes: 8192,
            ..sealing_limits()
        };
        let mut engine = filled(&dir.path().join("sealed"), limits);
        let settled = engine.state.newest / HOUR_NS - 1;
        let per_hour = |engine: &Engine| {
            let mut hours = BTreeMap::<u64, usize>::new();
            for block in &engine.sealed["alpha"] {
                *hours.entry(block.min_time / HOUR_NS).or_default() += 1;
            }
            hours
        };
        assert!(
            per_hour(&engine)
                .values()
                .any(|count| *count > MERGE_INPUTS)
        );
        let merges = compact_all(&mut engine);
        assert!(merges > 2);
        for (hour, count) in per_hour(&engine) {
            if hour < settled {
                assert_eq!(count, 1, "hour {hour} left {count} blocks");
            }
        }
        assert_same(&expected, &answers(&engine));
        // A late trace sealed into a merged hour joins its block.
        let mut late = batches().remove(0);
        for resource in &mut late.resource_spans {
            for scope in &mut resource.scope_spans {
                for span in &mut scope.spans {
                    span.trace_id[0] = 0xee;
                }
            }
        }
        engine.ingest("alpha", late).unwrap();
        let head: BTreeMap<String, Vec<TraceId>> = BTreeMap::from([(
            "alpha".to_owned(),
            engine.state.tenants["alpha"]
                .traces
                .keys()
                .copied()
                .collect(),
        )]);
        engine.seal(&head).unwrap();
        let first = per_hour(&engine).into_iter().next().unwrap();
        assert_eq!(first.1, 2);
        assert!(compact_all(&mut engine) > 0);
        assert_eq!(per_hour(&engine).into_iter().next().unwrap(), (first.0, 1));
    }
}

/// How a search's time split between finding matching traces (`visit`) and
/// reading those traces' spans within an hour of the window (`fetch`), and
/// how many frames the fetch decoded: drill-down searches over 3-minute
/// windows scanned 9-12 s each at 10:19 UTC on 2026-12-08.
#[derive(Clone, Copy, Debug, Default)]
pub struct SearchSplit {
    pub visit: std::time::Duration,
    pub fetch: std::time::Duration,
    pub fetched_frames: usize,
}

thread_local! {
    static SEARCH_SPLIT: std::cell::Cell<SearchSplit> = std::cell::Cell::new(SearchSplit::default());
    static FETCHED_FRAMES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
