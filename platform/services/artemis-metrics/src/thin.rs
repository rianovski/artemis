//! Counter selections cut to the samples MetricsQL's `rate`, `increase`,
//! `irate` and `resets` read, so a window of days fits a select's budget.
//!
//! The hub's SLO page asks `rate(calls_total[30d])`: 296 span series at one
//! sample per 10 s is 77 M points, far past an ingester's select budget
//! (2026-12-02). VictoriaMetrics' answers use only the samples around each
//! window's edges and its counter resets: between two kept samples a counter
//! that never drops adds no correction, so dropping the samples between them
//! leaves every kept sample's reset-corrected value as it was.
//!
//! `max_over_time` and `min_over_time` read only each window's largest and
//! smallest sample: the Releases panel's `max_over_time(calls_total[7d])`
//! outgrew the budget too. Every window is a run of the cells between
//! consecutive window edges, so each cell's largest and smallest sample are
//! all those functions need.

use serde::{Deserialize, Serialize};

use crate::engine::STALE_NAN_BITS;

/// Shortest range worth cutting: below it a selection is small anyway.
pub const MIN_RANGE_MS: i64 = 3_600_000;
/// Samples at a series' start kept whole: MetricsQL estimates the scrape
/// interval from its first 20 gaps.
const HEAD: usize = 21;
/// Series this short are left whole.
const SHORT: usize = 64;

/// The evaluations of a counter function over one range selector:
/// `first, first + step, … ≤ last`, each reading `(t - range, t]`. Times in
/// milliseconds, after offset and `@` are applied.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Windows {
    pub first_ms: i64,
    pub last_ms: i64,
    pub step_ms: i64,
    pub range_ms: i64,
}

impl Windows {
    pub fn valid(&self) -> bool {
        self.step_ms > 0 && self.range_ms > 0 && self.first_ms <= self.last_ms
    }

    /// The window edges (`t`, and `t - range`) in `[lo, hi]`, in order and
    /// each once; none when either kind has more than [`MAX_EXTREMA_EDGES`].
    fn edges(&self, lo: i64, hi: i64) -> Option<impl Iterator<Item = i64>> {
        let ends = self.indices(lo, hi, 0);
        let starts = self.indices(lo, hi, -self.range_ms);
        if [&ends, &starts]
            .iter()
            .any(|indices| indices.end - indices.start > MAX_EXTREMA_EDGES)
        {
            return None;
        }
        let Self {
            first_ms,
            step_ms,
            range_ms,
            ..
        } = *self;
        let mut ends = ends.map(move |k| first_ms + k * step_ms).peekable();
        let mut starts = starts
            .map(move |k| first_ms + k * step_ms - range_ms)
            .peekable();
        Some(std::iter::from_fn(move || {
            let next = match (ends.peek(), starts.peek()) {
                (Some(end), Some(start)) => *end.min(start),
                (Some(edge), None) | (None, Some(edge)) => *edge,
                (None, None) => return None,
            };
            ends.next_if_eq(&next);
            starts.next_if_eq(&next);
            Some(next)
        }))
    }

    /// Evaluation indices `k` whose time `first + k·step + shift` lies in
    /// `[lo, hi]`.
    fn indices(&self, lo: i64, hi: i64, shift: i64) -> std::ops::Range<i64> {
        let count = (self.last_ms - self.first_ms) / self.step_ms;
        let base = self.first_ms + shift;
        let from = (lo - base).max(0);
        let from = from / self.step_ms + i64::from(from % self.step_ms != 0);
        let to = (hi - base).min(count * self.step_ms);
        if to < 0 {
            return 0..0;
        }
        from..(to / self.step_ms + 1)
    }
}

