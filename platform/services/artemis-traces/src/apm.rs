//! Metrics from spans, as the hub's APM collector makes them (Alloy's
//! `otelcol.connector.spanmetrics`): per service, span name, kind, status and
//! configured dimensions, a cumulative call counter and, optionally, a
//! duration histogram. They go to the metrics backend as OTLP every flush;
//! artemis-metrics' Alloy projection names and labels them as the hub stores
//! them (`traces_span_metrics_calls_total`, `…_duration_seconds_bucket`).

use std::collections::BTreeMap;

use opentelemetry_proto::tonic::{
    collector::{metrics::v1::ExportMetricsServiceRequest, trace::v1::ExportTraceServiceRequest},
    common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value::Value},
    metrics::v1::{
        self as metrics_v1, AggregationTemporality, HistogramDataPoint, Metric, NumberDataPoint,
        ResourceMetrics, ScopeMetrics, metric, number_data_point,
    },
    resource::v1::Resource,
    trace::v1::{Span, span::SpanKind, status::StatusCode},
};
use serde::Deserialize;

/// The scope Alloy's connector names its metrics with.
pub const SCOPE: &str = "spanmetricsconnector";
const MAX_GENERATORS: usize = 8;
const MAX_DIMENSIONS: usize = 32;
const MAX_BUCKETS: usize = 64;
const MAX_SERIES: usize = 100_000;
const MAX_VALUE_BYTES: usize = 2048;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApmConfig {
    /// The trace tenant whose spans make metrics. Unset: no metrics.
    pub tenant: Option<String>,
    /// OTLP/HTTP metrics endpoint, signal path included
    /// (artemis-metrics: `http://127.0.0.1:9009/v1/metrics`).
    pub metrics_endpoint: Option<url::Url>,
    /// Environment variable holding the metrics backend's bearer token.
    pub token_env: Option<String>,
    pub flush_interval_secs: u64,
    pub request_timeout_ms: u64,
    /// Series one export request may become in Prometheus terms (a
    /// histogram point is its buckets, `_sum` and `_count`): artemis-metrics
    /// takes at most 100 000 series a batch, and one flush of the hub's span
    /// metrics is about 250 000 (2026-12-02).
    pub max_series_per_request: usize,
    pub span_metrics: Vec<SpanMetricsConfig>,
    /// Service graph metrics (Alloy's servicegraph connector).
    pub service_graph: Option<crate::servicegraph::ServiceGraphConfig>,
    /// A label on every exported point naming this generator, with its
    /// value from `instance_env`. Sharded ingesters each count their own
    /// traces; without it their cumulative series of one label set would
    /// overwrite each other (Tempo's `__metrics_gen_instance`).
    pub instance_label: Option<String>,
    pub instance_env: Option<String>,
}

impl Default for ApmConfig {
    fn default() -> Self {
        Self {
            tenant: None,
            metrics_endpoint: None,
            token_env: None,
            flush_interval_secs: 5,
            request_timeout_ms: 10_000,
            max_series_per_request: 20_000,
            span_metrics: vec![],
            service_graph: None,
            instance_label: None,
            instance_env: None,
        }
    }
}

/// One generator, as one `otelcol.connector.spanmetrics` block.
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpanMetricsConfig {
    /// Metric name prefix: `<namespace>.calls`, `<namespace>.duration`.
    pub namespace: String,
    /// Span attributes, then resource attributes, added when present.
    pub dimensions: Vec<String>,
    /// Upper bounds in seconds; empty disables the duration histogram.
    pub histogram_buckets_secs: Vec<f64>,
    /// Series per generator; past it, new combinations count in one series
    /// labelled `otel.metric.overflow="true"`.
    pub cardinality_limit: usize,
    /// A series not updated for this long is no longer exported.
    pub expiration_secs: u64,
    /// Only spans with an error status (`otelcol.processor.filter` before it).
    pub errors_only: bool,
    /// Copies the status message, cut to `error_message_max_bytes`, into
    /// this span attribute before the dimensions are read.
    pub error_message_attribute: Option<String>,
    pub error_message_max_bytes: usize,
}

