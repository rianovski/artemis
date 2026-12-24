//! Evaluates the series of one selection over all steps of a range query.
//!
//! A range query used to evaluate its whole plan again at each step: every
//! step searched each series for its window, copied it and copied the
//! series' labels. Here a selection under a function, an aggregation or
//! nothing at all is walked one series at a time instead: the steps only
//! move forward, so each window starts looking where the last one ended,
//! and the labels are read once. Series are independent, so a large
//! selection is spread over a few threads; an aggregation still adds them in
//! their order, so its floating-point sums do not depend on the threads.

use artemis_protocol::remote_write::Label;

use super::{
    CounterFunction, CounterSeries, Dialect, Error, Evaluation, Groups, LOOKBACK_NS,
    Row as Selected, SelectionTime, charge, functions::Rollup, nanos, timestamp, victoria_fresh,
};
use crate::engine::Timestamp;

/// Values held at once while sweeping: 16 MiB.
const MAX_CELLS: usize = 1_048_576;
/// Values worth a thread of their own.
const PARALLEL_CELLS: usize = 16_384;

/// The steps of a range query.
#[derive(Clone, Copy, Debug)]
pub(super) struct Grid {
    pub first: i128,
    pub step: i128,
    pub count: usize,
}

impl Grid {
    pub fn time(&self, index: usize) -> Result<Timestamp, Error> {
        timestamp(self.first + index as i128 * self.step)
    }

    /// Which step `time` is, if one.
    fn index(&self, time: Timestamp) -> Option<usize> {
        let since = nanos(time) - self.first;
        (since >= 0 && since % self.step == 0)
            .then(|| (since / self.step) as usize)
            .filter(|index| *index < self.count)
    }
}

/// One evaluation: its time, and that time after the selection's `offset`
/// and `@`.
#[derive(Clone, Copy)]
struct Step {
    at: i128,
    time: Timestamp,
    /// The window's start, for a function of a range.
    lower: Timestamp,
}

