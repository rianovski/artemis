//! What a pipeline counted in the frames of merged blocks, kept beside them.
//!
//! A merged block never changes, so what one pipeline and grouping find in
//! one of its frames is found once: the count and bytes of each group per
//! five minutes, and the unwrapped samples. A later read adds those up
//! instead of decoding every line again (counting a busy project's lines by
//! level took 22 s for six hours and never finished for a week, 2026-12-23).
//!
//! `<block>.<hash of the pipeline and grouping>.tly` holds the frames some
//! read of that pipeline has gone through; frames it does not hold are read.
//! The files are only ever a saving: one that is missing, torn or of another
//! version is ignored and written again.
//!
//! The queries that read many hours are remembered (`tallies.json`). A block
//! is counted for them once it is merged, and for a new one every block there
//! is, the newest first, so a page of days neither waits for the days' lines
//! nor is refused for their number.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use artemis_cluster::hash64;
use prost::Message;

use crate::{engine::Labels, model::Stream};

/// The counts' slots: `(k * SLOT_NS, (k + 1) * SLOT_NS]`, as a range
/// aggregation's windows are open at their start.
pub(crate) const SLOT_NS: u64 = 300 * 1_000_000_000;
/// A frame with more cells or samples than this is not kept.
const MAX_FRAME_CELLS: usize = 4096;
/// Queries remembered, and for how long one not asked again stays.
const MAX_KNOWN: usize = 256;
const KNOWN_SECS: u64 = 7 * 24 * 3600;
/// Files kept at most: past it those of the pipelines asked longest ago go.
const MAX_FILES: usize = 40_000;
const VERSION: u32 = 1;
const EXTENSION: &str = "tly";
const KNOWN: &str = "tallies.json";
const MAX_FILE_BYTES: usize = 256 << 20;

/// Events of one group in one slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cell {
    pub group: u32,
    pub slot: u64,
    pub count: i64,
    pub bytes: i64,
}

/// What one frame holds for a pipeline.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FrameTally {
    /// Per group and slot, ordered by slot.
    pub cells: Vec<Cell>,
    /// Unwrapped samples: group, time, value.
    pub samples: Vec<(u32, u64, f64)>,
}

/// The last nanosecond before `slot` begins, and its last one.
pub(crate) fn slot_of(time: u64) -> u64 {
    time.saturating_sub(1) / SLOT_NS
}

/// The times an event of `slot` may have, within a frame's `[first, last]`.
pub(crate) fn slot_span(slot: u64, (first, last): (u64, u64)) -> (u64, u64) {
    (
        first.max(slot * SLOT_NS + 1),
        last.min((slot + 1).saturating_mul(SLOT_NS)),
    )
}

/// Counts a frame's events while it is read.
#[derive(Default)]
pub(crate) struct FrameCount {
    cells: BTreeMap<(u64, u32), (i64, i64)>,
    samples: Vec<(u32, u64, f64)>,
    refused: bool,
}

impl FrameCount {
    pub fn count(&mut self, group: u32, time: u64, bytes: i64) {
        let cell = self.cells.entry((slot_of(time), group)).or_default();
        cell.0 += 1;
        cell.1 += bytes;
        self.refused |= self.cells.len() > MAX_FRAME_CELLS;
    }

    pub fn sample(&mut self, group: u32, time: u64, value: f64) {
        self.samples.push((group, time, value));
        self.refused |= self.samples.len() > MAX_FRAME_CELLS;
    }

    /// This frame cannot be kept (its pipeline fails on some event).
    pub fn refuse(&mut self) {
        self.refused = true;
    }

    pub fn finish(self) -> Option<FrameTally> {
        (!self.refused).then(|| FrameTally {
            cells: self
                .cells
                .into_iter()
                .map(|((slot, group), (count, bytes))| Cell {
                    group,
                    slot,
                    count,
                    bytes,
                })
                .collect(),
            samples: self.samples,
        })
    }
}

