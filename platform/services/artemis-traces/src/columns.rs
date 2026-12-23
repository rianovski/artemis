//! Per-block span columns: what searches and metrics queries ask of a span,
//! kept apart from the span itself, written as `<block>.col`.
//!
//! A query no rollup answers read every frame of its window: 3 500 frames of
//! 1 MiB for an hour of one ingester, 5-9 s even with the spans it refused
//! never decoded (`raw`), since most of the time went into decompressing
//! them (2026-12-23). The columns of a frame are a few percent of it. They
//! hold each span's identity, times, name, kind, status and the attributes
//! in `HELD`; every resource attribute is held once per block.
//!
//! A query on held attributes is answered from the columns alone. One that
//! also names others reads from them which frames can hold a match, and only
//! those are decoded. The file is a cache: missing, damaged or written by
//! another version, the frames are read as before.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, OnceLock, Weak,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

use opentelemetry_proto::tonic::{
    common::v1::{AnyValue, KeyValue, any_value},
    trace::v1::{Span, Status},
};
use prost::Message;

use crate::{
    engine::{Error, Filter, Scope, TagValue, kind_name, status_name},
    model::{Context, Entry, SharedContext, SpanId, TraceId},
    sealed::Sealed,
};

const EXTENSION: &str = "col";
/// Ends the file, so its version is told by reading a few bytes.
const MAGIC: &[u8; 8] = b"spancol1";
/// Footer length and checksum before `MAGIC`.
const TRAILER: usize = 16;

/// The span attributes held, sorted. A file names those it holds, so adding
/// one leaves older files usable for queries that do not ask for it.
/// Left out: statements, full URLs and connection keys, which are nearly
/// unique per span and would be most of the file.
pub(crate) const HELD: [&str; 31] = [
    "artemis.caller.thread.id",
    "artemis.http.host",
    "client.address",
    "db.collection.name",
    "db.name",
    "db.namespace",
    "db.operation",
    "db.operation.name",
    "db.sql.table",
    "db.system",
    "db.system.name",
    "error.type",
    "exception.type",
    "http.method",
    "http.request.method",
    "http.response.status_code",
    "http.route",
    "http.status_code",
    "messaging.destination.name",
    "messaging.operation",
    "messaging.operation.name",
    "messaging.system",
    "network.peer.address",
    "peer.service",
    "rpc.method",
    "rpc.service",
    "rpc.system",
    "server.address",
    "server.port",
    "thread.id",
    "user_agent.original",
];

fn held(key: &str) -> Option<usize> {
    HELD.binary_search(&key).ok()
}

#[derive(Clone, PartialEq, Message)]
struct Footer {
    /// The attributes a column's `key` counts into.
    #[prost(string, repeated, tag = "1")]
    keys: Vec<String>,
    /// Encoded `Context`s, which rows name by position.
    #[prost(bytes = "bytes", repeated, tag = "2")]
    contexts: Vec<prost::bytes::Bytes>,
    /// Per frame of the block, its columns' compressed and decoded bytes; 0
    /// for a frame that holds a span the columns cannot say.
    #[prost(uint32, repeated, tag = "3")]
    lengths: Vec<u32>,
    #[prost(uint32, repeated, tag = "4")]
    decoded: Vec<u32>,
}

/// An attribute value: a string of the frame's (1), an integer (2), a
/// double's bits (3) or a boolean (4).
#[derive(Clone, PartialEq, Message)]
struct Value {
    #[prost(uint32, tag = "1")]
    kind: u32,
    #[prost(uint32, tag = "2")]
    text: u32,
    #[prost(sint64, tag = "3")]
    number: i64,
    #[prost(fixed64, tag = "4")]
    bits: u64,
}

#[derive(Clone, PartialEq, Message)]
struct Column {
    #[prost(uint32, tag = "1")]
    key: u32,
    /// Per row, a position in `values` plus one, or 0 without the attribute.
    #[prost(uint32, repeated, tag = "2")]
    rows: Vec<u32>,
}

/// One frame's spans, a value per row in each field.
#[derive(Clone, PartialEq, Message)]
struct Rows {
    /// The first is the empty string.
    #[prost(string, repeated, tag = "1")]
    strings: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    values: Vec<Value>,
    /// Trace IDs, 16 bytes each, which `trace` names by position.
    #[prost(bytes = "vec", tag = "3")]
    traces: Vec<u8>,
    #[prost(uint32, repeated, tag = "4")]
    trace: Vec<u32>,
    #[prost(uint32, repeated, tag = "5")]
    context: Vec<u32>,
    /// Span IDs, 8 bytes each.
    #[prost(bytes = "vec", tag = "6")]
    spans: Vec<u8>,
    /// Parent span IDs, 8 bytes each, zeros for none.
    #[prost(bytes = "vec", tag = "7")]
    parents: Vec<u8>,
    #[prost(uint32, repeated, tag = "8")]
    names: Vec<u32>,
    #[prost(int32, repeated, tag = "9")]
    kinds: Vec<i32>,
    /// The status code plus one, 0 without a status.
    #[prost(uint32, repeated, tag = "10")]
    status: Vec<u32>,
    #[prost(uint32, repeated, tag = "11")]
    messages: Vec<u32>,
    #[prost(fixed64, repeated, tag = "12")]
    starts: Vec<u64>,
    #[prost(uint64, repeated, tag = "13")]
    durations: Vec<u64>,
    #[prost(message, repeated, tag = "14")]
    columns: Vec<Column>,
}

