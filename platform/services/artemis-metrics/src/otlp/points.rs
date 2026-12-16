use artemis_protocol::otlp_metrics::{InvalidMetrics, histogram_valid, point_valid};
use opentelemetry_proto::tonic::{
    common::v1::KeyValue,
    metrics::v1::{HistogramDataPoint, metric, number_data_point},
};

use crate::engine::Value;

pub(super) struct Projection<'a> {
    pub attributes: &'a [KeyValue],
    pub time_unix_nano: u64,
    pub flags: u32,
    pub suffix: &'static str,
    pub bound: Option<f64>,
    pub value: Value,
}

pub(super) struct Points<'a> {
    pub kind: &'static str,
    pub metadata_type: i32,
    pub values: Box<dyn Iterator<Item = Projection<'a>> + 'a>,
}

fn histogram(point: &HistogramDataPoint) -> impl Iterator<Item = Projection<'_>> {
    let buckets = point
        .bucket_counts
        .iter()
        .enumerate()
        .scan(0u64, |total, (index, count)| {
            *total += count;
            Some((
                "_bucket",
                Some(
                    point
                        .explicit_bounds
                        .get(index)
                        .copied()
                        .unwrap_or(f64::INFINITY),
                ),
                Value::Integer(*total as i64),
            ))
        });
    buckets
        .chain(std::iter::once((
            "_count",
            None,
            Value::Integer(point.count as i64),
        )))
        .chain(point.sum.map(|sum| ("_sum", None, Value::float(sum))))
        .chain(point.min.map(|min| ("_min", None, Value::float(min))))
        .chain(point.max.map(|max| ("_max", None, Value::float(max))))
        .map(move |(suffix, bound, value)| Projection {
            attributes: &point.attributes,
            time_unix_nano: point.time_unix_nano,
            flags: point.flags,
            suffix,
            bound,
            value,
        })
}

pub(super) fn project(data: &mut Option<metric::Data>) -> Result<Points<'_>, InvalidMetrics> {
    let (points, kind, monotonic) = match data {
        Some(metric::Data::Gauge(gauge)) => (&mut gauge.data_points, "gauge", false),
        Some(metric::Data::Sum(sum)) if sum.aggregation_temporality == 2 => (
            &mut sum.data_points,
            if sum.is_monotonic {
                "cumulative_counter"
            } else {
                "cumulative_sum"
            },
            sum.is_monotonic,
        ),
        Some(metric::Data::Histogram(value)) if value.aggregation_temporality == 2 => {
            for point in &mut value.data_points {
                histogram_valid(point)?;
                if !point.exemplars.is_empty() {
                    return Err(InvalidMetrics::Unsupported);
                }
                if point.count > i64::MAX as u64
                    || point
                        .attributes
                        .iter()
                        .any(|attribute| attribute.key == "le")
                {
                    return Err(InvalidMetrics::Invalid);
                }
            }
            return Ok(Points {
                kind: "cumulative_histogram",
                metadata_type: 3,
                values: Box::new(value.data_points.iter().flat_map(histogram)),
            });
        }
        _ => return Err(InvalidMetrics::Unsupported),
    };
    for point in points.iter_mut() {
        point_valid(point, monotonic)?;
        if !point.exemplars.is_empty() {
            return Err(InvalidMetrics::Unsupported);
        }
    }
    Ok(Points {
        kind,
        metadata_type: if monotonic { 1 } else { 2 },
        values: Box::new(points.iter().map(|point| Projection {
            attributes: &point.attributes,
            time_unix_nano: point.time_unix_nano,
            flags: point.flags,
            suffix: "",
            bound: None,
            value: match point.value {
                Some(number_data_point::Value::AsInt(value)) => Value::Integer(value),
                Some(number_data_point::Value::AsDouble(value)) => Value::float(value),
                None => unreachable!("validated number point"),
            },
        })),
    })
}