/// The frames a file holds, in columns: small, and quick to decode.
#[derive(Clone, PartialEq, Message)]
struct Columns {
    #[prost(uint32, repeated, tag = "1")]
    frames: Vec<u32>,
    /// Cells and samples of each frame.
    #[prost(uint32, repeated, tag = "2")]
    cells: Vec<u32>,
    #[prost(uint32, repeated, tag = "3")]
    samples: Vec<u32>,
    #[prost(uint32, repeated, tag = "4")]
    cell_group: Vec<u32>,
    /// Slots from `first_slot`.
    #[prost(uint64, tag = "5")]
    first_slot: u64,
    #[prost(uint32, repeated, tag = "6")]
    cell_slot: Vec<u32>,
    #[prost(int64, repeated, tag = "7")]
    cell_count: Vec<i64>,
    #[prost(int64, repeated, tag = "8")]
    cell_bytes: Vec<i64>,
    #[prost(uint32, repeated, tag = "9")]
    sample_group: Vec<u32>,
    #[prost(uint64, repeated, tag = "10")]
    sample_time: Vec<u64>,
    #[prost(double, repeated, tag = "11")]
    sample_value: Vec<f64>,
}

#[derive(Clone, PartialEq, Message)]
struct Contents {
    #[prost(uint32, tag = "1")]
    version: u32,
    /// The pipeline and grouping, spelled out: a hash may collide.
    #[prost(string, tag = "2")]
    key: String,
    #[prost(message, repeated, tag = "3")]
    groups: Vec<Stream>,
    /// `Columns`, compressed.
    #[prost(bytes = "vec", tag = "4")]
    columns: Vec<u8>,
}

/// A block's kept frames for one pipeline and grouping.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct BlockTally {
    pub groups: Vec<Labels>,
    pub frames: HashMap<u32, FrameTally>,
}

impl BlockTally {
    /// Reads the file, or nothing when there is none that can be used.
    fn read(path: &Path, key: &str) -> Option<Self> {
        let bytes = artemis_vault::read(path, u64::MAX).ok()??;
        let (body, sum) = bytes.split_at_checked(bytes.len().checked_sub(8)?)?;
        if hash64(body) != u64::from_le_bytes(sum.try_into().ok()?) {
            return None;
        }
        let contents = Contents::decode(body).ok()?;
        if contents.version != VERSION || contents.key != key {
            return None;
        }
        let columns = zstd::bulk::decompress(&contents.columns, MAX_FILE_BYTES).ok()?;
        let columns = Columns::decode(columns.as_slice()).ok()?;
        let groups: Vec<Labels> = contents
            .groups
            .into_iter()
            .map(|group| group.labels.into())
            .collect();
        let known = |group: &u32| (*group as usize) < groups.len();
        let cells = columns.cell_group.len();
        let samples = columns.sample_group.len();
        let total = |counts: &[u32]| counts.iter().map(|&count| count as usize).sum::<usize>();
        if columns.frames.len() != columns.cells.len()
            || columns.frames.len() != columns.samples.len()
            || total(&columns.cells) != cells
            || total(&columns.samples) != samples
            || columns.cell_slot.len() != cells
            || columns.cell_count.len() != cells
            || columns.cell_bytes.len() != cells
            || columns.sample_time.len() != samples
            || columns.sample_value.len() != samples
            || !columns.cell_group.iter().all(known)
            || !columns.sample_group.iter().all(known)
        {
            return None;
        }
        let (mut cell, mut sample) = (0, 0);
        let mut frames = HashMap::with_capacity(columns.frames.len());
        for (index, &frame) in columns.frames.iter().enumerate() {
            let cells = cell..cell + columns.cells[index] as usize;
            let samples = sample..sample + columns.samples[index] as usize;
            (cell, sample) = (cells.end, samples.end);
            frames.insert(
                frame,
                FrameTally {
                    cells: cells
                        .map(|at| Cell {
                            group: columns.cell_group[at],
                            slot: columns.first_slot + u64::from(columns.cell_slot[at]),
                            count: columns.cell_count[at],
                            bytes: columns.cell_bytes[at],
                        })
                        .collect(),
                    samples: samples
                        .map(|at| {
                            (
                                columns.sample_group[at],
                                columns.sample_time[at],
                                columns.sample_value[at],
                            )
                        })
                        .collect(),
                },
            );
        }
        Some(Self { groups, frames })
    }

