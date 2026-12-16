use artemis_protocol::{
    otlp_metrics::{InvalidMetrics, attributes},
    remote_write::{Label, MetricMetadata},
};
use opentelemetry_proto::tonic::{
    collector::metrics::v1::ExportMetricsServiceRequest,
    common::v1::{KeyValue, any_value},
};
use prost::Message;

use crate::engine::{Batch, Limits, Point, STALE_NAN_BITS, Series, Timestamp, Value};

pub mod alloy;
mod points;

/// `[otlp]`: how OTLP metrics become series.
#[derive(Clone, Debug, Default, serde::Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct OtlpConfig {
    /// `artemis` (default): names kept, identity labels (`otel_kind`,
    /// `otel_unit`, `otel_identity_*`). `alloy`: as Grafana Alloy's
    /// Prometheus exporter writes them; see [`alloy`].
    pub projection: Projection,
    #[serde(flatten)]
    pub alloy: alloy::AlloyOptions,
}

#[derive(Clone, Copy, Debug, Default, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Projection {
    #[default]
    Artemis,
    Alloy,
}

impl OtlpConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.projection == Projection::Artemis && self.alloy != alloy::AlloyOptions::default() {
            return Err("otlp: these settings need projection = \"alloy\"".into());
        }
        self.alloy.validate()
    }
}

/// Converts with the configured projection.
pub fn convert_with(
    request: ExportMetricsServiceRequest,
    tenant: &str,
    limits: &Limits,
    config: &OtlpConfig,
) -> Result<Batch, InvalidMetrics> {
    match config.projection {
        Projection::Artemis => convert(request, tenant, limits),
        Projection::Alloy => alloy::convert(request, tenant, limits, &config.alloy),
    }
}

#[derive(Clone, PartialEq, Message)]
struct Context {
    #[prost(bytes = "vec", tag = "1")]
    resource: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    scope: Vec<u8>,
    #[prost(string, tag = "3")]
    resource_schema: String,
    #[prost(string, tag = "4")]
    scope_schema: String,
    #[prost(string, tag = "5")]
    name: String,
    #[prost(string, tag = "6")]
    unit: String,
    #[prost(string, tag = "7")]
    kind: String,
    #[prost(bytes = "vec", tag = "8")]
    point_attributes: Vec<u8>,
    #[prost(bytes = "vec", tag = "9")]
    metric_metadata: Vec<u8>,
}

fn name(source: &str, metric: bool) -> Result<String, InvalidMetrics> {
    let mut output = String::new();
    for (index, ch) in source.chars().enumerate() {
        if index == 0 && ch.is_ascii_digit() {
            output.push('_');
        }
        output.push(
            if ch.is_ascii_alphanumeric() || ch == '_' || (metric && ch == ':') {
                ch
            } else {
                '_'
            },
        );
    }
    if output.is_empty() || output.len() > 256 {
        return Err(InvalidMetrics::Invalid);
    }
    Ok(output)
}
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn label(name: impl Into<String>, value: impl Into<String>) -> Label {
    Label {
        name: name.into(),
        value: value.into(),
    }
}
fn labels(
    output: &mut Vec<Label>,
    source: &[KeyValue],
    prefix: &str,
) -> Result<(), InvalidMetrics> {
    for entry in source {
        let value = match entry
            .value
            .as_ref()
            .and_then(|value| value.value.as_ref())
            .ok_or(InvalidMetrics::Invalid)?
        {
            any_value::Value::StringValue(value) => value.clone(),
            any_value::Value::BytesValue(value) => hex(value),
            any_value::Value::BoolValue(value) => value.to_string(),
            any_value::Value::IntValue(value) => value.to_string(),
            any_value::Value::DoubleValue(value) => value.to_string(),
            _ => return Err(InvalidMetrics::Unsupported),
        };
        let key = format!("{prefix}{}", name(&entry.key, false)?);
        if key.len() > 256
            || (prefix.is_empty()
                && (key.starts_with("otel_")
                    || key.starts_with("resource_")
                    || key.starts_with("scope_")
                    || key.starts_with("__")))
        {
            return Err(InvalidMetrics::Invalid);
        }
        output.push(label(key, value));
    }
    Ok(())
}

