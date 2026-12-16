use std::collections::BTreeSet;

use artemis_config::{MetricReducer, MetricsConfig, MetricsProtocol};
use opentelemetry_proto::tonic::{
    collector::metrics::v1::ExportMetricsServiceRequest,
    common::v1::any_value,
    metrics::v1::{NumberDataPoint, metric},
};
use prost::Message;

use super::{histograms, processing, prometheus};
pub use artemis_protocol::otlp_metrics::InvalidMetrics;
use artemis_protocol::otlp_metrics::{attributes, point_valid};

pub struct Normalized {
    pub bytes: Vec<u8>,
    pub samples: usize,
    pub filtered: usize,
    pub aggregated: usize,
    pub series: BTreeSet<Vec<u8>>,
}

pub(super) fn append(key: &mut Vec<u8>, bytes: &[u8]) {
    key.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    key.extend_from_slice(bytes);
}

pub fn normalize(
    mut request: ExportMetricsServiceRequest,
    config: &MetricsConfig,
) -> Result<Normalized, InvalidMetrics> {
    let mut series = BTreeSet::new();
    let mut seen_samples = 0;
    let mut samples = 0;
    let mut filtered = 0;
    let mut aggregated = 0;
    let mut metric_count = 0;
    let mut aggregate_metrics = BTreeSet::new();
    let mut aggregate_key_bytes = 0;
    if request.resource_metrics.len() > 32 {
        return Err(InvalidMetrics::TooLarge);
    }
    for resource in &mut request.resource_metrics {
        if resource.schema_url.len() > 256 || resource.scope_metrics.len() > 32 {
            return Err(InvalidMetrics::TooLarge);
        }
        let mut resource_key = Vec::new();
        if let Some(value) = &mut resource.resource {
            if !value.entity_refs.is_empty() {
                return Err(InvalidMetrics::Unsupported);
            }
            attributes(&mut value.attributes)?;
            let identity = opentelemetry_proto::tonic::resource::v1::Resource {
                attributes: value.attributes.clone(),
                ..Default::default()
            };
            append(&mut resource_key, &identity.encode_to_vec());
        } else {
            append(&mut resource_key, &[]);
        }
        append(&mut resource_key, resource.schema_url.as_bytes());
        for scope in &mut resource.scope_metrics {
            let mut context_key = resource_key.clone();
            if scope.schema_url.len() > 256 {
                return Err(InvalidMetrics::TooLarge);
            }
            append(&mut context_key, scope.schema_url.as_bytes());
            if let Some(value) = &mut scope.scope {
                if value.name.len() > 256 || value.version.len() > 256 {
                    return Err(InvalidMetrics::TooLarge);
                }
                attributes(&mut value.attributes)?;
                // Dropped-attribute counts are diagnostics, not series identity.
                let mut identity = value.clone();
                identity.dropped_attributes_count = 0;
                append(&mut context_key, &identity.encode_to_vec());
            } else {
                append(&mut context_key, &[]);
            }
            metric_count += scope.metrics.len();
            if metric_count > config.limits.batch_samples {
                return Err(InvalidMetrics::TooLarge);
            }
            for metric in &mut scope.metrics {
                if metric.name.len() > 256
                    || metric.description.len() > 1024
                    || metric.unit.len() > 64
                {
                    return Err(InvalidMetrics::TooLarge);
                }
                if metric.name.is_empty() {
                    return Err(InvalidMetrics::Invalid);
                }
                attributes(&mut metric.metadata)?;
            }
            processing::merge_fragments(&mut scope.metrics, &config.process)?;
            for metric in &mut scope.metrics {
                if let Some(metric::Data::Histogram(histogram)) = &metric.data {
                    seen_samples += histogram.data_points.len();
                    if seen_samples > config.limits.batch_samples {
                        return Err(InvalidMetrics::TooLarge);
                    }
                    let counts = histograms::normalize(metric, config, &context_key, &mut series)?;
                    samples += counts.0;
                    filtered += counts.1;
                    aggregated += counts.2;
                    continue;
                }
                let mut key = context_key.clone();
                let (points, monotonic, gauge) = match &mut metric.data {
                    Some(metric::Data::Gauge(gauge)) => {
                        append(&mut key, b"gauge");
                        (&mut gauge.data_points, false, true)
                    }
                    Some(metric::Data::Sum(sum))
                        if matches!(sum.aggregation_temporality, 1 | 2) =>
                    {
                        append(
                            &mut key,
                            &[
                                b's',
                                sum.aggregation_temporality as u8,
                                u8::from(sum.is_monotonic),
                            ],
                        );
                        (&mut sum.data_points, sum.is_monotonic, false)
                    }
                    _ => return Err(InvalidMetrics::Unsupported),
                };
                seen_samples += points.len();
                if seen_samples > config.limits.batch_samples {
                    return Err(InvalidMetrics::TooLarge);
                }
                for point in points.iter_mut() {
                    point_valid(point, monotonic)?;
                }
                let keep_metric = (config.filter.include_names.is_empty()
                    || config.filter.include_names.contains(&metric.name))
                    && !config.filter.drop_names.contains(&metric.name);
                points.retain(|point| {
                    let keep = keep_metric && config.filter.required_labels.iter().all(|(key, value)| {
                        point.attributes.iter().any(|attribute| {
                            &attribute.key == key && matches!(attribute.value.as_ref().and_then(|v| v.value.as_ref()), Some(any_value::Value::StringValue(s)) if s == value)
                        })
                    });
                    if !keep { filtered += 1; }
                    keep
                });
                if points.is_empty() {
                    continue;
                }
                if config
                    .process
                    .iter()
                    .any(|rule| rule.rename_to.as_deref() == Some(metric.name.as_str()))
                {
                    return Err(InvalidMetrics::Invalid);
                }
                let rule = config.process.iter().find(|rule| rule.name == metric.name);
                if let Some(rule) = rule {
                    if let Some(factor) = rule.scale {
                        processing::scale(points, factor)?;
                    }
                    if let Some(name) = &rule.rename_to {
                        metric.name.clone_from(name);
                    }
                    if let Some(unit) = &rule.unit {
                        metric.unit.clone_from(unit);
                    }
                }
                append(&mut key, metric.name.as_bytes());
                append(&mut key, metric.unit.as_bytes());
                if let Some((rule, reducer)) =
                    rule.and_then(|rule| rule.aggregate.map(|reducer| (rule, reducer)))
                {
                    if !gauge && reducer != MetricReducer::Sum {
                        return Err(InvalidMetrics::Unsupported);
                    }
                    let mut identity = context_key.clone();
                    append(&mut identity, metric.name.as_bytes());
                    aggregate_key_bytes += identity.len();
                    if aggregate_key_bytes > config.limits.batch_bytes {
                        return Err(InvalidMetrics::TooLarge);
                    }
                    if !aggregate_metrics.insert(identity) {
                        return Err(InvalidMetrics::Invalid);
                    }
                    aggregated += processing::aggregate(points, reducer, &rule.group_by)?;
                }
                for point in points.iter() {
                    let mut series_key = key.clone();
                    let identity = NumberDataPoint {
                        attributes: point.attributes.clone(),
                        ..Default::default()
                    };
                    append(&mut series_key, &identity.encode_to_vec());
                    if series_key.len() > 4096 {
                        return Err(InvalidMetrics::TooLarge);
                    }
                    series.insert(series_key);
                }
                samples += points.len();
            }
            scope.metrics.retain(|metric| match &metric.data {
                Some(metric::Data::Gauge(value)) => !value.data_points.is_empty(),
                Some(metric::Data::Sum(value)) => !value.data_points.is_empty(),
                Some(metric::Data::Histogram(value)) => !value.data_points.is_empty(),
                _ => false,
            });
        }
        resource
            .scope_metrics
            .retain(|scope| !scope.metrics.is_empty());
    }
    request
        .resource_metrics
        .retain(|resource| !resource.scope_metrics.is_empty());
    let bytes = match config.exporter_protocol {
        MetricsProtocol::OtlpHttp => request.encode_to_vec(),
        MetricsProtocol::PrometheusRemoteWrite => {
            prometheus::remote_write(request, &config.process)?
        }
    };
    if bytes.len() > config.limits.batch_bytes {
        return Err(InvalidMetrics::TooLarge);
    }
    Ok(Normalized {
        bytes,
        samples,
        filtered,
        aggregated,
        series,
    })
}