impl Rows {
    fn len(&self) -> usize {
        self.trace.len()
    }

    /// Whether every position a row names is there.
    fn whole(&self, contexts: usize, keys: usize) -> bool {
        let rows = self.len();
        let within = |ids: &[u32], count: usize| {
            ids.len() == rows && ids.iter().all(|id| (*id as usize) < count)
        };
        self.traces.len().is_multiple_of(16)
            && within(&self.trace, self.traces.len() / 16)
            && within(&self.context, contexts)
            && self.spans.len() == rows * 8
            && self.parents.len() == rows * 8
            && within(&self.names, self.strings.len())
            && self.kinds.len() == rows
            && self.status.len() == rows
            && within(&self.messages, self.strings.len())
            && self.starts.len() == rows
            && self.durations.len() == rows
            && self.columns.iter().all(|column| {
                (column.key as usize) < keys && within(&column.rows, self.values.len() + 1)
            })
            && self
                .values
                .iter()
                .all(|value| value.kind != 1 || (value.text as usize) < self.strings.len())
    }

    fn trace_id(&self, trace: u32) -> TraceId {
        let at = trace as usize * 16;
        self.traces[at..at + 16].try_into().expect("16 bytes")
    }

    fn tag(&self, value: &Value) -> TagValue<'_> {
        match value.kind {
            1 => TagValue::String(self.strings[value.text as usize].as_str().into()),
            2 => TagValue::Int(value.number),
            3 => TagValue::Float(f64::from_bits(value.bits)),
            _ => TagValue::Bool(value.number != 0),
        }
    }

    fn any_value(&self, value: &Value) -> any_value::Value {
        match value.kind {
            1 => any_value::Value::StringValue(self.strings[value.text as usize].clone()),
            2 => any_value::Value::IntValue(value.number),
            3 => any_value::Value::DoubleValue(f64::from_bits(value.bits)),
            _ => any_value::Value::BoolValue(value.number != 0),
        }
    }
}

#[cfg(test)]
use {crate::engine::entry_value, std::collections::BTreeMap};

/// One frame's columns as its spans pass. Blocks have a `timeline` now: the
/// tests alone still write these files, to read them.
#[cfg(test)]
#[derive(Default)]
struct Builder {
    rows: Rows,
    strings: HashMap<String, u32>,
    values: BTreeMap<(u32, u32, i64, u64), u32>,
    traces: HashMap<TraceId, u32>,
    columns: Vec<Vec<u32>>,
    /// A span of the frame has something the columns cannot say.
    broken: bool,
}

#[cfg(test)]
impl Builder {
    fn text(&mut self, text: &str) -> u32 {
        if text.is_empty() {
            return 0;
        }
        if let Some(id) = self.strings.get(text) {
            return *id;
        }
        let id = self.strings.len() as u32 + 1;
        self.strings.insert(text.to_owned(), id);
        self.rows.strings.push(text.to_owned());
        id
    }

    fn add(&mut self, entry: &Entry, context: u32) {
        let span = &entry.span;
        let code = span.status.as_ref().map_or(Some(0), |status| {
            u32::try_from(status.code).ok()?.checked_add(1)
        });
        let parent = match span.parent_span_id.as_slice() {
            [] => Some([0; 8]),
            id => <[u8; 8]>::try_from(id).ok().filter(|id| *id != [0; 8]),
        };
        let duration = span
            .end_time_unix_nano
            .checked_sub(span.start_time_unix_nano);
        let (Some(code), Some(parent), Some(duration)) = (code, parent, duration) else {
            self.broken = true;
            return;
        };
        if self.rows.strings.is_empty() {
            self.rows.strings.push(String::new());
        }
        let row = self.rows.len();
        let trace = match self.traces.get(&entry.trace_id) {
            Some(id) => *id,
            None => {
                let id = self.traces.len() as u32;
                self.traces.insert(entry.trace_id, id);
                self.rows.traces.extend(entry.trace_id);
                id
            }
        };
        let name = self.text(&span.name);
        let message = self.text(span.status.as_ref().map_or("", |status| &status.message));
        self.rows.trace.push(trace);
        self.rows.context.push(context);
        self.rows.spans.extend(entry.span_id);
        self.rows.parents.extend(parent);
        self.rows.names.push(name);
        self.rows.kinds.push(span.kind);
        self.rows.status.push(code);
        self.rows.messages.push(message);
        self.rows.starts.push(span.start_time_unix_nano);
        self.rows.durations.push(duration);
        self.columns.resize(HELD.len(), Vec::new());
        for (index, key) in HELD.iter().enumerate() {
            let value = match entry_value(entry, Scope::Span, key) {
                Some(TagValue::String(text)) => (1, self.text(&text), 0, 0),
                Some(TagValue::Int(value)) => (2, 0, value, 0),
                Some(TagValue::Float(value)) => (3, 0, 0, value.to_bits()),
                Some(TagValue::Bool(value)) => (4, 0, i64::from(value), 0),
                _ => continue,
            };
            let next = self.values.len() as u32 + 1;
            let id = *self.values.entry(value).or_insert(next);
            if id == next {
                let (kind, text, number, bits) = value;
                self.rows.values.push(Value {
                    kind,
                    text,
                    number,
                    bits,
                });
            }
            let column = &mut self.columns[index];
            column.resize(row, 0);
            column.push(id);
        }
    }

