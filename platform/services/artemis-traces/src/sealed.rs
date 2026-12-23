//! Sealed trace blocks: whole traces moved out of the in-memory head into
//! immutable files (`artemis_storage::block`), one per tenant per seal.
//!
//! Spans are sorted by trace ID and cut into frames; a frame's key is its
//! first and last trace ID, so the frames of a block cover ascending ID
//! ranges. A trace is split only past `SPLIT_BYTES`: consecutive frames then
//! share its ID. Block metadata keeps a bloom
//! filter of the block's trace IDs, one bloom filter per frame of the
//! engine's index keys (resource or span attribute = value) its spans
//! carry, the journal sequence the seal covered (replayed spans at or below
//! it that the block holds are not applied again) and, for a merge, the
//! files it replaces.
//!
//! Index keys are bloom filters rather than exact postings because most of
//! them are near-unique (URL paths with IDs, client addresses, pod names):
//! exact postings cost about 500 KB of memory per 30-second block at the
//! hub's rate, filters about 10 bits a key, and a frame points at a frame
//! either way.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use artemis_storage::{
    StorageError,
    block::{self, Block, BlockWriter},
};
use opentelemetry_proto::tonic::trace::v1::Span;
use prost::Message;

use crate::{
    engine::{Error, IndexPolicy, index_keys},
    model::{self, Context, Entry, SharedContext, SpanId, TraceId},
};

/// Encoded span bytes per frame before the next trace starts a new one.
const FRAME_BYTES: usize = 1 << 20;
/// Encoded span bytes per frame before even the same trace goes on in a new
/// one. One trace of the hub outgrew the block crate's 256 MiB frame when
/// its hour's seals were joined; every merge of that hour failed, no later
/// hour was tried, and each ingester kept 41 000 seals (2026-12-22).
/// Versions up to 0.2.211 refuse a block with a split trace.
const SPLIT_BYTES: usize = 8 << 20;
const BLOOM_BITS_PER_KEY: usize = 10;
const BLOOM_HASHES: u32 = 7;

#[derive(Clone, PartialEq, Message)]
struct Meta {
    #[prost(uint32, tag = "1")]
    version: u32,
    #[prost(string, tag = "2")]
    tenant: String,
    /// Earliest span start and latest span end.
    #[prost(uint64, tag = "3")]
    min_time: u64,
    #[prost(uint64, tag = "4")]
    max_time: u64,
    /// The highest journal sequence the block covers.
    #[prost(uint64, tag = "5")]
    through: u64,
    /// 0 for a seal of the head, 1 for a merge of blocks.
    #[prost(uint32, tag = "6")]
    level: u32,
    #[prost(string, repeated, tag = "7")]
    replaces: Vec<String>,
    #[prost(bytes = "vec", tag = "8")]
    bloom: Vec<u8>,
    #[prost(uint64, tag = "9")]
    traces: u64,
    /// Per frame, a bloom filter of the index keys its spans carry.
    #[prost(bytes = "vec", repeated, tag = "10")]
    frame_keys: Vec<Vec<u8>>,
    /// Only the traces `thin::choose` kept are left. Versions before
    /// 0.2.214 do not know it and read the block as any other.
    #[prost(bool, tag = "11")]
    thinned: bool,
}

/// A frame's payload: the contexts once, then the spans grouped by context
/// (each group in trace order) and left encoded, so a read that filters on
/// resource attributes decodes only the groups whose context matches.
#[derive(Clone, PartialEq, Message)]
struct Frame {
    #[prost(message, repeated, tag = "1")]
    contexts: Vec<Context>,
    #[prost(message, repeated, tag = "3")]
    groups: Vec<Group>,
}

#[derive(Clone, PartialEq, Message)]
struct Group {
    #[prost(uint32, tag = "1")]
    context: u32,
    #[prost(uint32, tag = "2")]
    count: u32,
    /// An encoded `Spans`.
    #[prost(bytes = "bytes", tag = "3")]
    spans: prost::bytes::Bytes,
}

/// `Frame` read for span keys only: prost skips the contexts and every
/// other span field without decoding them.
#[derive(Clone, PartialEq, Message)]
struct KeyFrame {
    #[prost(message, repeated, tag = "3")]
    groups: Vec<Group>,
}
#[derive(Clone, PartialEq, Message)]
struct KeySpans {
    #[prost(message, repeated, tag = "1")]
    spans: Vec<KeySpan>,
}
/// The ID fields of an OTLP `Span` (tags 1 and 2).
#[derive(Clone, PartialEq, Message)]
struct KeySpan {
    #[prost(bytes = "vec", tag = "1")]
    trace_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    span_id: Vec<u8>,
}

/// `Frame` and `Spans` with the contexts and spans left encoded: a lookup
/// decodes only what it returns.
#[derive(Clone, PartialEq, Message)]
struct RawFrame {
    #[prost(bytes = "bytes", repeated, tag = "1")]
    contexts: Vec<prost::bytes::Bytes>,
    #[prost(message, repeated, tag = "3")]
    groups: Vec<Group>,
}
#[derive(Clone, PartialEq, Message)]
struct RawSpans {
    #[prost(bytes = "bytes", repeated, tag = "1")]
    spans: Vec<prost::bytes::Bytes>,
}

#[derive(Clone, PartialEq, Message)]
struct Spans {
    #[prost(message, repeated, tag = "1")]
    spans: Vec<Span>,
}

/// A bloom filter over trace IDs or index keys, stable on disk.
struct Bloom {
    bits: Vec<u64>,
}

fn mix(mut value: u64) -> u64 {
    // splitmix64's finalizer.
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

fn hashes(trace: &TraceId) -> (u64, u64) {
    let high = u64::from_le_bytes(trace[..8].try_into().expect("trace ID length"));
    let low = u64::from_le_bytes(trace[8..].try_into().expect("trace ID length"));
    let first = mix(low ^ mix(high));
    (first, mix(first ^ 0x9e37_79b9_7f4a_7c15) | 1)
}

/// An even spread of trace IDs, whatever made them.
pub(crate) fn trace_hash(trace: &TraceId) -> u64 {
    hashes(trace).0
}

fn key_hashes(key: &[u8]) -> (u64, u64) {
    let mut state = mix(key.len() as u64);
    for chunk in key.chunks(8) {
        let mut word = [0u8; 8];
        word[..chunk.len()].copy_from_slice(chunk);
        state = mix(state ^ u64::from_le_bytes(word));
    }
    (state, mix(state ^ 0x9e37_79b9_7f4a_7c15) | 1)
}

impl Bloom {
    fn new(items: usize) -> Self {
        let words = (items * BLOOM_BITS_PER_KEY).div_ceil(64).max(1);
        Self {
            bits: vec![0; words],
        }
    }

    fn positions(&self, (first, step): (u64, u64)) -> impl Iterator<Item = usize> + use<> {
        let size = self.bits.len() as u64 * 64;
        (0..u64::from(BLOOM_HASHES))
            .map(move |index| (first.wrapping_add(index.wrapping_mul(step)) % size) as usize)
    }

    fn set(&mut self, hash: (u64, u64)) {
        for bit in self.positions(hash).collect::<Vec<_>>() {
            self.bits[bit / 64] |= 1 << (bit % 64);
        }
    }

    fn test(&self, hash: (u64, u64)) -> bool {
        self.positions(hash)
            .all(|bit| self.bits[bit / 64] & (1 << (bit % 64)) != 0)
    }

    fn insert(&mut self, trace: &TraceId) {
        self.set(hashes(trace));
    }

    fn may_contain(&self, trace: &TraceId) -> bool {
        self.test(hashes(trace))
    }

    fn encode(&self) -> Vec<u8> {
        self.bits
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect()
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() || !bytes.len().is_multiple_of(8) {
            return None;
        }
        Some(Self {
            bits: bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|word| u64::from_le_bytes(*word))
                .collect(),
        })
    }
}

fn posting(resource: bool, name: &str, value: &str) -> Vec<u8> {
    let mut key = Vec::with_capacity(name.len() + value.len() + 2);
    key.push(if resource { b'r' } else { b's' });
    key.extend_from_slice(name.as_bytes());
    key.push(0);
    key.extend_from_slice(value.as_bytes());
    key
}

pub(crate) fn directory(root: &Path, tenant: &str) -> PathBuf {
    root.join("blocks").join(tenant)
}

