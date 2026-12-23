//! Per-block trace summaries: for each trace of a sealed block, what a
//! search answer says about it beside its matched spans (first start, last
//! end, root, spans and errors per service), written as `<block>.sum`.
//!
//! A search finds its traces in 0.03-0.15 s and then decoded every frame
//! holding one of them within an hour of the window to say how long each
//! trace was and who started it: 600-2 500 frames, 6-46 s an ingester
//! (2026-12-22), most of them for one trace present in every block.
//!
//! The file is a block (`artemis_storage::block`) of small frames in
//! trace-ID order, opened for one read and not kept open. It is a cache:
//! missing or damaged, the block's own frames are decoded as before.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
};

use artemis_storage::block::{Block, BlockWriter};
use prost::Message;

use crate::{
    engine::{Error, attribute},
    model::{Entry, SpanId, TraceId},
};

const EXTENSION: &str = "sum";
const META: &[u8] = b"trace summaries 1";
/// Traces per frame: a found trace costs one frame's read.
const FRAME_TRACES: usize = 1024;
/// Earliest spans with a parent kept while a trace is read, to name one
/// whose root was never sent.
const ORPHANS: usize = 64;

#[derive(Clone, PartialEq, Message)]
struct File {
    #[prost(message, repeated, tag = "1")]
    traces: Vec<Summary>,
}

/// What one block (or the head) knows of one trace.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct Summary {
    #[prost(bytes = "vec", tag = "1")]
    trace: Vec<u8>,
    #[prost(fixed64, tag = "2")]
    pub(crate) start: u64,
    #[prost(fixed64, tag = "3")]
    pub(crate) end: u64,
    #[prost(message, repeated, tag = "4")]
    pub(crate) services: Vec<Service>,
    /// The earliest span without a parent.
    #[prost(message, optional, tag = "5")]
    root: Option<Named>,
    /// Without a root, the earliest span whose parent is not here.
    #[prost(message, optional, tag = "6")]
    orphan: Option<Named>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct Service {
    #[prost(string, tag = "1")]
    pub(crate) name: String,
    #[prost(uint64, tag = "2")]
    pub(crate) spans: u64,
    #[prost(uint64, tag = "3")]
    pub(crate) errors: u64,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct Named {
    #[prost(fixed64, tag = "1")]
    start: u64,
    #[prost(string, tag = "2")]
    pub(crate) service: String,
    #[prost(string, tag = "3")]
    pub(crate) name: String,
}

fn earliest(kept: &mut Option<Named>, other: Option<Named>) {
    if let Some(other) = other
        && kept.as_ref().is_none_or(|kept| other.start < kept.start)
    {
        *kept = Some(other);
    }
}

impl Summary {
    /// Joins what another block holds of the same trace. A parent held by
    /// the other block is not looked for: of two orphans the earlier names
    /// the trace, and a parent starts before its children.
    pub(crate) fn join(&mut self, other: Summary) {
        self.start = self.start.min(other.start);
        self.end = self.end.max(other.end);
        for service in other.services {
            match self
                .services
                .iter_mut()
                .find(|kept| kept.name == service.name)
            {
                Some(kept) => {
                    kept.spans += service.spans;
                    kept.errors += service.errors;
                }
                None => self.services.push(service),
            }
        }
        earliest(&mut self.root, other.root);
        earliest(&mut self.orphan, other.orphan);
    }

    /// The span the trace is named by.
    pub(crate) fn named(&self) -> Option<&Named> {
        self.root.as_ref().or(self.orphan.as_ref())
    }
}

/// Builds one trace's summary from its spans, each given once.
#[derive(Default)]
pub(crate) struct Builder {
    times: Option<(u64, u64)>,
    services: BTreeMap<String, (u64, u64)>,
    root: Option<Named>,
    spans: HashSet<SpanId>,
    /// The `ORPHANS` earliest spans with a parent, by start.
    children: BTreeMap<(u64, SpanId), (Vec<u8>, Named)>,
}

impl Builder {
    pub(crate) fn add(&mut self, entry: &Entry) {
        let span = &entry.span;
        let (start, end) = (span.start_time_unix_nano, span.end_time_unix_nano);
        let times = self.times.get_or_insert((start, end));
        *times = (times.0.min(start), times.1.max(end));
        let service = attribute(entry, true, "service.name").unwrap_or_default();
        if !self.services.contains_key(service) {
            self.services.insert(service.to_owned(), (0, 0));
        }
        let counts = self.services.get_mut(service).expect("inserted");
        counts.0 += 1;
        counts.1 += u64::from(span.status.as_ref().is_some_and(|status| status.code == 2));
        self.spans.insert(entry.span_id);
        let named = || Named {
            start,
            service: service.to_owned(),
            name: span.name.clone(),
        };
        if span.parent_span_id.is_empty() {
            if self.root.as_ref().is_none_or(|root| start < root.start) {
                self.root = Some(named());
                self.children.clear();
            }
        } else if self.root.is_none()
            && (self.children.len() < ORPHANS
                || self
                    .children
                    .last_key_value()
                    .is_some_and(|(last, _)| (start, entry.span_id) < *last))
        {
            self.children.insert(
                (start, entry.span_id),
                (span.parent_span_id.clone(), named()),
            );
            if self.children.len() > ORPHANS {
                self.children.pop_last();
            }
        }
    }

    pub(crate) fn finish(self, trace: TraceId) -> Option<Summary> {
        let (start, end) = self.times?;
        let orphan = if self.root.is_some() {
            None
        } else {
            let lacks_parent = |parent: &[u8]| {
                SpanId::try_from(parent).map_or(true, |parent| !self.spans.contains(&parent))
            };
            self.children
                .values()
                .find(|(parent, _)| lacks_parent(parent))
                .map(|(_, named)| named.clone())
        };
        Some(Summary {
            trace: trace.to_vec(),
            start,
            end,
            services: self
                .services
                .into_iter()
                .map(|(name, (spans, errors))| Service {
                    name,
                    spans,
                    errors,
                })
                .collect(),
            root: self.root,
            orphan,
        })
    }
}

pub(crate) fn path_of(block: &Path) -> PathBuf {
    block.with_extension(EXTENSION)
}

pub(crate) fn is_summary(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == EXTENSION)
}

