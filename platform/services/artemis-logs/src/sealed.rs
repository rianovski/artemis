//! Sealed log blocks: events moved out of the in-memory head into immutable
//! files (`artemis_storage::block`), one per tenant per seal.
//!
//! A frame holds one stream's events in time order (a protobuf `Stream`
//! without labels); its key is the stream's labels (a `Stream` without
//! events). Postings map `name\0value` of every label to the frames that
//! carry it. Block metadata records the journal sequence the seal covered
//! and the time boundary below which it took the head's events, so a crash
//! between writing a block and checkpointing the journal is resolved on
//! open: replayed events at or below that sequence and below the boundary
//! are already in the block.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use artemis_storage::{
    StorageError,
    block::{self, Block, BlockWriter},
};
use prost::Message;

use crate::{
    engine::{Error, Labels},
    model::{Event, Label, Stream},
    query::Query,
};

#[derive(Clone, PartialEq, Message)]
struct Meta {
    #[prost(uint32, tag = "1")]
    version: u32,
    #[prost(string, tag = "2")]
    tenant: String,
    #[prost(uint64, tag = "3")]
    min_time: u64,
    #[prost(uint64, tag = "4")]
    max_time: u64,
    /// The journal sequence the seal covered.
    #[prost(uint64, tag = "5")]
    through: u64,
    /// Head events below this time (and at or below `through`) were sealed.
    #[prost(uint64, tag = "6")]
    boundary: u64,
    /// 0 for a seal of the head, 1 for a merge of blocks (compaction).
    #[prost(uint32, tag = "7")]
    level: u32,
    /// A merged block keeps every input's coverage.
    #[prost(message, repeated, tag = "8")]
    coverage: Vec<CoverageMeta>,
    /// The files a merged block replaces; left over by a crash, they are
    /// deleted on open.
    #[prost(string, repeated, tag = "9")]
    replaces: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
struct CoverageMeta {
    #[prost(uint64, tag = "1")]
    through: u64,
    #[prost(uint64, tag = "2")]
    boundary: u64,
}

/// Events per frame of a merged block: one decode stays small.
#[cfg(not(test))]
const MERGED_FRAME_EVENTS: usize = 8192;
#[cfg(test)]
const MERGED_FRAME_EVENTS: usize = 4;

/// Events of one stream a merge holds before it writes them, whatever the
/// watermark says.
#[cfg(not(test))]
const MERGE_PENDING_EVENTS: usize = 8 * MERGED_FRAME_EVENTS;
#[cfg(test)]
const MERGE_PENDING_EVENTS: usize = 2 * MERGED_FRAME_EVENTS;

#[cfg(test)]
thread_local! {
    /// Merges on this thread that wrote past the watermark.
    pub(crate) static CAPPED_MERGES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// One sealed block, its footer in memory.
pub(crate) struct Sealed {
    block: Block,
    pub(crate) min_time: u64,
    pub(crate) max_time: u64,
    /// The highest journal sequence the block covers.
    pub(crate) through: u64,
    pub(crate) level: u32,
    coverage: Vec<Coverage>,
    replaces: Vec<String>,
    /// Each frame's stream labels.
    pub(crate) labels: Vec<Labels>,
}

/// A seal's coverage: replayed events at or below `through` and below
/// `boundary` are already in a block.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Coverage {
    pub(crate) through: u64,
    pub(crate) boundary: u64,
}

fn posting(name: &str, value: &str) -> Vec<u8> {
    let mut key = Vec::with_capacity(name.len() + value.len() + 1);
    key.extend_from_slice(name.as_bytes());
    key.push(0);
    key.extend_from_slice(value.as_bytes());
    key
}

pub(crate) fn directory(root: &Path, tenant: &str) -> PathBuf {
    root.join("blocks").join(tenant)
}

/// Writes one block of `streams` (each one stream's events in time order).
pub(crate) fn write(
    root: &Path,
    tenant: &str,
    streams: &[(&[Label], Vec<&Event>)],
    (through, boundary): (u64, u64),
) -> Result<PathBuf, Error> {
    let dir = directory(root, tenant);
    let name = format!("{through:020}.blk");
    let mut writer = BlockWriter::create(&dir, &name, 3)?;
    let mut postings = BTreeMap::<Vec<u8>, Vec<u32>>::new();
    let (mut min_time, mut max_time) = (u64::MAX, 0);
    for (labels, events) in streams {
        let (Some(first), Some(last)) = (events.first(), events.last()) else {
            continue;
        };
        min_time = min_time.min(first.timestamp_ns);
        max_time = max_time.max(last.timestamp_ns);
        let key = Stream {
            labels: labels.to_vec(),
            events: vec![],
        }
        .encode_to_vec();
        let payload = Stream {
            labels: vec![],
            events: events.iter().map(|event| (*event).clone()).collect(),
        }
        .encode_to_vec();
        let count = u32::try_from(events.len()).map_err(|_| Error::Limit("sealed stream"))?;
        let id = writer.add(
            &key,
            (first.timestamp_ns, last.timestamp_ns),
            count,
            &payload,
        )?;
        for label in labels.iter() {
            postings
                .entry(posting(&label.name, &label.value))
                .or_default()
                .push(id);
        }
    }
    let meta = Meta {
        version: 1,
        tenant: tenant.into(),
        min_time,
        max_time,
        through,
        boundary,
        ..Meta::default()
    };
    Ok(writer.finish(&postings, &meta.encode_to_vec())?)
}

/// Merges `inputs` (blocks of one tenant, oldest seal first) into one block:
/// each stream's events from every input, in time order (equal times keep
/// the inputs' order, which is arrival order), in frames of at most
/// `MERGED_FRAME_EVENTS`. Writes the file and returns its path; the inputs
/// are left for the caller to drop.
pub(crate) fn merge(root: &Path, tenant: &str, inputs: &[&Sealed]) -> Result<PathBuf, Error> {
    let (Some(first), Some(last)) = (
        inputs.iter().map(|block| block.through).min(),
        inputs.iter().map(|block| block.through).max(),
    ) else {
        return Err(Error::Limit("empty block merge"));
    };
    let mut streams = BTreeMap::<&Labels, Vec<(usize, u32)>>::new();
    for (index, block) in inputs.iter().enumerate() {
        for (id, labels) in block.labels.iter().enumerate() {
            streams.entry(labels).or_default().push((index, id as u32));
        }
    }
    let dir = directory(root, tenant);
    let mut writer = BlockWriter::create(&dir, &format!("{first:020}-{last:020}.blk"), 3)?;
    let mut postings = BTreeMap::<Vec<u8>, Vec<u32>>::new();
    for (labels, frames) in streams {
        let key = Stream {
            labels: labels.to_vec(),
            events: vec![],
        }
        .encode_to_vec();
        // Stream the frames in input order instead of loading the stream's
        // whole hour: an event of a later frame is never older than that
        // frame's first event, so everything older than the earliest first
        // event still to come is final. A busy stream sealed every few
        // seconds made the all-at-once merge exceed its memory (M2).
        let mut still_to_come = vec![u64::MAX; frames.len() + 1];
        for (position, &(index, id)) in frames.iter().enumerate().rev() {
            still_to_come[position] =
                still_to_come[position + 1].min(inputs[index].frame_span(id).0);
        }
        let mut pending: Vec<Event> = Vec::new();
        for (position, &(index, id)) in frames.iter().enumerate() {
            pending.extend(inputs[index].events(id)?);
            // Stable: equal times keep the inputs' order (arrival order).
            pending.sort_by_key(|event| event.timestamp_ns);
            let watermark = still_to_come[position + 1];
            let ready = pending.partition_point(|event| event.timestamp_ns < watermark);
            let mut whole = ready - ready % MERGED_FRAME_EVENTS;
            // One late frame (an agent's backlog, a skewed clock) holds the
            // watermark back for the rest of the hour, and the stream's whole
            // hour piled up here until the merge was OOM-killed, on every
            // restart (hub, 2026-11-30). Past the cap the oldest events go
            // out anyway. A stream's frames may then overlap in time; reads
            // keep one cursor per frame, so answers do not change.
            if pending.len() - whole > MERGE_PENDING_EVENTS {
                let over = pending.len() - MERGE_PENDING_EVENTS;
                #[cfg(test)]
                CAPPED_MERGES.with(|count| count.set(count.get() + 1));
                whole = over
                    .next_multiple_of(MERGED_FRAME_EVENTS)
                    .min(pending.len());
            }
            if whole > 0 {
                let rest = pending.split_off(whole);
                write_frames(&mut writer, &mut postings, &key, labels, &pending)?;
                pending = rest;
            }
        }
        write_frames(&mut writer, &mut postings, &key, labels, &pending)?;
    }
    let meta = Meta {
        version: 1,
        tenant: tenant.into(),
        min_time: inputs.iter().map(|block| block.min_time).min().unwrap_or(0),
        max_time: inputs.iter().map(|block| block.max_time).max().unwrap_or(0),
        through: last,
        boundary: 0,
        level: 1,
        coverage: inputs
            .iter()
            .flat_map(|block| block.coverage.iter())
            .map(|seal| CoverageMeta {
                through: seal.through,
                boundary: seal.boundary,
            })
            .collect(),
        replaces: inputs
            .iter()
            .filter_map(|block| block.file_name().map(str::to_owned))
            .collect(),
    };
    Ok(writer.finish(&postings, &meta.encode_to_vec())?)
}

/// Writes `events` (time-ordered, one stream) as frames of at most
/// `MERGED_FRAME_EVENTS`.
fn write_frames(
    writer: &mut BlockWriter,
    postings: &mut BTreeMap<Vec<u8>, Vec<u32>>,
    key: &[u8],
    labels: &Labels,
    events: &[Event],
) -> Result<(), Error> {
    for chunk in events.chunks(MERGED_FRAME_EVENTS) {
        let (Some(head), Some(tail)) = (chunk.first(), chunk.last()) else {
            continue;
        };
        let payload = Stream {
            labels: vec![],
            events: chunk.to_vec(),
        }
        .encode_to_vec();
        let id = writer.add(
            key,
            (head.timestamp_ns, tail.timestamp_ns),
            chunk.len() as u32,
            &payload,
        )?;
        for label in labels.iter() {
            postings
                .entry(posting(&label.name, &label.value))
                .or_default()
                .push(id);
        }
    }
    Ok(())
}

/// Opens every block of `tenant`, oldest seal first. Interns label sets so a
/// stream sealed in many blocks is held once.
pub(crate) fn open_all(
    root: &Path,
    tenant: &str,
    interned: &mut BTreeSet<Labels>,
) -> Result<Vec<Sealed>, Error> {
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
    paths.retain(|path| path.extension().is_some_and(|ext| ext == "blk"));
    paths.sort();
    let mut sealed = Vec::with_capacity(paths.len());
    for path in paths {
        sealed.push(open_one(&path, tenant, interned)?);
    }
    // A crash between writing a merged block and deleting its inputs leaves
    // both: the merged block is complete (it was renamed into place), so the
    // inputs go.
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
            kept.push(block);
        }
    }
    kept.sort_by_key(|block| block.through);
    Ok(kept)
}