/// Bytes on disk of the blocks under `root` per kind of file, by extension:
/// how much of the volume are spans and how much is kept beside them to read
/// them fast. Walked again after ten minutes on a thread of its own; until
/// the first walk is over there is nothing to say.
pub(crate) fn bytes_by_kind(root: &Path) -> BTreeMap<String, u64> {
    type Walked = (Option<std::time::Instant>, BTreeMap<String, u64>);
    static LAST: std::sync::Mutex<Walked> = std::sync::Mutex::new((None, BTreeMap::new()));
    let last = || LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut now = last();
    if now.0.is_none_or(|at| at.elapsed().as_secs() >= 600) {
        now.0 = Some(std::time::Instant::now());
        let blocks = root.join("blocks");
        let _ = std::thread::Builder::new()
            .name("trace-disk-kinds".into())
            .spawn(move || last().1 = walk(&blocks));
    }
    now.1.clone()
}

pub(crate) fn walk(blocks: &Path) -> BTreeMap<String, u64> {
    let mut bytes = BTreeMap::new();
    let entries = |dir: &Path| std::fs::read_dir(dir).into_iter().flatten().flatten();
    for file in entries(blocks).flat_map(|tenant| entries(&tenant.path())) {
        if let Some(kind) = file.path().extension().and_then(|kind| kind.to_str())
            && let Ok(meta) = file.metadata()
        {
            *bytes.entry(kind.to_owned()).or_default() += meta.len();
        }
    }
    bytes
}

/// Writes whole traces (ascending trace ID) as one block.
struct Writer<'a> {
    writer: BlockWriter,
    policy: &'a IndexPolicy,
    frame_blooms: Vec<Vec<u8>>,
    bloom: Bloom,
    contexts: Vec<Context>,
    context_ids: BTreeMap<Vec<u8>, u32>,
    /// Spans per context ID, in trace order.
    groups: Vec<Vec<Span>>,
    frame_spans: usize,
    frame_keys: BTreeSet<Vec<u8>>,
    frame_bytes: usize,
    frame_time: (u64, u64),
    first: Option<TraceId>,
    last: TraceId,
    min_time: u64,
    max_time: u64,
    rollup: crate::rollup::Builder,
    summaries: crate::summary::Writer,
    timeline: crate::timeline::Writer,
}

impl<'a> Writer<'a> {
    fn create(
        root: &Path,
        tenant: &str,
        name: &str,
        traces: usize,
        policy: &'a IndexPolicy,
    ) -> Result<Self, Error> {
        Ok(Self {
            writer: BlockWriter::create(&directory(root, tenant), name, 3)?,
            policy,
            frame_blooms: Vec::new(),
            bloom: Bloom::new(traces),
            contexts: Vec::new(),
            context_ids: BTreeMap::new(),
            groups: Vec::new(),
            frame_spans: 0,
            frame_keys: BTreeSet::new(),
            frame_bytes: 0,
            frame_time: (u64::MAX, 0),
            first: None,
            last: [0; 16],
            min_time: u64::MAX,
            max_time: 0,
            rollup: crate::rollup::Builder::default(),
            summaries: crate::summary::Writer::create(&directory(root, tenant).join(name)),
            timeline: crate::timeline::Writer::default(),
        })
    }