/// A selection and what is read from each of its series on their own.
#[derive(Clone, Copy)]
pub(super) enum Leaf<'a> {
    /// The latest sample within the lookback.
    Latest(&'a [Selected], SelectionTime),
    Counter(CounterFunction, i128, &'a [CounterSeries], SelectionTime),
    /// Rows without staleness markers.
    Rollup(Rollup, i128, &'a [Selected], SelectionTime),
}

impl<'a> Leaf<'a> {
    fn len(&self) -> usize {
        match self {
            Self::Latest(rows, _) | Self::Rollup(_, _, rows, _) => rows.len(),
            Self::Counter(_, _, rows, _) => rows.len(),
        }
    }

    pub fn labels(&self, row: usize) -> &'a [Label] {
        match self {
            Self::Latest(rows, _) | Self::Rollup(_, _, rows, _) => &rows[row].labels,
            Self::Counter(_, _, rows, _) => &rows[row].labels,
        }
    }

    pub fn all_labels(self) -> impl Iterator<Item = &'a [Label]> {
        (0..self.len()).map(move |row| self.labels(row))
    }

    fn step(&self, time: Timestamp) -> Result<Step, Error> {
        let (range, timing) = match self {
            Self::Latest(_, timing) => (0, timing),
            Self::Counter(_, range, _, timing) | Self::Rollup(_, range, _, timing) => {
                (*range, timing)
            }
        };
        let resolved = timing.resolve(time)?;
        Ok(Step {
            at: nanos(time),
            time: resolved,
            lower: timestamp(nanos(resolved) - range)?,
        })
    }

    /// Hands `each` the value of `row` at every step that has one, with the
    /// step's index and the time of the last sample read. `steps` never go
    /// back. Returns the work done, in the units of the query's budget.
    fn sweep(
        &self,
        row: usize,
        steps: &[Step],
        (dialect, interval): (Dialect, i128),
        mut each: impl FnMut(usize, f64, Timestamp),
    ) -> usize {
        let mut work = steps.len();
        let (mut start, mut end) = (0, 0);
        match self {
            Self::Latest(rows, _) => {
                let samples = &rows[row].samples;
                for (index, step) in steps.iter().enumerate() {
                    end = samples.seek(end, step.time);
                    let Some(last) = end.checked_sub(1) else {
                        continue;
                    };
                    let at = samples.time(last);
                    let age = nanos(step.time) - nanos(at);
                    if age < LOOKBACK_NS
                        && !samples.is_stale(last)
                        && (dialect != Dialect::VictoriaMetrics
                            || victoria_fresh(samples, age, interval))
                    {
                        each(index, samples.value(last), at);
                    }
                }
            }
            Self::Counter(function, range, rows, _) => {
                let row = &rows[row];
                for (index, step) in steps.iter().enumerate() {
                    end = row.samples.seek(end, step.time);
                    start = row.samples.seek(start, step.lower);
                    let upper = nanos(step.time);
                    if let Some(value) =
                        function.sample(row, start, end, upper - range, upper, dialect, &mut work)
                    {
                        each(index, value, step.time);
                    }
                }
            }
            Self::Rollup(rollup, _, rows, _) => {
                let samples = &rows[row].samples;
                for (index, step) in steps.iter().enumerate() {
                    end = samples.seek(end, step.time);
                    start = samples.seek(start, step.lower);
                    work += 2 * (end - start);
                    if start < end
                        && let Some(value) = rollup.value(samples, start..end, step.at, dialect)
                    {
                        each(index, value, step.time);
                    }
                }
            }
        }
        work
    }

    /// Every series' value at one time, in order: its index, the value and
    /// the time of the last sample read.
    pub fn at(
        &self,
        time: Timestamp,
        evaluation: &mut Evaluation,
        mut each: impl FnMut(usize, f64, Timestamp),
    ) -> Result<(), Error> {
        let step = [self.step(time)?];
        let context = (evaluation.dialect, evaluation.step);
        for row in 0..self.len() {
            let work = self.sweep(row, &step, context, |_, value, at| each(row, value, at));
            charge(&mut evaluation.work, work)?;
        }
        Ok(())
    }

    /// Hands `each` every series in order with its value at each step.
    fn over(
        &self,
        grid: &Grid,
        evaluation: &mut Evaluation,
        mut each: impl FnMut(usize, &[Option<f64>]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let steps = (0..grid.count)
            .map(|index| self.step(grid.time(index)?))
            .collect::<Result<Vec<_>, _>>()?;
        let context = (evaluation.dialect, evaluation.step);
        let batch = (MAX_CELLS / grid.count).max(1);
        let mut first = 0;
        while first < self.len() {
            let rows = batch.min(self.len() - first);
            let left = evaluation.work.limit - evaluation.work.used;
            let parts = crate::parallel::ranges(rows, rows * grid.count, PARALLEL_CELLS, |range| {
                let mut cells = vec![None; range.len() * grid.count];
                let mut work = 0;
                for (row, cells) in range.zip(cells.chunks_exact_mut(grid.count)) {
                    work += self.sweep(first + row, &steps, context, |index, value, _| {
                        cells[index] = Some(value);
                    });
                    // Past the budget the query fails: do no more.
                    if work > left {
                        break;
                    }
                }
                (cells, work)
            });
            for (_, work) in &parts {
                charge(&mut evaluation.work, *work)?;
            }
            let values = parts
                .iter()
                .flat_map(|(cells, _)| cells.chunks_exact(grid.count));
            for (row, values) in values.enumerate() {
                each(first + row, values)?;
            }
            first += rows;
        }
        Ok(())
    }
}

/// How an aggregation joins the values of a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fold {
    Sum,
    Count,
    Avg,
    Min,
    Max,
    Group,
}

/// A group's value so far and how many values it joins.
pub(super) type Total = (f64, usize);

