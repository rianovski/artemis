use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

use artemis_config::{MetricReducer, MetricRule};
use opentelemetry_proto::tonic::{
    common::v1::KeyValue,
    metrics::v1::{Metric, NumberDataPoint, exemplar, metric::Data, number_data_point::Value},
};
use prost::Message;

use super::model::InvalidMetrics;

pub(super) fn merge_fragments(
    metrics: &mut Vec<Metric>,
    rules: &[MetricRule],
) -> Result<(), InvalidMetrics> {
    if !rules.iter().any(|rule| rule.aggregate.is_some()) {
        return Ok(());
    }
    let mut index = BTreeMap::new();
    let mut merged: Vec<Metric> = Vec::with_capacity(metrics.len());
    for mut metric in std::mem::take(metrics) {
        if rules
            .iter()
            .any(|rule| rule.aggregate.is_some() && rule.name == metric.name)
        {
            match index.entry(metric.name.clone()) {
                Entry::Vacant(entry) => {
                    entry.insert(merged.len());
                }
                Entry::Occupied(entry) => {
                    let first = &mut merged[*entry.get()];
                    if first.unit != metric.unit || first.metadata != metric.metadata {
                        return Err(InvalidMetrics::Invalid);
                    }
                    match (&mut first.data, &mut metric.data) {
                        (Some(Data::Gauge(left)), Some(Data::Gauge(right))) => {
                            left.data_points.append(&mut right.data_points);
                        }
                        (Some(Data::Sum(left)), Some(Data::Sum(right)))
                            if left.aggregation_temporality == right.aggregation_temporality
                                && left.is_monotonic == right.is_monotonic =>
                        {
                            left.data_points.append(&mut right.data_points);
                        }
                        (Some(Data::Histogram(left)), Some(Data::Histogram(right)))
                            if left.aggregation_temporality == right.aggregation_temporality =>
                        {
                            left.data_points.append(&mut right.data_points);
                        }
                        _ => return Err(InvalidMetrics::Invalid),
                    }
                    if first.description.len() < metric.description.len() {
                        first.description = metric.description;
                    }
                    continue;
                }
            }
        }
        merged.push(metric);
    }
    *metrics = merged;
    Ok(())
}

fn exact_float(value: i64) -> Result<f64, InvalidMetrics> {
    let float = value as f64;
    if float as i128 == i128::from(value) {
        Ok(float)
    } else {
        Err(InvalidMetrics::Invalid)
    }
}

fn finite(value: f64) -> Result<f64, InvalidMetrics> {
    value
        .is_finite()
        .then_some(value)
        .ok_or(InvalidMetrics::Invalid)
}

fn as_float(value: Value) -> Result<f64, InvalidMetrics> {
    match value {
        Value::AsDouble(value) => finite(value),
        Value::AsInt(value) => exact_float(value),
    }
}

pub(super) fn scale(points: &mut [NumberDataPoint], factor: f64) -> Result<(), InvalidMetrics> {
    if factor == 1.0 {
        return Ok(());
    }
    for point in points {
        if point.flags == 0 {
            let value = as_float(point.value.ok_or(InvalidMetrics::Invalid)?)?;
            point.value = Some(Value::AsDouble(finite(value * factor)?));
        }
        for exemplar in &mut point.exemplars {
            let value = match exemplar.value.ok_or(InvalidMetrics::Invalid)? {
                exemplar::Value::AsInt(value) => exact_float(value)?,
                exemplar::Value::AsDouble(value) => value,
            };
            exemplar.value = Some(exemplar::Value::AsDouble(finite(value * factor)?));
        }
    }
    Ok(())
}

fn attribute_key(attributes: &[KeyValue]) -> Vec<u8> {
    let mut key = Vec::new();
    for value in attributes {
        value
            .encode_length_delimited(&mut key)
            .expect("encoding into Vec");
    }
    key
}

fn reduce(
    current: Value,
    next: Value,
    reducer: MetricReducer,
    count: u32,
) -> Result<Value, InvalidMetrics> {
    if let (Value::AsInt(left), Value::AsInt(right)) = (current, next) {
        match reducer {
            MetricReducer::Sum => {
                return left
                    .checked_add(right)
                    .map(Value::AsInt)
                    .ok_or(InvalidMetrics::Invalid);
            }
            MetricReducer::Min => return Ok(Value::AsInt(left.min(right))),
            MetricReducer::Max => return Ok(Value::AsInt(left.max(right))),
            MetricReducer::Mean => {}
        }
    }
    let left = as_float(current)?;
    let right = as_float(next)?;
    let value = match reducer {
        MetricReducer::Sum => left + right,
        MetricReducer::Min => left.min(right),
        MetricReducer::Max => left.max(right),
        MetricReducer::Mean => {
            let n = f64::from(count);
            left * ((n - 1.0) / n) + right / n
        }
    };
    Ok(Value::AsDouble(finite(value)?))
}

pub(super) fn aggregate(
    points: &mut Vec<NumberDataPoint>,
    reducer: MetricReducer,
    group_by: &[String],
) -> Result<usize, InvalidMetrics> {
    let input_count = points.len();
    let mut sources = BTreeSet::new();
    let mut groups = BTreeMap::new();
    for mut point in std::mem::take(points) {
        let timestamp = point.time_unix_nano;
        if point.flags != 0 || !sources.insert((timestamp, attribute_key(&point.attributes))) {
            return Err(InvalidMetrics::Invalid);
        }
        let mut value = point.value.ok_or(InvalidMetrics::Invalid)?;
        if reducer == MetricReducer::Mean || matches!(value, Value::AsDouble(_)) {
            value = Value::AsDouble(as_float(value)?);
        }
        point
            .attributes
            .retain(|label| group_by.contains(&label.key));
        let key = (timestamp, attribute_key(&point.attributes));
        match groups.entry(key) {
            Entry::Vacant(entry) => {
                point.exemplars.clear();
                entry.insert((point, value, 1u32));
            }
            Entry::Occupied(mut entry) => {
                let (first, aggregate, count) = entry.get_mut();
                if first.start_time_unix_nano != point.start_time_unix_nano {
                    return Err(InvalidMetrics::Invalid);
                }
                *count += 1;
                *aggregate = reduce(*aggregate, value, reducer, *count)?;
            }
        }
    }
    points.extend(groups.into_values().map(|(mut point, value, _)| {
        point.value = Some(value);
        point
    }));
    Ok(input_count - points.len())
}