    /// Its encoded columns, or None when they cannot say its spans.
    fn finish(mut self) -> Option<Vec<u8>> {
        if self.broken {
            return None;
        }
        let rows = self.rows.len();
        for (key, mut column) in self.columns.into_iter().enumerate() {
            if !column.is_empty() {
                column.resize(rows, 0);
                self.rows.columns.push(Column {
                    key: key as u32,
                    rows: column,
                });
            }
        }
        Some(self.rows.encode_to_vec())
    }
}

/// Writes a block's columns as its spans pass, frame by frame. Best effort:
/// a failure is logged and leaves the block without the file.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Writer {
    bytes: Vec<u8>,
    footer: Footer,
    contexts: HashMap<Vec<u8>, u32>,
    /// The contexts met in this frame, by address: held here, so an address
    /// is not another's.
    met: HashMap<usize, (Arc<SharedContext>, u32)>,
    frame: Builder,
    failed: bool,
}

#[cfg(test)]
impl Writer {
    /// The file of a block that is in place, as earlier versions left it.
    pub(crate) fn write(block: &Sealed) {
        let mut writer = Self::default();
        for frame in 0..block.frame_count() as u32 {
            block
                .entries(frame)
                .unwrap()
                .iter()
                .for_each(|entry| writer.add(entry));
            writer.flush();
        }
        writer.finish(block.path());
        forget(block.id);
    }

    pub(crate) fn add(&mut self, entry: &Entry) {
        let address = Arc::as_ptr(&entry.context) as usize;
        let context = match self.met.get(&address) {
            Some((_, id)) => *id,
            None => {
                let id = match self.contexts.get(&entry.context.encoded) {
                    Some(id) => *id,
                    None => {
                        let id = self.contexts.len() as u32;
                        self.contexts.insert(entry.context.encoded.clone(), id);
                        self.footer
                            .contexts
                            .push(entry.context.value.encode_to_vec().into());
                        id
                    }
                };
                self.met.insert(address, (Arc::clone(&entry.context), id));
                id
            }
        };
        self.frame.add(entry, context);
    }

    /// Ends a frame: called once for each frame of the block, in order.
    pub(crate) fn flush(&mut self) {
        self.met.clear();
        let columns = std::mem::take(&mut self.frame).finish();
        let (length, decoded) = match &columns {
            None => (0, 0),
            Some(columns) => match zstd::bulk::compress(columns, 3) {
                Ok(compressed) => {
                    self.bytes.extend_from_slice(&compressed);
                    (compressed.len() as u32, columns.len() as u32)
                }
                Err(_) => {
                    self.failed = true;
                    (0, 0)
                }
            },
        };
        self.footer.lengths.push(length);
        self.footer.decoded.push(decoded);
    }

    /// Puts the file in place; call it once the block itself is.
    pub(crate) fn finish(mut self, block: &Path) {
        if self.failed {
            tracing::warn!(block = %block.display(), "trace columns not compressed");
            return;
        }
        self.footer.keys = HELD.iter().map(|key| (*key).to_owned()).collect();
        let target = path_of(block);
        // The block crate removes `*.writing` files a crash left behind.
        let temporary = PathBuf::from(format!("{}.writing", target.display()));
        let result = (|| -> std::io::Result<()> {
            let footer = zstd::bulk::compress(&self.footer.encode_to_vec(), 3)?;
            self.bytes.extend_from_slice(&footer);
            let checksum = crc32fast::hash(&self.bytes);
            self.bytes
                .extend_from_slice(&(footer.len() as u32).to_le_bytes());
            self.bytes.extend_from_slice(&checksum.to_le_bytes());
            self.bytes.extend_from_slice(MAGIC);
            artemis_vault::write(&temporary, &self.bytes)?;
            std::fs::rename(&temporary, &target)
        })();
        if let Err(error) = result {
            let _ = std::fs::remove_file(&temporary);
            tracing::warn!(%error, block = %block.display(), "trace columns not written");
        }
    }
}

pub(crate) fn path_of(block: &Path) -> PathBuf {
    block.with_extension(EXTENSION)
}

pub(crate) fn is_columns(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == EXTENSION)
}

/// Writes `block`'s timeline when it has none, from these columns where it
/// has them, else from its frames; whether it did.
pub(crate) fn write_missing(block: &Sealed) -> Result<bool, Error> {
    if crate::timeline::present(block.path()) || !block.path().exists() {
        return Ok(false);
    }
    let scan = Scan::new(vec![(&[], (0, u64::MAX))], false, Some(&HELD));
    let columns = Table::read(block.path(), block.frame_count())
        .filter(|table| table.keys.iter().all(Option::is_some));
    let mut writer = crate::timeline::Writer::default();
    for frame in 0..block.frame_count() as u32 {
        let held = columns
            .as_ref()
            .and_then(|table| scan.rows(table, &table.rows(frame)?));
        match held {
            Some(Found::Spans(spans, _)) => spans.iter().for_each(|entry| writer.add(entry)),
            _ => block
                .entries_once(frame)?
                .iter()
                .for_each(|entry| writer.add(entry)),
        }
        writer.flush();
    }
    writer.finish(block.path());
    // A merge may have replaced the block meanwhile, and its files with it.
    if !block.path().exists() {
        let _ = std::fs::remove_file(crate::timeline::path_of(block.path()));
    }
    crate::timeline::forget(block.id);
    drop_replaced(block);
    Ok(true)
}