    /// Adds spans of `trace`; a trace may come in several calls in a row.
    fn trace<'e>(
        &mut self,
        trace: TraceId,
        spans: impl IntoIterator<Item = &'e Entry>,
    ) -> Result<(), Error> {
        if self.frame_bytes >= FRAME_BYTES && self.last != trace {
            self.flush()?;
        }
        self.bloom.insert(&trace);
        for entry in spans {
            if self.frame_bytes >= SPLIT_BYTES {
                self.flush()?;
            }
            self.first.get_or_insert(trace);
            self.last = trace;
            let span = &entry.span;
            self.frame_bytes += span.encoded_len();
            self.frame_time.0 = self.frame_time.0.min(span.start_time_unix_nano);
            self.frame_time.1 = self.frame_time.1.max(span.end_time_unix_nano);
            for (resource, name, value) in index_keys(entry, self.policy) {
                self.frame_keys.insert(posting(resource, &name, &value));
            }
            let context = match self.context_ids.get(&entry.context.encoded) {
                Some(id) => *id,
                None => {
                    let id = self.contexts.len() as u32;
                    self.contexts.push(entry.context.value.clone());
                    self.context_ids.insert(entry.context.encoded.clone(), id);
                    self.groups.push(Vec::new());
                    id
                }
            };
            self.groups[context as usize].push(span.clone());
            self.rollup.add(entry);
            self.summaries.add(entry);
            self.timeline.add(entry);
            self.frame_spans += 1;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Error> {
        let Some(first) = self.first.take() else {
            return Ok(());
        };
        let count = u32::try_from(std::mem::take(&mut self.frame_spans))
            .map_err(|_| Error::Limit("sealed frame spans"))?;
        let groups = std::mem::take(&mut self.groups)
            .into_iter()
            .enumerate()
            .map(|(context, spans)| Group {
                context: context as u32,
                count: spans.len() as u32,
                spans: Spans { spans }.encode_to_vec().into(),
            })
            .collect();
        let payload = Frame {
            contexts: std::mem::take(&mut self.contexts),
            groups,
        }
        .encode_to_vec();
        self.context_ids.clear();
        let mut key = first.to_vec();
        key.extend_from_slice(&self.last);
        let (start, end) = std::mem::replace(&mut self.frame_time, (u64::MAX, 0));
        self.min_time = self.min_time.min(start);
        self.max_time = self.max_time.max(end);
        self.writer.add(&key, (start, end), count, &payload)?;
        self.timeline.flush();
        let keys = std::mem::take(&mut self.frame_keys);
        let mut bloom = Bloom::new(keys.len());
        for key in &keys {
            bloom.set(key_hashes(key));
        }
        self.frame_blooms.push(bloom.encode());
        self.frame_bytes = 0;
        Ok(())
    }

    fn finish(
        mut self,
        tenant: &str,
        (through, level): (u64, u32),
        replaces: Vec<String>,
        traces: u64,
        thinned: bool,
    ) -> Result<PathBuf, Error> {
        self.flush()?;
        let meta = Meta {
            version: 3,
            tenant: tenant.into(),
            min_time: self.min_time.min(self.max_time),
            max_time: self.max_time,
            through,
            level,
            replaces,
            bloom: self.bloom.encode(),
            traces,
            frame_keys: self.frame_blooms,
            thinned,
        };
        let rollup = std::mem::take(&mut self.rollup);
        let path = self
            .writer
            .finish(&BTreeMap::new(), &meta.encode_to_vec())?;
        crate::rollup::write(&path, rollup);
        self.summaries.finish(&path);
        self.timeline.finish(&path);
        Ok(path)
    }
}

/// Writes one block of whole traces sealed from the head at journal
/// sequence `through`.
pub(crate) fn write(
    root: &Path,
    tenant: &str,
    traces: &BTreeMap<TraceId, Vec<&Entry>>,
    through: u64,
    policy: &IndexPolicy,
) -> Result<PathBuf, Error> {
    let mut writer = Writer::create(
        root,
        tenant,
        &format!("{through:020}.blk"),
        traces.len(),
        policy,
    )?;
    for (trace, spans) in traces {
        writer.trace(*trace, spans.iter().copied())?;
    }
    writer.finish(tenant, (through, 0), Vec::new(), traces.len() as u64, false)
}

/// Merges `inputs` (blocks of one tenant) into one block, walking their
/// frames in trace-ID order, one decoded frame per input at a time. A trace
/// held by several inputs is joined; a span held twice is kept once. Its
/// spans are written as they are read, never all held: one trace may be
/// hundreds of megabytes. With `keep`, only those traces are written, and
/// of a trace over `thin::TRACE_SPANS` the rest only where it failed.
pub(crate) fn merge(
    root: &Path,
    tenant: &str,
    inputs: &[&Sealed],
    policy: &IndexPolicy,
    keep: Option<&HashSet<TraceId>>,
) -> Result<PathBuf, Error> {
    let (Some(first), Some(last)) = (
        inputs.iter().map(|block| block.through).min(),
        inputs.iter().map(|block| block.through).max(),
    ) else {
        return Err(Error::Limit("empty block merge"));
    };
    let traces = keep.map_or_else(
        || inputs.iter().map(|block| block.traces).sum::<u64>() as usize,
        HashSet::len,
    );
    // Its own name: a merged hour thinned alone would else replace its file
    // and then be deleted as its own input.
    let suffix = if keep.is_some() { "-thin" } else { "" };
    let mut writer = Writer::create(
        root,
        tenant,
        &format!("{first:020}-{last:020}{suffix}.blk"),
        traces,
        policy,
    )?;
    // Per input: its decoded frame (traces in ascending ID) and next frame.
    struct Input {
        traces: std::vec::IntoIter<(TraceId, Vec<Entry>)>,
        next_frame: u32,
    }
    let mut cursors: Vec<Input> = inputs
        .iter()
        .map(|_| Input {
            traces: Vec::new().into_iter(),
            next_frame: 0,
        })
        .collect();
    let mut heap = BinaryHeap::new();
    let mut pending: Vec<Option<(TraceId, Vec<Entry>)>> = (0..inputs.len()).map(|_| None).collect();
    let advance = |index: usize,
                   cursors: &mut Vec<Input>,
                   pending: &mut Vec<Option<(TraceId, Vec<Entry>)>>|
     -> Result<Option<TraceId>, Error> {
        loop {
            if let Some(trace) = cursors[index].traces.next() {
                let id = trace.0;
                pending[index] = Some(trace);
                return Ok(Some(id));
            }
            let block = inputs[index];
            let frame = cursors[index].next_frame;
            if frame as usize >= block.frame_count() {
                return Ok(None);
            }
            cursors[index].next_frame += 1;
            cursors[index].traces = by_trace(block.entries_once(frame)?).into_iter();
        }
    };
    for index in 0..inputs.len() {
        if let Some(id) = advance(index, &mut cursors, &mut pending)? {
            heap.push(Reverse((id, index)));
        }
    }
    let mut written = 0;
    while let Some(Reverse((id, _))) = heap.peek().copied() {
        let mut seen: HashSet<SpanId> = HashSet::new();
        let wanted = keep.is_none_or(|keep| keep.contains(&id));
        while let Some(&Reverse((next, index))) = heap.peek() {
            if next != id {
                break;
            }
            heap.pop();
            let (_, mut entries) = pending[index].take().expect("pending trace");
            if wanted {
                entries.retain(|entry| {
                    seen.insert(entry.span_id)
                        && (keep.is_none()
                            || seen.len() <= crate::thin::TRACE_SPANS
                            || crate::thin::failed(entry))
                });
                writer.trace(id, &entries)?;
            }
            if let Some(next) = advance(index, &mut cursors, &mut pending)? {
                heap.push(Reverse((next, index)));
            }
        }
        written += u64::from(wanted);
    }
    writer.finish(
        tenant,
        (last, 1),
        inputs
            .iter()
            .filter_map(|block| block.file_name().map(str::to_owned))
            .collect(),
        written,
        keep.is_some(),
    )
}

fn by_trace(entries: Vec<Entry>) -> Vec<(TraceId, Vec<Entry>)> {
    let mut traces: Vec<(TraceId, Vec<Entry>)> = Vec::new();
    for entry in entries {
        match traces.last_mut() {
            Some((id, spans)) if *id == entry.trace_id => spans.push(entry),
            _ => traces.push((entry.trace_id, vec![entry])),
        }
    }
    traces
}

/// One sealed block, its footer in memory.
pub(crate) struct Sealed {
    block: Block,
    /// Unique for the process: caches key on it, as a merged block may
    /// reuse a freed allocation or another block's `through`.
    pub(crate) id: u64,
    pub(crate) min_time: u64,
    pub(crate) max_time: u64,
    pub(crate) through: u64,
    /// 0 for a seal, 1 for a merge.
    pub(crate) level: u32,
    pub(crate) traces: u64,
    /// Only the traces `thin::choose` kept are left.
    pub(crate) thinned: bool,
    replaces: Vec<String>,
    bloom: Bloom,
    frame_keys: Vec<Bloom>,
    /// Each frame's first and last trace ID, ascending; a split trace ends
    /// one frame and starts the next.
    ranges: Vec<(TraceId, TraceId)>,
}

/// Fills the read caches (decoded rollups; span IDs of blocks sealed from
/// the head) for `blocks` on a background thread, oldest first so the
/// newest stay when a cache is full: the first metrics query after a
/// restart read them all itself (4.6 s against 0.5 s warm, 2026-12-05).
/// Only blocks ending within `WARM_WINDOW` of the newest are read. Rollups
/// are read a section at a time, quickly enough to need no warming.
pub(crate) fn warm(mut blocks: Vec<Arc<Sealed>>) {
    let Some(newest) = blocks.iter().map(|block| block.max_time).max() else {
        return;
    };
    blocks.retain(|block| block.max_time + WARM_WINDOW >= newest);
    blocks.sort_by_key(|block| block.max_time);
    let spawned = std::thread::Builder::new()
        .name("trace-cache-warm".into())
        .spawn(move || {
            // Before the caches, which take half an hour to fill: without
            // them every search of the last hours decodes frames. Newest
            // first; older blocks get theirs from the merges.
            let mut written = 0usize;
            for block in blocks.iter().rev() {
                if block.max_time + SUMMARY_WINDOW < newest {
                    break;
                }
                written += usize::from(crate::summary::write_missing(block).unwrap_or(false));
            }
            if written > 0 {
                tracing::info!(written, "trace summaries written for older blocks");
            }
            for block in &blocks {
                if block.level == 0 && block.max_time + KEYS_WINDOW >= newest {
                    let _ = block.all_span_keys();
                }
                crate::engine::warm_tag_names(block);
                if block.level > 0 {
                    let _ = block.frame_times();
                }
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "trace cache warm-up not started");
    }
}

/// Rewrites the rollups of `blocks`, which an older version wrote, newest
/// first, so a key added to the rollups answers from
/// them at once rather than as the old blocks age out: after
/// `http.response.status_code` was added, 1 386 of an hour's 2 054 blocks
/// still lacked it and the Traces facets decoded them all (2026-12-06).
/// One rewrite at a time across the process.
pub(crate) fn rewrite_outdated(blocks: &[Arc<Sealed>]) {
    static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if RUNNING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let mut rewritten = 0usize;
    for block in blocks.iter().rev() {
        if !block.path().exists() {
            continue;
        }
        let began = std::time::Instant::now();
        let mut builder = crate::rollup::Builder::default();
        // The columns hold all a rollup counts, in a few percent of the bytes.
        let counted = crate::columns::every(block, &crate::rollup::reads(), |entry| {
            builder.add(entry);
        });
        let read = if counted {
            Ok(())
        } else {
            builder = crate::rollup::Builder::default();
            (0..block.frame_count() as u32).try_for_each(|frame| {
                block
                    .entries_once(frame)
                    .map(|entries| entries.iter().for_each(|entry| builder.add(entry)))
            })
        };
        // A merge may have replaced the block meanwhile; its rollup went with it.
        if read.is_ok() && block.path().exists() {
            crate::rollup::write(block.path(), builder);
            if !block.path().exists() {
                let _ = std::fs::remove_file(crate::rollup::path_of(block.path()));
            }
            rewritten += 1;
            if rewritten.is_multiple_of(100) {
                tracing::info!(rewritten, "trace rollups counted again");
            }
        }
        // Queries and ingest come first.
        std::thread::sleep(began.elapsed() / 2);
    }
    if rewritten > 0 {
        tracing::info!(rewritten, "trace rollups rewritten to the current version");
    }
    RUNNING.store(false, std::sync::atomic::Ordering::Release);
}

/// How far back from the newest block `warm` reads rollups, and span IDs.
const WARM_WINDOW: u64 = 24 * 3_600_000_000_000;
/// How far back it writes summaries for blocks without: the hours merges
/// leave alone, and the one before.
const SUMMARY_WINDOW: u64 = 4 * 3_600_000_000_000;
const KEYS_WINDOW: u64 = 2 * 3_600_000_000_000;

/// Bytes and entries held by the span-ID cache, for `/metrics`.
pub(crate) fn key_cache_usage() -> (usize, usize) {
    let cache = KEY_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (cache.bytes, cache.entries.len())
}

/// Span IDs kept by `Sealed::all_span_keys`, by block id.
const KEY_CACHE_BYTES: usize = 256 << 20;

#[derive(Default)]
struct KeyCache {
    entries: std::collections::HashMap<u64, Arc<Vec<(TraceId, model::SpanId)>>>,
    order: std::collections::VecDeque<(u64, usize)>,
    bytes: usize,
}

static KEY_CACHE: std::sync::LazyLock<std::sync::Mutex<KeyCache>> =
    std::sync::LazyLock::new(Default::default);

/// Per frame, its traces' time spans sorted by start, with the running
/// maximum of their ends: a frame holds a span meeting `[start, end]` only
/// if some trace starting by `end` ends at or after `start`. Frames are in
/// trace-ID order, so each spans its block's whole time and the frame
/// times prune nothing; a pod's 2-second drill-down decoded every frame
/// of every overlapping merged block, 8-14 s an ingester (2026-12-07).
/// Times are whole seconds from `base` (starts down, ends up), half the
/// memory of nanoseconds: 0.2.180 kept 146 of an ingester's 766 blocks in
/// 192 MiB.
pub(crate) struct FrameTimes {
    base: u64,
    frames: Vec<(Vec<u32>, Vec<u32>)>,
}

impl FrameTimes {
    fn bytes(&self) -> usize {
        self.frames
            .iter()
            .map(|(starts, ends)| 4 * (starts.len() + ends.len()) + 48)
            .sum::<usize>()
            + 64
    }

    /// One frame's traces' (start, end): sorted, with the running maximum
    /// of the ends.
    fn frame(mut spans: Vec<(u32, u32)>) -> (Vec<u32>, Vec<u32>) {
        spans.sort_unstable();
        let mut most = 0;
        spans
            .into_iter()
            .map(|(start, end)| {
                most = most.max(end);
                (start, most)
            })
            .unzip()
    }

    pub(crate) fn meets(&self, frame: u32, start: u64, end: u64) -> bool {
        let (start, end) = (self.floor(start), self.floor(end));
        self.frames
            .get(frame as usize)
            .is_none_or(|(starts, ends)| {
                let began = starts.partition_point(|&first| first <= end);
                began > 0 && ends[began - 1] >= start
            })
    }

    fn floor(&self, time: u64) -> u32 {
        u32::try_from(time.saturating_sub(self.base) / 1_000_000_000).unwrap_or(u32::MAX)
    }

    fn ceil(&self, time: u64) -> u32 {
        u32::try_from(time.saturating_sub(self.base).div_ceil(1_000_000_000)).unwrap_or(u32::MAX)
    }
}

/// Decompressed frames kept by `Sealed::frame`, by block and frame id.
/// A Traces page's connection drill-down sends dozens of searches over
/// windows seconds apart; each read, checked and unpacked the same frames
/// again, about 265 ms of CPU a search, and forty queued to 3-8 s
/// (2026-12-07). At 192 MiB the hub hit 8% of reads under real use
/// (2026-12-08): search windows and trace metrics over the same hours
/// pushed frames out before the next window reused them, and a page of
/// searches took 8-14 s each. `ARTEMIS_FRAME_CACHE_MIB` sets the size.
const FRAME_CACHE_MIB: usize = 512;

fn frame_cache_bytes() -> usize {
    static BYTES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("ARTEMIS_FRAME_CACHE_MIB")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(FRAME_CACHE_MIB)
            << 20
    })
}

