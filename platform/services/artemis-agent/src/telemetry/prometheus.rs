use std::collections::{BTreeMap, BTreeSet};

use artemis_config::{MetricRelabel, MetricRule};
use artemis_protocol::remote_write::{Label, Sample, TimeSeries, WriteRequest};
use opentelemetry_proto::tonic::{
    collector::metrics::v1::ExportMetricsServiceRequest,
    common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value},
    metrics::v1::{
        Gauge, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum, metric,
        number_data_point,
    },
};
use prost::Message;

use super::model::InvalidMetrics;

fn valid_name(name: &str, metric: bool) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_' || (metric && b == b':'))
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || (metric && b == b':'))
        && name.len() <= 256
}

fn label(key: String, value: String) -> KeyValue {
    KeyValue {
        key,
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(value)),
        }),
        ..Default::default()
    }
}

fn skip_space(bytes: &[u8], position: &mut usize) {
    while bytes.get(*position).is_some_and(u8::is_ascii_whitespace) {
        *position += 1;
    }
}

fn labels(line: &str, position: &mut usize) -> Result<Vec<(String, String)>, InvalidMetrics> {
    let mut result = Vec::new();
    let bytes = line.as_bytes();
    if bytes.get(*position) != Some(&b'{') {
        return Ok(result);
    }
    *position += 1;
    loop {
        skip_space(bytes, position);
        if bytes.get(*position) == Some(&b'}') {
            *position += 1;
            break;
        }
        let start = *position;
        while bytes
            .get(*position)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            *position += 1;
        }
        let key = &line[start..*position];
        if !valid_name(key, false) || key.starts_with("__") {
            return Err(InvalidMetrics::Invalid);
        }
        skip_space(bytes, position);
        if bytes.get(*position) != Some(&b'=') {
            return Err(InvalidMetrics::Invalid);
        }
        *position += 1;
        skip_space(bytes, position);
        if bytes.get(*position) != Some(&b'"') {
            return Err(InvalidMetrics::Invalid);
        }
        *position += 1;
        let mut value = Vec::new();
        loop {
            match bytes.get(*position) {
                Some(b'"') => {
                    *position += 1;
                    break;
                }
                Some(b'\\') => {
                    *position += 1;
                    value.push(match bytes.get(*position) {
                        Some(b'\\') => b'\\',
                        Some(b'"') => b'"',
                        Some(b'n') => b'\n',
                        _ => return Err(InvalidMetrics::Invalid),
                    });
                    *position += 1;
                }
                Some(byte) => {
                    value.push(*byte);
                    *position += 1;
                }
                None => return Err(InvalidMetrics::Invalid),
            }
            if value.len() > 256 {
                return Err(InvalidMetrics::TooLarge);
            }
        }
        if result.iter().any(|(name, _)| name == key) {
            return Err(InvalidMetrics::Invalid);
        }
        result.push((
            key.to_owned(),
            String::from_utf8(value).map_err(|_| InvalidMetrics::Invalid)?,
        ));
        if result.len() > 30 {
            return Err(InvalidMetrics::TooLarge);
        }
        skip_space(bytes, position);
        match bytes.get(*position) {
            Some(b',') => *position += 1,
            Some(b'}') => {
                *position += 1;
                break;
            }
            _ => return Err(InvalidMetrics::Invalid),
        }
    }
    Ok(result)
}

fn sample_is_counter(
    name: &str,
    types: &BTreeMap<String, String>,
    attributes: &[(String, String)],
) -> Result<bool, InvalidMetrics> {
    match types.get(name).map(String::as_str) {
        Some("counter") => return Ok(true),
        Some("histogram") => return Err(InvalidMetrics::Invalid),
        Some("summary") => {
            let quantile = boundary(attributes, "quantile")?;
            if !(0.0..=1.0).contains(&quantile) {
                return Err(InvalidMetrics::Invalid);
            }
            return Ok(false);
        }
        Some(_) => return Ok(false),
        None => {}
    }
    for suffix in ["_bucket", "_count", "_sum"] {
        if let Some(family) = name.strip_suffix(suffix) {
            let kind = types.get(family).map(String::as_str);
            if suffix == "_bucket" && kind == Some("histogram") {
                if boundary(attributes, "le")?.is_nan() {
                    return Err(InvalidMetrics::Invalid);
                }
                return Ok(true);
            }
            if suffix != "_bucket" && matches!(kind, Some("histogram" | "summary")) {
                return Ok(suffix == "_count");
            }
        }
    }
    Ok(false)
}

fn boundary(attributes: &[(String, String)], name: &str) -> Result<f64, InvalidMetrics> {
    attributes
        .iter()
        .find(|(key, _)| key == name)
        .ok_or(InvalidMetrics::Invalid)?
        .1
        .parse()
        .map_err(|_| InvalidMetrics::Invalid)
}