pub(crate) fn open_one(
    path: &Path,
    tenant: &str,
    interned: &mut BTreeSet<Labels>,
) -> Result<Sealed, Error> {
    let corrupt = |what| Error::Storage(StorageError::Corrupt(what));
    let mut block = Block::open(path)?;
    let meta = Meta::decode(block.meta()).map_err(|_| corrupt("sealed log block metadata"))?;
    if meta.version != 1
        || meta.tenant != tenant
        || meta.min_time > meta.max_time
        || meta.level > 1
        || (meta.level == 0 && !(meta.coverage.is_empty() && meta.replaces.is_empty()))
    {
        return Err(corrupt("sealed log block metadata"));
    }
    let mut labels = Vec::with_capacity(block.frames().len());
    for frame in block.frames() {
        let stream =
            Stream::decode(frame.key.as_slice()).map_err(|_| corrupt("sealed log stream key"))?;
        let set: Labels = stream.labels.into();
        let set = match interned.get(&set) {
            Some(existing) => existing.clone(),
            None => {
                interned.insert(set.clone());
                set
            }
        };
        labels.push(set);
    }
    // The labels are interned above; the frames' copies are not needed.
    block.release_keys();
    let coverage = if meta.level == 0 {
        vec![Coverage {
            through: meta.through,
            boundary: meta.boundary,
        }]
    } else {
        meta.coverage
            .iter()
            .map(|seal| Coverage {
                through: seal.through,
                boundary: seal.boundary,
            })
            .collect()
    };
    Ok(Sealed {
        min_time: meta.min_time,
        max_time: meta.max_time,
        through: meta.through,
        level: meta.level,
        coverage,
        replaces: meta.replaces,
        labels,
        block,
    })
}