/// How a selection may be cut, and for which evaluations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// `rate`, `increase`, `irate`, `resets`: see [`cut`].
    Counter(Windows),
    /// `max_over_time`, `min_over_time`: see [`cut_extrema`].
    Extrema(Windows),
    /// A bare selector evaluated at every step: see [`cut_latest`].
    Latest(Windows),
    /// `tfirst_over_time`, `tlast_over_time`: see
    /// [`cut_edges`].
    Edges(Windows),
}

impl Cut {
    pub fn windows(&self) -> &Windows {
        match self {
            Self::Counter(windows)
            | Self::Extrema(windows)
            | Self::Latest(windows)
            | Self::Edges(windows) => windows,
        }
    }

    pub fn apply(&self, samples: &mut Vec<(i64, f64)>) {
        match self {
            Self::Counter(windows) => cut(samples, windows),
            Self::Extrema(windows) => cut_extrema(samples, windows),
            Self::Latest(windows) => cut_latest(samples, windows),
            Self::Edges(windows) => cut_edges(samples, windows),
        }
    }

    /// Whether parts of a series cut on their own and merged keep what
    /// cutting the whole keeps even when the parts overlap in time.
    pub fn overlap_safe(&self) -> bool {
        matches!(self, Self::Latest(_) | Self::Edges(_))
    }
}

/// How many of time-sorted `samples` are at or before `time`, given that the
/// first `from` are: window edges are walked in order and lie close together.
fn seek(samples: &[(i64, f64)], mut from: usize, time: i64) -> usize {
    for _ in 0..8 {
        match samples.get(from) {
            Some((t, _)) if *t <= time => from += 1,
            _ => return from,
        }
    }
    from + samples[from..].partition_point(|(t, _)| *t <= time)
}

/// Most evaluations whose cells an extrema cut walks; beyond, it keeps all.
const MAX_EXTREMA_EDGES: i64 = 100_000;

/// Cuts time-sorted `samples` to the largest and smallest sample of every
/// cell between consecutive window edges (`t - range`, `t`), keeping the
/// first of equal ones. A series with any NaN (staleness markers included)
/// stays whole: NaN changes what the folds return.
pub fn cut_extrema(samples: &mut Vec<(i64, f64)>, windows: &Windows) {
    let n = samples.len();
    if n <= SHORT || !windows.valid() || samples.iter().any(|(_, v)| v.is_nan()) {
        return;
    }
    let (lo, hi) = (samples[0].0, samples[n - 1].0);
    let Some(edges) = windows.edges(lo, hi) else {
        return;
    };
    let mut keep = vec![false; n];
    // Cells are `(edge[i-1], edge[i]]`, plus the open ends before the first
    // edge and after the last.
    let mut start = 0;
    let close = |from: usize, to: usize, keep: &mut Vec<bool>| {
        if from >= to {
            return;
        }
        let (mut max, mut min) = (from, from);
        for index in from + 1..to {
            if samples[index].1 > samples[max].1 {
                max = index;
            }
            if samples[index].1 < samples[min].1 {
                min = index;
            }
        }
        keep[max] = true;
        keep[min] = true;
    };
    for edge in edges {
        let end = seek(samples, start, edge);
        close(start, end, &mut keep);
        start = end;
    }
    close(start, n, &mut keep);
    let mut index = 0;
    samples.retain(|_| {
        index += 1;
        keep[index - 1]
    });
}