#[derive(Default)]
struct FrameCache {
    entries: std::collections::HashMap<(u64, u32), prost::bytes::Bytes>,
    order: std::collections::VecDeque<((u64, u32), usize)>,
    bytes: usize,
}

static FRAME_CACHE: std::sync::LazyLock<std::sync::Mutex<FrameCache>> =
    std::sync::LazyLock::new(Default::default);
static FRAME_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FRAME_MISSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Bytes, entries, hits and misses of the frame cache, for `/metrics`.
pub(crate) fn frame_cache_usage() -> (usize, usize, u64, u64) {
    let cache = FRAME_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (
        cache.bytes,
        cache.entries.len(),
        FRAME_HITS.load(std::sync::atomic::Ordering::Relaxed),
        FRAME_MISSES.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// `FrameTimes` kept by `Sealed::frame_times`, by block id.
const TIME_CACHE_BYTES: usize = 640 << 20;

#[derive(Default)]
struct TimeCache {
    entries: std::collections::HashMap<u64, Arc<FrameTimes>>,
    order: std::collections::VecDeque<(u64, usize)>,
    bytes: usize,
}

static TIME_CACHE: std::sync::LazyLock<std::sync::Mutex<TimeCache>> =
    std::sync::LazyLock::new(Default::default);

/// Bytes and entries held by the frame-time cache, for `/metrics`.
pub(crate) fn time_cache_usage() -> (usize, usize) {
    let cache = TIME_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (cache.bytes, cache.entries.len())
}

/// The trace ID and times of an OTLP `Span` (tags 1, 7 and 8).
#[derive(Clone, PartialEq, Message)]
struct TimeSpan {
    #[prost(bytes = "vec", tag = "1")]
    trace_id: Vec<u8>,
    #[prost(fixed64, tag = "7")]
    start_time_unix_nano: u64,
    #[prost(fixed64, tag = "8")]
    end_time_unix_nano: u64,
}
#[derive(Clone, PartialEq, Message)]
struct TimeSpans {
    #[prost(message, repeated, tag = "1")]
    spans: Vec<TimeSpan>,
}

/// Opens every block of `tenant`, oldest seal first, deleting the inputs a
/// completed merge replaced.
pub(crate) fn open_all(root: &Path, tenant: &str) -> Result<Vec<Arc<Sealed>>, Error> {
    let dir = directory(root, tenant);
    block::remove_temporary(&dir)?;
    let mut paths = match std::fs::read_dir(&dir) {
        Ok(entries) => entries
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(StorageError::from(error).into()),
    };
    // A rollup whose block is gone (a crash between the two deletes, or a
    // version that knew no rollups deleted the block) is removed.
    for path in paths.iter().filter(|path| {
        crate::rollup::is_rollup(path)
            || crate::summary::is_summary(path)
            || crate::columns::is_columns(path)
            || crate::timeline::is_timeline(path)
    }) {
        if !path.with_extension("blk").exists() {
            remove_file(path)?;
        }
    }
    paths.retain(|path| path.extension().is_some_and(|ext| ext == "blk"));
    paths.sort();
    let mut sealed = Vec::with_capacity(paths.len());
    for path in paths {
        sealed.push(open_one(&path, tenant)?);
    }
    let replaced: BTreeSet<String> = sealed
        .iter()
        .flat_map(|block| block.replaces.iter().cloned())
        .collect();
    let mut kept = Vec::with_capacity(sealed.len());
    for block in sealed {
        if block
            .file_name()
            .is_some_and(|name| replaced.contains(name))
        {
            remove(block.path())?;
        } else {
            kept.push(Arc::new(block));
        }
    }
    kept.sort_by_key(|block| block.through);
    Ok(kept)
}

pub(crate) fn open_one(path: &Path, tenant: &str) -> Result<Sealed, Error> {
    let corrupt = |what| Error::Storage(StorageError::Corrupt(what));
    let mut block = Block::open(path)?;
    let meta = Meta::decode(block.meta()).map_err(|_| corrupt("sealed trace block metadata"))?;
    let bloom = Bloom::decode(&meta.bloom).ok_or(corrupt("sealed trace bloom filter"))?;
    let frame_keys = meta
        .frame_keys
        .iter()
        .map(|bytes| Bloom::decode(bytes))
        .collect::<Option<Vec<_>>>()
        .ok_or(corrupt("sealed trace key filter"))?;
    if meta.version != 3
        || meta.tenant != tenant
        || frame_keys.len() != block.frames().len()
        || meta.min_time > meta.max_time
        || meta.level > 1
        || (meta.level == 0 && !meta.replaces.is_empty())
    {
        return Err(corrupt("sealed trace block metadata"));
    }
    let mut ranges = Vec::with_capacity(block.frames().len());
    for frame in block.frames() {
        let (Ok(first), Ok(last)) = (
            TraceId::try_from(frame.key.get(..16).unwrap_or_default()),
            TraceId::try_from(frame.key.get(16..).unwrap_or_default()),
        ) else {
            return Err(corrupt("sealed trace frame key"));
        };
        if first > last || ranges.last().is_some_and(|(_, previous)| *previous > first) {
            return Err(corrupt("sealed trace frame order"));
        }
        ranges.push((first, last));
    }
    block.release_keys();
    block.release_meta();
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    Ok(Sealed {
        id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        min_time: meta.min_time,
        max_time: meta.max_time,
        through: meta.through,
        level: meta.level,
        traces: meta.traces,
        thinned: meta.thinned,
        replaces: meta.replaces,
        bloom,
        frame_keys,
        ranges,
        block,
    })
}

/// Deletes `block`'s files (`remove`) and what the caches keep of it:
/// a merge or retention replaced it, so no new read asks for it.
pub(crate) fn retire(block: &Sealed) -> Result<(), Error> {
    crate::rollup::forget(block.path());
    let id = block.id;
    crate::columns::forget(id);
    crate::timeline::forget(id);
    {
        let mut cache = KEY_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cache.entries.remove(&id).is_some() {
            let size: usize = cache
                .order
                .iter()
                .filter(|kept| kept.0 == id)
                .map(|kept| kept.1)
                .sum();
            cache.order.retain(|kept| kept.0 != id);
            cache.bytes -= size;
        }
    }
    {
        let mut cache = TIME_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cache.entries.remove(&id).is_some() {
            let size: usize = cache
                .order
                .iter()
                .filter(|kept| kept.0 == id)
                .map(|kept| kept.1)
                .sum();
            cache.order.retain(|kept| kept.0 != id);
            cache.bytes -= size;
        }
    }
    remove(block.path())
}

/// Deletes a block file, its rollup, summaries and columns; one already gone counts as deleted.
pub(crate) fn remove(path: &Path) -> Result<(), Error> {
    remove_file(&crate::rollup::path_of(path))?;
    remove_file(&crate::summary::path_of(path))?;
    remove_file(&crate::columns::path_of(path))?;
    remove_file(&crate::timeline::path_of(path))?;
    remove_file(path)
}

fn remove_file(path: &Path) -> Result<(), Error> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(StorageError::from(error).into())
        }
        _ => Ok(()),
    }
}