    fn write(&self, path: &Path, key: &str) -> std::io::Result<()> {
        let mut frames: Vec<(&u32, &FrameTally)> = self.frames.iter().collect();
        frames.sort_unstable_by_key(|(id, _)| **id);
        let first_slot = frames
            .iter()
            .flat_map(|(_, frame)| frame.cells.iter().map(|cell| cell.slot))
            .min()
            .unwrap_or(0);
        let mut columns = Columns {
            first_slot,
            ..Columns::default()
        };
        for (&id, frame) in frames {
            columns.frames.push(id);
            columns.cells.push(frame.cells.len() as u32);
            columns.samples.push(frame.samples.len() as u32);
            for cell in &frame.cells {
                let slot = u32::try_from(cell.slot - first_slot)
                    .map_err(|_| std::io::Error::other("tally slots"))?;
                columns.cell_group.push(cell.group);
                columns.cell_slot.push(slot);
                columns.cell_count.push(cell.count);
                columns.cell_bytes.push(cell.bytes);
            }
            for &(group, time, value) in &frame.samples {
                columns.sample_group.push(group);
                columns.sample_time.push(time);
                columns.sample_value.push(value);
            }
        }
        let mut bytes = Contents {
            version: VERSION,
            key: key.into(),
            groups: self
                .groups
                .iter()
                .map(|labels| Stream {
                    labels: labels.to_vec(),
                    events: vec![],
                })
                .collect(),
            columns: zstd::bulk::compress(&columns.encode_to_vec(), 3)?,
        }
        .encode_to_vec();
        let sum = hash64(&bytes);
        bytes.extend_from_slice(&sum.to_le_bytes());
        // Unique per writer: two reads of one pipeline may finish together.
        static WRITER: AtomicU64 = AtomicU64::new(0);
        let temporary = path.with_extension(format!(
            "{}.writing",
            WRITER.fetch_add(1, Ordering::Relaxed)
        ));
        artemis_vault::write(&temporary, &bytes)?;
        std::fs::rename(&temporary, path)
    }

    /// Adds `frames`, whose groups are numbered by `groups`.
    fn add(&mut self, frames: Vec<(u32, FrameTally)>, groups: &[Labels]) {
        let mut index: HashMap<Labels, u32> = self
            .groups
            .iter()
            .enumerate()
            .map(|(at, labels)| (labels.clone(), at as u32))
            .collect();
        for (id, mut frame) in frames {
            let mut number = |group: &mut u32| {
                let labels = &groups[*group as usize];
                *group = *index.entry(labels.clone()).or_insert_with(|| {
                    self.groups.push(labels.clone());
                    self.groups.len() as u32 - 1
                });
            };
            frame
                .cells
                .iter_mut()
                .for_each(|cell| number(&mut cell.group));
            frame
                .samples
                .iter_mut()
                .for_each(|sample| number(&mut sample.0));
            self.frames.insert(id, frame);
        }
    }
}

/// Frames counted by one thread, and the groups that number them.
pub(crate) type Counted = (Vec<(u32, FrameTally)>, Vec<Labels>);

#[derive(Default)]
struct Held {
    /// Pipeline hashes with a file, per block (its path without extension).
    files: HashMap<PathBuf, HashSet<u64>>,
    /// When each pipeline was last asked (seconds).
    asked: HashMap<u64, u64>,
    /// Queries that read many hours: the expression, and when last asked.
    known: BTreeMap<String, u64>,
    /// Merged blocks to count for the known queries, the next one last.
    due: Vec<PathBuf>,
    /// A query is new here: every merged block is due.
    all: bool,
}

/// The kept counts of one store.
#[derive(Default)]
pub(crate) struct Tallies {
    held: Mutex<Held>,
    known_path: Option<PathBuf>,
    /// Frames added up from what was kept, and frames read.
    pub kept: AtomicU64,
    pub read: AtomicU64,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |now| now.as_secs())
}

fn file(block: &Path, hash: u64) -> PathBuf {
    block.with_extension(format!("{hash:016x}.{EXTENSION}"))
}