pub fn convert(
    mut request: ExportMetricsServiceRequest,
    tenant: &str,
    limits: &Limits,
) -> Result<Batch, InvalidMetrics> {
    if request.resource_metrics.len() > 32 || request.encoded_len() > limits.max_batch_bytes {
        return Err(InvalidMetrics::TooLarge);
    }
    let mut batch = Batch {
        tenant: tenant.into(),
        series: vec![],
        metadata: vec![],
    };
    let mut catalog: std::collections::BTreeMap<Vec<Label>, Vec<Point>> =
        std::collections::BTreeMap::new();
    let mut metadata: std::collections::BTreeMap<String, MetricMetadata> =
        std::collections::BTreeMap::new();
    let mut encoded_bytes = tenant.len() + 64;
    let mut points_seen = 0usize;
    let mut metrics_seen = 0usize;
    for resource in &mut request.resource_metrics {
        if resource.schema_url.len() > 256 || resource.scope_metrics.len() > 32 {
            return Err(InvalidMetrics::TooLarge);
        }
        let mut base = Vec::new();
        let resource_identity = if let Some(value) = &mut resource.resource {
            if !value.entity_refs.is_empty() {
                return Err(InvalidMetrics::Unsupported);
            }
            attributes(&mut value.attributes)?;
            labels(&mut base, &value.attributes, "resource_")?;
            let mut identity = value.clone();
            identity.dropped_attributes_count = 0;
            identity.encode_to_vec()
        } else {
            vec![]
        };
        for scope in &mut resource.scope_metrics {
            if scope.schema_url.len() > 256 {
                return Err(InvalidMetrics::TooLarge);
            }
            let mut scope_labels = base.clone();
            let scope_identity = if let Some(value) = &mut scope.scope {
                if value.name.len() > 256 || value.version.len() > 256 {
                    return Err(InvalidMetrics::TooLarge);
                }
                attributes(&mut value.attributes)?;
                labels(&mut scope_labels, &value.attributes, "scope_")?;
                scope_labels.push(label("otel_scope_name", &value.name));
                scope_labels.push(label("otel_scope_version", &value.version));
                let mut identity = value.clone();
                identity.dropped_attributes_count = 0;
                identity.encode_to_vec()
            } else {
                vec![]
            };
            for metric in &mut scope.metrics {
                metrics_seen += 1;
                if metrics_seen > limits.max_batch_series
                    || metric.name.len() > 256
                    || metric.description.len() > 1024
                    || metric.unit.len() > 64
                {
                    return Err(InvalidMetrics::TooLarge);
                }
                attributes(&mut metric.metadata)?;
                let metric_name = name(&metric.name, true)?;
                let points = points::project(&mut metric.data)?;
                let kind = points.kind;
                let entry = MetricMetadata {
                    r#type: points.metadata_type,
                    metric_family_name: metric_name.clone(),
                    help: metric.description.clone(),
                    unit: metric.unit.clone(),
                };
                if let Some(previous) = metadata.get(&metric_name) {
                    if previous != &entry {
                        return Err(InvalidMetrics::Invalid);
                    }
                } else {
                    encoded_bytes += entry.encoded_len() + 10;
                    metadata.insert(metric_name.clone(), entry);
                }
                if encoded_bytes > limits.max_batch_bytes {
                    return Err(InvalidMetrics::TooLarge);
                }
                for point in points.values {
                    points_seen += 1;
                    if points_seen > limits.max_batch_points {
                        return Err(InvalidMetrics::TooLarge);
                    }
                    let mut point_labels = scope_labels.clone();
                    labels(&mut point_labels, point.attributes, "")?;
                    let projected_name = format!("{metric_name}{}", point.suffix);
                    if projected_name.len() > 256 {
                        return Err(InvalidMetrics::TooLarge);
                    }
                    point_labels.push(label("__name__", projected_name));
                    if let Some(bound) = point.bound {
                        let value = if bound == f64::INFINITY {
                            "+Inf".into()
                        } else {
                            bound.to_string()
                        };
                        point_labels.push(label("le", value));
                    }
                    point_labels.push(label("otel_kind", kind));
                    point_labels.push(label("otel_unit", &metric.unit));
                    let context = Context {
                        resource: resource_identity.clone(),
                        scope: scope_identity.clone(),
                        resource_schema: resource.schema_url.clone(),
                        scope_schema: scope.schema_url.clone(),
                        name: metric.name.clone(),
                        unit: metric.unit.clone(),
                        kind: kind.into(),
                        point_attributes:
                            opentelemetry_proto::tonic::metrics::v1::NumberDataPoint {
                                attributes: point.attributes.to_vec(),
                                ..Default::default()
                            }
                            .encode_to_vec(),
                        metric_metadata: opentelemetry_proto::tonic::metrics::v1::Metric {
                            metadata: metric.metadata.clone(),
                            ..Default::default()
                        }
                        .encode_to_vec(),
                    }
                    .encode_to_vec();
                    if context.len() > 16_384 {
                        return Err(InvalidMetrics::TooLarge);
                    }
                    // Canonical context keeps type and original-key identity after display-name mapping.
                    for (index, chunk) in context.chunks(2_048).enumerate() {
                        point_labels.push(label(format!("otel_identity_{index}"), hex(chunk)));
                    }
                    point_labels.sort_unstable_by(|a, b| a.name.cmp(&b.name));
                    if point_labels.len() > 128
                        || point_labels
                            .windows(2)
                            .any(|pair| pair[0].name == pair[1].name)
                    {
                        return Err(InvalidMetrics::Invalid);
                    }
                    let value = if point.flags & 1 != 0 {
                        Value::FloatBits(STALE_NAN_BITS)
                    } else {
                        point.value
                    };
                    let stored = Point::new(Timestamp::nanoseconds(point.time_unix_nano), value);
                    encoded_bytes += stored.encoded_len() + 10;
                    if !catalog.contains_key(&point_labels) {
                        encoded_bytes += point_labels
                            .iter()
                            .map(|label| label.encoded_len() + 10)
                            .sum::<usize>()
                            + 32;
                    }
                    if encoded_bytes > limits.max_batch_bytes {
                        return Err(InvalidMetrics::TooLarge);
                    }
                    catalog.entry(point_labels).or_default().push(stored);
                    if catalog.len() > limits.max_batch_series {
                        return Err(InvalidMetrics::TooLarge);
                    }
                }
            }
        }
    }
    batch.series = catalog
        .into_iter()
        .map(|(labels, points)| Series { labels, points })
        .collect();
    batch.metadata = metadata.into_values().collect();
    if batch.encoded_len() > limits.max_batch_bytes {
        return Err(InvalidMetrics::TooLarge);
    }
    Ok(batch)
}