impl Sealed {
    pub(crate) fn overlaps(&self, start: u64, end: u64) -> bool {
        self.min_time <= end && self.max_time >= start
    }

    pub(crate) fn path(&self) -> &Path {
        self.block.path()
    }

    pub(crate) fn file_name(&self) -> Option<&str> {
        self.block.path().file_name().and_then(|name| name.to_str())
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.block.heap_bytes()
            + 8 * self.bloom.bits.len()
            + self
                .frame_keys
                .iter()
                .map(|bloom| 8 * bloom.bits.len() + 24)
                .sum::<usize>()
            + 32 * self.ranges.len()
    }

    #[allow(dead_code)] // block metrics (T5b) use it
    pub(crate) fn frame_count(&self) -> usize {
        self.ranges.len()
    }

    /// Frames whose spans may match every `(resource, key, value)` given
    /// (all frames without any), and whose time span meets `[start, end]`.
    pub(crate) fn matching(
        &self,
        indexed: &[(bool, &str, &str)],
        start: u64,
        end: u64,
    ) -> Vec<u32> {
        let keys: Vec<(u64, u64)> = indexed
            .iter()
            .map(|(resource, key, value)| key_hashes(&posting(*resource, key, value)))
            .collect();
        (0..self.frame_keys.len() as u32)
            .filter(|id| {
                let bloom = &self.frame_keys[*id as usize];
                keys.iter().all(|key| bloom.test(*key))
            })
            .filter(|id| {
                let frame = &self.block.frames()[*id as usize];
                frame.first <= end && frame.last >= start
            })
            .collect()
    }

    /// The frames that may hold `trace`: at most one, unless it was split.
    pub(crate) fn frames_of(&self, trace: &TraceId) -> std::ops::Range<u32> {
        if !self.bloom.may_contain(trace) {
            return 0..0;
        }
        self.frames_between(trace)
    }

    /// `frames_of` by the frames' ID ranges alone.
    fn frames_between(&self, trace: &TraceId) -> std::ops::Range<u32> {
        let from = self.ranges.partition_point(|(_, last)| last < trace);
        let to = self.ranges.partition_point(|(first, _)| first <= trace);
        from as u32..to.max(from) as u32
    }

    /// Every (trace, span) ID of the block, sorted, read once per process
    /// and kept (`KEY_CACHE_BYTES`, oldest out): the exact test of whether
    /// the head holds one of the block's spans (`Reader::head_may_share`).
    pub(crate) fn all_span_keys(&self) -> Result<Arc<Vec<(TraceId, model::SpanId)>>, Error> {
        if let Some(keys) = KEY_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .get(&self.id)
        {
            return Ok(keys.clone());
        }
        let mut keys = Vec::new();
        for frame in 0..self.frame_count() as u32 {
            keys.extend(self.span_keys(frame)?);
        }
        keys.sort_unstable();
        keys.dedup();
        let keys = Arc::new(keys);
        let size = keys.len() * std::mem::size_of::<(TraceId, model::SpanId)>() + 64;
        let mut cache = KEY_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if size <= KEY_CACHE_BYTES / 4 && !cache.entries.contains_key(&self.id) {
            cache.entries.insert(self.id, keys.clone());
            cache.order.push_back((self.id, size));
            cache.bytes += size;
            while cache.bytes > KEY_CACHE_BYTES {
                let Some((oldest, gone)) = cache.order.pop_front() else {
                    break;
                };
                cache.entries.remove(&oldest);
                cache.bytes -= gone;
            }
        }
        Ok(keys)
    }

    /// Whether pruning `[start, end]` by `frame_times` can pay: the window
    /// is under half the block's time and does not cover it.
    pub(crate) fn narrow(&self, start: u64, end: u64) -> bool {
        let span = self.max_time.saturating_sub(self.min_time);
        end.saturating_sub(start) < span / 2 && (start > self.min_time || end < self.max_time)
    }

    /// The block's `FrameTimes`, read once per process (span IDs and times
    /// only) and kept (`TIME_CACHE_BYTES`, oldest out).
    pub(crate) fn frame_times(&self) -> Result<Arc<FrameTimes>, Error> {
        if let Some(times) = self.cached_times() {
            return Ok(times);
        }
        let times = match self.summary_times() {
            Some(times) => times,
            None => self.span_times()?,
        };
        let times = Arc::new(times);
        let size = times.bytes();
        let mut cache = TIME_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if size <= TIME_CACHE_BYTES / 4 && !cache.entries.contains_key(&self.id) {
            cache.entries.insert(self.id, times.clone());
            cache.order.push_back((self.id, size));
            cache.bytes += size;
            while cache.bytes > TIME_CACHE_BYTES {
                let Some((oldest, gone)) = cache.order.pop_front() else {
                    break;
                };
                cache.entries.remove(&oldest);
                cache.bytes -= gone;
            }
        }
        Ok(times)
    }

    /// `frame_times`, when it was read before.
    pub(crate) fn cached_times(&self) -> Option<Arc<FrameTimes>> {
        TIME_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .get(&self.id)
            .cloned()
    }

    #[cfg(test)]
    pub(crate) fn forget_times(&self) {
        let mut cache = TIME_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(times) = cache.entries.remove(&self.id) {
            cache.bytes -= times.bytes();
            cache.order.retain(|(id, _)| *id != self.id);
        }
    }

    /// `FrameTimes` from the block's summary file, a small part of the
    /// block: each trace's first start and last end, in every frame that
    /// may hold it. None unless the file holds every trace of the block.
    fn summary_times(&self) -> Option<FrameTimes> {
        let mut times = FrameTimes {
            base: self.min_time,
            frames: Vec::with_capacity(self.frame_count()),
        };
        let mut frames: Vec<Vec<(u32, u32)>> = vec![Vec::new(); self.frame_count()];
        let mut traces = 0u64;
        crate::summary::times(self.path(), |trace, first, last| {
            traces += 1;
            for frame in self.frames_between(&trace) {
                frames[frame as usize].push((times.floor(first), times.ceil(last)));
            }
        })?;
        if traces != self.traces || frames.iter().any(Vec::is_empty) {
            return None;
        }
        times
            .frames
            .extend(frames.into_iter().map(FrameTimes::frame));
        Some(times)
    }

    /// `FrameTimes` from the spans themselves: the whole block is read.
    fn span_times(&self) -> Result<FrameTimes, Error> {
        let corrupt = || Error::Storage(StorageError::Corrupt("sealed trace frame"));
        let mut times = FrameTimes {
            base: self.min_time,
            frames: Vec::with_capacity(self.frame_count()),
        };
        for id in 0..self.frame_count() as u32 {
            let bytes = prost::bytes::Bytes::from(self.block.read(id)?);
            let frame = KeyFrame::decode(bytes).map_err(|_| corrupt())?;
            let mut traces: std::collections::HashMap<Vec<u8>, (u64, u64)> =
                std::collections::HashMap::new();
            for group in frame.groups {
                for span in TimeSpans::decode(group.spans).map_err(|_| corrupt())?.spans {
                    let times = traces.entry(span.trace_id).or_insert((u64::MAX, 0));
                    times.0 = times.0.min(span.start_time_unix_nano);
                    times.1 = times.1.max(span.end_time_unix_nano);
                }
            }
            let spans = traces
                .into_values()
                .map(|(first, last)| (times.floor(first), times.ceil(last)))
                .collect();
            times.frames.push(FrameTimes::frame(spans));
        }
        Ok(times)
    }