/// Removes `block`'s columns once its timeline is there: beside it nothing
/// reads them, and they take half as much disk as the blocks (30 GB an
/// ingester for 8 days, 2026-12-23).
fn drop_replaced(block: &Sealed) {
    if crate::timeline::present(block.path()) {
        forget(block.id);
        if let Err(error) = std::fs::remove_file(path_of(block.path()))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, block = %block.path().display(), "trace columns not removed");
        }
    }
}

/// A block's columns: compressed per frame, its contexts decoded.
pub(crate) struct Table {
    /// Where each attribute of `HELD` is among the file's, if it is.
    keys: Vec<Option<u32>>,
    key_count: usize,
    contexts: Vec<Arc<SharedContext>>,
    bytes: Vec<u8>,
    /// Per frame: from, to, decoded length.
    frames: Vec<(usize, usize, usize)>,
}

impl Table {
    fn read(block: &Path, frames: usize) -> Option<Self> {
        let mut bytes = artemis_vault::read(&path_of(block), u64::MAX).ok()??;
        let trailer = bytes.len().checked_sub(TRAILER)?;
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"));
        let (length, checksum) = (word(trailer) as usize, word(trailer + 4));
        if &bytes[trailer + 8..] != MAGIC || crc32fast::hash(&bytes[..trailer]) != checksum {
            return None;
        }
        let begin = trailer.checked_sub(length)?;
        let footer = zstd::stream::decode_all(&bytes[begin..trailer]).ok()?;
        let footer = Footer::decode(footer.as_slice()).ok()?;
        if footer.lengths.len() != frames || footer.decoded.len() != frames {
            return None;
        }
        let mut at = 0;
        let mut places = Vec::with_capacity(frames);
        for (length, decoded) in footer.lengths.iter().zip(&footer.decoded) {
            let to = at + *length as usize;
            places.push((at, to, *decoded as usize));
            at = to;
        }
        if at != begin {
            return None;
        }
        bytes.truncate(begin);
        bytes.shrink_to_fit();
        let contexts = footer
            .contexts
            .into_iter()
            .map(|encoded| shared_context(&encoded))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            keys: HELD
                .iter()
                .map(|key| {
                    let at = footer.keys.iter().position(|name| name == key)?;
                    Some(at as u32)
                })
                .collect(),
            key_count: footer.keys.len(),
            contexts,
            bytes,
            frames: places,
        })
    }

    /// Bytes held in memory, without the contexts other tables share.
    fn size(&self) -> usize {
        self.bytes.len() + self.contexts.len() * 8 + self.frames.len() * 24 + 256
    }

    fn rows(&self, frame: u32) -> Option<Rows> {
        let (from, to, decoded) = *self.frames.get(frame as usize)?;
        if from == to {
            return None;
        }
        let bytes = zstd::bulk::decompress(&self.bytes[from..to], decoded).ok()?;
        let rows = Rows::decode(bytes.as_slice()).ok()?;
        rows.whole(self.contexts.len(), self.key_count)
            .then_some(rows)
    }
}

/// The one decoded copy of a context that every table naming it shares: the
/// same few hundred pods are in each block, and a copy per block was most of
/// the cache (209 blocks took 363 MB, 2026-12-23).
pub(crate) fn shared_context(encoded: &[u8]) -> Option<Arc<SharedContext>> {
    use std::hash::{BuildHasher, RandomState};
    type Known = (HashMap<u64, Vec<Weak<SharedContext>>>, usize);
    static STATE: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    static KNOWN: LazyLock<Mutex<Known>> = LazyLock::new(Default::default);
    let hash = STATE.hash_one(encoded);
    let mut known = KNOWN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (contexts, sweep_at) = &mut *known;
    if let Some(found) = contexts
        .get(&hash)
        .into_iter()
        .flatten()
        .filter_map(Weak::upgrade)
        .find(|context| context.encoded == encoded)
    {
        return Some(found);
    }
    let context = Arc::new(SharedContext {
        value: Context::decode(encoded).ok()?,
        encoded: encoded.to_vec(),
    });
    // Those no table names any more go when the map has doubled.
    if contexts.len() >= (*sweep_at).max(1024) {
        contexts.retain(|_, kept| {
            kept.retain(|context| context.strong_count() > 0);
            !kept.is_empty()
        });
        *sweep_at = contexts.len() * 2;
    }
    contexts
        .entry(hash)
        .or_default()
        .push(Arc::downgrade(&context));
    Some(context)
}

/// Tables kept between queries, least recently opened out first: an hour of
/// one ingester's columns is about 60 MB, a day's about 1 GB.
const CACHE_BYTES: usize = 256 << 20;

type Slot = Arc<OnceLock<Option<Arc<Table>>>>;

#[derive(Default)]
struct Cache {
    entries: HashMap<u64, (Slot, usize)>,
    order: VecDeque<u64>,
    bytes: usize,
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);
/// Frames answered from columns, told by them to hold nothing asked for, and
/// read whole.
static ANSWERED: AtomicU64 = AtomicU64::new(0);
static EMPTY: AtomicU64 = AtomicU64::new(0);
static WHOLE: AtomicU64 = AtomicU64::new(0);

