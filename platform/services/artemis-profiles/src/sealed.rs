//! Sealed profile blocks: profiles moved out of the in-memory head into
//! immutable files (`artemis_storage::block`), one per tenant per seal, and
//! merged into one per tenant-hour later.
//!
//! A frame holds one series' profiles in time order (a `FramePayload`): the
//! symbol and stack tables of the run (`symbols`), and per profile its ID,
//! times, totals and samples as stack IDs and values. Its key is the series
//! (`SeriesKey`: labels and profile types). Postings map
//! `name\0value` of every label to the frames that carry it. As in the logs
//! store, block metadata records the journal sequence a seal covered and the
//! time boundary below which it took the head's profiles, so a crash between
//! writing a block and checkpointing the journal is resolved on open:
//! replayed profiles at or below that sequence and below the boundary are
//! already in the block.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use artemis_storage::{
    StorageError,
    block::{self, Block, BlockWriter},
};
use bytes::Bytes;
use prost::Message;

use crate::{
    engine::{Body, Entry, Error, SeriesKey},
    pprof::Profile,
    symbols::{Builder, FrameTables, Samples},
};

/// A frame stops at this many profiles or about this many encoded bytes, so
/// one decode stays small while a series' hour still shares one table.
const FRAME_PROFILES: usize = 4096;
const FRAME_BYTES: usize = 4 << 20;
const VERSION: u32 = 2;

#[derive(Clone, PartialEq, Message)]
struct Meta {
    #[prost(uint32, tag = "1")]
    version: u32,
    #[prost(string, tag = "2")]
    tenant: String,
    #[prost(int64, tag = "3")]
    min_time: i64,
    #[prost(int64, tag = "4")]
    max_time: i64,
    /// The journal sequence the seal covered.
    #[prost(uint64, tag = "5")]
    through: u64,
    /// Head profiles below this time (and at or below `through`) were sealed.
    #[prost(int64, tag = "6")]
    boundary: i64,
    /// 0 for a seal of the head, 1 for a merge of blocks.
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
    #[prost(int64, tag = "2")]
    boundary: i64,
}

#[derive(Clone, PartialEq, Message)]
struct EntryRecord {
    #[prost(bytes = "vec", tag = "1")]
    id: Vec<u8>,
    #[prost(int64, tag = "2")]
    time_nanos: i64,
    #[prost(int64, tag = "3")]
    duration_nanos: i64,
    /// One per type of the frame's series, in its order.
    #[prost(int64, repeated, tag = "4")]
    totals: Vec<i64>,
    #[prost(int64, tag = "6")]
    period: i64,
    #[prost(uint64, tag = "7")]
    protobuf_bytes: u64,
    /// Stack IDs of the frame's tables, ascending, each stored as the
    /// difference from the previous one (a profile's samples are a set:
    /// sorted, the IDs cost a few bits each).
    #[prost(uint32, repeated, tag = "8")]
    stacks: Vec<u32>,
    /// One value per type of the series for each stack.
    #[prost(sint64, repeated, tag = "9")]
    values: Vec<i64>,
    /// Non-zero: every value was a multiple of this (the period, for a
    /// count × period CPU profile) and is stored divided by it.
    #[prost(int64, tag = "10")]
    divisor: i64,
}

#[derive(Clone, PartialEq, Message)]
struct FramePayload {
    #[prost(message, repeated, tag = "1")]
    entries: Vec<EntryRecord>,
    #[prost(bytes = "bytes", tag = "2")]
    tables: Bytes,
}

/// One sealed block, its footer in memory.
pub(crate) struct Sealed {
    block: Block,
    pub(crate) min_time: i64,
    pub(crate) max_time: i64,
    /// The highest journal sequence the block covers.
    pub(crate) through: u64,
    pub(crate) level: u32,
    coverage: Vec<Coverage>,
    replaces: Vec<String>,
    /// Each frame's series, interned across blocks.
    pub(crate) keys: Vec<Arc<SeriesKey>>,
}

/// A seal's coverage: replayed profiles at or below `through` and below
/// `boundary` are already in a block.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Coverage {
    pub(crate) through: u64,
    pub(crate) boundary: i64,
}