    /// Frame `id`'s (trace, span) IDs, without decoding the spans: a seal
    /// asks this of every older block that may hold a trace it seals.
    pub(crate) fn span_keys(&self, id: u32) -> Result<Vec<(TraceId, model::SpanId)>, Error> {
        let corrupt = || Error::Storage(StorageError::Corrupt("sealed trace frame"));
        let bytes = prost::bytes::Bytes::from(self.block.read(id)?);
        let frame = KeyFrame::decode(bytes).map_err(|_| corrupt())?;
        let mut keys = Vec::new();
        for group in frame.groups {
            let spans = KeySpans::decode(group.spans).map_err(|_| corrupt())?.spans;
            if spans.len() != group.count as usize {
                return Err(corrupt());
            }
            for span in spans {
                keys.push((
                    model::id(&span.trace_id).map_err(|_| corrupt())?,
                    model::id(&span.span_id).map_err(|_| corrupt())?,
                ));
            }
        }
        keys.sort_unstable();
        keys.dedup();
        Ok(keys)
    }

    /// Frame `id` decompressed, from `FRAME_CACHE` when it is there.
    fn frame(&self, id: u32) -> Result<prost::bytes::Bytes, Error> {
        if let Some(bytes) = self.cached_frame(id) {
            return Ok(bytes);
        }
        let bytes = prost::bytes::Bytes::from(self.block.read(id)?);
        self.keep_frame(id, &bytes);
        Ok(bytes)
    }

    fn cached_frame(&self, id: u32) -> Option<prost::bytes::Bytes> {
        use std::sync::atomic::Ordering::Relaxed;
        let found = FRAME_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .get(&(self.id, id))
            .cloned();
        let counter = if found.is_some() {
            &FRAME_HITS
        } else {
            &FRAME_MISSES
        };
        counter.fetch_add(1, Relaxed);
        found
    }

    fn keep_frame(&self, id: u32, bytes: &prost::bytes::Bytes) {
        let key = (self.id, id);
        let size = bytes.len();
        let mut cache = FRAME_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let limit = frame_cache_bytes();
        if size <= limit / 16 && !cache.entries.contains_key(&key) {
            cache.entries.insert(key, bytes.clone());
            cache.order.push_back((key, size));
            cache.bytes += size;
            while cache.bytes > limit {
                let Some((oldest, gone)) = cache.order.pop_front() else {
                    break;
                };
                cache.entries.remove(&oldest);
                cache.bytes -= gone;
            }
        }
    }

    /// Decodes frame `id`'s spans, in trace-ID order.
    /// Frame `id`'s spans in trace order.
    pub(crate) fn entries(&self, id: u32) -> Result<Vec<Entry>, Error> {
        self.sorted(self.decode_frame(id, self.frame(id)?)?)
    }

    /// `entries` for a pass that reads every frame once (merge, rollup
    /// rewrite, tag-name scan): the frames skip `FRAME_CACHE`, which they
    /// would otherwise fill and empty of what searches reuse (0 hits at
    /// 512 MiB right after a restart, 2026-12-08).
    pub(crate) fn entries_once(&self, id: u32) -> Result<Vec<Entry>, Error> {
        let bytes = prost::bytes::Bytes::from(self.block.read(id)?);
        self.sorted(self.decode_frame(id, bytes)?)
    }

    #[cfg(test)]
    fn cached(&self, id: u32) -> bool {
        FRAME_CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .contains_key(&(self.id, id))
    }

    fn sorted(&self, mut entries: Vec<Entry>) -> Result<Vec<Entry>, Error> {
        // Groups are each in trace order; a stable sort keeps a trace's
        // spans in the order they were written.
        entries.sort_by_key(|entry| entry.trace_id);
        Ok(entries)
    }

    /// Frame `id`'s spans that `sieve` lets through, and how many it looked
    /// at. The rest are never decoded (`raw`).
    pub(crate) fn sifted(
        &self,
        id: u32,
        sieve: &crate::raw::Sieve<'_>,
    ) -> Result<(Vec<Entry>, usize), Error> {
        let mut looked = 0;
        let mut found = Vec::new();
        self.each_group(id, |context, spans| {
            if !sieve.takes_context(context) {
                return Ok(());
            }
            looked += spans.len();
            for bytes in spans {
                if crate::raw::RawSpan::read(bytes).is_none_or(|span| sieve.may(&span, context)) {
                    found.push(self.entry(id, context, bytes)?);
                }
            }
            Ok(())
        })?;
        Ok((found, looked))
    }