/// Kept bytes and tables; frames answered, empty and read whole.
pub(crate) fn usage() -> (usize, usize, [(&'static str, u64); 3]) {
    let cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (
        cache.bytes,
        cache.entries.len(),
        [
            ("answered", ANSWERED.load(Relaxed)),
            ("empty", EMPTY.load(Relaxed)),
            ("whole", WHOLE.load(Relaxed)),
        ],
    )
}

/// Drops what is kept of a block, that it has no file included.
pub(crate) fn forget(block: u64) {
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((_, size)) = cache.entries.remove(&block) {
        cache.bytes -= size;
        cache.order.retain(|kept| *kept != block);
    }
}

/// `block`'s columns, read once and kept; None when it has no usable file.
/// Threads asking for one being read wait for it.
fn table(block: &Sealed) -> Option<Arc<Table>> {
    let slot = {
        let mut cache = CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match cache.entries.get(&block.id) {
            Some((slot, _)) => Arc::clone(slot),
            None => {
                let slot = Slot::default();
                cache.entries.insert(block.id, (Arc::clone(&slot), 0));
                cache.order.push_back(block.id);
                slot
            }
        }
    };
    let mut read = false;
    let table = slot
        .get_or_init(|| {
            read = true;
            Table::read(block.path(), block.frame_count()).map(Arc::new)
        })
        .clone();
    if read {
        let size = table.as_ref().map_or(64, |table| table.size());
        let mut cache = CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((kept, bytes)) = cache.entries.get_mut(&block.id)
            && Arc::ptr_eq(kept, &slot)
        {
            *bytes = size;
            cache.bytes += size;
        }
        while cache.bytes > CACHE_BYTES && cache.order.len() > 1 {
            let Some(oldest) = cache.order.pop_front() else {
                break;
            };
            if let Some((_, gone)) = cache.entries.remove(&oldest) {
                cache.bytes -= gone;
            }
        }
    }
    table
}

/// Which of a dictionary's values a condition accepts, asked once each.
struct Memo(std::cell::RefCell<Vec<u8>>);

impl Memo {
    fn new(count: usize) -> Self {
        Self(std::cell::RefCell::new(vec![0; count]))
    }

    fn get(&self, at: usize, ask: impl FnOnce() -> bool) -> bool {
        let mut known = self.0.borrow_mut();
        if known[at] == 0 {
            known[at] = 1 + u8::from(ask());
        }
        known[at] == 2
    }
}

/// A filter whose every condition the columns hold.
pub(crate) enum Test<'f> {
    Any(Vec<Test<'f>>),
    All(Vec<Test<'f>>),
    Resource(&'f Filter),
    Intrinsic(&'f Filter),
    Attribute(usize, &'f Filter),
}

impl<'f> Test<'f> {
    fn new(filter: &'f Filter) -> Option<Self> {
        if !filter.any.is_empty() {
            let tests = filter.any.iter().map(Self::new).collect::<Option<_>>()?;
            return Some(Self::Any(tests));
        }
        if !filter.all.is_empty() {
            let tests = filter.all.iter().map(Self::new).collect::<Option<_>>()?;
            return Some(Self::All(tests));
        }
        match filter.scope {
            Scope::Resource => Some(Self::Resource(filter)),
            Scope::Intrinsic => Some(Self::Intrinsic(filter)),
            Scope::Span => Some(Self::Attribute(held(&filter.key)?, filter)),
        }
    }

    fn keys(&self, into: &mut Vec<usize>) {
        match self {
            Self::Any(tests) | Self::All(tests) => tests.iter().for_each(|test| test.keys(into)),
            Self::Attribute(key, _) => into.push(*key),
            Self::Resource(_) | Self::Intrinsic(_) => {}
        }
    }
}

/// `Test` over one frame's rows.
enum Ready<'t> {
    Any(Vec<Ready<'t>>),
    All(Vec<Ready<'t>>),
    Resource(&'t Filter, Memo),
    Name(&'t Filter, Memo),
    Message(&'t Filter, Memo),
    Intrinsic(&'t Filter),
    /// No span of the frame has the attribute: the same answer for each.
    Same(bool),
    Attribute(&'t Filter, &'t [u32], Memo),
}

/// One frame's columns with the block's contexts.
struct Frame<'t> {
    table: &'t Table,
    rows: &'t Rows,
}

impl<'t> Frame<'t> {
    /// The rows of an attribute of `HELD`, if a span here has it.
    fn column(&self, key: usize) -> Option<&'t [u32]> {
        let key = self.table.keys[key]?;
        self.rows
            .columns
            .iter()
            .find(|column| column.key == key)
            .map(|column| column.rows.as_slice())
    }

    fn all(&self, tests: &'t [Test<'_>]) -> Vec<Ready<'t>> {
        tests.iter().map(|test| self.ready(test)).collect()
    }

    fn ready(&self, test: &'t Test<'_>) -> Ready<'t> {
        match test {
            Test::Any(tests) => Ready::Any(self.all(tests)),
            Test::All(tests) => Ready::All(self.all(tests)),
            Test::Resource(filter) => Ready::Resource(filter, Memo::new(self.table.contexts.len())),
            Test::Intrinsic(filter) => match filter.key.as_str() {
                "name" => Ready::Name(filter, Memo::new(self.rows.strings.len())),
                "statusMessage" => Ready::Message(filter, Memo::new(self.rows.strings.len())),
                _ => Ready::Intrinsic(filter),
            },
            Test::Attribute(key, filter) => match self.column(*key) {
                None => Ready::Same(filter.accepts(None)),
                Some(rows) => Ready::Attribute(filter, rows, Memo::new(self.rows.values.len() + 1)),
            },
        }
    }

    fn passes(&self, test: &Ready<'_>, row: usize) -> bool {
        let text = |id: usize| Some(TagValue::String(self.rows.strings[id].as_str().into()));
        match test {
            Ready::Any(tests) => tests.iter().any(|test| self.passes(test, row)),
            Ready::All(tests) => tests.iter().all(|test| self.passes(test, row)),
            Ready::Same(passes) => *passes,
            Ready::Resource(filter, memo) => {
                let at = self.rows.context[row] as usize;
                memo.get(at, || {
                    filter.accepts(crate::engine::resource_value(
                        &self.table.contexts[at],
                        &filter.key,
                    ))
                })
            }
            Ready::Name(filter, memo) => {
                let at = self.rows.names[row] as usize;
                memo.get(at, || filter.accepts(text(at)))
            }
            Ready::Message(filter, memo) => {
                let at = self.rows.messages[row] as usize;
                memo.get(at, || filter.accepts(text(at)))
            }
            Ready::Attribute(filter, rows, memo) => {
                let at = rows[row] as usize;
                memo.get(at, || {
                    filter.accepts(
                        at.checked_sub(1)
                            .map(|at| self.rows.tag(&self.rows.values[at])),
                    )
                })
            }
            Ready::Intrinsic(filter) => filter.accepts(match filter.key.as_str() {
                "duration" => Some(TagValue::Duration(self.rows.durations[row])),
                "status" => Some(TagValue::Status(status_name(
                    self.rows.status[row].checked_sub(1).map(|code| code as i32),
                ))),
                "kind" => Some(TagValue::Kind(kind_name(self.rows.kinds[row]))),
                _ => None,
            }),
        }
    }

    /// Row `row` as a span with the attributes of `columns` (sorted by key)
    /// and nothing else the columns do not hold.
    fn entry(&self, row: usize, columns: &[(&str, &[u32])]) -> Entry {
        let rows = self.rows;
        let bytes =
            |ids: &[u8]| -> [u8; 8] { ids[row * 8..row * 8 + 8].try_into().expect("8 bytes") };
        let span_id: SpanId = bytes(&rows.spans);
        let parent = bytes(&rows.parents);
        let start = rows.starts[row];
        Entry {
            context: Arc::clone(&self.table.contexts[rows.context[row] as usize]),
            trace_id: rows.trace_id(rows.trace[row]),
            span_id,
            charge: 0,
            span: Span {
                parent_span_id: if parent == [0; 8] {
                    Vec::new()
                } else {
                    parent.to_vec()
                },
                name: rows.strings[rows.names[row] as usize].clone(),
                kind: rows.kinds[row],
                start_time_unix_nano: start,
                end_time_unix_nano: start + rows.durations[row],
                attributes: columns
                    .iter()
                    .filter_map(|(key, column)| {
                        let at = (column[row] as usize).checked_sub(1)?;
                        Some(KeyValue {
                            key: (*key).to_owned(),
                            value: Some(AnyValue {
                                value: Some(rows.any_value(&rows.values[at])),
                            }),
                            ..Default::default()
                        })
                    })
                    .collect(),
                status: rows.status[row].checked_sub(1).map(|code| Status {
                    code: code as i32,
                    message: rows.strings[rows.messages[row] as usize].clone(),
                }),
                ..Default::default()
            },
        }
    }
}

/// One selector: its conditions the columns hold, and the time a span must
/// overlap.
pub(crate) struct Selector<'f> {
    /// Decided by the span's context; the rest is not asked of others.
    pub(crate) context: Vec<Test<'f>>,
    pub(crate) tests: Vec<Test<'f>>,
    pub(crate) window: (u64, u64),
}

/// What the columns say of a frame.
pub(crate) enum Found {
    /// Every span asked for (none, often), and how many were looked at. Of a
    /// structural query, whole traces with a span for each of its selectors.
    Spans(Vec<Entry>, usize),
    /// Some span may match, which only the frame itself can tell.
    Read,
}

/// A query as it is asked of columns.
pub(crate) struct Scan<'f> {
    /// One, or for a structural query one per selector of its chain.
    pub(crate) selectors: Vec<Selector<'f>>,
    structural: bool,
    /// Every condition is held, and every attribute the reader asks for.
    pub(crate) complete: bool,
    /// The attributes the entries given carry.
    pub(crate) carried: Vec<usize>,
    /// Those and the conditions': a file without one is not used.
    pub(crate) asked: Vec<usize>,
}

impl<'f> Scan<'f> {
    /// `reads`: the span attributes the reader takes from each span, None
    /// when it may take any.
    pub(crate) fn new(
        selectors: Vec<(&'f [Filter], (u64, u64))>,
        structural: bool,
        reads: Option<&[&str]>,
    ) -> Self {
        let mut complete = reads.is_some();
        let mut carried = Vec::new();
        for key in reads.into_iter().flatten() {
            match held(key) {
                Some(key) => carried.push(key),
                None => complete = false,
            }
        }
        let mut asked = Vec::new();
        let selectors = selectors
            .into_iter()
            .map(|(filters, window)| {
                let (mut context, mut tests) = (Vec::new(), Vec::new());
                for filter in filters.iter().filter(|filter| filter.ancestors.is_none()) {
                    match Test::new(filter) {
                        Some(test) => {
                            test.keys(&mut asked);
                            if filter.resource_only() {
                                context.push(test);
                            } else {
                                tests.push(test);
                            }
                        }
                        None => complete = false,
                    }
                }
                Selector {
                    context,
                    tests,
                    window,
                }
            })
            .collect();
        if structural {
            // The chain's conditions are asked again of the entries given.
            carried.extend(&asked);
        }
        asked.extend(&carried);
        for keys in [&mut carried, &mut asked] {
            keys.sort_unstable();
            keys.dedup();
        }
        Self {
            selectors,
            structural,
            complete,
            carried,
            asked,
        }
    }

    /// What `block`'s columns say of its frame `id`; None without them.
    pub(crate) fn frame(&self, block: &Sealed, id: u32) -> Option<Found> {
        let found = table(block)
            .filter(|table| self.asked.iter().all(|key| table.keys[*key].is_some()))
            .and_then(|table| self.rows(&table, &table.rows(id)?));
        match &found {
            Some(Found::Spans(spans, _)) if spans.is_empty() => &EMPTY,
            Some(Found::Spans(..)) => &ANSWERED,
            Some(Found::Read) | None => &WHOLE,
        }
        .fetch_add(1, Relaxed);
        found
    }

    fn rows(&self, table: &Table, rows: &Rows) -> Option<Found> {
        let frame = Frame { table, rows };
        let ready: Vec<_> = self
            .selectors
            .iter()
            .map(|selector| {
                (
                    frame.all(&selector.context),
                    frame.all(&selector.tests),
                    selector.window,
                )
            })
            .collect();
        let overlaps = |row: usize, (from, to): (u64, u64)| {
            let start = rows.starts[row];
            start <= to && start + rows.durations[row] >= from
        };
        let columns: Vec<(&str, &[u32])> = self
            .carried
            .iter()
            .filter_map(|key| Some((HELD[*key], frame.column(*key)?)))
            .collect();
        if !self.structural {
            let (context, tests, window) = ready.first()?;
            let mut looked = 0;
            let mut found = Vec::new();
            for row in 0..rows.len() {
                if !context.iter().all(|test| frame.passes(test, row)) {
                    continue;
                }
                looked += 1;
                if overlaps(row, *window) && tests.iter().all(|test| frame.passes(test, row)) {
                    if !self.complete {
                        return Some(Found::Read);
                    }
                    found.push(frame.entry(row, &columns));
                }
            }
            return Some(Found::Spans(found, looked));
        }
        // Which selectors each trace has a span for.
        let all = (1u64 << ready.len().min(63)) - 1;
        let mut passed = vec![0u64; rows.traces.len() / 16];
        for row in 0..rows.len() {
            let trace = rows.trace[row] as usize;
            for (at, (context, tests, window)) in ready.iter().take(63).enumerate() {
                if passed[trace] & (1 << at) == 0
                    && overlaps(row, *window)
                    && context.iter().all(|test| frame.passes(test, row))
                    && tests.iter().all(|test| frame.passes(test, row))
                {
                    passed[trace] |= 1 << at;
                }
            }
        }
        let wanted: HashSet<u32> = (0..passed.len() as u32)
            .filter(|trace| passed[*trace as usize] == all)
            .collect();
        if !wanted.is_empty() && !self.complete {
            return Some(Found::Read);
        }
        let found = (0..rows.len())
            .filter(|_| !wanted.is_empty())
            .filter(|row| wanted.contains(&rows.trace[*row]))
            .map(|row| frame.entry(row, &columns))
            .collect();
        Some(Found::Spans(found, rows.len()))
    }
}

/// Gives `each` every span of `block` with the attributes `reads` names and
/// no others, from its columns alone, and keeps nothing of them: false when
/// they cannot say all of it.
pub(crate) fn every(block: &Sealed, reads: &[&str], mut each: impl FnMut(&Entry)) -> bool {
    if crate::timeline::present(block.path()) {
        return crate::timeline::every(block, reads, each);
    }
    let scan = Scan::new(vec![(&[], (0, u64::MAX))], false, Some(reads));
    let Some(table) = scan
        .complete
        .then(|| Table::read(block.path(), block.frame_count()))
        .flatten()
        .filter(|table| scan.asked.iter().all(|key| table.keys[*key].is_some()))
    else {
        return false;
    };
    (0..block.frame_count() as u32).all(|frame| {
        let found = table.rows(frame).and_then(|rows| scan.rows(&table, &rows));
        let Some(Found::Spans(spans, _)) = found else {
            return false;
        };
        spans.iter().for_each(&mut each);
        true
    })
}

/// Writes the columns of the blocks that have none, newest first, resting as
/// long as it works: an older version left them, and the queries of their
/// hours read whole frames until then. One pass at a time in the process.
pub(crate) fn fill(blocks: &[Arc<Sealed>]) {
    static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if RUNNING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let mut written = 0usize;
    for block in blocks {
        let began = std::time::Instant::now();
        match write_missing(block) {
            Ok(true) => {
                written += 1;
                std::thread::sleep(began.elapsed());
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%error, block = %block.path().display(), "trace columns not written");
            }
        }
        if written > 0 && written.is_multiple_of(100) {
            tracing::info!(written, "trace columns written for older blocks");
        }
    }
    if written > 0 {
        tracing::info!(written, "trace columns complete");
    }
    RUNNING.store(false, std::sync::atomic::Ordering::Release);
}

/// `fill` for a tenant's blocks on a thread of its own.
pub(crate) fn fill_apart(blocks: Vec<Arc<Sealed>>) {
    let (done, mut missing): (Vec<_>, Vec<_>) = blocks
        .into_iter()
        .partition(|block| crate::timeline::present(block.path()));
    if !missing.is_empty() {
        tracing::info!(blocks = missing.len(), "blocks without trace columns");
    }
    missing.sort_by_key(|block| std::cmp::Reverse(block.max_time));
    let spawned = std::thread::Builder::new()
        .name("trace-columns-fill".into())
        .spawn(move || {
            done.iter().for_each(|block| drop_replaced(block));
            fill(&missing);
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "trace columns not filled in");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_attributes_are_found_by_name() {
        assert!(HELD.is_sorted());
        assert_eq!(held("http.route"), Some(16));
        assert_eq!(HELD[16], "http.route");
        assert_eq!(held("url.full"), None);
    }

    /// Every operator over every type of value, alone and in groups: the
    /// columns give exactly the spans the filters accept, with the values
    /// asked for, or say that the frame must be read when one may match.
    #[test]
    fn columns_answer_as_the_spans_do() {
        use crate::raw::tests::{cases, entries, filters};
        let dir = tempfile::tempdir().unwrap();
        let (mut spans, mut read, mut empty) = (0, 0, 0);
        for (n, (key, other)) in [("http.route", "server.address"), ("http.route", "url.full")]
            .into_iter()
            .enumerate()
        {
            let entries = entries(key, other);
            let mut traces: BTreeMap<TraceId, Vec<&Entry>> = BTreeMap::new();
            for entry in &entries {
                traces.entry(entry.trace_id).or_default().push(entry);
            }
            let policy = crate::engine::IndexPolicy::default();
            let path =
                crate::sealed::write(dir.path(), "t", &traces, n as u64 + 1, &policy).unwrap();
            let block = crate::sealed::open_one(&path, "t").unwrap();
            assert_eq!(block.frame_count(), 1);
            Writer::write(&block);
            let whole: BTreeMap<_, _> = block
                .entries(0)
                .unwrap()
                .into_iter()
                .map(|entry| ((entry.trace_id, entry.span_id), entry))
                .collect();
            for case in &cases(&filters(key, other)) {
                for window in [(0, u64::MAX), (1_004, 1_010)] {
                    let expected: BTreeMap<_, _> = whole
                        .iter()
                        .filter(|(_, entry)| {
                            entry.span.start_time_unix_nano <= window.1
                                && entry.span.end_time_unix_nano >= window.0
                                && case.iter().all(|filter| filter.matches(entry))
                        })
                        .collect();
                    let reads = [key, "server.address"];
                    let scan = Scan::new(vec![(case, window)], false, Some(&reads));
                    match scan.frame(&block, 0).expect("columns") {
                        Found::Read => {
                            assert!(!scan.complete);
                            read += 1;
                        }
                        Found::Spans(found, _) if !scan.complete => {
                            assert!(found.is_empty() && expected.is_empty(), "{case:?}");
                            empty += 1;
                        }
                        Found::Spans(found, _) => {
                            let found: BTreeMap<_, _> = found
                                .iter()
                                .map(|entry| ((entry.trace_id, entry.span_id), entry))
                                .collect();
                            assert!(found.keys().eq(expected.keys().copied()), "{case:?}");
                            for (id, entry) in &found {
                                let from = &whole[id];
                                for (scope, key) in [
                                    (Scope::Span, reads[0]),
                                    (Scope::Span, reads[1]),
                                    (Scope::Resource, "service.name"),
                                    (Scope::Intrinsic, "name"),
                                    (Scope::Intrinsic, "status"),
                                    (Scope::Intrinsic, "statusMessage"),
                                    (Scope::Intrinsic, "kind"),
                                    (Scope::Intrinsic, "duration"),
                                ] {
                                    let value =
                                        |entry| format!("{:?}", entry_value(entry, scope, key));
                                    assert_eq!(value(entry), value(from), "{key}");
                                }
                                assert_eq!(
                                    entry.span.start_time_unix_nano,
                                    from.span.start_time_unix_nano
                                );
                                assert_eq!(entry.span.parent_span_id, from.span.parent_span_id);
                                assert_eq!(entry.span.status, from.span.status);
                            }
                            spans += found.len();
                        }
                    }
                }
            }
        }
        assert!(
            spans > 5_000 && read > 100 && empty > 100,
            "{spans} {read} {empty}"
        );
    }

    #[test]
    fn tables_share_their_contexts() {
        // Of its own: the tests beside this one hold those of `entries`.
        let mut value = crate::raw::tests::entries("http.route", "url.full")[0]
            .context
            .value
            .clone();
        value.resource_schema_url = "tables_share_their_contexts".into();
        let encoded = &value.encode_to_vec();
        let first = shared_context(encoded).unwrap();
        assert!(Arc::ptr_eq(&first, &shared_context(encoded).unwrap()));
        assert_eq!(first.value, value);
        let address = Arc::downgrade(&first);
        drop(first);
        assert!(address.upgrade().is_none(), "kept without a table");
        assert_eq!(shared_context(encoded).unwrap().value, value);
    }

    /// A span the columns cannot say leaves its frame to be read whole.
    #[test]
    fn a_frame_with_an_odd_span_has_no_columns() {
        let entries = crate::raw::tests::entries("http.route", "url.full");
        for odd in 0..3 {
            let mut entry = entries[0].clone();
            match odd {
                0 => entry.span.parent_span_id = vec![1, 2, 3],
                1 => entry.span.parent_span_id = vec![0; 8],
                _ => {
                    entry.span.status = Some(Status {
                        code: -1,
                        ..Default::default()
                    })
                }
            }
            let mut builder = Builder::default();
            builder.add(&entries[1], 0);
            builder.add(&entry, 0);
            assert!(builder.finish().is_none(), "{odd}");
        }
    }
}