pub fn parse(
    source: &str,
    now_ns: u64,
    job: &str,
    instance: &str,
    max_samples: usize,
) -> Result<ExportMetricsServiceRequest, InvalidMetrics> {
    parse_with_relabel(source, now_ns, job, instance, max_samples, &[])
}

pub fn parse_with_relabel(
    source: &str,
    now_ns: u64,
    job: &str,
    instance: &str,
    max_samples: usize,
    relabel: &[MetricRelabel],
) -> Result<ExportMetricsServiceRequest, InvalidMetrics> {
    if !source.is_empty() && !source.ends_with('\n') {
        return Err(InvalidMetrics::Invalid);
    }
    let mut types = BTreeMap::new();
    let mut metrics = Vec::new();
    let mut seen = BTreeSet::new();
    let mut seen_names = BTreeSet::new();
    let mut samples = 0;
    for line in source.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(comment) = line.strip_prefix('#') {
            let fields: Vec<_> = comment.split_whitespace().collect();
            if fields.first() == Some(&"TYPE") {
                if fields.len() != 3
                    || !valid_name(fields[1], true)
                    || seen_names.contains(fields[1])
                    || types.contains_key(fields[1])
                    || (matches!(fields[2], "histogram" | "summary")
                        && ["_bucket", "_count", "_sum"]
                            .iter()
                            .any(|suffix| seen_names.contains(&format!("{}{suffix}", fields[1]))))
                {
                    return Err(InvalidMetrics::Invalid);
                }
                if !matches!(
                    fields[2],
                    "gauge" | "counter" | "untyped" | "histogram" | "summary"
                ) {
                    return Err(InvalidMetrics::Unsupported);
                }
                types.insert(fields[1].to_owned(), fields[2].to_owned());
            }
            continue;
        }
        if samples >= max_samples {
            return Err(InvalidMetrics::TooLarge);
        }
        samples += 1;
        let name_end = line
            .bytes()
            .position(|b| b == b'{' || b.is_ascii_whitespace())
            .ok_or(InvalidMetrics::Invalid)?;
        let name = &line[..name_end];
        if !valid_name(name, true) {
            return Err(InvalidMetrics::Invalid);
        }
        let mut position = name_end;
        let mut attributes = labels(line, &mut position)?;
        if !line
            .as_bytes()
            .get(position)
            .is_some_and(u8::is_ascii_whitespace)
        {
            return Err(InvalidMetrics::Invalid);
        }
        let mut fields = line[position..].split_whitespace();
        let value = match fields.next().ok_or(InvalidMetrics::Invalid)? {
            "+Inf" => f64::INFINITY,
            "-Inf" => f64::NEG_INFINITY,
            "NaN" => f64::NAN,
            text => text.parse::<f64>().map_err(|_| InvalidMetrics::Invalid)?,
        };
        let timestamp = match fields.next() {
            Some(value) => value
                .parse::<u64>()
                .ok()
                .and_then(|ms| ms.checked_mul(1_000_000))
                .filter(|ns| *ns > 0)
                .ok_or(InvalidMetrics::Invalid)?,
            None => now_ns,
        };
        if fields.next().is_some() {
            return Err(InvalidMetrics::Invalid);
        }
        let counter = sample_is_counter(name, &types, &attributes)?;
        if counter && value < 0.0 {
            return Err(InvalidMetrics::Invalid);
        }
        seen_names.insert(name.to_owned());
        for (name, value) in [("job", job), ("instance", instance)] {
            if attributes.iter().any(|(key, _)| key == name) {
                return Err(InvalidMetrics::Unsupported);
            }
            attributes.push((name.to_owned(), value.to_owned()));
        }
        let mut name = name.to_owned();
        if !relabel.is_empty() {
            let mut labels: BTreeMap<_, _> = attributes.into_iter().collect();
            labels.insert("__name__".into(), name);
            let mut keep = true;
            for rule in relabel {
                if !rule
                    .apply(&mut labels)
                    .map_err(|_| InvalidMetrics::TooLarge)?
                {
                    keep = false;
                    break;
                }
            }
            if !keep {
                continue;
            }
            name = labels.remove("__name__").ok_or(InvalidMetrics::Invalid)?;
            if !valid_name(&name, true) {
                return Err(InvalidMetrics::Invalid);
            }
            attributes = labels.into_iter().collect();
        } else {
            attributes.sort_by(|a, b| a.0.cmp(&b.0));
        }
        let attributes: Vec<_> = attributes
            .into_iter()
            .map(|(key, value)| label(key, value))
            .collect();
        let identity = (
            name.clone(),
            NumberDataPoint {
                attributes: attributes.clone(),
                ..Default::default()
            }
            .encode_to_vec(),
        );
        if !seen.insert(identity) {
            return Err(InvalidMetrics::Invalid);
        }
        let point = NumberDataPoint {
            attributes,
            time_unix_nano: timestamp,
            value: Some(number_data_point::Value::AsDouble(value)),
            ..Default::default()
        };
        let data = if counter {
            metric::Data::Sum(Sum {
                data_points: vec![point],
                aggregation_temporality: 2,
                is_monotonic: true,
            })
        } else {
            metric::Data::Gauge(Gauge {
                data_points: vec![point],
            })
        };
        metrics.push(Metric {
            name,
            data: Some(data),
            ..Default::default()
        });
    }
    Ok(ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            scope_metrics: vec![ScopeMetrics {
                scope: Some(InstrumentationScope {
                    name: "artemis.prometheus".into(),
                    ..Default::default()
                }),
                metrics,
                ..Default::default()
            }],
            ..Default::default()
        }],
    })
}