/// Cuts time-sorted `samples` to the first and the last real sample of
/// every cell between consecutive window edges (`t - range`, `t`): a window
/// is a run of cells, and `tfirst_over_time` and `tlast_over_time` read
/// only its first or last real sample. Staleness
/// markers go: range selections skip them. The Image Releases panel's
/// `tfirst_over_time(image_info[15d])` outgrew the select budget
/// (2026-12-06). The first or last real sample of a cell is some part's
/// first or last there, so parts may overlap.
pub fn cut_edges(samples: &mut Vec<(i64, f64)>, windows: &Windows) {
    let n = samples.len();
    if n <= SHORT || !windows.valid() {
        return;
    }
    let (lo, hi) = (samples[0].0, samples[n - 1].0);
    let Some(edges) = windows.edges(lo, hi) else {
        return;
    };
    let real = |index: &usize| samples[*index].1.to_bits() != STALE_NAN_BITS;
    let mut keep = vec![false; n];
    let mut close = |from: usize, to: usize| {
        if let Some(first) = (from..to).find(real) {
            keep[first] = true;
        }
        if let Some(last) = (from..to).rev().find(real) {
            keep[last] = true;
        }
    };
    let mut start = 0;
    for edge in edges {
        let end = seek(samples, start, edge);
        close(start, end);
        start = end;
    }
    close(start, n);
    let mut index = 0;
    samples.retain(|_| {
        index += 1;
        keep[index - 1]
    });
}

/// Cuts time-sorted `samples` to what a bare selector reads when evaluated
/// at `first, first + step, … ≤ last`: the first samples (MetricsQL
/// estimates the scrape interval from the first 20 gaps), the latest sample
/// at or before every evaluation (a staleness marker included: it hides the
/// series), and the last sample. A dashboard's 5-day range of a gauge
/// otherwise selected every scrape for one sample a step (2026-12-06).
/// Every sample kept from a part is kept from the whole too, overlapping or
/// not: the whole's latest at a time is some part's latest at it.
pub fn cut_latest(samples: &mut Vec<(i64, f64)>, windows: &Windows) {
    let n = samples.len();
    if n <= SHORT || !windows.valid() {
        return;
    }
    let (lo, hi) = (samples[0].0, samples[n - 1].0);
    let indices = windows.indices(lo, hi, 0);
    if indices.end - indices.start > MAX_EXTREMA_EDGES {
        return;
    }
    let mut keep = vec![false; n];
    // Two more than the whole needs: a part cut after an instant window's
    // pick may hold two older samples the whole's pick does not.
    keep[..HEAD + 2].iter_mut().for_each(|k| *k = true);
    keep[n - 1] = true;
    let mut after = 0;
    for k in indices {
        after = seek(samples, after, windows.first_ms + k * windows.step_ms);
        if let Some(index) = after.checked_sub(1) {
            keep[index] = true;
        }
    }
    let mut index = 0;
    samples.retain(|_| {
        index += 1;
        keep[index - 1]
    });
}