pub(crate) fn posting(name: &str, value: &str) -> Vec<u8> {
    let mut key = Vec::with_capacity(name.len() + value.len() + 1);
    key.extend_from_slice(name.as_bytes());
    key.push(0);
    key.extend_from_slice(value.as_bytes());
    key
}

pub(crate) fn directory(root: &Path, tenant: &str) -> PathBuf {
    root.join("blocks").join(tenant)
}

/// Adds one series' profiles (time order, no duplicate IDs) as frames.
/// Head profiles are resolved from their pprof; sealed ones (a merge) have
/// their stacks moved into the new frame's tables.
fn add_series(
    writer: &mut BlockWriter,
    postings: &mut BTreeMap<Vec<u8>, Vec<u32>>,
    key: &SeriesKey,
    entries: &[&Entry],
) -> Result<(), Error> {
    let encoded_key = key.encode_to_vec();
    let mut builder = Builder::default();
    let mut records = Vec::new();
    let mut flush = |builder: Builder, records: Vec<EntryRecord>| -> Result<(), Error> {
        let first = records[0].time_nanos as u64;
        let last = records[records.len() - 1].time_nanos as u64;
        let count = records.len() as u32;
        let payload = FramePayload {
            entries: records,
            tables: builder.finish(),
        }
        .encode_to_vec();
        let id = writer.add(&encoded_key, (first, last), count, &payload)?;
        for label in &key.labels {
            postings
                .entry(posting(&label.name, &label.value))
                .or_default()
                .push(id);
        }
        Ok(())
    };
    for entry in entries {
        let (period, stacks, values) = match &entry.body {
            Body::Raw(pprof) => {
                let (_, profile) = Profile::parse(pprof).map_err(Error::Invalid)?;
                let types = key
                    .types
                    .iter()
                    .map(|kind| {
                        profile
                            .sample_type
                            .iter()
                            .position(|value| {
                                profile.value_type(value).is_ok_and(|(sample, unit)| {
                                    sample == kind.sample_type && unit == kind.sample_unit
                                })
                            })
                            .ok_or(Error::Invalid("profile type unavailable"))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let (stacks, values) = builder.add_profile(&profile, &types);
                (profile.period, stacks, values)
            }
            Body::Sealed { period, samples } => {
                let stacks = samples
                    .stacks
                    .iter()
                    .map(|&id| builder.move_stack(&samples.tables, id))
                    .collect::<Result<Vec<_>, _>>()?;
                builder.count_samples(stacks.len(), samples.values.len());
                (*period, stacks, samples.values.clone())
            }
        };
        let (stacks, mut values) = sorted_deltas(stacks, values, key.types.len());
        let divisor = if period > 1 && values.iter().all(|value| value % period == 0) {
            values.iter_mut().for_each(|value| *value /= period);
            period
        } else {
            0
        };
        records.push(EntryRecord {
            id: entry.id.to_vec(),
            time_nanos: entry.time_nanos,
            duration_nanos: entry.duration_nanos,
            totals: entry.totals.clone(),
            period,
            protobuf_bytes: entry.protobuf_bytes as u64,
            stacks,
            values,
            divisor,
        });
        if records.len() == FRAME_PROFILES || builder.bytes() >= FRAME_BYTES {
            flush(std::mem::take(&mut builder), std::mem::take(&mut records))?;
        }
    }
    if !records.is_empty() {
        flush(builder, records)?;
    }
    Ok(())
}

/// Samples sorted by stack ID, the IDs as differences.
fn sorted_deltas(stacks: Vec<u32>, values: Vec<i64>, types: usize) -> (Vec<u32>, Vec<i64>) {
    let mut order: Vec<usize> = (0..stacks.len()).collect();
    order.sort_by_key(|&row| stacks[row]);
    let mut previous = 0;
    let mut deltas = Vec::with_capacity(stacks.len());
    let mut sorted = Vec::with_capacity(values.len());
    for row in order {
        deltas.push(stacks[row] - previous);
        previous = stacks[row];
        sorted.extend_from_slice(&values[row * types..(row + 1) * types]);
    }
    (deltas, sorted)
}

fn span<'a>(series: impl Iterator<Item = &'a Vec<&'a Entry>>) -> (i64, i64) {
    series
        .flatten()
        .fold((i64::MAX, i64::MIN), |(low, high), entry| {
            (low.min(entry.time_nanos), high.max(entry.time_nanos))
        })
}

/// Writes one block of `series` (each one series' profiles in time order).
pub(crate) fn write(
    root: &Path,
    tenant: &str,
    series: &BTreeMap<Arc<SeriesKey>, Vec<&Entry>>,
    (through, boundary): (u64, i64),
) -> Result<PathBuf, Error> {
    let mut writer =
        BlockWriter::create(&directory(root, tenant), &format!("{through:020}.blk"), 3)?;
    let mut postings = BTreeMap::new();
    for (key, entries) in series {
        add_series(&mut writer, &mut postings, key, entries)?;
    }
    let (min_time, max_time) = span(series.values());
    let meta = Meta {
        version: VERSION,
        tenant: tenant.into(),
        min_time,
        max_time,
        through,
        boundary,
        ..Meta::default()
    };
    Ok(writer.finish(&postings, &meta.encode_to_vec())?)
}

/// Merges `inputs` (blocks of one tenant) into one block: each series'
/// profiles from every input in time order, a profile ID once. Writes the
/// file and returns its path; the inputs are left for the caller to drop.
pub(crate) fn merge(root: &Path, tenant: &str, inputs: &[&Sealed]) -> Result<PathBuf, Error> {
    let (Some(first), Some(last)) = (
        inputs.iter().map(|block| block.through).min(),
        inputs.iter().map(|block| block.through).max(),
    ) else {
        return Err(Error::Limit("empty block merge"));
    };
    let mut series = BTreeMap::<&Arc<SeriesKey>, Vec<(usize, u32)>>::new();
    for (index, block) in inputs.iter().enumerate() {
        for (id, key) in block.keys.iter().enumerate() {
            series.entry(key).or_default().push((index, id as u32));
        }
    }
    let mut writer = BlockWriter::create(
        &directory(root, tenant),
        &format!("{first:020}-{last:020}.blk"),
        3,
    )?;
    let mut postings = BTreeMap::new();
    let (mut min_time, mut max_time) = (i64::MAX, i64::MIN);
    for (key, frames) in series {
        let mut entries = Vec::new();
        for (index, id) in frames {
            entries.extend(inputs[index].entries(id)?);
        }
        entries.sort_by_key(|entry| (entry.time_nanos, entry.id));
        entries.dedup_by_key(|entry| entry.id);
        if let (Some(head), Some(tail)) = (entries.first(), entries.last()) {
            min_time = min_time.min(head.time_nanos);
            max_time = max_time.max(tail.time_nanos);
        }
        let refs: Vec<&Entry> = entries.iter().collect();
        add_series(&mut writer, &mut postings, key, &refs)?;
    }
    let meta = Meta {
        version: VERSION,
        tenant: tenant.into(),
        min_time,
        max_time,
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

/// Opens every block of `tenant`, oldest seal first, interning series keys
/// so a series sealed in many blocks is held once.
pub(crate) fn open_all(
    root: &Path,
    tenant: &str,
    interned: &mut BTreeSet<Arc<SeriesKey>>,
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

pub(crate) fn intern(interned: &mut BTreeSet<Arc<SeriesKey>>, key: SeriesKey) -> Arc<SeriesKey> {
    if let Some(existing) = interned.get(&key) {
        return existing.clone();
    }
    let key = Arc::new(key);
    interned.insert(key.clone());
    key
}

pub(crate) fn open_one(
    path: &Path,
    tenant: &str,
    interned: &mut BTreeSet<Arc<SeriesKey>>,
) -> Result<Sealed, Error> {
    let corrupt = |what| Error::Storage(StorageError::Corrupt(what));
    let mut block = Block::open(path)?;
    let meta = Meta::decode(block.meta()).map_err(|_| corrupt("sealed profile block metadata"))?;
    if meta.version != VERSION
        || meta.tenant != tenant
        || meta.min_time > meta.max_time
        || meta.min_time < 0
        || meta.level > 1
        || (meta.level == 0 && !(meta.coverage.is_empty() && meta.replaces.is_empty()))
    {
        return Err(corrupt("sealed profile block metadata"));
    }
    let mut keys = Vec::with_capacity(block.frames().len());
    for frame in block.frames() {
        let key = SeriesKey::decode(frame.key.as_slice())
            .map_err(|_| corrupt("sealed profile series key"))?;
        if key.labels.is_empty() || key.types.is_empty() {
            return Err(corrupt("sealed profile series key"));
        }
        keys.push(intern(interned, key));
    }
    // The keys are interned above; the frames' copies are not needed.
    block.release_keys();
    block.release_meta();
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
        keys,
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

    pub(crate) fn overlaps(&self, start: i64, end: i64) -> bool {
        self.min_time < end && self.max_time >= start
    }

    pub(crate) fn path(&self) -> &Path {
        self.block.path()
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.block.heap_bytes() + 8 * self.keys.len()
    }

    pub(crate) fn frame_span(&self, id: u32) -> (i64, i64) {
        let frame = &self.block.frames()[id as usize];
        (frame.first as i64, frame.last as i64)
    }

    /// Frames whose series passes `wants` and meets `[start, end)`. With
    /// `exact` (label name and value pairs every wanted series carries), the
    /// smallest of their postings narrows the frames first.
    pub(crate) fn matching(
        &self,
        exact: &[(&str, &str)],
        (start, end): (i64, i64),
        wants: &dyn Fn(&SeriesKey) -> bool,
    ) -> Vec<u32> {
        let candidates: Vec<u32> = if exact.is_empty() {
            (0..self.keys.len() as u32).collect()
        } else {
            let mut smallest: Option<&[u32]> = None;
            for (name, value) in exact {
                match self.block.postings(&posting(name, value)) {
                    None => return Vec::new(),
                    Some(ids) if smallest.is_none_or(|best| ids.len() < best.len()) => {
                        smallest = Some(ids);
                    }
                    Some(_) => {}
                }
            }
            smallest.unwrap_or_default().to_vec()
        };
        candidates
            .into_iter()
            .filter(|&id| {
                let (first, last) = self.frame_span(id);
                first < end && last >= start && wants(&self.keys[id as usize])
            })
            .collect()
    }

    /// Decodes frame `id`'s profiles, in time order.
    pub(crate) fn entries(&self, id: u32) -> Result<Vec<Entry>, Error> {
        let corrupt = || Error::Storage(StorageError::Corrupt("sealed profile frame"));
        let bytes = self.block.read(id)?;
        let payload = FramePayload::decode(bytes.as_slice()).map_err(|_| corrupt())?;
        let types = self.keys[id as usize].types.len();
        let frame = &self.block.frames()[id as usize];
        if payload.entries.len() != frame.count as usize {
            return Err(corrupt());
        }
        let tables = Arc::new(FrameTables::new(payload.tables));
        let mut entries = Vec::with_capacity(payload.entries.len());
        let mut previous = i64::MIN;
        for record in payload.entries {
            let id: [u8; 32] = record.id.as_slice().try_into().map_err(|_| corrupt())?;
            if record.totals.len() != types
                || record.values.len() != record.stacks.len() * types
                || record.time_nanos < previous
                || crate::engine::id_time(&id) != record.time_nanos
            {
                return Err(corrupt());
            }
            previous = record.time_nanos;
            let mut values = record.values;
            if record.divisor != 0 {
                for value in &mut values {
                    *value = value.checked_mul(record.divisor).ok_or_else(corrupt)?;
                }
            }
            let mut stacks = record.stacks;
            let mut stack = 0u32;
            for delta in &mut stacks {
                stack = stack.checked_add(*delta).ok_or_else(corrupt)?;
                *delta = stack;
            }
            entries.push(Entry {
                id,
                time_nanos: record.time_nanos,
                duration_nanos: record.duration_nanos,
                totals: record.totals,
                protobuf_bytes: record.protobuf_bytes as usize,
                body: Body::Sealed {
                    period: record.period,
                    samples: Samples {
                        tables: tables.clone(),
                        stacks,
                        values,
                    },
                },
            });
        }
        Ok(entries)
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

/// Whether a replayed profile at `sequence` and `time` is already sealed.
pub(crate) fn covered(coverage: &[Coverage], sequence: u64, time: i64) -> bool {
    coverage
        .iter()
        .any(|seal| sequence <= seal.through && time < seal.boundary)
}