/// Writes a block's summaries as its spans pass, in trace-ID order. Best
/// effort: a failure is logged and leaves the block without the file.
pub(crate) struct Writer {
    out: Option<BlockWriter>,
    current: Option<(TraceId, Builder)>,
    frame: Vec<Summary>,
}

impl Writer {
    pub(crate) fn create(block: &Path) -> Self {
        let target = path_of(block);
        let out = target
            .parent()
            .zip(target.file_name().and_then(|name| name.to_str()))
            .and_then(|(dir, name)| {
                BlockWriter::create(dir, name, 3)
                    .inspect_err(|error| failed(block, error))
                    .ok()
            });
        Self {
            out,
            current: None,
            frame: Vec::new(),
        }
    }

    pub(crate) fn add(&mut self, entry: &Entry) {
        if self.out.is_none() {
            return;
        }
        if self
            .current
            .as_ref()
            .is_none_or(|(trace, _)| *trace != entry.trace_id)
        {
            self.end_trace();
            self.current = Some((entry.trace_id, Builder::default()));
        }
        if let Some((_, builder)) = &mut self.current {
            builder.add(entry);
        }
    }

    fn end_trace(&mut self) {
        if let Some((trace, builder)) = self.current.take() {
            self.frame.extend(builder.finish(trace));
        }
        if self.frame.len() >= FRAME_TRACES {
            self.flush();
        }
    }

    fn flush(&mut self) {
        let (Some(first), Some(last)) = (self.frame.first(), self.frame.last()) else {
            return;
        };
        let key = [first.trace.as_slice(), last.trace.as_slice()].concat();
        let times = self
            .frame
            .iter()
            .fold((u64::MAX, 0), |(start, end), summary| {
                (start.min(summary.start), end.max(summary.end))
            });
        let traces = std::mem::take(&mut self.frame);
        let count = traces.len() as u32;
        let payload = File { traces }.encode_to_vec();
        if let Some(out) = &mut self.out
            && let Err(error) = out.add(&key, times, count, &payload)
        {
            tracing::warn!(%error, "trace summaries not written");
            self.out = None;
        }
    }