/// What in a request an OTLP projection cannot take, for the log: the first
/// metric whose kind, temporality, exemplars or attribute types are not
/// supported, or the resource's entity references.
pub(crate) fn unsupported_part(request: &ExportMetricsServiceRequest) -> String {
    use opentelemetry_proto::tonic::{common::v1::any_value, metrics::v1::metric};
    let scalar = |attributes: &[opentelemetry_proto::tonic::common::v1::KeyValue]| {
        attributes.iter().find_map(
            |kv| match kv.value.as_ref().and_then(|v| v.value.as_ref()) {
                // `artemis_protocol::otlp_metrics` refuses longer values as
                // unsupported (a 300-byte span name, 2026-12-02).
                Some(any_value::Value::StringValue(text)) if text.len() > 256 => {
                    Some(format!("{} ({} bytes, over 256)", kv.key, text.len()))
                }
                Some(any_value::Value::BytesValue(bytes)) if bytes.len() > 256 => {
                    Some(format!("{} ({} bytes, over 256)", kv.key, bytes.len()))
                }
                Some(
                    any_value::Value::StringValue(_)
                    | any_value::Value::BytesValue(_)
                    | any_value::Value::BoolValue(_)
                    | any_value::Value::IntValue(_)
                    | any_value::Value::DoubleValue(_),
                )
                | None => None,
                Some(_) => Some(kv.key.clone()),
            },
        )
    };
    for resource in &request.resource_metrics {
        if let Some(value) = &resource.resource {
            if !value.entity_refs.is_empty() {
                return "resource entity_refs".into();
            }
            if let Some(key) = scalar(&value.attributes) {
                return format!("resource attribute {key} is not a scalar");
            }
        }
        for scope in &resource.scope_metrics {
            if let Some(key) = scope.scope.as_ref().and_then(|s| scalar(&s.attributes)) {
                return format!("scope attribute {key}");
            }
            for metric in &scope.metrics {
                let name = &metric.name;
                let found = match &metric.data {
                    None => Some("no data".to_owned()),
                    Some(metric::Data::Gauge(g)) => g.data_points.iter().find_map(|p| {
                        (!p.exemplars.is_empty())
                            .then(|| "gauge exemplars".to_owned())
                            .or_else(|| scalar(&p.attributes).map(|k| format!("attribute {k}")))
                    }),
                    Some(metric::Data::Sum(s)) if s.aggregation_temporality != 2 => {
                        Some(format!("sum temporality {}", s.aggregation_temporality))
                    }
                    Some(metric::Data::Sum(s)) => s.data_points.iter().find_map(|p| {
                        (!p.exemplars.is_empty())
                            .then(|| "sum exemplars".to_owned())
                            .or_else(|| scalar(&p.attributes).map(|k| format!("attribute {k}")))
                    }),
                    Some(metric::Data::Histogram(h)) if h.aggregation_temporality != 2 => Some(
                        format!("histogram temporality {}", h.aggregation_temporality),
                    ),
                    Some(metric::Data::Histogram(h)) => h.data_points.iter().find_map(|p| {
                        (!p.exemplars.is_empty())
                            .then(|| "histogram exemplars".to_owned())
                            .or_else(|| scalar(&p.attributes).map(|k| format!("attribute {k}")))
                    }),
                    Some(metric::Data::ExponentialHistogram(_)) => {
                        Some("exponential histogram".into())
                    }
                    Some(metric::Data::Summary(_)) => Some("summary".into()),
                };
                if let Some(found) = found {
                    return format!("{name}: {found}");
                }
            }
        }
    }
    "nothing found".into()
}