impl Sealed {
    /// The seals this block holds: one, or every input's for a merge.
    pub(crate) fn coverage(&self) -> &[Coverage] {
        &self.coverage
    }

    pub(crate) fn file_name(&self) -> Option<&str> {
        self.block.path().file_name().and_then(|name| name.to_str())
    }

    pub(crate) fn overlaps(&self, start: u64, end: u64) -> bool {
        self.min_time < end && self.max_time >= start
    }

    pub(crate) fn path(&self) -> &Path {
        self.block.path()
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.block.heap_bytes() + 8 * self.labels.len()
    }

    /// Frames whose stream matches `query` (all frames without one) and whose
    /// time span meets `[start, end)`.
    pub(crate) fn matching(&self, query: Option<&Query>, start: u64, end: u64) -> Vec<u32> {
        let candidates: Vec<u32> = match query.and_then(|query| {
            query
                .exact_labels()
                .map(|(name, value)| self.block.postings(&posting(name, value)))
                .min_by_key(|ids| ids.map_or(0, <[u32]>::len))
        }) {
            Some(None) => return Vec::new(),
            Some(Some(ids)) => ids.to_vec(),
            None => (0..self.labels.len() as u32).collect(),
        };
        candidates
            .into_iter()
            .filter(|id| {
                let frame = &self.block.frames()[*id as usize];
                frame.first < end
                    && frame.last >= start
                    && query.is_none_or(|query| query.matches_labels(&self.labels[*id as usize]))
            })
            .collect()
    }