    /// Puts the file in place; call it once the block itself is.
    pub(crate) fn finish(mut self, block: &Path) {
        self.end_trace();
        self.flush();
        if let Some(out) = self.out.take()
            && let Err(error) = out.finish(&BTreeMap::new(), META)
        {
            failed(block, &error);
        }
    }
}

fn failed(block: &Path, error: &artemis_storage::StorageError) {
    tracing::warn!(%error, block = %block.display(), "trace summaries not written");
}

/// The summaries `block` holds of `traces` (IDs its filter may have let
/// through wrongly are absent), or None when it has no usable file.
pub(crate) fn read(block: &Path, traces: &[TraceId]) -> Option<Vec<(TraceId, Summary)>> {
    let file = Block::open(&path_of(block)).ok()?;
    if file.meta() != META {
        return None;
    }
    let frames = file.frames();
    let mut wanted = BTreeSet::new();
    for trace in traces {
        let at = frames
            .partition_point(|frame| frame.key.get(16..).is_some_and(|last| last < &trace[..]));
        if frames
            .get(at)
            .is_some_and(|frame| frame.key.get(..16).is_some_and(|first| first <= &trace[..]))
        {
            wanted.insert(at as u32);
        }
    }
    let traces: HashSet<&TraceId> = traces.iter().collect();
    let mut found = Vec::new();
    for frame in wanted {
        pick(&file.read(frame).ok()?, &traces, &mut found)?;
    }
    Some(found)
}

/// Decodes of a frame (a `File`) the summaries of `traces` alone. A list of
/// 300 traces meets nearly every frame of a merged block: decoding all 1024
/// summaries of each took 0.4-2.3 s a search (2026-12-23).
fn pick(
    mut frame: &[u8],
    traces: &HashSet<&TraceId>,
    found: &mut Vec<(TraceId, Summary)>,
) -> Option<()> {
    // Field 1, length-delimited: of the file a summary, of a summary its
    // trace, which is written first.
    const FIRST: u8 = 0x0a;
    while let Some((&tag, rest)) = frame.split_first() {
        frame = rest;
        let length = prost::decode_length_delimiter(&mut frame).ok()?;
        let summary = frame.get(..length).filter(|_| tag == FIRST)?;
        frame = &frame[length..];
        let id: &TraceId = match summary.split_first_chunk::<2>()? {
            ([FIRST, 16], rest) => rest.first_chunk()?,
            _ => return None,
        };
        if traces.contains(id) {
            found.push((*id, Summary::decode(summary).ok()?));
        }
    }
    Some(())
}

/// Calls `visit` with every summary of `block`; what a missing or damaged
/// file holds is passed over.
pub(crate) fn each(block: &Path, mut visit: impl FnMut(TraceId, &Summary)) {
    let Ok(file) = Block::open(&path_of(block)) else {
        return;
    };
    if file.meta() != META {
        return;
    }
    for frame in 0..file.frames().len() as u32 {
        let Some(decoded) = file
            .read(frame)
            .ok()
            .and_then(|bytes| File::decode(bytes.as_slice()).ok())
        else {
            return;
        };
        for summary in &decoded.traces {
            if let Ok(id) = TraceId::try_from(summary.trace.as_slice()) {
                visit(id, summary);
            }
        }
    }
}

/// `Summary` read for its trace and times only.
#[derive(Clone, PartialEq, Message)]
struct Times {
    #[prost(bytes = "bytes", tag = "1")]
    trace: prost::bytes::Bytes,
    #[prost(fixed64, tag = "2")]
    start: u64,
    #[prost(fixed64, tag = "3")]
    end: u64,
}
#[derive(Clone, PartialEq, Message)]
struct TimesFile {
    #[prost(message, repeated, tag = "1")]
    traces: Vec<Times>,
}