impl Fold {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "sum" => Self::Sum,
            "count" => Self::Count,
            "avg" => Self::Avg,
            "min" => Self::Min,
            "max" => Self::Max,
            "group" => Self::Group,
            _ => return None,
        })
    }

    pub fn start(self) -> Total {
        match self {
            Self::Min | Self::Max => (f64::NAN, 0),
            _ => (0.0, 0),
        }
    }

    pub fn add(self, total: &mut Total, value: f64) {
        match self {
            Self::Min if total.0.is_nan() || value < total.0 => total.0 = value,
            Self::Max if total.0.is_nan() || value > total.0 => total.0 = value,
            Self::Min | Self::Max => {}
            _ => total.0 += value,
        }
        total.1 += 1;
    }

    pub fn finish(self, (value, count): Total) -> f64 {
        match self {
            Self::Count => count as f64,
            Self::Avg => value / count as f64,
            Self::Group => 1.0,
            _ => value,
        }
    }
}

impl Groups {
    /// The groups' totals at `time`. A range query's are computed for all
    /// its steps the first time one is asked for, unless they are too many
    /// to hold.
    pub fn totals(
        &self,
        fold: Fold,
        leaf: Leaf,
        time: Timestamp,
        evaluation: &mut Evaluation,
    ) -> Result<std::borrow::Cow<'_, [Total]>, Error> {
        let groups = self.labels.len();
        if let Some(grid) = evaluation.grid
            && grid.count > 1
            && grid.count * groups <= MAX_CELLS
            && let Some(index) = grid.index(time)
        {
            let totals = match self.steps.get() {
                Some(totals) => totals,
                None => {
                    let mut totals = vec![fold.start(); grid.count * groups];
                    leaf.over(&grid, evaluation, |row, values| {
                        let group = self.of[row];
                        for (index, value) in values.iter().enumerate() {
                            if let Some(value) = value {
                                fold.add(&mut totals[index * groups + group], *value);
                            }
                        }
                        Ok(())
                    })?;
                    self.steps.get_or_init(|| totals)
                }
            };
            return Ok(totals[index * groups..(index + 1) * groups].into());
        }
        let mut totals = vec![fold.start(); groups];
        leaf.at(time, evaluation, |row, value, _| {
            fold.add(&mut totals[self.of[row]], value);
        })?;
        Ok(totals.into())
    }
}

/// The values of one label set over a range query, by step.
pub(super) type Row = (Vec<Label>, Vec<(u32, f64)>);

/// A range query's answer straight from its selection, when nothing is done
/// to it: a row for each series with a value, sorted by labels.
pub(super) fn rows(
    leaf: Leaf,
    grid: &Grid,
    evaluation: &mut Evaluation,
    max_output: usize,
) -> Result<Vec<Row>, Error> {
    let victoria = evaluation.dialect == Dialect::VictoriaMetrics;
    let mut rows: Vec<Row> = Vec::new();
    let mut count = 0;
    leaf.over(grid, evaluation, |row, values| {
        count += values.iter().flatten().count();
        if count > max_output {
            return Err(Error::Invalid("result point budget exceeded"));
        }
        let values: Vec<(u32, f64)> = values
            .iter()
            .enumerate()
            .filter_map(|(index, value)| Some((index as u32, (*value)?)))
            .filter(|(_, value)| !(victoria && value.is_nan()))
            .collect();
        if !values.is_empty() {
            rows.push((leaf.labels(row).to_vec(), values));
        }
        Ok(())
    })?;
    rows.sort_by(|(left, _), (right, _)| left.cmp(right));
    // Series whose labels a function made equal are one row if they never
    // have a value at the same step.
    let mut joined: Vec<Row> = Vec::with_capacity(rows.len());
    for (labels, values) in rows {
        match joined.last_mut() {
            Some((last, held)) if *last == labels => {
                held.extend(values);
                held.sort_unstable_by_key(|(index, _)| *index);
                if held.windows(2).any(|pair| pair[0].0 == pair[1].0) {
                    return Err(Error::Invalid("expression produces duplicate label sets"));
                }
            }
            _ => joined.push((labels, values)),
        }
    }
    Ok(joined)
}