    /// Frame `id`'s traces that have, for each of `sieves`, a span it lets
    /// through, each whole: what a structural query needs to follow parents.
    pub(crate) fn sifted_traces(
        &self,
        id: u32,
        sieves: &[crate::raw::Sieve<'_>],
    ) -> Result<(Vec<Entry>, usize), Error> {
        let all = (1u64 << sieves.len().min(63)) - 1;
        let mut looked = 0;
        // Which sieves each trace has passed; every bit for one whose spans
        // cannot be read in place.
        let mut passed: std::collections::HashMap<Vec<u8>, u64> = std::collections::HashMap::new();
        let mut unread = false;
        self.each_group(id, |context, spans| {
            looked += spans.len();
            let takes: Vec<bool> = sieves.iter().map(|s| s.takes_context(context)).collect();
            for bytes in spans {
                let Some(span) = crate::raw::RawSpan::read(bytes) else {
                    unread = true;
                    continue;
                };
                let mut bits = 0;
                for (at, sieve) in sieves.iter().take(63).enumerate() {
                    if takes[at] && sieve.may(&span, context) {
                        bits |= 1 << at;
                    }
                }
                if bits != 0 {
                    match passed.get_mut(span.trace) {
                        Some(kept) => *kept |= bits,
                        None => {
                            passed.insert(span.trace.to_vec(), bits);
                        }
                    }
                }
            }
            Ok(())
        })?;
        passed.retain(|_, bits| *bits == all);
        let mut found = Vec::new();
        if unread || !passed.is_empty() {
            self.each_group(id, |context, spans| {
                for bytes in spans {
                    let wanted = unread
                        || crate::raw::RawSpan::read(bytes)
                            .is_none_or(|span| passed.contains_key(span.trace));
                    if wanted {
                        found.push(self.entry(id, context, bytes)?);
                    }
                }
                Ok(())
            })?;
        }
        Ok((found, looked))
    }

    /// Calls `visit` with each of frame `id`'s groups: an entry carrying only
    /// the group's context, and its encoded spans.
    fn each_group(
        &self,
        id: u32,
        mut visit: impl FnMut(&Entry, &[prost::bytes::Bytes]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let corrupt = || Error::Storage(StorageError::Corrupt("sealed trace frame"));
        let frame = RawFrame::decode(self.frame(id)?).map_err(|_| corrupt())?;
        let total: u64 = frame
            .groups
            .iter()
            .map(|group| u64::from(group.count))
            .sum();
        if total != u64::from(self.block.frames()[id as usize].count) {
            return Err(corrupt());
        }
        let mut contexts: Vec<Option<Entry>> = vec![None; frame.contexts.len()];
        for group in frame.groups {
            let at = group.context as usize;
            let encoded = frame.contexts.get(at).ok_or_else(corrupt)?;
            let context = match &mut contexts[at] {
                Some(context) => context,
                empty => empty.insert(Entry {
                    context: Arc::new(SharedContext {
                        value: Context::decode(encoded.clone()).map_err(|_| corrupt())?,
                        encoded: encoded.to_vec(),
                    }),
                    span: Span::default(),
                    trace_id: [0; 16],
                    span_id: [0; 8],
                    charge: 0,
                }),
            };
            let spans = RawSpans::decode(group.spans).map_err(|_| corrupt())?.spans;
            if spans.len() != group.count as usize {
                return Err(corrupt());
            }
            visit(context, &spans)?;
        }
        Ok(())
    }

    fn entry(&self, id: u32, context: &Entry, span: &prost::bytes::Bytes) -> Result<Entry, Error> {
        let corrupt = || Error::Storage(StorageError::Corrupt("sealed trace frame"));
        let span = Span::decode(span.clone()).map_err(|_| corrupt())?;
        let entry = Entry {
            trace_id: model::id(&span.trace_id).map_err(|_| corrupt())?,
            span_id: model::id(&span.span_id).map_err(|_| corrupt())?,
            context: Arc::clone(&context.context),
            span,
            charge: 0,
        };
        let (first, last) = self.ranges[id as usize];
        if entry.trace_id < first || entry.trace_id > last {
            return Err(corrupt());
        }
        Ok(entry)
    }

    fn decode_frame(&self, id: u32, bytes: prost::bytes::Bytes) -> Result<Vec<Entry>, Error> {
        let corrupt = || Error::Storage(StorageError::Corrupt("sealed trace frame"));
        let frame = Frame::decode(bytes).map_err(|_| corrupt())?;
        let contexts: Vec<Arc<SharedContext>> = frame
            .contexts
            .into_iter()
            .map(|value| {
                Arc::new(SharedContext {
                    encoded: value.encode_to_vec(),
                    value,
                })
            })
            .collect();
        let (first, last) = self.ranges[id as usize];
        let total: u64 = frame
            .groups
            .iter()
            .map(|group| u64::from(group.count))
            .sum();
        if total != u64::from(self.block.frames()[id as usize].count) {
            return Err(corrupt());
        }
        let mut entries = Vec::new();
        for group in frame.groups {
            let context = contexts.get(group.context as usize).ok_or_else(corrupt)?;
            let spans = Spans::decode(group.spans).map_err(|_| corrupt())?.spans;
            if spans.len() != group.count as usize {
                return Err(corrupt());
            }
            let begin = entries.len();
            for span in spans {
                let entry = Entry {
                    trace_id: model::id(&span.trace_id).map_err(|_| corrupt())?,
                    span_id: model::id(&span.span_id).map_err(|_| corrupt())?,
                    context: Arc::clone(context),
                    span,
                    charge: 0,
                };
                if entry.trace_id < first
                    || entry.trace_id > last
                    || entries[begin..]
                        .last()
                        .is_some_and(|previous: &Entry| previous.trace_id > entry.trace_id)
                {
                    return Err(corrupt());
                }
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    #[cfg(test)]
    pub(crate) fn trace(&self, trace: &TraceId) -> Result<Vec<Entry>, Error> {
        let mut found = Vec::new();
        for frame in self.frames_of(trace) {
            found.extend(self.trace_in(frame, trace)?);
        }
        Ok(found)
    }

    /// The spans of `trace` in frame `id` (one of `frames_of`). The block's
    /// filter lets about one trace in a hundred through wrongly: across
    /// 18,000 blocks a lookup decoded some 150 frames whole for nothing,
    /// 2-6 s (2026-12-22). Only the spans returned are decoded here, and a
    /// frame without any does not enter `FRAME_CACHE`.
    pub(crate) fn trace_in(&self, id: u32, trace: &TraceId) -> Result<Vec<Entry>, Error> {
        let corrupt = || Error::Storage(StorageError::Corrupt("sealed trace frame"));
        let (bytes, cached) = match self.cached_frame(id) {
            Some(bytes) => (bytes, true),
            None => (prost::bytes::Bytes::from(self.block.read(id)?), false),
        };
        let frame = RawFrame::decode(bytes.clone()).map_err(|_| corrupt())?;
        let mut found = Vec::new();
        for group in frame.groups {
            let spans = RawSpans::decode(group.spans).map_err(|_| corrupt())?.spans;
            if spans.len() != group.count as usize {
                return Err(corrupt());
            }
            let mut context = None;
            for encoded in spans {
                if !of_trace(&encoded, trace).map_err(|_| corrupt())? {
                    continue;
                }
                let context = match &context {
                    Some(context) => context,
                    None => {
                        let encoded = frame
                            .contexts
                            .get(group.context as usize)
                            .ok_or_else(corrupt)?;
                        let value = Context::decode(encoded.clone()).map_err(|_| corrupt())?;
                        context.insert(Arc::new(SharedContext {
                            encoded: value.encode_to_vec(),
                            value,
                        }))
                    }
                };
                let span = Span::decode(encoded).map_err(|_| corrupt())?;
                found.push(Entry {
                    trace_id: *trace,
                    span_id: model::id(&span.span_id).map_err(|_| corrupt())?,
                    context: Arc::clone(context),
                    span,
                    charge: 0,
                });
            }
        }
        if !cached && !found.is_empty() {
            self.keep_frame(id, &bytes);
        }
        Ok(found)
    }
}

/// Whether an encoded `Span` is one of `trace`: its ID is the first field
/// (tag 1, 16 bytes) as this store writes spans.
fn of_trace(span: &prost::bytes::Bytes, trace: &TraceId) -> Result<bool, prost::DecodeError> {
    if let Some([0x0a, 16, id @ ..]) = span.get(..18) {
        return Ok(id == trace);
    }
    Ok(KeySpan::decode(span.clone())?.trace_id == trace)
}

#[cfg(test)]
mod tests {
    use opentelemetry_proto::tonic::{
        collector::trace::v1::ExportTraceServiceRequest,
        common::v1::{AnyValue, KeyValue, any_value},
        resource::v1::Resource,
        trace::v1::{ResourceSpans, ScopeSpans},
    };

    use super::*;

    fn text(key: &str, value: &str) -> KeyValue {
        KeyValue {
            key: key.into(),
            value: Some(AnyValue {
                value: Some(any_value::Value::StringValue(value.into())),
            }),
            ..Default::default()
        }
    }

    fn trace_id(n: u32) -> TraceId {
        let mut id = [0; 16];
        id[12..].copy_from_slice(&(n + 1).to_be_bytes());
        id
    }

    /// `traces` traces of three spans each, alternating two services, with
    /// a padding attribute so that frames fill.
    fn entries(traces: std::ops::Range<u32>, start: u64) -> Vec<Entry> {
        // A batch holds at most 4,096 spans.
        (traces.start..traces.end)
            .step_by(1000)
            .flat_map(|first| batch(first..(first + 1000).min(traces.end), start))
            .collect()
    }

    fn batch(traces: std::ops::Range<u32>, start: u64) -> Vec<Entry> {
        let mut groups: BTreeMap<&str, Vec<Span>> = BTreeMap::new();
        for n in traces {
            let service = if n % 2 == 0 { "checkout" } else { "payments" };
            for span in 0..3u8 {
                groups.entry(service).or_default().push(Span {
                    trace_id: trace_id(n).to_vec(),
                    span_id: vec![span + 1; 8],
                    name: format!("op-{span}"),
                    start_time_unix_nano: start + u64::from(n) * 1000,
                    end_time_unix_nano: start + u64::from(n) * 1000 + 500,
                    attributes: vec![
                        text("pad", &"x".repeat(300)),
                        text("route", &format!("/r/{}", n % 7)),
                    ],
                    ..Default::default()
                });
            }
        }
        let request = ExportTraceServiceRequest {
            resource_spans: groups
                .into_iter()
                .map(|(service, spans)| ResourceSpans {
                    resource: Some(Resource {
                        attributes: vec![text("service.name", service)],
                        ..Default::default()
                    }),
                    scope_spans: vec![ScopeSpans {
                        spans,
                        ..Default::default()
                    }],
                    ..Default::default()
                })
                .collect(),
        };
        model::normalize(request).unwrap().entries
    }

    fn grouped(entries: &[Entry]) -> BTreeMap<TraceId, Vec<&Entry>> {
        let mut traces: BTreeMap<TraceId, Vec<&Entry>> = BTreeMap::new();
        for entry in entries {
            traces.entry(entry.trace_id).or_default().push(entry);
        }
        for spans in traces.values_mut() {
            spans.sort_by_key(|entry| entry.span_id);
        }
        traces
    }

    fn policy() -> IndexPolicy {
        IndexPolicy {
            resource_attributes: vec!["service.name".into()],
            span_attributes: vec!["route".into()],
        }
    }

    fn encoded(entries: &[Entry]) -> Vec<Vec<u8>> {
        let mut spans: Vec<Vec<u8>> = entries
            .iter()
            .map(|entry| [entry.context.encoded.clone(), entry.span.encode_to_vec()].concat())
            .collect();
        spans.sort();
        spans
    }

    #[test]
    fn frame_times_keep_every_frame_a_window_meets() {
        let dir = tempfile::tempdir().unwrap();
        let spans = entries(0..3000, 1_000_000);
        let path = write(dir.path(), "alpha", &grouped(&spans), 42, &policy()).unwrap();
        let block = open_one(&path, "alpha").unwrap();
        let times = block.frame_times().unwrap();
        let all = block.frame_count() as u32;
        for (start, end) in [
            (1_000_000, 1_000_400),
            (1_500_000, 1_500_100),
            (2_999_700, 2_999_800),
            (3_999_000, 4_000_000),
            (1_000_600, 1_000_900),
        ] {
            let meeting: Vec<u32> = (0..all)
                .filter(|frame| {
                    block.entries(*frame).unwrap().iter().any(|entry| {
                        entry.span.start_time_unix_nano <= end
                            && entry.span.end_time_unix_nano >= start
                    })
                })
                .collect();
            let kept: Vec<u32> = (0..all)
                .filter(|frame| times.meets(*frame, start, end))
                .collect();
            // Whole seconds keep a superset; these spans are microseconds apart.
            assert!(
                meeting.iter().all(|frame| kept.contains(frame)),
                "[{start}, {end}]"
            );
            assert!(block.narrow(start, end));
        }
        let spans = block.span_times().unwrap();
        let summaries = block.summary_times().expect("a summary file");
        assert_eq!(spans.frames, summaries.frames);
        assert!(!block.narrow(0, u64::MAX));
        // Traces seconds apart: a window keeps exactly the frames it meets.
        const S: u64 = 1_000_000_000;
        let base = 1_700_000_000 * S;
        let frames: Vec<Vec<(u64, u64)>> = vec![
            vec![(base, base + 2 * S), (base + 100 * S, base + 101 * S)],
            vec![(base + 10 * S, base + 60 * S)],
            vec![(base + 200 * S + 1, base + 201 * S)],
        ];
        let mut times = FrameTimes {
            base,
            frames: Vec::new(),
        };
        for spans in frames {
            let spans = spans
                .iter()
                .map(|(a, b)| (times.floor(*a), times.ceil(*b)))
                .collect();
            times.frames.push(FrameTimes::frame(spans));
        }
        let kept = |start: u64, end: u64| -> Vec<u32> {
            (0..3)
                .filter(|frame| times.meets(*frame, base + start, base + end))
                .collect()
        };
        assert_eq!(kept(30 * S, 31 * S), vec![1]);
        assert_eq!(kept(5 * S, 8 * S), Vec::<u32>::new());
        assert_eq!(kept(100 * S, 100 * S + 5), vec![0]);
        assert_eq!(kept(150 * S, 199 * S), Vec::<u32>::new());
        assert_eq!(kept(200 * S + 2, 200 * S + 3), vec![2]);
        assert_eq!(kept(0, 300 * S), vec![0, 1, 2]);
    }

    #[test]
    fn traces_round_trip_by_id_and_by_posting() {
        let dir = tempfile::tempdir().unwrap();
        let spans = entries(0..3000, 1_000_000);
        let path = write(dir.path(), "alpha", &grouped(&spans), 42, &policy()).unwrap();
        let block = open_one(&path, "alpha").unwrap();
        assert!(block.frame_count() > 2, "{} frames", block.frame_count());
        assert_eq!(block.through, 42);
        for n in [0, 1, 999, 1500, 2999] {
            let found = block.trace(&trace_id(n)).unwrap();
            let expected: Vec<Entry> = entries(n..n + 1, 1_000_000);
            assert_eq!(encoded(&found), encoded(&expected), "trace {n}");
        }
        // IDs the block does not hold: the bloom or the ranges say no.
        let misses = (5000..15_000)
            .filter(|n| !block.frames_of(&trace_id(*n)).is_empty())
            .count();
        assert!(misses < 300, "{misses} false positives in 10,000");
        for n in 5000..5100 {
            assert!(block.trace(&trace_id(n)).unwrap().is_empty());
        }
        // Postings narrow frames; every span with the value is in them.
        let frames = block.matching(&[(false, "route", "/r/3")], 0, u64::MAX);
        let hits: usize = frames
            .iter()
            .flat_map(|id| block.entries(*id).unwrap())
            .filter(|entry| {
                entry
                    .span
                    .attributes
                    .iter()
                    .any(|attr| attr.key == "route" && attr == &text("route", "/r/3"))
            })
            .count();
        assert_eq!(hits, 3 * (0..3000).filter(|n| n % 7 == 3).count());
        assert!(
            block
                .matching(&[(true, "service.name", "nowhere")], 0, u64::MAX)
                .is_empty()
        );
        assert!(block.matching(&[], 0, 999_999).is_empty());
    }

    #[test]
    fn a_frame_read_again_comes_from_the_cache_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let spans = entries(0..2000, 1_000_000);
        let path = write(dir.path(), "alpha", &grouped(&spans), 7, &policy()).unwrap();
        let block = open_one(&path, "alpha").unwrap();
        let hits = || super::frame_cache_usage().2;
        let first = block.entries(0).unwrap();
        let before = hits();
        let again = block.entries(0).unwrap();
        assert!(hits() > before, "the second read missed the cache");
        assert_eq!(encoded(&again), encoded(&first));
        // Every frame read through the cache still gives every span once.
        let all: usize = (0..block.frame_count() as u32)
            .map(|id| block.entries(id).unwrap().len())
            .sum();
        assert_eq!(all, spans.len());
    }

    #[test]
    fn a_read_once_frame_matches_and_stays_out_of_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let spans = entries(0..2000, 1_000_000);
        let path = write(dir.path(), "once", &grouped(&spans), 8, &policy()).unwrap();
        let block = open_one(&path, "once").unwrap();
        let once = block.entries_once(0).unwrap();
        assert!(!block.cached(0), "a read-once pass filled the cache");
        let cached = block.entries(0).unwrap();
        assert!(block.cached(0));
        assert_eq!(encoded(&once), encoded(&cached));
    }

    #[test]
    fn a_merge_joins_traces_and_keeps_each_span_once() {
        let dir = tempfile::tempdir().unwrap();
        let first = entries(0..1500, 1_000_000);
        // Overlaps the first block on traces 1000..1500 (the same spans:
        // a resend) and adds 1500..2500.
        let second = entries(1000..2500, 1_000_000);
        let a = open_one(
            &write(dir.path(), "alpha", &grouped(&first), 10, &policy()).unwrap(),
            "alpha",
        )
        .unwrap();
        let b = open_one(
            &write(dir.path(), "alpha", &grouped(&second), 20, &policy()).unwrap(),
            "alpha",
        )
        .unwrap();
        let path = merge(dir.path(), "alpha", &[&a, &b], &policy(), None).unwrap();
        let merged = open_one(&path, "alpha").unwrap();
        assert_eq!((merged.through, merged.level, merged.traces), (20, 1, 2500));
        let all: Vec<Entry> = (0..merged.frame_count() as u32)
            .flat_map(|id| merged.entries(id).unwrap())
            .collect();
        assert_eq!(encoded(&all), encoded(&entries(0..2500, 1_000_000)));
        assert_eq!(merged.trace(&trace_id(1200)).unwrap().len(), 3);
        // Reopening the directory drops the replaced inputs.
        drop((a, b, merged));
        let blocks = open_all(dir.path(), "alpha").unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].level, 1);
    }

    /// One trace larger than a frame may be, in every input: its spans go
    /// over several frames and every read finds all of them.
    #[test]
    fn a_trace_larger_than_a_frame_is_split_and_read_whole() {
        let dir = tempfile::tempdir().unwrap();
        let huge = trace_id(500);
        let block = |seal: u64| {
            let mut spans = entries(0..1000, 1_000_000);
            spans.retain(|entry| entry.trace_id != huge);
            let sample = spans[0].clone();
            for n in 0..12_000u64 {
                let mut entry = sample.clone();
                entry.trace_id = huge;
                entry.span.trace_id = huge.to_vec();
                // Half of the spans are in both inputs.
                entry.span_id = (seal * 6_000 + n + 1).to_be_bytes();
                entry.span.span_id = entry.span_id.to_vec();
                entry.span.attributes = vec![text("pad", &"x".repeat(1_500))];
                spans.push(entry);
            }
            let path = write(dir.path(), "alpha", &grouped(&spans), seal + 1, &policy()).unwrap();
            open_one(&path, "alpha").unwrap()
        };
        let (a, b) = (block(0), block(1));
        assert!(a.frames_of(&huge).len() > 1, "not split");
        let path = merge(dir.path(), "alpha", &[&a, &b], &policy(), None).unwrap();
        let merged = open_one(&path, "alpha").unwrap();
        assert!(merged.frames_of(&huge).len() > 2);
        assert!(
            merged
                .block
                .frames()
                .iter()
                .all(|frame| (frame.decoded_bytes() as usize) < 2 * SPLIT_BYTES)
        );
        assert_eq!(merged.trace(&huge).unwrap().len(), 18_000);
        for n in [0, 499, 501, 999] {
            assert_eq!(merged.trace(&trace_id(n)).unwrap().len(), 3, "trace {n}");
        }
        let all: usize = (0..merged.frame_count() as u32)
            .map(|frame| merged.entries_once(frame).unwrap().len())
            .sum();
        assert_eq!(all, 18_000 + 999 * 3);
        let found = crate::summary::read(&path, &[huge, trace_id(3)]).unwrap();
        let spans = |id: TraceId| -> u64 {
            let (_, summary) = found.iter().find(|(trace, _)| *trace == id).unwrap();
            summary.services.iter().map(|service| service.spans).sum()
        };
        assert_eq!((spans(huge), spans(trace_id(3))), (18_000, 3));
    }
}