impl Default for SpanMetricsConfig {
    fn default() -> Self {
        Self {
            namespace: "traces.span.metrics".into(),
            dimensions: vec![],
            // Alloy's default explicit buckets.
            histogram_buckets_secs: vec![
                0.002, 0.004, 0.006, 0.008, 0.01, 0.05, 0.1, 0.2, 0.4, 0.8, 1.0, 1.4, 2.0, 5.0,
                10.0, 15.0,
            ],
            cardinality_limit: 1_000,
            expiration_secs: u64::MAX / 1_000_000_000,
            errors_only: false,
            error_message_attribute: None,
            error_message_max_bytes: 200,
        }
    }
}

impl ApmConfig {
    pub fn enabled(&self) -> bool {
        self.tenant.is_some()
    }
    pub fn validate(&self, tenants: &[String]) -> Result<(), &'static str> {
        let Some(tenant) = &self.tenant else {
            return if self.span_metrics.is_empty()
                && self.service_graph.is_none()
                && self.metrics_endpoint.is_none()
            {
                Ok(())
            } else {
                Err("apm settings need apm.tenant")
            };
        };
        if !tenants.contains(tenant) {
            return Err("apm.tenant must be a configured tenant");
        }
        let Some(endpoint) = &self.metrics_endpoint else {
            return Err("apm.metrics_endpoint is required");
        };
        if !matches!(endpoint.scheme(), "http" | "https") || endpoint.host().is_none() {
            return Err("apm.metrics_endpoint must be an http(s) URL");
        }
        if !(1..=300).contains(&self.flush_interval_secs)
            || !(100..=60_000).contains(&self.request_timeout_ms)
            || !(100..=100_000).contains(&self.max_series_per_request)
            || (self.span_metrics.is_empty() && self.service_graph.is_none())
            || self.span_metrics.len() > MAX_GENERATORS
            || self.token_env.as_ref().is_some_and(|name| name.is_empty())
        {
            return Err("apm needs 1..300 s flushes, a 100..60000 ms timeout and 1..8 generators");
        }
        if let Some(graph) = &self.service_graph {
            graph.validate()?;
        }
        let mut namespaces = std::collections::BTreeSet::new();
        for generator in &self.span_metrics {
            let buckets = &generator.histogram_buckets_secs;
            if generator.namespace.is_empty()
                || !namespaces.insert(generator.namespace.as_str())
                || generator.dimensions.len() > MAX_DIMENSIONS
                || generator.dimensions.iter().any(String::is_empty)
                || buckets.len() > MAX_BUCKETS
                || buckets.iter().any(|b| !b.is_finite() || *b <= 0.0)
                || buckets.windows(2).any(|w| w[0] >= w[1])
                || !(1..=MAX_SERIES).contains(&generator.cardinality_limit)
                || generator.expiration_secs == 0
                || generator
                    .error_message_attribute
                    .as_ref()
                    .is_some_and(|name| name.is_empty())
                || generator.error_message_max_bytes > MAX_VALUE_BYTES
            {
                return Err("invalid apm.span_metrics generator");
            }
        }
        Ok(())
    }
}

/// A series' identity: its attributes in output order.
type Key = Vec<(String, String)>;

struct Series {
    start_ns: u64,
    last_ns: u64,
    calls: u64,
    sum_secs: f64,
    buckets: Vec<u64>,
}

struct Generator {
    config: SpanMetricsConfig,
    series: BTreeMap<Key, Series>,
}

/// All generators' running state for the configured tenant.
pub struct SpanMetrics {
    generators: Vec<Generator>,
    service_graph: Option<crate::servicegraph::ServiceGraph>,
}

/// pdata's `AsString`: how Alloy turns an attribute into a label value.
pub(crate) fn as_string(value: &AnyValue) -> String {
    match &value.value {
        Some(Value::StringValue(s)) => s.clone(),
        Some(Value::BoolValue(b)) => b.to_string(),
        Some(Value::IntValue(i)) => i.to_string(),
        Some(Value::DoubleValue(d)) => go_float(*d),
        Some(Value::BytesValue(b)) => {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode(b)
        }
        Some(Value::ArrayValue(_) | Value::KvlistValue(_)) => {
            serde_json::to_string(&json(value)).unwrap_or_default()
        }
        Some(Value::StringValueStrindex(_)) | None => String::new(),
    }
}