/// Cuts time-sorted `samples` to what the counter functions read over
/// `windows`: the first samples, every NaN (staleness markers included), both
/// samples of every drop, the two last samples, and two samples on each side
/// of every window edge. Those functions skip staleness markers, so a marker
/// is not one of the two. Cutting parts of a series that do not overlap in time and
/// then cutting their concatenation keeps what cutting it whole keeps.
pub fn cut(samples: &mut Vec<(i64, f64)>, windows: &Windows) {
    let n = samples.len();
    if n <= SHORT || !windows.valid() {
        return;
    }
    let (lo, hi) = (samples[0].0, samples[n - 1].0);
    // Edges so close together that nearly every sample is next to one.
    if windows
        .edges(lo, hi)
        .is_some_and(|edges| edges.take(n).count() * 4 + HEAD >= n)
    {
        return;
    }
    let mut keep = vec![false; n];
    let mut real = Vec::with_capacity(n);
    let mut previous: Option<usize> = None;
    for (index, (_, value)) in samples.iter().enumerate() {
        keep[index] = value.is_nan();
        if value.to_bits() == STALE_NAN_BITS {
            continue;
        }
        real.push(index);
        if let Some(p) = previous
            && *value < samples[p].1
        {
            keep[p] = true;
            keep[index] = true;
        }
        previous = Some(index);
    }
    for index in real.iter().take(HEAD).chain(real.iter().rev().take(2)) {
        keep[*index] = true;
    }
    for shift in [0, -windows.range_ms] {
        // Samples, and real ones, at or before the edge.
        let (mut after, mut passed) = (0, 0);
        for k in windows.indices(lo, hi, shift) {
            after = seek(
                samples,
                after,
                windows.first_ms + k * windows.step_ms + shift,
            );
            passed += real[passed..].partition_point(|index| *index < after);
            for index in &real[passed.saturating_sub(2)..(passed + 2).min(real.len())] {
                keep[*index] = true;
            }
        }
    }
    let mut index = 0;
    samples.retain(|_| {
        index += 1;
        keep[index - 1]
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MetricsQL's reset correction (query.rs `victoria_corrected`).
    fn corrected(samples: &[(i64, f64)]) -> Vec<(i64, f64)> {
        let mut correction = 0.0;
        let mut previous = samples.first().map_or(0.0, |s| s.1);
        samples
            .iter()
            .filter(|s| s.1.to_bits() != STALE_NAN_BITS)
            .map(|&(t, v)| {
                let drop = v - previous;
                if drop < 0.0 {
                    if -drop * 8.0 < previous {
                        correction -= drop;
                    } else {
                        correction += previous;
                    }
                }
                previous = v;
                (t, v + correction)
            })
            .collect()
    }

    fn series(n: i64) -> Vec<(i64, f64)> {
        let mut value = 0.0;
        (0..n)
            .map(|i| {
                value += ((i * 7919) % 13) as f64;
                if i % 997 == 500 {
                    value = 3.0; // full reset
                }
                if i % 1499 == 700 {
                    value -= 1.0; // partial reset
                }
                (i * 10_000 + (i * 31) % 7, value)
            })
            .collect()
    }

    #[test]
    fn kept_samples_keep_their_corrected_values_and_window_edges() {
        let full = series(30_000);
        for windows in [
            Windows {
                first_ms: 299_990_000,
                last_ms: 299_990_000,
                step_ms: 1,
                range_ms: 86_400_000,
            },
            Windows {
                first_ms: 100_000_000,
                last_ms: 290_000_000,
                step_ms: 3_600_000,
                range_ms: 7_200_000,
            },
            Windows {
                first_ms: 5_000,
                last_ms: 5_000,
                step_ms: 60_000,
                range_ms: 3_600_000,
            },
        ] {
            let mut thin = full.clone();
            cut(&mut thin, &windows);
            assert!(
                thin.len() * 10 < full.len(),
                "{} of {}",
                thin.len(),
                full.len()
            );
            let whole: std::collections::BTreeMap<i64, f64> =
                corrected(&full).into_iter().collect();
            for (t, v) in corrected(&thin) {
                assert_eq!(whole[&t], v, "corrected value at {t}");
            }
            // Every window's first and last sample, and the one before it, survive.
            let mut t = windows.first_ms;
            while t <= windows.last_ms {
                let lower = t - windows.range_ms;
                let inside: Vec<_> = full.iter().filter(|s| s.0 > lower && s.0 <= t).collect();
                let before = full.iter().rev().find(|s| s.0 <= lower);
                for s in inside
                    .first()
                    .copied()
                    .into_iter()
                    .chain(inside.last().copied())
                    .chain(before)
                {
                    assert!(thin.contains(s), "edge sample {s:?} of window ending {t}");
                }
                t += windows.step_ms;
            }
        }
    }

    #[test]
    fn counter_cuts_look_past_staleness_markers_and_keep_nan() {
        let marker = f64::from_bits(STALE_NAN_BITS);
        let windows = Windows {
            first_ms: 1_000_000,
            last_ms: 9_000_000,
            step_ms: 1_000_000,
            range_ms: 3_600_000,
        };
        let mut full: Vec<(i64, f64)> = (0..1_000).map(|i| (i * 10_000, i as f64)).collect();
        // Markers right before an edge, and among the first and last samples.
        for index in [3, 4, 599, 600, 998, 999] {
            full[index].1 = marker;
        }
        full[450].1 = f64::NAN;
        let real = |samples: &[(i64, f64)]| -> Vec<(i64, u64)> {
            samples
                .iter()
                .filter(|(_, v)| v.to_bits() != STALE_NAN_BITS)
                .map(|(t, v)| (*t, v.to_bits()))
                .collect()
        };
        let mut thin = full.clone();
        cut(&mut thin, &windows);
        assert!(thin.len() < 200, "{}", thin.len());
        let (full, thin) = (real(&full), real(&thin));
        assert_eq!(full[..HEAD], thin[..HEAD]);
        assert!(thin.contains(&(4_500_000, f64::NAN.to_bits())));
        for edge in (1_000_000..=9_000_000).step_by(1_000_000) {
            for edge in [edge, edge - windows.range_ms] {
                let near = |samples: &[(i64, u64)]| {
                    let after = samples.partition_point(|(t, _)| *t <= edge);
                    samples[after.saturating_sub(2)..(after + 2).min(samples.len())].to_vec()
                };
                if edge >= 0 {
                    assert_eq!(near(&full), near(&thin), "{edge}");
                }
            }
        }
        assert_eq!(full[full.len() - 2..], thin[thin.len() - 2..]);
    }

    #[test]
    fn extrema_cuts_keep_every_windows_largest_and_smallest() {
        let full = series(30_000);
        for windows in [
            Windows {
                first_ms: 299_990_000,
                last_ms: 299_990_000,
                step_ms: 1,
                range_ms: 86_400_000,
            },
            Windows {
                first_ms: 100_000_000,
                last_ms: 290_000_000,
                step_ms: 3_600_000,
                range_ms: 7_200_000,
            },
            Windows {
                first_ms: 100_000_003,
                last_ms: 290_000_000,
                step_ms: 7_000_000,
                range_ms: 5_000_000,
            },
        ] {
            let mut thin = full.clone();
            cut_extrema(&mut thin, &windows);
            assert!(
                thin.len() * 10 < full.len(),
                "{} of {}",
                thin.len(),
                full.len()
            );
            let mut t = windows.first_ms;
            while t <= windows.last_ms {
                let inside = |s: &[(i64, f64)]| -> Vec<f64> {
                    s.iter()
                        .filter(|p| p.0 > t - windows.range_ms && p.0 <= t)
                        .map(|p| p.1)
                        .collect()
                };
                let (a, b) = (inside(&full), inside(&thin));
                assert_eq!(a.is_empty(), b.is_empty(), "window ending {t}");
                let max = |v: &[f64]| v.iter().copied().fold(f64::MIN, f64::max);
                let min = |v: &[f64]| v.iter().copied().fold(f64::MAX, f64::min);
                assert_eq!(max(&a), max(&b), "max of window ending {t}");
                assert_eq!(min(&a), min(&b), "min of window ending {t}");
                t += windows.step_ms;
            }
        }
        // Cutting parts then their concatenation keeps what cutting the whole keeps.
        let windows = Windows {
            first_ms: 150_000_000,
            last_ms: 199_000_000,
            step_ms: 600_000,
            range_ms: 86_400_000,
        };
        let mut whole = full.clone();
        cut_extrema(&mut whole, &windows);
        let mut joined = Vec::new();
        for part in full.chunks(1_234) {
            let mut part = part.to_vec();
            cut_extrema(&mut part, &windows);
            joined.extend(part);
        }
        cut_extrema(&mut joined, &windows);
        assert_eq!(whole, joined);
        // NaN keeps a series whole.
        let mut with_nan = full.clone();
        with_nan[500].1 = f64::NAN;
        let before = with_nan.len();
        cut_extrema(&mut with_nan, &windows);
        assert_eq!(with_nan.len(), before);
    }

    #[test]
    fn cutting_parts_then_the_whole_equals_cutting_the_whole() {
        let full = series(20_000);
        let windows = Windows {
            first_ms: 150_000_000,
            last_ms: 199_000_000,
            step_ms: 600_000,
            range_ms: 86_400_000,
        };
        let mut whole = full.clone();
        cut(&mut whole, &windows);
        let mut joined = Vec::new();
        for part in full.chunks(1_234) {
            let mut part = part.to_vec();
            cut(&mut part, &windows);
            joined.extend(part);
        }
        cut(&mut joined, &windows);
        let whole_corrected: std::collections::BTreeMap<i64, f64> =
            corrected(&full).into_iter().collect();
        for (t, v) in corrected(&joined) {
            assert_eq!(whole_corrected[&t], v);
        }
        for s in &whole {
            assert!(joined.contains(s), "{s:?} kept whole but lost in parts");
        }
    }

    #[test]
    fn latest_cuts_keep_what_each_evaluation_reads_from_any_parts() {
        let windows = Windows {
            first_ms: 3_600_000,
            last_ms: 7_200_000,
            step_ms: 60_000,
            range_ms: 1,
        };
        let whole: Vec<(i64, f64)> = (0..600).map(|i| (i * 15_000, (i % 7) as f64)).collect();
        let latest = |samples: &[(i64, f64)], time: i64| {
            samples.iter().rev().find(|(t, _)| *t <= time).copied()
        };
        let mut cut = whole.clone();
        cut_latest(&mut cut, &windows);
        assert!(cut.len() < 100, "{}", cut.len());
        assert_eq!(cut[..HEAD], whole[..HEAD]);
        for time in (3_600_000..=7_200_000).step_by(60_000) {
            assert_eq!(latest(&cut, time), latest(&whole, time));
        }
        // Overlapping parts, cut on their own, merged and cut again.
        let (mut a, mut b): (Vec<_>, Vec<_>) =
            whole.iter().partition(|(t, _)| (t / 15_000) % 3 == 0);
        cut_latest(&mut a, &windows);
        cut_latest(&mut b, &windows);
        let mut merged: Vec<(i64, f64)> = a.into_iter().chain(b).collect();
        merged.sort_by_key(|(t, _)| *t);
        cut_latest(&mut merged, &windows);
        assert_eq!(merged, cut);
    }

    #[test]
    fn edge_cuts_keep_every_windows_first_and_last_real_sample() {
        let windows = Windows {
            first_ms: 3_600_000,
            last_ms: 7_200_000,
            step_ms: 300_000,
            range_ms: 1_800_000,
        };
        let mut whole: Vec<(i64, f64)> = (0..800).map(|i| (i * 15_000, (i % 13) as f64)).collect();
        whole[300].1 = f64::from_bits(STALE_NAN_BITS);
        whole[301].1 = f64::from_bits(STALE_NAN_BITS);
        let window = |samples: &[(i64, f64)], t: i64| -> Vec<(i64, f64)> {
            samples
                .iter()
                .filter(|(at, v)| {
                    *at > t - windows.range_ms && *at <= t && v.to_bits() != STALE_NAN_BITS
                })
                .copied()
                .collect()
        };
        let ends = |samples: &[(i64, f64)], t: i64| {
            let w = window(samples, t);
            (w.first().copied(), w.last().copied())
        };
        let mut cut = whole.clone();
        cut_edges(&mut cut, &windows);
        assert!(cut.len() < 100, "{}", cut.len());
        for t in (3_600_000..=7_200_000).step_by(300_000) {
            assert_eq!(ends(&cut, t), ends(&whole, t), "{t}");
        }
        let (mut a, mut b): (Vec<_>, Vec<_>) =
            whole.iter().partition(|(t, _)| (t / 15_000) % 4 != 1);
        cut_edges(&mut a, &windows);
        cut_edges(&mut b, &windows);
        let mut merged: Vec<(i64, f64)> = a.into_iter().chain(b).collect();
        merged.sort_by_key(|(t, _)| *t);
        cut_edges(&mut merged, &windows);
        assert_eq!(merged, cut);
    }
}
