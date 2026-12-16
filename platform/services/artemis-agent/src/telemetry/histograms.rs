use std::collections::{BTreeMap, BTreeSet};

use artemis_config::{MetricReducer, MetricsConfig};
use artemis_protocol::otlp_metrics::histogram_valid;
use opentelemetry_proto::tonic::{
    common::v1::any_value,
    metrics::v1::{HistogramDataPoint, Metric, NumberDataPoint, exemplar, metric},
};
use prost::Message;

use super::model::{InvalidMetrics, append};

fn finite(value: f64) -> Result<f64, InvalidMetrics> {
    value
        .is_finite()
        .then_some(value)
        .ok_or(InvalidMetrics::Invalid)
}

fn scale(point: &mut HistogramDataPoint, factor: f64) -> Result<(), InvalidMetrics> {
    if factor == 1.0 {
        return Ok(());
    }
    for value in point
        .explicit_bounds
        .iter_mut()
        .chain(point.sum.iter_mut())
        .chain(point.min.iter_mut())
        .chain(point.max.iter_mut())
    {
        *value = finite(*value * factor)?;
    }
    for exemplar in &mut point.exemplars {
        let value = match exemplar.value.ok_or(InvalidMetrics::Invalid)? {
            exemplar::Value::AsDouble(value) => value,
            exemplar::Value::AsInt(value) => {
                let float = value as f64;
                if float as i128 != i128::from(value) {
                    return Err(InvalidMetrics::Invalid);
                }
                float
            }
        };
        exemplar.value = Some(exemplar::Value::AsDouble(finite(value * factor)?));
    }
    histogram_valid(point)
}

fn identity(point: &HistogramDataPoint) -> Vec<u8> {
    NumberDataPoint {
        attributes: point.attributes.clone(),
        ..Default::default()
    }
    .encode_to_vec()
}

fn combine(left: &mut HistogramDataPoint, right: HistogramDataPoint) -> Result<(), InvalidMetrics> {
    if left.start_time_unix_nano != right.start_time_unix_nano
        || left.explicit_bounds != right.explicit_bounds
        || left.bucket_counts.len() != right.bucket_counts.len()
    {
        return Err(InvalidMetrics::Invalid);
    }
    left.count = left
        .count
        .checked_add(right.count)
        .ok_or(InvalidMetrics::Invalid)?;
    for (left, right) in left.bucket_counts.iter_mut().zip(right.bucket_counts) {
        *left = left.checked_add(right).ok_or(InvalidMetrics::Invalid)?;
    }
    left.sum = left
        .sum
        .zip(right.sum)
        .map(|(left, right)| finite(left + right))
        .transpose()?;
    left.min = left
        .min
        .zip(right.min)
        .map(|(left, right)| finite(left.min(right)))
        .transpose()?;
    left.max = left
        .max
        .zip(right.max)
        .map(|(left, right)| finite(left.max(right)))
        .transpose()?;
    Ok(())
}

pub(super) fn normalize(
    metric: &mut Metric,
    config: &MetricsConfig,
    context_key: &[u8],
    series: &mut BTreeSet<Vec<u8>>,
) -> Result<(usize, usize, usize), InvalidMetrics> {
    let Some(metric::Data::Histogram(histogram)) = &mut metric.data else {
        return Err(InvalidMetrics::Unsupported);
    };
    if !matches!(histogram.aggregation_temporality, 1 | 2) {
        return Err(InvalidMetrics::Unsupported);
    }
    let points = &mut histogram.data_points;
    for point in points.iter_mut() {
        histogram_valid(point)?;
    }
    let original = points.len();
    let keep_metric = (config.filter.include_names.is_empty()
        || config.filter.include_names.contains(&metric.name))
        && !config.filter.drop_names.contains(&metric.name);
    points.retain(|point| keep_metric && config.filter.required_labels.iter().all(|(key, value)| {
        point.attributes.iter().any(|attribute| &attribute.key == key
            && matches!(attribute.value.as_ref().and_then(|v| v.value.as_ref()), Some(any_value::Value::StringValue(s)) if s == value))
    }));
    let filtered = original - points.len();
    if points.is_empty() {
        return Ok((0, filtered, 0));
    }
    if config
        .process
        .iter()
        .any(|rule| rule.rename_to.as_deref() == Some(metric.name.as_str()))
    {
        return Err(InvalidMetrics::Invalid);
    }
    let rule = config.process.iter().find(|rule| rule.name == metric.name);
    let before_aggregation = points.len();
    if let Some(rule) = rule {
        if let Some(factor) = rule.scale {
            for point in points.iter_mut() {
                scale(point, factor)?;
            }
        }
        if let Some(name) = &rule.rename_to {
            metric.name.clone_from(name);
        }
        if let Some(unit) = &rule.unit {
            metric.unit.clone_from(unit);
        }
        if let Some(reducer) = rule.aggregate {
            if reducer != MetricReducer::Sum {
                return Err(InvalidMetrics::Unsupported);
            }
            let mut sources = BTreeSet::new();
            let mut groups = BTreeMap::<_, HistogramDataPoint>::new();
            for mut point in std::mem::take(points) {
                if point.flags != 0
                    || point
                        .sum
                        .iter()
                        .chain(point.min.iter())
                        .chain(point.max.iter())
                        .any(|value| !value.is_finite())
                    || !sources.insert((point.time_unix_nano, identity(&point)))
                {
                    return Err(InvalidMetrics::Invalid);
                }
                point
                    .attributes
                    .retain(|label| rule.group_by.contains(&label.key));
                point.exemplars.clear();
                let key = (point.time_unix_nano, identity(&point));
                if let Some(first) = groups.get_mut(&key) {
                    combine(first, point)?;
                } else {
                    groups.insert(key, point);
                }
            }
            points.extend(groups.into_values());
        }
    }
    let mut key = context_key.to_vec();
    append(&mut key, &[b'h', histogram.aggregation_temporality as u8]);
    append(&mut key, metric.name.as_bytes());
    append(&mut key, metric.unit.as_bytes());
    for point in points.iter() {
        let mut key = key.clone();
        append(&mut key, &identity(point));
        if key.len() > 4096 {
            return Err(InvalidMetrics::TooLarge);
        }
        series.insert(key);
    }
    Ok((points.len(), filtered, before_aggregation - points.len()))
}