    pub(crate) fn frame_span(&self, id: u32) -> (u64, u64) {
        let frame = &self.block.frames()[id as usize];
        (frame.first, frame.last)
    }

    pub(crate) fn frame_count(&self, id: u32) -> usize {
        self.block.frames()[id as usize].count as usize
    }

    /// Frame `id`'s encoded event bytes (before compression).
    pub(crate) fn frame_bytes(&self, id: u32) -> u64 {
        u64::from(self.block.frames()[id as usize].decoded_bytes())
    }

    /// Decodes frame `id`'s events, in time order.
    pub(crate) fn events(&self, id: u32) -> Result<Vec<Event>, Error> {
        let bytes = self.block.read(id)?;
        let stream = Stream::decode(bytes.as_slice())
            .map_err(|_| Error::Storage(StorageError::Corrupt("sealed log events")))?;
        if stream.events.len() != self.frame_count(id)
            || stream
                .events
                .windows(2)
                .any(|pair| pair[0].timestamp_ns > pair[1].timestamp_ns)
        {
            return Err(Error::Storage(StorageError::Corrupt("sealed log events")));
        }
        Ok(stream.events)
    }
}

/// Deletes a block file; one already gone counts as deleted.
pub(crate) fn remove(path: &Path) -> Result<(), Error> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(StorageError::from(error).into())
        }
        _ => Ok(()),
    }
}

/// Whether a replayed event at `sequence` and `time` is already sealed.
pub(crate) fn covered(coverage: &[Coverage], sequence: u64, time: u64) -> bool {
    coverage
        .iter()
        .any(|seal| sequence <= seal.through && time < seal.boundary)
}