fn json(value: &AnyValue) -> serde_json::Value {
    match &value.value {
        Some(Value::StringValue(s)) => s.clone().into(),
        Some(Value::BoolValue(b)) => (*b).into(),
        Some(Value::IntValue(i)) => (*i).into(),
        Some(Value::DoubleValue(d)) => serde_json::Number::from_f64(*d)
            .map(serde_json::Value::Number)
            .unwrap_or_else(|| go_float(*d).into()),
        Some(Value::ArrayValue(a)) => a.values.iter().map(json).collect(),
        Some(Value::KvlistValue(l)) => l
            .values
            .iter()
            .filter_map(|kv| kv.value.as_ref().map(|v| (kv.key.clone(), json(v))))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        _ => serde_json::Value::Null,
    }
}

/// Go's `strconv.FormatFloat(v, 'f', -1, 64)`.
fn go_float(v: f64) -> String {
    if v.is_nan() {
        "NaN".into()
    } else if v.is_infinite() {
        if v > 0.0 { "+Inf" } else { "-Inf" }.into()
    } else {
        // Rust's Display is the shortest round-trip decimal without exponent.
        format!("{v}")
    }
}

pub(crate) fn attribute<'a>(attributes: &'a [KeyValue], key: &str) -> Option<&'a AnyValue> {
    attributes
        .iter()
        .find(|kv| kv.key == key)
        .and_then(|kv| kv.value.as_ref())
}

fn kind_name(kind: i32) -> &'static str {
    SpanKind::try_from(kind)
        .unwrap_or(SpanKind::Unspecified)
        .as_str_name()
}

fn status_name(span: &Span) -> &'static str {
    StatusCode::try_from(span.status.as_ref().map_or(0, |s| s.code))
        .unwrap_or(StatusCode::Unset)
        .as_str_name()
}

/// Longest label value the metrics store takes over OTLP
/// (`artemis_protocol::otlp_metrics`): one longer value refuses the whole
/// request, every series in it. A browser span named after a URL with its
/// query string did that to a part of the span metrics every flush
/// (2026-12-02 13:02).
pub(crate) const MAX_LABEL_VALUE_BYTES: usize = 256;

/// Cuts every value of `key` to [`MAX_LABEL_VALUE_BYTES`], on a character
/// boundary. Values cut alike count into one series.
pub(crate) fn bound_values(key: &mut [(String, String)]) {
    for (_, value) in key.iter_mut() {
        if value.len() > MAX_LABEL_VALUE_BYTES {
            let end = cut(value, MAX_LABEL_VALUE_BYTES).len();
            value.truncate(end);
        }
    }
}

fn cut(message: &str, max_bytes: usize) -> &str {
    if message.len() <= max_bytes {
        return message;
    }
    let mut end = max_bytes;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    &message[..end]
}

impl Generator {
    fn key(&self, resource: &[KeyValue], span: &Span) -> Key {
        let mut key = Vec::with_capacity(4 + self.config.dimensions.len());
        if let Some(service) = attribute(resource, "service.name") {
            key.push(("service.name".to_string(), as_string(service)));
        }
        key.push(("span.name".to_string(), span.name.clone()));
        key.push(("span.kind".to_string(), kind_name(span.kind).to_string()));
        key.push(("status.code".to_string(), status_name(span).to_string()));
        let message = self.config.error_message_attribute.as_ref().map(|name| {
            let text = span.status.as_ref().map_or("", |s| s.message.as_str());
            (name, cut(text, self.config.error_message_max_bytes))
        });
        for dimension in &self.config.dimensions {
            let value = match &message {
                Some((name, text)) if *name == dimension => Some((*text).to_string()),
                _ => attribute(&span.attributes, dimension)
                    .or_else(|| attribute(resource, dimension))
                    .map(as_string),
            };
            if let Some(value) = value {
                key.push((dimension.clone(), value));
            }
        }
        bound_values(&mut key);
        key
    }