/// Calls `visit` with the first start and last end of every trace of
/// `block`, or returns None (after some calls, perhaps) when it has no
/// usable file.
pub(crate) fn times(block: &Path, mut visit: impl FnMut(TraceId, u64, u64)) -> Option<()> {
    let file = Block::open(&path_of(block)).ok()?;
    if file.meta() != META {
        return None;
    }
    for frame in 0..file.frames().len() as u32 {
        let bytes = prost::bytes::Bytes::from(file.read(frame).ok()?);
        for trace in TimesFile::decode(bytes).ok()?.traces {
            visit(
                TraceId::try_from(&trace.trace[..]).ok()?,
                trace.start,
                trace.end,
            );
        }
    }
    Some(())
}

/// Writes the summaries of a block an older version sealed.
pub(crate) fn write_missing(block: &crate::sealed::Sealed) -> Result<bool, Error> {
    if path_of(block.path()).exists() || !block.path().exists() {
        return Ok(false);
    }
    let mut writer = Writer::create(block.path());
    for frame in 0..block.frame_count() as u32 {
        for entry in block.entries_once(frame)? {
            writer.add(&entry);
        }
    }
    writer.finish(block.path());
    // A merge may have replaced the block meanwhile.
    if !block.path().exists() {
        let _ = std::fs::remove_file(path_of(block.path()));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summaries(count: u64, services: u64) -> Vec<Summary> {
        (0..count)
            .map(|n| Summary {
                trace: (u128::from(n) << 64 | 7).to_be_bytes().to_vec(),
                start: n,
                end: n + 5,
                services: (0..services)
                    .map(|k| Service {
                        name: format!("service-{k}"),
                        spans: k + 1,
                        errors: 0,
                    })
                    .collect(),
                root: n.is_multiple_of(3).then(|| Named {
                    start: n,
                    service: "gateway".into(),
                    name: "GET /".into(),
                }),
                orphan: None,
            })
            .collect()
    }

    #[test]
    fn a_frame_gives_the_traces_asked_for_alone() {
        let traces = summaries(300, 3);
        let payload = File {
            traces: traces.clone(),
        }
        .encode_to_vec();
        let ids: Vec<TraceId> = [0u64, 7, 8, 299, 5000]
            .iter()
            .map(|n| (u128::from(*n) << 64 | 7).to_be_bytes())
            .collect();
        let wanted: HashSet<&TraceId> = ids.iter().collect();
        let mut found = Vec::new();
        pick(&payload, &wanted, &mut found).unwrap();
        let expected: Vec<_> = [0usize, 7, 8, 299]
            .iter()
            .map(|n| (ids_of(&traces[*n]), traces[*n].clone()))
            .collect();
        assert_eq!(found, expected);
        // Cut anywhere, it says so or gives whole summaries only.
        for cut in 1..200 {
            let mut found = Vec::new();
            let _ = pick(&payload[..payload.len() - cut], &wanted, &mut found);
            assert!(found.iter().all(|one| expected.contains(one)));
        }
        assert!(pick(b"\x12\x01a", &wanted, &mut found).is_none());
    }

    fn ids_of(summary: &Summary) -> TraceId {
        summary.trace.as_slice().try_into().unwrap()
    }

    /// 300 traces of a merged block's 200 000.
    #[test]
    #[ignore]
    fn bench_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.blk");
        let mut writer = Writer::create(&path);
        for summary in summaries(200_000, 3) {
            writer.frame.push(summary);
            writer.end_trace();
        }
        writer.finish(&path);
        let ids: Vec<TraceId> = (0..300u64)
            .map(|n| (u128::from(n * 661) << 64 | 7).to_be_bytes())
            .collect();
        for _ in 0..3 {
            let began = std::time::Instant::now();
            assert_eq!(read(&path, &ids).unwrap().len(), 300);
            println!("read: {:.1?}", began.elapsed());
            let began = std::time::Instant::now();
            let file = Block::open(&path_of(&path)).unwrap();
            println!("open: {:.1?}", began.elapsed());
            let mut all = 0;
            for frame in 0..file.frames().len() as u32 {
                all += File::decode(file.read(frame).unwrap().as_slice())
                    .unwrap()
                    .traces
                    .len();
            }
            println!("decoding {all}: {:.1?}", began.elapsed());
        }
    }
}
