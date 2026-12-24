//! The head: active series in memory, as Prometheus' head block keeps them.
//! Label names and values are interned once; a series holds its label pairs
//! as symbol ids, its open chunk and the closed chunks not yet written to a
//! block. Postings map each label pair to the ids carrying it, in id order.

use std::{
    collections::{HashMap, HashSet},
    hash::{BuildHasher, Hash, Hasher},
    sync::Arc,
};

use artemis_protocol::remote_write::Label;

use super::chunk::{Chunk, Iter};
use crate::engine::Matcher;

#[derive(Debug, PartialEq, Eq)]
pub enum AppendError {
    /// Older than the series' last sample and not already stored.
    OutOfOrder,
    /// A different value at a timestamp already stored.
    Conflict,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Appended {
    New,
    Duplicate,
}

#[derive(Default)]
struct Symbols {
    ids: HashMap<Arc<str>, u32>,
    strings: Vec<Arc<str>>,
}

impl Symbols {
    fn intern(&mut self, value: &str) -> u32 {
        if let Some(id) = self.ids.get(value) {
            return *id;
        }
        let id = self.strings.len() as u32;
        let shared: Arc<str> = Arc::from(value);
        self.strings.push(shared.clone());
        self.ids.insert(shared, id);
        id
    }

    fn get(&self, value: &str) -> Option<u32> {
        self.ids.get(value).copied()
    }

    fn name(&self, id: u32) -> &str {
        &self.strings[id as usize]
    }
}

/// A chunk that will not grow any more.
pub struct Closed {
    pub min_time: i64,
    pub max_time: i64,
    pub count: u16,
    /// Shared, so a cut or checkpoint can take it without copying.
    pub bytes: Arc<[u8]>,
}

impl Closed {
    pub fn iter(&self) -> Iter<'_> {
        Iter::new(&self.bytes, self.count)
    }
}

pub struct HeadSeries {
    /// (name, value) symbol ids, sorted by name.
    labels: Box<[(u32, u32)]>,
    closed: Vec<Closed>,
    open: Chunk,
}

impl HeadSeries {
    pub fn closed(&self) -> &[Closed] {
        &self.closed
    }

    pub fn open(&self) -> &Chunk {
        &self.open
    }

    fn last_time(&self) -> Option<i64> {
        if !self.open.is_empty() {
            Some(self.open.max_time())
        } else {
            self.closed.last().map(|c| c.max_time)
        }
    }

    /// The value stored at `t`, if any.
    fn value_at(&self, t: i64) -> Option<f64> {
        let in_open = !self.open.is_empty() && self.open.min_time() <= t;
        if in_open {
            return self.open.iter().find(|(st, _)| *st == t).map(|(_, v)| v);
        }
        self.closed
            .iter()
            .find(|c| c.min_time <= t && t <= c.max_time)
            .and_then(|c| c.iter().find(|(st, _)| *st == t).map(|(_, v)| v))
    }

    fn sample_count(&self) -> u64 {
        self.closed.iter().map(|c| u64::from(c.count)).sum::<u64>() + u64::from(self.open.len())
    }

    fn heap_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.labels.len() * 8
            + self.open.capacity()
            + self.closed.capacity() * std::mem::size_of::<Closed>()
            + self.closed.iter().map(|c| c.bytes.len()).sum::<usize>()
    }
}

/// Ids sharing one label-set hash (almost always one).
enum Bucket {
    One(u32),
    Many(Vec<u32>),
}

#[derive(Default)]
pub struct Head {
    symbols: Symbols,
    /// Indexed by series id. Ids are never reused (the log and checkpoints
    /// name series by id), so a series dropped by a cut leaves an empty
    /// slot; boxed, an empty slot costs 8 bytes instead of a whole series.
    series: Vec<Option<Box<HeadSeries>>>,
    live: usize,
    by_hash: ByHash,
    postings: HashMap<(u32, u32), Vec<u32>>,
    values: HashMap<u32, HashSet<u32>>,
    samples: u64,
}

/// One random seed per process; the hashes are never stored.
static LABEL_HASH: std::sync::LazyLock<foldhash::fast::RandomState> =
    std::sync::LazyLock::new(foldhash::fast::RandomState::default);

/// The hash `Head` finds a series by.
pub fn label_hash(labels: &[Label]) -> u64 {
    let mut hasher = LABEL_HASH.build_hasher();
    for label in labels {
        label.name.hash(&mut hasher);
        label.value.hash(&mut hasher);
    }
    hasher.finish()
}