    fn observe(&mut self, resource: &[KeyValue], span: &Span, now_ns: u64) {
        if self.config.errors_only && status_name(span) != "STATUS_CODE_ERROR" {
            return;
        }
        let mut key = self.key(resource, span);
        if !self.series.contains_key(&key) && self.series.len() >= self.config.cardinality_limit {
            key = vec![("otel.metric.overflow".into(), "true".into())];
        }
        let buckets = self.config.histogram_buckets_secs.len();
        let series = self.series.entry(key).or_insert_with(|| Series {
            start_ns: now_ns,
            last_ns: now_ns,
            calls: 0,
            sum_secs: 0.0,
            buckets: vec![0; buckets + 1],
        });
        let seconds = span
            .end_time_unix_nano
            .saturating_sub(span.start_time_unix_nano) as f64
            / 1e9;
        series.calls += 1;
        series.last_ns = now_ns;
        series.sum_secs += seconds;
        let index = self
            .config
            .histogram_buckets_secs
            .iter()
            .position(|bound| seconds <= *bound)
            .unwrap_or(buckets);
        series.buckets[index] += 1;
    }

    fn metrics(&mut self, now_ns: u64) -> Vec<Metric> {
        let ttl = self.config.expiration_secs.saturating_mul(1_000_000_000);
        self.series
            .retain(|_, series| now_ns.saturating_sub(series.last_ns) <= ttl);
        if self.series.is_empty() {
            return vec![];
        }
        let attributes = |key: &Key| -> Vec<KeyValue> {
            key.iter()
                .map(|(k, v)| KeyValue {
                    key: k.clone(),
                    value: Some(AnyValue {
                        value: Some(Value::StringValue(v.clone())),
                    }),
                    ..Default::default()
                })
                .collect()
        };
        let calls = Metric {
            name: format!("{}.calls", self.config.namespace),
            data: Some(metric::Data::Sum(
                opentelemetry_proto::tonic::metrics::v1::Sum {
                    data_points: self
                        .series
                        .iter()
                        .map(|(key, s)| NumberDataPoint {
                            attributes: attributes(key),
                            start_time_unix_nano: s.start_ns,
                            time_unix_nano: now_ns,
                            value: Some(number_data_point::Value::AsInt(
                                i64::try_from(s.calls).unwrap_or(i64::MAX),
                            )),
                            ..Default::default()
                        })
                        .collect(),
                    aggregation_temporality: AggregationTemporality::Cumulative as i32,
                    is_monotonic: true,
                },
            )),
            ..Default::default()
        };
        let mut out = vec![calls];
        if !self.config.histogram_buckets_secs.is_empty() {
            out.push(Metric {
                name: format!("{}.duration", self.config.namespace),
                unit: "s".into(),
                data: Some(metric::Data::Histogram(
                    opentelemetry_proto::tonic::metrics::v1::Histogram {
                        data_points: self
                            .series
                            .iter()
                            .map(|(key, s)| HistogramDataPoint {
                                attributes: attributes(key),
                                start_time_unix_nano: s.start_ns,
                                time_unix_nano: now_ns,
                                count: s.calls,
                                sum: Some(s.sum_secs),
                                bucket_counts: s.buckets.clone(),
                                explicit_bounds: self.config.histogram_buckets_secs.clone(),
                                ..Default::default()
                            })
                            .collect(),
                        aggregation_temporality: AggregationTemporality::Cumulative as i32,
                    },
                )),
                ..Default::default()
            });
        }
        out
    }
}

impl SpanMetrics {
    pub fn new(configs: &[SpanMetricsConfig]) -> Self {
        Self {
            generators: configs
                .iter()
                .map(|config| Generator {
                    config: config.clone(),
                    series: BTreeMap::new(),
                })
                .collect(),
            service_graph: None,
        }
    }

    pub fn with_service_graph(
        mut self,
        config: Option<&crate::servicegraph::ServiceGraphConfig>,
    ) -> Self {
        self.service_graph = config.cloned().map(crate::servicegraph::ServiceGraph::new);
        self
    }

    /// Counts every span of an accepted request.
    pub fn observe(&mut self, request: &ExportTraceServiceRequest, now_ns: u64) {
        for resource_spans in &request.resource_spans {
            let resource = resource_spans
                .resource
                .as_ref()
                .map_or(&[][..], |r| r.attributes.as_slice());
            for scope in &resource_spans.scope_spans {
                for span in &scope.spans {
                    for generator in &mut self.generators {
                        generator.observe(resource, span, now_ns);
                    }
                }
            }
        }
        if let Some(graph) = &mut self.service_graph {
            graph.observe(request, now_ns);
        }
    }