impl Tallies {
    /// Finds the files beside `blocks` and drops those of blocks now gone.
    pub fn open(root: &Path, directories: &[PathBuf], blocks: &HashSet<PathBuf>) -> Self {
        let mut held = Held::default();
        for directory in directories {
            let Ok(entries) = std::fs::read_dir(directory) else {
                continue;
            };
            for path in entries.flatten().map(|entry| entry.path()) {
                if path.extension().is_none_or(|ext| ext != EXTENSION) {
                    continue;
                }
                let stem = path.with_extension("");
                let hash = stem
                    .extension()
                    .and_then(|hash| u64::from_str_radix(hash.to_str()?, 16).ok());
                let block = stem.with_extension("blk");
                match hash {
                    Some(hash) if blocks.contains(&block) => {
                        held.files.entry(block).or_default().insert(hash);
                    }
                    _ => {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
        }
        let known_path = root.join("blocks").join(KNOWN);
        if let Ok(Some(bytes)) = artemis_vault::read(&known_path, u64::MAX)
            && let Ok(known) = serde_json::from_slice(&bytes)
        {
            held.known = known;
            held.all = !held.known.is_empty();
        }
        Self {
            held: Mutex::new(held),
            known_path: Some(known_path),
            ..Self::default()
        }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// What `block` keeps for `key`.
    pub fn of(&self, block: &Path, key: &str) -> Option<BlockTally> {
        let hash = hash64(key.as_bytes());
        {
            let mut held = self.held();
            if !held.files.get(block)?.contains(&hash) {
                return None;
            }
            held.asked.insert(hash, now_secs());
        }
        BlockTally::read(&file(block, hash), key)
    }

    /// Keeps frames of `block` for `key`, beside those it has: each part's
    /// groups are numbered by its own list. A failure only costs the saving.
    pub fn keep(&self, block: &Path, key: &str, parts: Vec<Counted>) {
        if parts.is_empty() {
            return;
        }
        let hash = hash64(key.as_bytes());
        let path = file(block, hash);
        let mut tally = BlockTally::read(&path, key).unwrap_or_default();
        for (frames, groups) in parts {
            tally.add(frames, &groups);
        }
        if let Err(error) = tally.write(&path, key) {
            tracing::warn!(%error, "log counts not kept");
            return;
        }
        // The block may have been merged away or expired meanwhile.
        if !block.exists() {
            let _ = std::fs::remove_file(&path);
            return;
        }
        let mut held = self.held();
        held.files.entry(block.to_owned()).or_default().insert(hash);
        held.asked.insert(hash, now_secs());
        held.trim();
    }

    /// Drops the files of a block that is deleted.
    pub fn forget(&self, block: &Path) {
        let mut held = self.held();
        held.due.retain(|due| due != block);
        for hash in held.files.remove(block).into_iter().flatten() {
            let _ = std::fs::remove_file(file(block, hash));
        }
    }

    /// Remembers a query that read many hours; written when it is new and
    /// once an hour while it is asked.
    pub fn remember(&self, source: &str) {
        let now = now_secs();
        let mut held = self.held();
        if held
            .known
            .get(source)
            .is_some_and(|asked| asked + 3600 > now)
        {
            return;
        }
        held.all |= held.known.insert(source.to_owned(), now).is_none();
        held.known.retain(|_, asked| *asked + KNOWN_SECS > now);
        while held.known.len() > MAX_KNOWN {
            let oldest = held.known.iter().min_by_key(|(_, asked)| **asked);
            let Some(oldest) = oldest.map(|(source, _)| source.clone()) else {
                break;
            };
            held.known.remove(&oldest);
        }
        let Some(path) = &self.known_path else {
            return;
        };
        let written = serde_json::to_vec(&held.known)
            .map_err(std::io::Error::other)
            .and_then(|bytes| {
                let temporary = path.with_extension("json.writing");
                artemis_vault::write(&temporary, &bytes)?;
                std::fs::rename(&temporary, path)
            });
        if let Err(error) = written {
            tracing::warn!(%error, "known log queries not kept");
        }
    }

    /// The queries remembered, the latest asked first.
    pub fn known(&self) -> Vec<String> {
        let held = self.held();
        let mut known: Vec<_> = held.known.iter().collect();
        known.sort_by_key(|(_, asked)| std::cmp::Reverse(**asked));
        known
            .into_iter()
            .map(|(source, _)| source.clone())
            .collect()
    }

    /// `block` was merged: count it for the known queries.
    pub fn due(&self, block: &Path) {
        self.held().due.push(block.to_owned());
    }

    /// The next block to count; `merged` lists all there are, oldest first.
    pub fn next_due(&self, merged: impl FnOnce() -> Vec<PathBuf>) -> Option<PathBuf> {
        let mut held = self.held();
        if std::mem::take(&mut held.all) {
            held.due = merged();
        }
        held.due.pop()
    }

    pub fn files(&self) -> usize {
        self.held().files.values().map(HashSet::len).sum()
    }
}

impl Held {
    fn trim(&mut self) {
        let mut files: usize = self.files.values().map(HashSet::len).sum();
        while files > MAX_FILES {
            let hashes: HashSet<u64> = self.files.values().flatten().copied().collect();
            let Some(oldest) = hashes
                .into_iter()
                .min_by_key(|hash| self.asked.get(hash).copied().unwrap_or(0))
            else {
                return;
            };
            for (block, hashes) in &mut self.files {
                if hashes.remove(&oldest) {
                    let _ = std::fs::remove_file(file(block, oldest));
                    files -= 1;
                }
            }
            self.asked.remove(&oldest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(value: &str) -> Labels {
        vec![crate::model::Label {
            name: "level".into(),
            value: value.into(),
        }]
        .into()
    }

    #[test]
    fn a_file_returns_what_was_kept_and_nothing_when_damaged() {
        let dir = tempfile::tempdir().unwrap();
        let block = dir.path().join("0001-0002.blk");
        std::fs::write(&block, b"block").unwrap();
        let tallies = Tallies::default();
        let mut count = FrameCount::default();
        count.count(0, 5, 10);
        count.count(0, SLOT_NS, 1);
        count.count(1, SLOT_NS + 1, 2);
        count.sample(1, 7, 0.5);
        let frame = count.finish().unwrap();
        // The end of a slot belongs to it: windows are open at their start.
        assert_eq!(
            frame.cells,
            [
                Cell {
                    group: 0,
                    slot: 0,
                    count: 2,
                    bytes: 11
                },
                Cell {
                    group: 1,
                    slot: 1,
                    count: 1,
                    bytes: 2
                }
            ]
        );
        tallies.keep(
            &block,
            "key",
            vec![(vec![(3, frame.clone())], vec![labels("a"), labels("b")])],
        );
        // Another read numbers its groups its own way.
        let mut other = FrameCount::default();
        other.count(0, 9, 4);
        tallies.keep(
            &block,
            "key",
            vec![(
                vec![(4, other.finish().unwrap()), (9, FrameTally::default())],
                vec![labels("b")],
            )],
        );
        let kept = tallies.of(&block, "key").unwrap();
        assert_eq!(kept.groups, [labels("a"), labels("b")]);
        assert_eq!(kept.frames[&3], frame);
        assert_eq!(kept.frames[&4].cells[0].group, 1);
        assert!(kept.frames[&9].cells.is_empty());
        assert!(tallies.of(&block, "other").is_none());

        // Found again after a restart; dropped with its block.
        let blocks = HashSet::from([block.clone()]);
        let reopened = Tallies::open(dir.path(), &[dir.path().into()], &blocks);
        assert_eq!(reopened.of(&block, "key").unwrap(), kept);
        let path = file(&block, hash64(b"key"));
        let good = std::fs::read(&path).unwrap();
        for index in 0..good.len() {
            let mut bad = good.clone();
            bad[index] ^= 0x40;
            std::fs::write(&path, &bad).unwrap();
            assert!(reopened.of(&block, "key").is_none(), "byte {index}");
        }
        std::fs::write(&path, &good[..good.len() / 2]).unwrap();
        assert!(reopened.of(&block, "key").is_none());
        std::fs::write(&path, &good).unwrap();
        reopened.forget(&block);
        assert!(!path.exists());
        std::fs::write(&path, &good).unwrap();
        Tallies::open(dir.path(), &[dir.path().into()], &HashSet::new());
        assert!(!path.exists());
    }

    #[test]
    fn a_frame_with_too_many_groups_is_not_kept() {
        let mut count = FrameCount::default();
        for group in 0..=MAX_FRAME_CELLS as u32 {
            count.count(group, 1, 1);
        }
        assert!(count.finish().is_none());
    }
}