/// `by_hash`'s keys are hashes already.
#[derive(Default, Clone, Copy)]
pub struct Hashed(u64);

impl Hasher for Hashed {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("only u64 keys")
    }
    fn write_u64(&mut self, hash: u64) {
        self.0 = hash;
    }
}

type ByHash = HashMap<u64, Bucket, std::hash::BuildHasherDefault<Hashed>>;

impl Head {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn series_count(&self) -> usize {
        self.live
    }

    pub fn samples(&self) -> u64 {
        self.samples
    }

    /// Ids of the live series, in id order.
    pub fn ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.series
            .iter()
            .enumerate()
            .filter(|(_, s)| s.is_some())
            .map(|(id, _)| id as u32)
    }

    pub fn series(&self, id: u32) -> Option<&HeadSeries> {
        self.series.get(id as usize).and_then(Option::as_deref)
    }

    /// The label set of a series, as written.
    /// A series' labels as symbol ids, for `symbol_table`.
    pub fn label_ids(&self, id: u32) -> Box<[(u32, u32)]> {
        self.series(id)
            .map_or_else(Box::default, |s| s.labels.clone())
    }

    /// The symbol table, shared: ids from `label_ids` index into it until
    /// the next `truncate_before` renumbers them.
    pub fn symbol_table(&self) -> Vec<Arc<str>> {
        self.symbols.strings.clone()
    }

    pub fn labels(&self, id: u32) -> Vec<Label> {
        self.series(id).map_or_else(Vec::new, |s| {
            s.labels
                .iter()
                .map(|(n, v)| Label {
                    name: self.symbols.name(*n).into(),
                    value: self.symbols.name(*v).into(),
                })
                .collect()
        })
    }

    fn find(&self, hash: u64, labels: &[Label]) -> Option<u32> {
        let same = |id: &u32| {
            self.series(*id).is_some_and(|s| {
                s.labels.len() == labels.len()
                    && s.labels.iter().zip(labels).all(|((n, v), l)| {
                        self.symbols.name(*n) == l.name && self.symbols.name(*v) == l.value
                    })
            })
        };
        match self.by_hash.get(&hash)? {
            Bucket::One(id) => same(id).then_some(*id),
            Bucket::Many(ids) => ids.iter().copied().find(|id| same(id)),
        }
    }

    /// The id of an existing series with exactly these canonical labels.
    pub fn lookup(&self, labels: &[Label]) -> Option<u32> {
        self.find(label_hash(labels), labels)
    }

    /// `lookup` with the labels' `label_hash` at hand.
    pub fn lookup_hashed(&self, hash: u64, labels: &[Label]) -> Option<u32> {
        self.find(hash, labels)
    }

    /// The id the next new series will get.
    pub fn next_id(&self) -> u32 {
        self.series.len() as u32
    }

    /// The series' id, created when new. `labels` must be canonical
    /// (sorted by name, no empty values, no duplicates).
    pub fn get_or_create(&mut self, labels: &[Label]) -> u32 {
        let hash = label_hash(labels);
        if let Some(id) = self.find(hash, labels) {
            return id;
        }
        let id = self.series.len() as u32;
        let pairs: Box<[(u32, u32)]> = labels
            .iter()
            .map(|l| (self.symbols.intern(&l.name), self.symbols.intern(&l.value)))
            .collect();
        for pair in pairs.iter() {
            self.postings.entry(*pair).or_default().push(id);
            self.values.entry(pair.0).or_default().insert(pair.1);
        }
        self.series.push(Some(Box::new(HeadSeries {
            labels: pairs,
            closed: vec![],
            open: Chunk::new(),
        })));
        self.live += 1;
        match self.by_hash.entry(hash) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(Bucket::One(id));
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                let bucket = slot.get_mut();
                *bucket = match std::mem::replace(bucket, Bucket::Many(vec![])) {
                    Bucket::One(other) => Bucket::Many(vec![other, id]),
                    Bucket::Many(mut ids) => {
                        ids.push(id);
                        Bucket::Many(ids)
                    }
                };
            }
        }
        id
    }

    /// Recreates a series under its logged id (WAL replay).
    pub fn restore_series(&mut self, id: u32, labels: &[Label]) {
        if self.series(id).is_some() {
            return;
        }
        if self.series.len() <= id as usize {
            self.series.resize_with(id as usize + 1, || None);
        }
        let pairs: Box<[(u32, u32)]> = labels
            .iter()
            .map(|l| (self.symbols.intern(&l.name), self.symbols.intern(&l.value)))
            .collect();
        for pair in pairs.iter() {
            let ids = self.postings.entry(*pair).or_default();
            let at = ids.partition_point(|other| *other < id);
            ids.insert(at, id);
            self.values.entry(pair.0).or_default().insert(pair.1);
        }
        self.series[id as usize] = Some(Box::new(HeadSeries {
            labels: pairs,
            closed: vec![],
            open: Chunk::new(),
        }));
        self.live += 1;
        let hash = label_hash(labels);
        match self.by_hash.entry(hash) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(Bucket::One(id));
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => match slot.get_mut() {
                Bucket::One(other) => {
                    let other = *other;
                    slot.insert(Bucket::Many(vec![other, id]));
                }
                Bucket::Many(ids) => ids.push(id),
            },
        }
    }

    /// Restores a checkpointed chunk: a full one is closed, a partial one
    /// (always the series' last) becomes the open chunk again.
    pub fn restore_chunk(&mut self, id: u32, count: u16, bytes: &[u8]) {
        let Some(series) = self.series.get_mut(id as usize).and_then(Option::as_mut) else {
            return;
        };
        let samples: Vec<_> = Iter::new(bytes, count).collect();
        let (Some(first), Some(last)) = (samples.first(), samples.last()) else {
            return;
        };
        if count >= super::chunk::MAX_SAMPLES {
            series.closed.push(Closed {
                min_time: first.0,
                max_time: last.0,
                count,
                bytes: bytes.into(),
            });
        } else {
            for (t, v) in &samples {
                series.open.append(*t, *v);
            }
        }
        self.samples += samples.len() as u64;
    }

    /// The head for a checkpoint, sharing symbols and closed chunk bytes.
    pub fn snapshot(&self, tenant: u8) -> super::wal::HeadSnapshot {
        let series = self
            .series
            .iter()
            .enumerate()
            .filter_map(|(id, s)| s.as_ref().map(|s| (id as u32, s)))
            .map(|(id, s)| {
                let mut chunks: Vec<(u16, Arc<[u8]>)> = s
                    .closed
                    .iter()
                    .map(|c| (c.count, c.bytes.clone()))
                    .collect();
                if !s.open.is_empty() {
                    chunks.push((s.open.len(), s.open.bytes().into()));
                }
                (id, s.labels.clone(), chunks)
            })
            .collect();
        super::wal::HeadSnapshot {
            tenant,
            symbols: self.symbols.strings.clone(),
            series,
        }
    }

    /// The head as checkpoint records: every live series, then its chunks.
    pub fn checkpoint_records(&self, tenant: u8) -> Vec<super::wal::Record> {
        let mut out = vec![];
        for (id, series) in self.series.iter().enumerate() {
            let Some(series) = series else { continue };
            let id = id as u32;
            out.push(super::wal::Record::Series {
                tenant,
                id,
                labels: self.labels(id),
            });
            for chunk in &series.closed {
                out.push(super::wal::Record::Chunk {
                    tenant,
                    id,
                    count: chunk.count,
                    bytes: chunk.bytes.clone(),
                });
            }
            if !series.open.is_empty() {
                out.push(super::wal::Record::Chunk {
                    tenant,
                    id,
                    count: series.open.len(),
                    bytes: series.open.bytes().into(),
                });
            }
        }
        out
    }

    /// Checks a sample without storing it.
    pub fn check(&self, id: u32, t: i64, v: f64) -> Result<Appended, AppendError> {
        let Some(series) = self.series(id) else {
            return Ok(Appended::New);
        };
        match series.last_time() {
            Some(last) if t <= last => match series.value_at(t) {
                Some(stored) if stored.to_bits() == v.to_bits() => Ok(Appended::Duplicate),
                Some(_) => Err(AppendError::Conflict),
                None => Err(AppendError::OutOfOrder),
            },
            _ => Ok(Appended::New),
        }
    }

    /// Stores a sample after `check` accepted it as new.
    pub fn append(&mut self, id: u32, t: i64, v: f64) -> Result<Appended, AppendError> {
        let outcome = self.check(id, t, v)?;
        if outcome == Appended::Duplicate {
            return Ok(outcome);
        }
        let series = self.series[id as usize]
            .as_mut()
            .expect("checked series exists");
        if series.open.is_full() {
            let mut full = std::mem::take(&mut series.open);
            full.shrink();
            series.closed.push(Closed {
                min_time: full.min_time(),
                max_time: full.max_time(),
                count: full.len(),
                bytes: full.bytes().into(),
            });
        }
        let stored = series.open.append(t, v);
        debug_assert!(stored, "check admitted the sample");
        self.samples += 1;
        Ok(Appended::New)
    }

    fn sorted_union(lists: Vec<&Vec<u32>>) -> Vec<u32> {
        let mut out: Vec<u32> = lists.into_iter().flatten().copied().collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    fn intersect(a: &[u32], b: &[u32]) -> Vec<u32> {
        let (mut i, mut j, mut out) = (0, 0, vec![]);
        while i < a.len() && j < b.len() {
            match a[i].cmp(&b[j]) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => {
                    out.push(a[i]);
                    i += 1;
                    j += 1;
                }
            }
        }
        out
    }

    /// Ids of live series matching every matcher (a missing label is "").
    pub fn matching(&self, matchers: &[Matcher]) -> Vec<u32> {
        let mut candidates: Option<Vec<u32>> = None;
        for matcher in matchers {
            let list = match matcher {
                Matcher::Equal(name, value) if !value.is_empty() => {
                    match (self.symbols.get(name), self.symbols.get(value)) {
                        (Some(n), Some(v)) => {
                            self.postings.get(&(n, v)).cloned().unwrap_or_default()
                        }
                        _ => return vec![],
                    }
                }
                Matcher::Regex(name, regex, false) if !regex.is_match("") => {
                    let Some(n) = self.symbols.get(name) else {
                        return vec![];
                    };
                    let lists = self.values.get(&n).map_or_else(Vec::new, |values| {
                        values
                            .iter()
                            .filter(|v| regex.is_match(self.symbols.name(**v)))
                            .filter_map(|v| self.postings.get(&(n, *v)))
                            .collect()
                    });
                    Self::sorted_union(lists)
                }
                _ => continue,
            };
            candidates = Some(match candidates {
                None => list,
                Some(previous) => Self::intersect(&previous, &list),
            });
            if candidates.as_ref().is_some_and(Vec::is_empty) {
                return vec![];
            }
        }
        let ids: Box<dyn Iterator<Item = u32>> = match candidates {
            Some(ids) => Box::new(ids.into_iter()),
            None => Box::new(
                self.series
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.is_some())
                    .map(|(id, _)| id as u32),
            ),
        };
        ids.filter(|id| {
            let Some(series) = self.series(*id) else {
                return false;
            };
            matchers.iter().all(|matcher| {
                let name = match matcher {
                    Matcher::Equal(n, _) | Matcher::NotEqual(n, _) | Matcher::Regex(n, _, _) => n,
                };
                let actual = self.symbols.get(name).map_or("", |n| {
                    series
                        .labels
                        .iter()
                        .find(|(ln, _)| *ln == n)
                        .map_or("", |(_, v)| self.symbols.name(*v))
                });
                match matcher {
                    Matcher::Equal(_, expected) => actual == expected,
                    Matcher::NotEqual(_, expected) => actual != expected,
                    Matcher::Regex(_, regex, negate) => regex.is_match(actual) != *negate,
                }
            })
        })
        .collect()
    }

    /// Whether a chunk of the series spans into `[start, end]`, from the
    /// chunks' bounds alone (nothing is decoded).
    pub fn overlaps(&self, id: u32, start: i64, end: i64) -> bool {
        let Some(series) = self.series(id) else {
            return false;
        };
        series
            .closed
            .iter()
            .any(|chunk| chunk.max_time >= start && chunk.min_time <= end)
            || (!series.open.is_empty()
                && series.open.max_time() >= start
                && series.open.min_time() <= end)
    }

    /// Samples of a series in `[start, end]`, in time order.
    pub fn samples_in(&self, id: u32, start: i64, end: i64) -> Vec<(i64, f64)> {
        let Some(series) = self.series(id) else {
            return vec![];
        };
        let mut out = vec![];
        for chunk in &series.closed {
            if chunk.max_time >= start && chunk.min_time <= end {
                let span = (chunk.min_time, chunk.max_time);
                chunk.iter().read_into(span, (start, end), &mut out);
            }
        }
        if !series.open.is_empty()
            && series.open.max_time() >= start
            && series.open.min_time() <= end
        {
            let span = (series.open.min_time(), series.open.max_time());
            series.open.iter().read_into(span, (start, end), &mut out);
        }
        out
    }

    /// The samples of `id` in `[start, end]` that a latest-only select
    /// keeps (`store::latest_samples`), decoding only the chunks it needs:
    /// walking back from the open chunk until `keep` real samples at or
    /// before `split` are found. The head refuses out-of-order samples, so
    /// its chunks are in time order. A 24 h `last_over_time` over 51k span
    /// series decoded every head sample of each (2026-12-07).
    pub fn latest_samples_in(
        &self,
        id: u32,
        (start, end): (i64, i64),
        split: i64,
        keep: usize,
    ) -> Vec<(i64, f64)> {
        let Some(series) = self.series(id) else {
            return vec![];
        };
        // Newest first; most series need one chunk or two.
        let mut parts: Vec<Vec<(i64, f64)>> = Vec::new();
        let mut real = 0;
        let mut take = |chunk: Iter<'_>, span: (i64, i64)| {
            let mut samples = Vec::new();
            chunk.read_into(span, (start, end), &mut samples);
            real += samples
                .iter()
                .rev()
                .filter(|(t, v)| *t <= split && v.to_bits() != crate::engine::STALE_NAN_BITS)
                .take(keep)
                .count();
            parts.push(samples);
            real >= keep
        };
        let mut done = false;
        let open = &series.open;
        if !open.is_empty() && open.max_time() >= start && open.min_time() <= end {
            done = take(open.iter(), (open.min_time(), open.max_time()));
        }
        if !done {
            for chunk in series.closed.iter().rev() {
                if chunk.min_time > end {
                    continue;
                }
                if chunk.max_time < start || take(chunk.iter(), (chunk.min_time, chunk.max_time)) {
                    break;
                }
            }
        }
        let mut samples = parts.pop().unwrap_or_default();
        samples.reserve_exact(parts.iter().map(Vec::len).sum());
        for part in parts.iter().rev() {
            samples.extend_from_slice(part);
        }
        samples
    }

    /// Live series with their sample counts, for `drop_flushed`.
    pub fn sample_counts(&self) -> Vec<(u32, u64)> {
        self.series
            .iter()
            .enumerate()
            .filter_map(|(id, s)| Some((id as u32, s.as_ref()?.sample_count())))
            .collect()
    }

    /// Drops the series written to a block whose sample count is still what
    /// it was then; a series that grew meanwhile stays whole and is written
    /// again (blocks may overlap). Ids are kept, as `truncate_before` does.
    pub fn drop_flushed(&mut self, flushed: &[(u32, u64)]) {
        let mut removed = 0u64;
        for (id, count) in flushed {
            let Some(slot) = self.series.get_mut(*id as usize) else {
                continue;
            };
            if slot.as_ref().is_some_and(|s| s.sample_count() == *count) {
                *slot = None;
                removed += count;
            }
        }
        if removed > 0 {
            self.samples -= removed;
            self.rebuild();
        }
    }

    /// Whether any chunk ends before `t` (what `truncate_before` would drop),
    /// without rebuilding anything.
    pub fn any_before(&self, t: i64) -> bool {
        self.series.iter().flatten().any(|s| {
            s.closed.first().is_some_and(|c| c.max_time < t)
                || (s.closed.is_empty() && !s.open.is_empty() && s.open.max_time() < t)
        })
    }

    /// Drops closed chunks ending before `t` (written to a block) and the
    /// series left with no samples, rebuilding the lookup tables.
    pub fn truncate_before(&mut self, t: i64) -> usize {
        let mut removed_samples = 0u64;
        for slot in &mut self.series {
            let Some(series) = slot else { continue };
            series.closed.retain(|c| {
                let keep = c.max_time >= t;
                if !keep {
                    removed_samples += u64::from(c.count);
                }
                keep
            });
            if !series.open.is_empty() && series.open.max_time() < t {
                removed_samples += u64::from(series.open.len());
                series.open = Chunk::new();
            }
            if series.closed.is_empty() && series.open.is_empty() {
                *slot = None;
            }
        }
        self.samples -= removed_samples;
        let before = self.live;
        self.rebuild();
        before - self.live
    }

    fn rebuild(&mut self) {
        let mut symbols = Symbols::default();
        let mut by_hash = ByHash::default();
        let mut postings: HashMap<(u32, u32), Vec<u32>> = HashMap::new();
        let mut values: HashMap<u32, HashSet<u32>> = HashMap::new();
        let mut live = 0;
        for (id, slot) in self.series.iter_mut().enumerate() {
            let Some(series) = slot else { continue };
            live += 1;
            let labels: Vec<Label> = series
                .labels
                .iter()
                .map(|(n, v)| Label {
                    name: self.symbols.name(*n).into(),
                    value: self.symbols.name(*v).into(),
                })
                .collect();
            series.labels = labels
                .iter()
                .map(|l| (symbols.intern(&l.name), symbols.intern(&l.value)))
                .collect();
            for pair in series.labels.iter() {
                postings.entry(*pair).or_default().push(id as u32);
                values.entry(pair.0).or_default().insert(pair.1);
            }
            let id = id as u32;
            match by_hash.entry(label_hash(&labels)) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(Bucket::One(id));
                }
                std::collections::hash_map::Entry::Occupied(mut slot) => match slot.get_mut() {
                    Bucket::One(other) => {
                        let other = *other;
                        slot.insert(Bucket::Many(vec![other, id]));
                    }
                    Bucket::Many(ids) => ids.push(id),
                },
            }
        }
        self.symbols = symbols;
        self.by_hash = by_hash;
        self.postings = postings;
        self.values = values;
        self.live = live;
    }

    /// Heap bytes held, approximately (what the RAM budget is checked with).
    /// Where the head's memory goes, for `examples/head_report.rs`.
    pub fn report(&self) -> Vec<(&'static str, u64)> {
        let live = self.series.iter().flatten();
        let (mut labels, mut closed, mut closed_bytes, mut closed_cap) = (0u64, 0u64, 0u64, 0u64);
        let (mut open_len, mut open_cap) = (0u64, 0u64);
        for s in live {
            labels += s.labels.len() as u64;
            closed += s.closed.len() as u64;
            closed_cap += s.closed.capacity() as u64;
            closed_bytes += s.closed.iter().map(|c| c.bytes.len() as u64).sum::<u64>();
            open_len += s.open.bytes().len() as u64;
            open_cap += s.open.capacity() as u64;
        }
        let singles = self.postings.values().filter(|v| v.len() == 1).count() as u64;
        vec![
            ("series", self.live as u64),
            ("series_slots", self.series.len() as u64),
            ("samples", self.samples),
            ("label_pairs", labels),
            ("symbols", self.symbols.strings.len() as u64),
            (
                "symbol_bytes",
                self.symbols.strings.iter().map(|s| s.len() as u64).sum(),
            ),
            ("postings", self.postings.len() as u64),
            ("postings_with_one_id", singles),
            (
                "postings_ids",
                self.postings.values().map(|v| v.len() as u64).sum(),
            ),
            (
                "postings_capacity",
                self.postings.values().map(|v| v.capacity() as u64).sum(),
            ),
            ("label_names", self.values.len() as u64),
            ("closed_chunks", closed),
            ("closed_capacity", closed_cap),
            ("closed_bytes", closed_bytes),
            ("open_bytes", open_len),
            ("open_capacity", open_cap),
            ("estimated_heap", self.heap_bytes() as u64),
        ]
    }

    pub fn heap_bytes(&self) -> usize {
        let symbols = self
            .symbols
            .strings
            .iter()
            .map(|s| s.len() + 16 + 16 + 24)
            .sum::<usize>();
        let series = self.series.capacity() * std::mem::size_of::<Option<Box<HeadSeries>>>()
            + self
                .series
                .iter()
                .flatten()
                .map(|s| s.heap_bytes())
                .sum::<usize>();
        let postings = self
            .postings
            .values()
            .map(|ids| ids.capacity() * 4 + 24 + 16)
            .sum::<usize>();
        let index =
            self.by_hash.len() * 24 + self.values.values().map(|v| v.len() * 8).sum::<usize>();
        symbols + series + postings + index
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(pairs: &[(&str, &str)]) -> Vec<Label> {
        pairs
            .iter()
            .map(|(n, v)| Label {
                name: (*n).into(),
                value: (*v).into(),
            })
            .collect()
    }

    #[test]
    fn latest_samples_in_choose_as_all_samples() {
        let stale = f64::from_bits(crate::engine::STALE_NAN_BITS);
        let mut head = Head::new();
        let a = head.get_or_create(&labels(&[("__name__", "up")]));
        for i in 0..650 {
            let v = if (350..480).contains(&i) {
                stale
            } else {
                i as f64
            };
            head.append(a, i * 1000, v).unwrap();
        }
        assert!(head.series(a).unwrap().closed().len() >= 4);
        let bits = |v: Vec<(i64, f64)>| {
            v.into_iter()
                .map(|(t, v)| (t, v.to_bits()))
                .collect::<Vec<_>>()
        };
        for (lo, hi) in [
            (0, 649_000),
            (100_000, 500_000),
            (250_000, 649_000),
            (640_000, 700_000),
        ] {
            for split in [
                0, 119_000, 120_000, 300_000, 400_000, 479_000, 600_000, 649_000,
            ] {
                for keep in [1, 2, 130] {
                    let mut all = head.samples_in(a, lo, hi);
                    crate::tsdb::store::latest_samples(&mut all, split, keep);
                    let mut cut = head.latest_samples_in(a, (lo, hi), split, keep);
                    crate::tsdb::store::latest_samples(&mut cut, split, keep);
                    assert_eq!(bits(cut), bits(all), "{lo} {hi} {split} {keep}");
                }
            }
        }
        assert!(head.latest_samples_in(a, (0, 649_000), 649_000, 1).len() < 200);
    }

    #[test]
    fn appends_dedups_and_refuses_out_of_order() {
        let mut head = Head::new();
        let a = head.get_or_create(&labels(&[("__name__", "up"), ("job", "a")]));
        assert_eq!(
            a,
            head.get_or_create(&labels(&[("__name__", "up"), ("job", "a")]))
        );
        for i in 0..300 {
            assert_eq!(head.append(a, i * 1000, i as f64), Ok(Appended::New));
        }
        assert_eq!(head.series(a).unwrap().closed().len(), 2);
        assert_eq!(head.append(a, 5_000, 5.0), Ok(Appended::Duplicate));
        assert_eq!(head.append(a, 299_000, 299.0), Ok(Appended::Duplicate));
        assert_eq!(head.append(a, 5_000, 6.0), Err(AppendError::Conflict));
        assert_eq!(head.append(a, 5_500, 6.0), Err(AppendError::OutOfOrder));
        assert_eq!(head.samples(), 300);
        let got = head.samples_in(a, 100_000, 130_000);
        assert_eq!(got.first(), Some(&(100_000, 100.0)));
        assert_eq!(got.len(), 31);
    }

    #[test]
    fn matchers_follow_the_old_engine() {
        let mut head = Head::new();
        let up_a = head.get_or_create(&labels(&[("__name__", "up"), ("job", "a")]));
        let up_b = head.get_or_create(&labels(&[("__name__", "up"), ("job", "b"), ("x", "1")]));
        let down = head.get_or_create(&labels(&[("__name__", "down"), ("job", "a")]));
        let rx = |p: &str| regex::Regex::new(&format!("^(?:{p})$")).unwrap();
        let m = |ms: Vec<Matcher>| head.matching(&ms);
        assert_eq!(
            m(vec![Matcher::Equal("__name__".into(), "up".into())]),
            [up_a, up_b]
        );
        assert_eq!(
            m(vec![
                Matcher::Equal("__name__".into(), "up".into()),
                Matcher::Equal("x".into(), String::new())
            ]),
            [up_a]
        );
        assert_eq!(
            m(vec![Matcher::Regex("job".into(), rx("a|z"), false)]),
            [up_a, down]
        );
        assert_eq!(m(vec![Matcher::NotEqual("job".into(), "a".into())]), [up_b]);
        assert_eq!(
            m(vec![Matcher::Regex("x".into(), rx(".*"), false)]),
            [up_a, up_b, down]
        );
        assert_eq!(
            m(vec![Matcher::Equal("job".into(), "nope".into())]),
            Vec::<u32>::new()
        );
        assert_eq!(m(vec![Matcher::Regex("job".into(), rx("a"), true)]), [up_b]);
    }

    #[test]
    fn series_dropped_by_a_cut_leave_small_slots() {
        // Hub series churn (~200 k new series an hour): ids are never
        // reused, so every dropped series leaves its slot behind for good.
        let mut head = Head::new();
        for round in 0..4 {
            for i in 0..10_000 {
                let id = head.get_or_create(&labels(&[
                    ("__name__", "up"),
                    ("pod", &format!("p-{round}-{i}")),
                ]));
                head.append(id, round * 1000, 1.0).unwrap();
            }
            head.truncate_before(round * 1000 + 1);
        }
        assert_eq!(head.series_count(), 0);
        assert_eq!(head.next_id(), 40_000);
        let per_slot = std::mem::size_of_val(&head.series[0]);
        assert!(per_slot <= 8, "an empty slot holds {per_slot} bytes");
    }

    #[test]
    fn a_snapshot_writes_the_same_frames_as_checkpoint_records() {
        let mut head = Head::new();
        let a = head.get_or_create(&labels(&[("__name__", "up"), ("job", "a")]));
        let gone = head.get_or_create(&labels(&[("__name__", "gone")]));
        let b = head.get_or_create(&labels(&[("__name__", "up"), ("job", "b")]));
        head.append(gone, 1, 1.0).unwrap();
        for i in 0..300 {
            head.append(a, 1_000 + i * 1000, i as f64).unwrap();
            if i % 2 == 0 {
                head.append(b, 1_000 + i * 1000, 1.0).unwrap();
            }
        }
        head.truncate_before(100);
        let one = tempfile::tempdir().unwrap();
        let two = tempfile::tempdir().unwrap();
        super::super::wal::write_checkpoint(one.path(), 1, &head.checkpoint_records(3)).unwrap();
        super::super::wal::write_checkpoint_heads(two.path(), 1, &[head.snapshot(3)]).unwrap();
        let name = "0000000001.ckpt";
        assert_eq!(
            std::fs::read(one.path().join(name)).unwrap(),
            std::fs::read(two.path().join(name)).unwrap()
        );
    }

    #[test]
    fn checkpoint_records_restore_the_same_head() {
        let mut head = Head::new();
        let a = head.get_or_create(&labels(&[("__name__", "a")]));
        let gone = head.get_or_create(&labels(&[("__name__", "gone")]));
        let b = head.get_or_create(&labels(&[("__name__", "b"), ("x", "1")]));
        head.append(gone, 1, 1.0).unwrap();
        for i in 0..250 {
            head.append(a, 1_000 + i * 1000, i as f64).unwrap();
            head.append(b, 1_000 + i * 1000, 0.5).unwrap();
        }
        head.truncate_before(100);
        let mut restored = Head::new();
        for record in head.checkpoint_records(0) {
            match record {
                super::super::wal::Record::Series { id, labels, .. } => {
                    restored.restore_series(id, &labels)
                }
                super::super::wal::Record::Chunk {
                    id, count, bytes, ..
                } => restored.restore_chunk(id, count, &bytes),
                super::super::wal::Record::Samples { .. } => unreachable!(),
            }
        }
        assert_eq!(restored.series_count(), 2);
        assert_eq!(restored.samples(), 500);
        assert!(restored.series(gone).is_none());
        for id in [a, b] {
            assert_eq!(restored.labels(id), head.labels(id));
            assert_eq!(
                restored.samples_in(id, 0, i64::MAX),
                head.samples_in(id, 0, i64::MAX)
            );
        }
        assert_eq!(restored.append(a, 251_000, 1.0), Ok(Appended::New));
        assert_eq!(
            restored.matching(&[Matcher::Equal("x".into(), "1".into())]),
            [b]
        );
        assert_eq!(
            restored.get_or_create(&labels(&[("__name__", "b"), ("x", "1")])),
            b
        );
    }

    #[test]
    fn truncation_drops_old_chunks_and_empty_series() {
        let mut head = Head::new();
        let old = head.get_or_create(&labels(&[("__name__", "gone"), ("pod", "p1")]));
        let kept = head.get_or_create(&labels(&[("__name__", "kept"), ("pod", "p2")]));
        for i in 0..240 {
            head.append(old, i * 1000, 1.0).unwrap();
            head.append(kept, i * 1000, 2.0).unwrap();
        }
        head.append(kept, 1_000_000, 3.0).unwrap();
        assert_eq!(head.truncate_before(500_000), 1);
        assert_eq!(head.series_count(), 1);
        assert_eq!(head.samples(), 1);
        assert!(head.series(old).is_none());
        assert_eq!(
            head.matching(&[Matcher::Equal("pod".into(), "p2".into())]),
            [kept]
        );
        assert!(
            head.matching(&[Matcher::Equal("pod".into(), "p1".into())])
                .is_empty()
        );
        let again = head.get_or_create(&labels(&[("__name__", "gone"), ("pod", "p1")]));
        assert_ne!(again, old, "ids are not reused");
        assert_eq!(
            head.labels(kept),
            labels(&[("__name__", "kept"), ("pod", "p2")])
        );
    }
}