    /// The current values of every live series, or None when there are none.
    /// The resource is empty, as the hub's pipeline leaves it
    /// (`keep_keys(attributes, [])`).
    pub fn export(&mut self, now_ns: u64) -> Option<ExportMetricsServiceRequest> {
        let scope = |name: &str, metrics: Vec<Metric>| ScopeMetrics {
            scope: Some(InstrumentationScope {
                name: name.into(),
                ..Default::default()
            }),
            metrics,
            ..Default::default()
        };
        let mut scopes = vec![];
        let metrics: Vec<Metric> = self
            .generators
            .iter_mut()
            .flat_map(|g| g.metrics(now_ns))
            .collect();
        if !metrics.is_empty() {
            scopes.push(scope(SCOPE, metrics));
        }
        if let Some(graph) = &mut self.service_graph {
            let metrics = graph.metrics(now_ns);
            if !metrics.is_empty() {
                scopes.push(scope(crate::servicegraph::SCOPE, metrics));
            }
        }
        (!scopes.is_empty()).then(|| ExportMetricsServiceRequest {
            resource_metrics: vec![ResourceMetrics {
                resource: Some(Resource::default()),
                scope_metrics: scopes,
                ..Default::default()
            }],
        })
    }

    /// `request` in parts of at most `max_series` series each, in order;
    /// a single point larger than that still goes, alone.
    pub fn split(
        request: ExportMetricsServiceRequest,
        max_series: usize,
    ) -> Vec<ExportMetricsServiceRequest> {
        let mut parts: Vec<ExportMetricsServiceRequest> = vec![];
        let mut weight = 0usize;
        for resource in request.resource_metrics {
            for scope in resource.scope_metrics {
                for metric in scope.metrics {
                    let points: Vec<(usize, metric::Data)> = match metric.data.clone() {
                        Some(metric::Data::Sum(sum)) => sum
                            .data_points
                            .into_iter()
                            .map(|p| {
                                let mut one = sum_shell(&metric);
                                if let Some(metric::Data::Sum(s)) = &mut one {
                                    s.data_points.push(p);
                                }
                                (1, one.expect("sum"))
                            })
                            .collect(),
                        Some(metric::Data::Gauge(gauge)) => gauge
                            .data_points
                            .into_iter()
                            .map(|p| {
                                (
                                    1,
                                    metric::Data::Gauge(metrics_v1::Gauge {
                                        data_points: vec![p],
                                    }),
                                )
                            })
                            .collect(),
                        Some(metric::Data::Histogram(histogram)) => histogram
                            .data_points
                            .into_iter()
                            .map(|p| {
                                let w = p.bucket_counts.len().max(1) + 2;
                                (
                                    w,
                                    metric::Data::Histogram(metrics_v1::Histogram {
                                        data_points: vec![p],
                                        aggregation_temporality: histogram.aggregation_temporality,
                                    }),
                                )
                            })
                            .collect(),
                        other => {
                            vec![(1, other.unwrap_or(metric::Data::Gauge(Default::default())))]
                        }
                    };
                    for (w, data) in points {
                        if parts.is_empty() || (weight + w > max_series && weight > 0) {
                            parts.push(ExportMetricsServiceRequest {
                                resource_metrics: vec![ResourceMetrics {
                                    resource: resource.resource.clone(),
                                    ..Default::default()
                                }],
                            });
                            weight = 0;
                        }
                        weight += w;
                        let target = &mut parts.last_mut().expect("part").resource_metrics[0];
                        let same_scope = target
                            .scope_metrics
                            .last()
                            .is_some_and(|s| s.scope == scope.scope);
                        if !same_scope {
                            target.scope_metrics.push(ScopeMetrics {
                                scope: scope.scope.clone(),
                                schema_url: scope.schema_url.clone(),
                                ..Default::default()
                            });
                        }
                        let metrics = &mut target.scope_metrics.last_mut().expect("scope").metrics;
                        match metrics.last_mut() {
                            Some(last)
                                if last.name == metric.name && same_kind(&last.data, &data) =>
                            {
                                append(&mut last.data, data)
                            }
                            _ => metrics.push(Metric {
                                data: Some(data),
                                ..metric_shell(&metric)
                            }),
                        }
                    }
                }
            }
        }
        parts
    }