pub(super) fn remote_write(
    request: ExportMetricsServiceRequest,
    rules: &[MetricRule],
) -> Result<Vec<u8>, InvalidMetrics> {
    let mut identities = BTreeSet::new();
    let mut derived = BTreeMap::<Vec<Label>, (usize, Vec<String>)>::new();
    let mut timeseries = Vec::<TimeSeries>::new();
    for resource in request.resource_metrics {
        if resource.resource.is_some() || !resource.schema_url.is_empty() {
            return Err(InvalidMetrics::Unsupported);
        }
        for scope in resource.scope_metrics {
            if !scope.schema_url.is_empty()
                || !scope.scope.is_some_and(|scope| {
                    scope.name == "artemis.prometheus"
                        && scope.attributes.is_empty()
                        && scope.version.is_empty()
                })
            {
                return Err(InvalidMetrics::Unsupported);
            }
            for metric in scope.metrics {
                if !valid_name(&metric.name, true) {
                    return Err(InvalidMetrics::Invalid);
                }
                let aggregate = rules.iter().any(|rule| {
                    rule.aggregate.is_some()
                        && rule.rename_to.as_deref() == Some(metric.name.as_str())
                });
                let points = match metric.data {
                    Some(metric::Data::Gauge(gauge)) => gauge.data_points,
                    Some(metric::Data::Sum(sum))
                        if sum.aggregation_temporality == 2 && sum.is_monotonic =>
                    {
                        sum.data_points
                    }
                    _ => return Err(InvalidMetrics::Unsupported),
                };
                for point in points {
                    if point.flags != 0 || !point.exemplars.is_empty() {
                        return Err(InvalidMetrics::Unsupported);
                    }
                    let Some(number_data_point::Value::AsDouble(value)) = point.value else {
                        return Err(InvalidMetrics::Unsupported);
                    };
                    let mut labels = vec![Label {
                        name: "__name__".into(),
                        value: metric.name.clone(),
                    }];
                    let mut empty_labels = Vec::new();
                    for attribute in point.attributes {
                        if !valid_name(&attribute.key, false) || attribute.key.starts_with("__") {
                            return Err(InvalidMetrics::Invalid);
                        }
                        let Some(any_value::Value::StringValue(value)) =
                            attribute.value.and_then(|value| value.value)
                        else {
                            return Err(InvalidMetrics::Unsupported);
                        };
                        if value.is_empty() {
                            if aggregate {
                                empty_labels.push(attribute.key);
                            }
                        } else {
                            labels.push(Label {
                                name: attribute.key,
                                value,
                            });
                        }
                    }
                    labels.sort_unstable_by(|a, b| a.name.cmp(&b.name));
                    let sample = Sample {
                        value: Some(value),
                        timestamp: (point.time_unix_nano / 1_000_000) as i64,
                    };
                    if !identities.insert(labels.clone()) {
                        let Some((index, previous_empty)) = derived.get(&labels) else {
                            return Err(InvalidMetrics::Invalid);
                        };
                        let series = &mut timeseries[*index];
                        if !aggregate
                            || previous_empty != &empty_labels
                            || series
                                .samples
                                .last()
                                .is_some_and(|previous| previous.timestamp >= sample.timestamp)
                        {
                            return Err(InvalidMetrics::Invalid);
                        }
                        series.samples.push(sample);
                        continue;
                    }
                    if aggregate {
                        derived.insert(labels.clone(), (timeseries.len(), empty_labels));
                    }
                    timeseries.push(TimeSeries {
                        labels,
                        samples: vec![sample],
                        ..Default::default()
                    });
                }
            }
        }
    }
    Ok(WriteRequest {
        timeseries,
        metadata: Vec::new(),
    }
    .encode_to_vec())
}
