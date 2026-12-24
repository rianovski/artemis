//! The samples a query evaluates, 16 bytes each. As protocol `Point`s they
//! took 40, and moving that much memory cost a dashboard's range query more
//! than its arithmetic.

use artemis_protocol::remote_write::Label;

use super::nanos;
use crate::engine::{Point, STALE_NAN_BITS, Series, Timestamp, Value};

/// A selected series.
#[derive(Default)]
pub struct Row {
    pub labels: Vec<Label>,
    pub samples: Samples,
}

/// Samples in time order.
#[derive(Default)]
pub struct Samples {
    /// Milliseconds and value.
    points: Vec<(i64, f64)>,
    /// Each sample's time past its millisecond; empty when all are on one,
    /// as in the TSDB.
    sub_millis: Vec<u32>,
}

impl From<Vec<(i64, f64)>> for Samples {
    fn from(points: Vec<(i64, f64)>) -> Self {
        Self {
            points,
            sub_millis: Vec::new(),
        }
    }
}

impl From<Series> for Row {
    fn from(series: Series) -> Self {
        let time = |point: &Point| point.timestamp.expect("stored time");
        let points = series.points;
        let whole = points.iter().all(|point| time(point).sub_millis_ns == 0);
        Self {
            labels: series.labels,
            samples: Samples {
                sub_millis: if whole {
                    Vec::new()
                } else {
                    points.iter().map(|p| time(p).sub_millis_ns).collect()
                },
                points: points
                    .iter()
                    .map(|p| (time(p).millis, p.value.expect("stored value").as_f64()))
                    .collect(),
            },
        }
    }
}

fn stale(value: f64) -> bool {
    value.to_bits() == STALE_NAN_BITS
}

/// The first of `items` that is `after`, as all behind it are; looked for
/// near the start first.
#[inline]
fn first_after<T>(items: &[T], after: impl Fn(&T) -> bool) -> usize {
    match items.iter().take(8).position(&after) {
        Some(index) => index,
        None => {
            let near = items.len().min(8);
            near + items[near..].partition_point(|item| !after(item))
        }
    }
}

impl Samples {
    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    #[inline]
    pub(super) fn time(&self, index: usize) -> Timestamp {
        Timestamp {
            millis: self.points[index].0,
            sub_millis_ns: self.sub_millis.get(index).copied().unwrap_or(0),
        }
    }

    /// The sample's time in nanoseconds.
    #[inline]
    pub(super) fn at(&self, index: usize) -> i128 {
        nanos(self.time(index))
    }

    #[inline]
    pub(super) fn value(&self, index: usize) -> f64 {
        self.points[index].1
    }

    pub(super) fn is_stale(&self, index: usize) -> bool {
        stale(self.value(index))
    }

    pub(super) fn values(
        &self,
        range: std::ops::Range<usize>,
    ) -> impl Iterator<Item = f64> + Clone + '_ {
        self.points[range].iter().map(|(_, value)| *value)
    }

    /// Drops the staleness markers.
    pub(super) fn retain_real(&mut self) {
        if !self.points.iter().any(|(_, value)| stale(*value)) {
            return;
        }
        if !self.sub_millis.is_empty() {
            let mut points = self.points.iter();
            self.sub_millis
                .retain(|_| points.next().is_some_and(|(_, value)| !stale(*value)));
        }
        self.points.retain(|(_, value)| !stale(*value));
    }

    /// How many samples are at or before `time`, given that the first `from`
    /// are. The steps of a query are walked in order, so it is seldom many
    /// more.
    #[inline]
    pub(super) fn seek(&self, from: usize, time: Timestamp) -> usize {
        if self.sub_millis.is_empty() {
            return from + first_after(&self.points[from..], |(millis, _)| *millis > time.millis);
        }
        let mut index = from;
        while index < self.len() && self.time(index) <= time {
            index += 1;
        }
        index
    }

    pub(super) fn point(&self, index: usize) -> Point {
        Point::new(
            self.time(index),
            Value::FloatBits(self.value(index).to_bits()),
        )
    }
}
