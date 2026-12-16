use opentelemetry_proto::tonic::{
    common::v1::{KeyValue, any_value},
    metrics::v1::{Exemplar, HistogramDataPoint, NumberDataPoint, number_data_point},
};
use thiserror::Error;

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum InvalidMetrics {
    #[error("unsupported metric type, temporality, attributes, or processing operation")]
    Unsupported,
    #[error("invalid metric metadata, attributes, timestamp, or value")]
    Invalid,
    #[error("request exceeds the configured sample, byte, or structural limits")]
    TooLarge,
}

pub fn attributes(values: &mut [KeyValue]) -> Result<(), InvalidMetrics> {
    if values.len() > 32 {
        return Err(InvalidMetrics::TooLarge);
    }
    values.sort_by(|a, b| a.key.cmp(&b.key));
    let mut previous: Option<&str> = None;
    for item in values {
        if item.key.is_empty()
            || item.key.len() > 256
            || item.key_strindex != 0
            || previous == Some(item.key.as_str())
        {
            return Err(InvalidMetrics::Invalid);
        }
        match item.value.as_ref().and_then(|value| value.value.as_ref()) {
            Some(any_value::Value::StringValue(s)) if s.len() <= 256 => {}
            Some(any_value::Value::BytesValue(s)) if s.len() <= 256 => {}
            Some(
                any_value::Value::BoolValue(_)
                | any_value::Value::IntValue(_)
                | any_value::Value::DoubleValue(_),
            ) => {}
            _ => return Err(InvalidMetrics::Unsupported),
        }
        previous = Some(&item.key);
    }
    Ok(())
}

pub fn point_valid(point: &mut NumberDataPoint, monotonic: bool) -> Result<(), InvalidMetrics> {
    attributes(&mut point.attributes)?;
    if point.time_unix_nano == 0
        || point.start_time_unix_nano > point.time_unix_nano
        || point.value.is_none()
        || point.flags & !1 != 0
    {
        return Err(InvalidMetrics::Invalid);
    }
    if monotonic && matches!(point.value, Some(number_data_point::Value::AsInt(value)) if value < 0)
    {
        return Err(InvalidMetrics::Invalid);
    }
    if monotonic
        && matches!(point.value, Some(number_data_point::Value::AsDouble(value)) if value < 0.0)
    {
        return Err(InvalidMetrics::Invalid);
    }
    exemplars(&mut point.exemplars)
}

fn exemplars(values: &mut [Exemplar]) -> Result<(), InvalidMetrics> {
    if values.len() > 8 {
        return Err(InvalidMetrics::TooLarge);
    }
    for exemplar in values {
        attributes(&mut exemplar.filtered_attributes)?;
        if exemplar.value.is_none()
            || exemplar.time_unix_nano == 0
            || !matches!(exemplar.span_id.len(), 0 | 8)
            || !matches!(exemplar.trace_id.len(), 0 | 16)
        {
            return Err(InvalidMetrics::Invalid);
        }
    }
    Ok(())
}

pub fn histogram_valid(point: &mut HistogramDataPoint) -> Result<(), InvalidMetrics> {
    attributes(&mut point.attributes)?;
    if point.bucket_counts.len() > 1024 {
        return Err(InvalidMetrics::TooLarge);
    }
    if point.time_unix_nano == 0
        || point.start_time_unix_nano > point.time_unix_nano
        || point.flags & !1 != 0
        || point.explicit_bounds.iter().any(|bound| !bound.is_finite())
        || point
            .explicit_bounds
            .windows(2)
            .any(|bounds| bounds[0] >= bounds[1])
        || (point.bucket_counts.is_empty() && !point.explicit_bounds.is_empty())
        || (!point.bucket_counts.is_empty()
            && (point.bucket_counts.len() != point.explicit_bounds.len() + 1
                || point
                    .bucket_counts
                    .iter()
                    .try_fold(0u64, |sum, count| sum.checked_add(*count))
                    != Some(point.count)))
        || (point.count == 0 && point.sum.is_some_and(|sum| sum != 0.0))
        || point.min.zip(point.max).is_some_and(|(min, max)| min > max)
    {
        return Err(InvalidMetrics::Invalid);
    }
    exemplars(&mut point.exemplars)
}