    pub fn series(&self) -> usize {
        self.generators
            .iter()
            .map(|g| g.series.len())
            .sum::<usize>()
            + self.service_graph.as_ref().map_or(0, |g| g.series())
    }
}

fn metric_shell(metric: &Metric) -> Metric {
    Metric {
        name: metric.name.clone(),
        description: metric.description.clone(),
        unit: metric.unit.clone(),
        metadata: metric.metadata.clone(),
        data: None,
    }
}

fn sum_shell(metric: &Metric) -> Option<metric::Data> {
    match &metric.data {
        Some(metric::Data::Sum(sum)) => Some(metric::Data::Sum(metrics_v1::Sum {
            data_points: vec![],
            aggregation_temporality: sum.aggregation_temporality,
            is_monotonic: sum.is_monotonic,
        })),
        _ => None,
    }
}

fn same_kind(a: &Option<metric::Data>, b: &metric::Data) -> bool {
    matches!(
        (a, b),
        (Some(metric::Data::Sum(_)), metric::Data::Sum(_))
            | (Some(metric::Data::Gauge(_)), metric::Data::Gauge(_))
            | (Some(metric::Data::Histogram(_)), metric::Data::Histogram(_))
    )
}

fn append(into: &mut Option<metric::Data>, data: metric::Data) {
    match (into, data) {
        (Some(metric::Data::Sum(a)), metric::Data::Sum(b)) => a.data_points.extend(b.data_points),
        (Some(metric::Data::Gauge(a)), metric::Data::Gauge(b)) => {
            a.data_points.extend(b.data_points)
        }
        (Some(metric::Data::Histogram(a)), metric::Data::Histogram(b)) => {
            a.data_points.extend(b.data_points)
        }
        _ => {}
    }
}

/// Adds `key=value` to every data point of `request`.
pub(crate) fn label_points(request: &mut ExportMetricsServiceRequest, key: &str, value: &str) {
    let label = KeyValue {
        key: key.to_owned(),
        value: Some(AnyValue {
            value: Some(Value::StringValue(value.to_owned())),
        }),
        ..Default::default()
    };
    for resource in &mut request.resource_metrics {
        for scope in &mut resource.scope_metrics {
            for metric in &mut scope.metrics {
                match &mut metric.data {
                    Some(metric::Data::Sum(sum)) => {
                        for point in &mut sum.data_points {
                            point.attributes.push(label.clone());
                        }
                    }
                    Some(metric::Data::Gauge(gauge)) => {
                        for point in &mut gauge.data_points {
                            point.attributes.push(label.clone());
                        }
                    }
                    Some(metric::Data::Histogram(histogram)) => {
                        for point in &mut histogram.data_points {
                            point.attributes.push(label.clone());
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry_proto::tonic::trace::v1::{ResourceSpans, ScopeSpans, Status};

    fn kv(key: &str, value: Value) -> KeyValue {
        KeyValue {
            key: key.into(),
            value: Some(AnyValue { value: Some(value) }),
            ..Default::default()
        }
    }

    fn request(spans: Vec<Span>) -> ExportTraceServiceRequest {
        ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(Resource {
                    attributes: vec![
                        kv("service.name", Value::StringValue("orders".into())),
                        kv("k8s.namespace.name", Value::StringValue("shop".into())),
                    ],
                    ..Default::default()
                }),
                scope_spans: vec![ScopeSpans {
                    spans,
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }
    }

    fn span(name: &str, millis: u64, status: Option<(i32, &str)>, attrs: Vec<KeyValue>) -> Span {
        Span {
            name: name.into(),
            kind: SpanKind::Server as i32,
            start_time_unix_nano: 1_000,
            end_time_unix_nano: 1_000 + millis * 1_000_000,
            status: status.map(|(code, message)| Status {
                code,
                message: message.into(),
            }),
            attributes: attrs,
            ..Default::default()
        }
    }

    fn labels(point: &[KeyValue]) -> Vec<(String, String)> {
        point
            .iter()
            .map(|kv| (kv.key.clone(), as_string(kv.value.as_ref().unwrap())))
            .collect()
    }

    #[test]
    fn a_large_export_splits_into_bounded_parts_without_losing_points() {
        let mut metrics = SpanMetrics::new(&[SpanMetricsConfig {
            histogram_buckets_secs: vec![0.005, 0.01, 1.0],
            cardinality_limit: 10_000,
            ..Default::default()
        }]);
        let spans = (0..500)
            .map(|i| span(&format!("GET /{i}"), 5, None, vec![]))
            .collect();
        metrics.observe(&request(spans), 10);
        let whole = metrics.export(20).unwrap();
        let count = |r: &ExportMetricsServiceRequest| -> (usize, usize) {
            let (mut points, mut weight) = (0, 0);
            for m in r
                .resource_metrics
                .iter()
                .flat_map(|r| &r.scope_metrics)
                .flat_map(|s| &s.metrics)
            {
                match &m.data {
                    Some(metric::Data::Sum(s)) => {
                        points += s.data_points.len();
                        weight += s.data_points.len();
                    }
                    Some(metric::Data::Histogram(h)) => {
                        points += h.data_points.len();
                        weight += h
                            .data_points
                            .iter()
                            .map(|p| p.bucket_counts.len() + 2)
                            .sum::<usize>();
                    }
                    _ => {}
                }
            }
            (points, weight)
        };
        let (points, _) = count(&whole);
        assert_eq!(points, 1_000);
        let parts = SpanMetrics::split(whole, 300);
        assert!(parts.len() > 5);
        assert_eq!(parts.iter().map(|p| count(p).0).sum::<usize>(), 1_000);
        assert!(parts.iter().all(|p| count(p).1 <= 300));
        let names: Vec<&str> = parts[0].resource_metrics[0].scope_metrics[0]
            .metrics
            .iter()
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(names, ["traces.span.metrics.calls"]);
    }

    #[test]
    fn long_label_values_are_cut_so_the_store_takes_the_request() {
        let mut metrics = SpanMetrics::new(&[SpanMetricsConfig {
            dimensions: vec!["http.url".into()],
            histogram_buckets_secs: vec![0.01],
            ..Default::default()
        }]);
        // Two names alike in their first 256 bytes count as one series.
        let long = format!("GET /callback?code={}é", "x".repeat(300));
        let longer = format!("{long}-and-more");
        let url = kv("http.url", Value::StringValue("u".repeat(5_000)));
        metrics.observe(
            &request(vec![
                span(&long, 5, None, vec![url.clone()]),
                span(&longer, 5, None, vec![url]),
            ]),
            10,
        );
        let export = metrics.export(20).unwrap();
        let mut calls = 0;
        for metric in export
            .resource_metrics
            .iter()
            .flat_map(|r| &r.scope_metrics)
            .flat_map(|s| &s.metrics)
        {
            let points: Vec<&[KeyValue]> = match &metric.data {
                Some(metric::Data::Sum(sum)) => {
                    calls += sum.data_points.len();
                    sum.data_points
                        .iter()
                        .map(|p| p.attributes.as_slice())
                        .collect()
                }
                Some(metric::Data::Histogram(h)) => h
                    .data_points
                    .iter()
                    .map(|p| p.attributes.as_slice())
                    .collect(),
                _ => vec![],
            };
            for (key, value) in points.into_iter().flat_map(labels) {
                assert!(
                    value.len() <= MAX_LABEL_VALUE_BYTES,
                    "{key} is {} bytes",
                    value.len()
                );
            }
        }
        assert_eq!(calls, 1, "both spans count into one series");
    }

    #[test]
    fn counts_and_buckets_follow_the_connector() {
        let mut metrics = SpanMetrics::new(&[SpanMetricsConfig {
            dimensions: vec!["k8s.namespace.name".into(), "http.status_code".into()],
            histogram_buckets_secs: vec![0.005, 0.01, 1.0],
            ..Default::default()
        }]);
        let status = kv("http.status_code", Value::IntValue(500));
        metrics.observe(
            &request(vec![
                span("GET /", 5, None, vec![]),
                span("GET /", 7, None, vec![]),
                span("GET /", 2_000, Some((2, "boom")), vec![status]),
            ]),
            10,
        );
        let out = metrics.export(20).unwrap();
        let scope = &out.resource_metrics[0].scope_metrics[0];
        assert_eq!(scope.scope.as_ref().unwrap().name, SCOPE);
        let Some(metric::Data::Sum(sum)) = &scope.metrics[0].data else {
            panic!()
        };
        assert_eq!(scope.metrics[0].name, "traces.span.metrics.calls");
        assert!(sum.is_monotonic);
        assert_eq!(sum.data_points.len(), 2);
        let ok = &sum.data_points[1];
        assert_eq!(
            labels(&ok.attributes),
            [
                ("service.name", "orders"),
                ("span.name", "GET /"),
                ("span.kind", "SPAN_KIND_SERVER"),
                ("status.code", "STATUS_CODE_UNSET"),
                ("k8s.namespace.name", "shop"),
            ]
            .map(|(k, v)| (k.to_string(), v.to_string()))
        );
        let Some(metric::Data::Histogram(histogram)) = &scope.metrics[1].data else {
            panic!()
        };
        assert_eq!(scope.metrics[1].unit, "s");
        let ok = &histogram.data_points[1];
        // 5 ms lands in the 5 ms bucket (upper bound inclusive), 7 ms in 10 ms.
        assert_eq!(ok.bucket_counts, [1, 1, 0, 0]);
        assert_eq!(ok.count, 2);
        let error = &histogram.data_points[0];
        assert_eq!(error.bucket_counts, [0, 0, 0, 1]);
        assert!(labels(&error.attributes).contains(&("http.status_code".into(), "500".into())));
    }

    #[test]
    fn errors_generator_keeps_errors_and_cuts_the_message() {
        let mut metrics = SpanMetrics::new(&[SpanMetricsConfig {
            namespace: "traces.errors".into(),
            dimensions: vec!["artemis.error.message".into()],
            histogram_buckets_secs: vec![],
            errors_only: true,
            error_message_attribute: Some("artemis.error.message".into()),
            error_message_max_bytes: 5,
            ..Default::default()
        }]);
        metrics.observe(
            &request(vec![
                span("a", 1, None, vec![]),
                span("a", 1, Some((2, "timeout!")), vec![]),
            ]),
            1,
        );
        let out = metrics.export(2).unwrap();
        let metrics = &out.resource_metrics[0].scope_metrics[0].metrics;
        assert_eq!(metrics.len(), 1, "no histogram");
        let Some(metric::Data::Sum(sum)) = &metrics[0].data else {
            panic!()
        };
        assert_eq!(sum.data_points.len(), 1);
        assert!(
            labels(&sum.data_points[0].attributes)
                .contains(&("artemis.error.message".into(), "timeo".into()))
        );
    }

    #[test]
    fn expiry_and_overflow() {
        let mut metrics = SpanMetrics::new(&[SpanMetricsConfig {
            cardinality_limit: 1,
            expiration_secs: 10,
            ..Default::default()
        }]);
        metrics.observe(
            &request(vec![span("a", 1, None, vec![]), span("b", 1, None, vec![])]),
            0,
        );
        assert_eq!(metrics.series(), 2);
        let out = metrics.export(1).unwrap();
        let Some(metric::Data::Sum(sum)) =
            &out.resource_metrics[0].scope_metrics[0].metrics[0].data
        else {
            panic!()
        };
        assert!(
            sum.data_points.iter().any(|p| labels(&p.attributes)
                == [("otel.metric.overflow".to_string(), "true".to_string())])
        );
        assert!(metrics.export(11_000_000_000).is_none());
    }

    #[test]
    fn settings_are_checked() {
        let tenants = vec!["hub".to_string()];
        assert!(ApmConfig::default().validate(&tenants).is_ok());
        let mut config = ApmConfig {
            tenant: Some("hub".into()),
            metrics_endpoint: Some("http://127.0.0.1:9009/v1/metrics".parse().unwrap()),
            span_metrics: vec![SpanMetricsConfig::default()],
            ..Default::default()
        };
        assert!(config.validate(&tenants).is_ok());
        assert!(config.validate(&["other".to_string()]).is_err());
        config.span_metrics[0].histogram_buckets_secs = vec![1.0, 0.5];
        assert!(config.validate(&tenants).is_err());
        config.span_metrics[0].histogram_buckets_secs = vec![];
        config.span_metrics.push(SpanMetricsConfig::default());
        assert!(config.validate(&tenants).is_err(), "duplicate namespace");
        let unset = ApmConfig {
            span_metrics: vec![SpanMetricsConfig::default()],
            ..Default::default()
        };
        assert!(
            unset.validate(&tenants).is_err(),
            "generators need a tenant"
        );
    }
}
