//! The OTLP projection Grafana Alloy's `otelcol.exporter.prometheus` makes
//! with `resource_to_telemetry_conversion = true` (Alloy 1.20.1), followed by
//! the relabelling a Prometheus pipeline commonly applies after it.
//!
//! Checked against Alloy itself by `tests/hub-compare/otlp_metrics_compare.py`.
//! What it does, in Alloy's order:
//!
//! - metric names are split into words at every character that is not a
//!   letter or digit, the unit's words are appended unless the name already
//!   has them (`s` → `seconds`, `By` → `bytes`, `1/s` → `per_second`, a
//!   `{…}` annotation dropped), cumulative monotonic sums end in `total`
//!   (moved there if the name has it elsewhere), gauges with unit `1` end in
//!   `ratio`, and a name starting with a digit gains a `_`;
//! - label names have every other character replaced by `_`; a leading digit
//!   gains `key_` and a single leading `_` gains `key` (`__x` stays);
//!   attributes with an empty value are left out;
//! - every resource attribute is a label; `job` is `service.namespace/
//!   service.name` (or the name alone) and `instance` `service.instance.id`;
//!   a resource with attributes also gives `target_info` (value 1) with them
//!   less `service.*`;
//! - histograms are `_bucket` (with `le`), `_sum` and `_count`; summaries
//!   carry `quantile` and have `_sum` and `_count`; `le` and `quantile` are
//!   written like Go's `strconv.FormatFloat(v, 'f', -1, 64)`;
//! - delta sums and histograms and exponential histograms are dropped, as
//!   Alloy drops them.
use std::collections::BTreeMap;

use artemis_protocol::{
    otlp_metrics::{InvalidMetrics, attributes, histogram_valid, point_valid},
    remote_write::{Label, MetricMetadata},
};
use opentelemetry_proto::tonic::{
    collector::metrics::v1::ExportMetricsServiceRequest,
    common::v1::{KeyValue, any_value},
    metrics::v1::{metric, number_data_point},
};
use prost::Message;
use serde::Deserialize;

use crate::engine::{Batch, Limits, Point, STALE_NAN_BITS, Series, Timestamp, Value};

/// `[otlp]` settings used when `projection = "alloy"`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AlloyOptions {
    /// `otel_scope_name` from the instrumentation scope's name, as an OTTL
    /// `set(datapoint.attributes["otel_scope_name"], instrumentation_scope.name)`
    /// would add it. The scope version is never written: with it Alloy 1.20.1
    /// passes nothing on, so no Alloy pipeline stores it.
    pub scope_name_label: bool,
    /// Copy `job`/`instance` into `exported_job`/`exported_instance` when not
    /// empty (relabel rules with `regex = "(.+)"`).
    pub exported_job_instance: bool,
    /// Drop `target_info` that has no `job`.
    pub drop_target_info_without_job: bool,
    /// How integer `le` bounds are written: `"go"` (`5`, Alloy) or
    /// `"prometheus3"` (`5.0`, as Prometheus 3 writes classic histograms).
    pub le_format: LeFormat,
    /// Labels set on every series last, replacing any of the same name.
    pub static_labels: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LeFormat {
    #[default]
    Go,
    Prometheus3,
}

impl AlloyOptions {
    pub fn validate(&self) -> Result<(), String> {
        if self.static_labels.len() > 16 {
            return Err("otlp.static_labels allows at most 16 labels".into());
        }
        for (name, value) in &self.static_labels {
            let valid = name.len() <= 256
                && name.chars().enumerate().all(|(i, c)| {
                    c == '_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit())
                })
                && !name.is_empty()
                && !name.starts_with("__");
            if !valid || value.is_empty() || value.len() > 256 {
                return Err(format!("otlp.static_labels: invalid label {name:?}"));
            }
        }
        Ok(())
    }
}

/// Go's `strconv.FormatFloat(v, 'f', -1, 64)`: shortest form, no exponent.
fn go_float(value: f64) -> String {
    if value == f64::INFINITY {
        "+Inf".into()
    } else if value == f64::NEG_INFINITY {
        "-Inf".into()
    } else if value.is_nan() {
        "NaN".into()
    } else {
        // Rust's Display is also shortest round-trip and never uses an exponent.
        format!("{value}")
    }
}

fn le_value(bound: f64, format: LeFormat) -> String {
    let text = go_float(bound);
    if format == LeFormat::Prometheus3
        && !text.is_empty()
        && text.bytes().all(|b| b.is_ascii_digit())
    {
        format!("{text}.0")
    } else {
        text
    }
}

fn attribute_value(entry: &KeyValue) -> Result<String, InvalidMetrics> {
    Ok(
        match entry
            .value
            .as_ref()
            .and_then(|value| value.value.as_ref())
            .ok_or(InvalidMetrics::Invalid)?
        {
            any_value::Value::StringValue(value) => value.clone(),
            any_value::Value::BytesValue(value) => super::hex(value),
            any_value::Value::BoolValue(value) => value.to_string(),
            any_value::Value::IntValue(value) => value.to_string(),
            any_value::Value::DoubleValue(value) => go_float(*value),
            _ => return Err(InvalidMetrics::Unsupported),
        },
    )
}

/// Prometheus' label-name normalisation for OTLP attribute keys.
pub(crate) fn label_name(key: &str) -> String {
    let mut name: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        name = format!("key_{name}");
    } else if name.starts_with('_') && !name.starts_with("__") {
        name = format!("key{name}");
    }
    name
}

const UNITS: &[(&str, &str)] = &[
    ("d", "days"),
    ("h", "hours"),
    ("min", "minutes"),
    ("s", "seconds"),
    ("ms", "milliseconds"),
    ("us", "microseconds"),
    ("ns", "nanoseconds"),
    ("By", "bytes"),
    ("KiBy", "kibibytes"),
    ("MiBy", "mebibytes"),
    ("GiBy", "gibibytes"),
    ("TiBy", "tibibytes"),
    ("KBy", "kilobytes"),
    ("MBy", "megabytes"),
    ("GBy", "gigabytes"),
    ("TBy", "terabytes"),
    ("m", "meters"),
    ("V", "volts"),
    ("A", "amperes"),
    ("J", "joules"),
    ("W", "watts"),
    ("g", "grams"),
    ("Cel", "celsius"),
    ("Hz", "hertz"),
    ("1", ""),
    ("%", "percent"),
];
const PER_UNITS: &[(&str, &str)] = &[
    ("s", "second"),
    ("m", "minute"),
    ("h", "hour"),
    ("d", "day"),
    ("w", "week"),
    ("mo", "month"),
    ("y", "year"),
];

fn unit_words(unit: &str, table: &[(&str, &str)]) -> Vec<String> {
    let unit = unit.trim();
    if unit.is_empty() || (unit.starts_with('{') && unit.ends_with('}')) {
        return vec![];
    }
    let mapped = table
        .iter()
        .find(|(from, _)| *from == unit)
        .map(|(_, to)| (*to).to_string())
        .unwrap_or_else(|| unit.to_string());
    mapped
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Prometheus' metric-name normalisation with suffixes, as Alloy applies it.
pub(crate) fn metric_name(name: &str, unit: &str, kind: Kind) -> Result<String, InvalidMetrics> {
    let mut words: Vec<String> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    let (main, per) = match unit.split_once('/') {
        Some((main, per)) => (main, Some(per)),
        None => (unit, None),
    };
    let main = unit_words(main, UNITS);
    if !main.is_empty() && !main.iter().all(|w| words.contains(w)) {
        words.extend(main);
    }
    if let Some(per) = per {
        let per = unit_words(per, PER_UNITS);
        if !per.is_empty()
            && !(words.contains(&"per".to_string()) && per.iter().all(|w| words.contains(w)))
        {
            words.push("per".into());
            words.extend(per);
        }
    }
    if kind == Kind::Counter {
        words.retain(|w| w != "total");
        words.push("total".into());
    }
    if kind == Kind::Gauge && unit.trim() == "1" && !words.iter().any(|w| w == "ratio") {
        words.push("ratio".into());
    }
    let mut out = words.join("_");
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    if out.is_empty() || out.len() > 256 {
        return Err(InvalidMetrics::Invalid);
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Gauge,
    Counter,
    UpDown,
    Histogram,
    Summary,
}

struct Builder<'a> {
    options: &'a AlloyOptions,
    limits: &'a Limits,
    catalog: BTreeMap<Vec<Label>, Vec<Point>>,
    metadata: BTreeMap<String, MetricMetadata>,
    encoded_bytes: usize,
    points_seen: usize,
}

impl Builder<'_> {
    /// Applies the relabelling and stores one sample.
    fn push(
        &mut self,
        mut labels: BTreeMap<String, String>,
        time: u64,
        value: Value,
    ) -> Result<(), InvalidMetrics> {
        if self.options.exported_job_instance {
            for (from, to) in [("job", "exported_job"), ("instance", "exported_instance")] {
                if let Some(value) = labels.get(from).filter(|v| !v.is_empty()).cloned() {
                    labels.insert(to.into(), value);
                }
            }
        }
        if self.options.drop_target_info_without_job
            && labels.get("__name__").map(String::as_str) == Some("target_info")
            && labels
                .get(if self.options.exported_job_instance {
                    "exported_job"
                } else {
                    "job"
                })
                .is_none_or(String::is_empty)
        {
            return Ok(());
        }
        for (name, value) in &self.options.static_labels {
            labels.insert(name.clone(), value.clone());
        }
        labels.retain(|_, v| !v.is_empty());
        if labels.len() > 128 || labels.iter().any(|(k, v)| k.len() > 256 || v.len() > 4096) {
            return Err(InvalidMetrics::TooLarge);
        }
        self.points_seen += 1;
        if self.points_seen > self.limits.max_batch_points {
            return Err(InvalidMetrics::TooLarge);
        }
        let labels: Vec<Label> = labels
            .into_iter()
            .map(|(name, value)| Label { name, value })
            .collect();
        let stored = Point::new(Timestamp::nanoseconds(time), value);
        self.encoded_bytes += stored.encoded_len() + 10;
        if !self.catalog.contains_key(&labels) {
            self.encoded_bytes += labels.iter().map(|l| l.encoded_len() + 10).sum::<usize>() + 32;
        }
        if self.encoded_bytes > self.limits.max_batch_bytes {
            return Err(InvalidMetrics::TooLarge);
        }
        self.catalog.entry(labels).or_default().push(stored);
        if self.catalog.len() > self.limits.max_batch_series {
            return Err(InvalidMetrics::TooLarge);
        }
        Ok(())
    }

    fn metadata(
        &mut self,
        family: &str,
        kind: Kind,
        help: &str,
        unit: &str,
    ) -> Result<(), InvalidMetrics> {
        let entry = MetricMetadata {
            r#type: match kind {
                Kind::Counter => 1,
                Kind::Gauge | Kind::UpDown => 2,
                Kind::Histogram => 3,
                Kind::Summary => 5,
            },
            metric_family_name: family.into(),
            help: help.into(),
            unit: unit.into(),
        };
        match self.metadata.get(family) {
            // Two metrics that normalise to one family keep the first's metadata.
            Some(_) => {}
            None => {
                self.encoded_bytes += entry.encoded_len() + 10;
                self.metadata.insert(family.into(), entry);
            }
        }
        Ok(())
    }
}

fn with_attributes(
    base: &BTreeMap<String, String>,
    attrs: &[KeyValue],
) -> Result<BTreeMap<String, String>, InvalidMetrics> {
    let mut labels = base.clone();
    for entry in attrs {
        let value = attribute_value(entry)?;
        if !value.is_empty() {
            labels.insert(label_name(&entry.key), value);
        }
    }
    Ok(labels)
}

fn value_of(point: &opentelemetry_proto::tonic::metrics::v1::NumberDataPoint) -> Value {
    if point.flags & 1 != 0 {
        return Value::FloatBits(STALE_NAN_BITS);
    }
    match point.value {
        Some(number_data_point::Value::AsInt(value)) => Value::Integer(value),
        Some(number_data_point::Value::AsDouble(value)) => Value::float(value),
        None => unreachable!("validated number point"),
    }
}

pub fn convert(
    mut request: ExportMetricsServiceRequest,
    tenant: &str,
    limits: &Limits,
    options: &AlloyOptions,
) -> Result<Batch, InvalidMetrics> {
    if request.resource_metrics.len() > 32 || request.encoded_len() > limits.max_batch_bytes {
        return Err(InvalidMetrics::TooLarge);
    }
    let mut builder = Builder {
        options,
        limits,
        catalog: BTreeMap::new(),
        metadata: BTreeMap::new(),
        encoded_bytes: tenant.len() + 64,
        points_seen: 0,
    };
    let mut metrics_seen = 0usize;
    for resource in &mut request.resource_metrics {
        if resource.scope_metrics.len() > 32 {
            return Err(InvalidMetrics::TooLarge);
        }
        let empty = vec![];
        let resource_attributes = match &mut resource.resource {
            Some(value) => {
                if !value.entity_refs.is_empty() {
                    return Err(InvalidMetrics::Unsupported);
                }
                attributes(&mut value.attributes)?;
                &value.attributes
            }
            None => &empty,
        };
        let text = |key: &str| {
            resource_attributes
                .iter()
                .find(|kv| kv.key == key)
                .map(attribute_value)
                .transpose()
                .map(Option::unwrap_or_default)
        };
        let (service, namespace, instance) = (
            text("service.name")?,
            text("service.namespace")?,
            text("service.instance.id")?,
        );
        let job = match (namespace.is_empty(), service.is_empty()) {
            (_, true) => String::new(),
            (true, false) => service,
            (false, false) => format!("{namespace}/{service}"),
        };
        let mut base = with_attributes(&BTreeMap::new(), resource_attributes)?;
        let mut identity = BTreeMap::new();
        for (name, value) in [("job", &job), ("instance", &instance)] {
            if !value.is_empty() {
                identity.insert(name.to_string(), value.clone());
            }
        }
        base.extend(identity.clone());
        let mut latest = 0u64;
        for scope in &mut resource.scope_metrics {
            let mut scope_base = base.clone();
            if let Some(value) = &mut scope.scope {
                if value.name.len() > 256 || value.version.len() > 256 {
                    return Err(InvalidMetrics::TooLarge);
                }
                attributes(&mut value.attributes)?;
                if options.scope_name_label && !value.name.is_empty() {
                    scope_base.insert("otel_scope_name".into(), value.name.clone());
                }
            }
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
                let (name, unit, help) = (
                    metric.name.clone(),
                    metric.unit.clone(),
                    metric.description.clone(),
                );
                match &mut metric.data {
                    Some(metric::Data::Gauge(gauge)) => {
                        let family = metric_name(&name, &unit, Kind::Gauge)?;
                        builder.metadata(&family, Kind::Gauge, &help, &unit)?;
                        for point in &mut gauge.data_points {
                            point_valid(point, false)?;
                            let mut labels = with_attributes(&scope_base, &point.attributes)?;
                            labels.insert("__name__".into(), family.clone());
                            latest = latest.max(point.time_unix_nano);
                            builder.push(labels, point.time_unix_nano, value_of(point))?;
                        }
                    }
                    Some(metric::Data::Sum(sum)) if sum.aggregation_temporality == 2 => {
                        let kind = if sum.is_monotonic {
                            Kind::Counter
                        } else {
                            Kind::UpDown
                        };
                        let family = metric_name(&name, &unit, kind)?;
                        builder.metadata(&family, kind, &help, &unit)?;
                        for point in &mut sum.data_points {
                            point_valid(point, sum.is_monotonic)?;
                            let mut labels = with_attributes(&scope_base, &point.attributes)?;
                            labels.insert("__name__".into(), family.clone());
                            latest = latest.max(point.time_unix_nano);
                            builder.push(labels, point.time_unix_nano, value_of(point))?;
                        }
                    }
                    Some(metric::Data::Histogram(histogram))
                        if histogram.aggregation_temporality == 2 =>
                    {
                        let family = metric_name(&name, &unit, Kind::Histogram)?;
                        builder.metadata(&family, Kind::Histogram, &help, &unit)?;
                        for point in &mut histogram.data_points {
                            histogram_valid(point)?;
                            if point.count > i64::MAX as u64 {
                                return Err(InvalidMetrics::Invalid);
                            }
                            let stale = point.flags & 1 != 0;
                            let pick = |value: Value| {
                                if stale {
                                    Value::FloatBits(STALE_NAN_BITS)
                                } else {
                                    value
                                }
                            };
                            let labels = with_attributes(&scope_base, &point.attributes)?;
                            let time = point.time_unix_nano;
                            latest = latest.max(time);
                            let mut cumulative = 0u64;
                            for (index, count) in point.bucket_counts.iter().enumerate() {
                                cumulative += count;
                                let bound = point
                                    .explicit_bounds
                                    .get(index)
                                    .copied()
                                    .unwrap_or(f64::INFINITY);
                                let mut bucket = labels.clone();
                                bucket.insert("__name__".into(), format!("{family}_bucket"));
                                bucket.insert("le".into(), le_value(bound, options.le_format));
                                builder.push(
                                    bucket,
                                    time,
                                    pick(Value::Integer(cumulative as i64)),
                                )?;
                            }
                            let mut count = labels.clone();
                            count.insert("__name__".into(), format!("{family}_count"));
                            builder.push(count, time, pick(Value::Integer(point.count as i64)))?;
                            if let Some(total) = point.sum {
                                let mut sum = labels;
                                sum.insert("__name__".into(), format!("{family}_sum"));
                                builder.push(sum, time, pick(Value::float(total)))?;
                            }
                        }
                    }
                    Some(metric::Data::Summary(summary)) => {
                        let family = metric_name(&name, &unit, Kind::Summary)?;
                        builder.metadata(&family, Kind::Summary, &help, &unit)?;
                        for point in &mut summary.data_points {
                            attributes(&mut point.attributes)?;
                            if point.time_unix_nano == 0
                                || point.start_time_unix_nano > point.time_unix_nano
                                || point.flags & !1 != 0
                                || point.count > i64::MAX as u64
                                || point.quantile_values.len() > 64
                                || point
                                    .quantile_values
                                    .iter()
                                    .any(|q| !(0.0..=1.0).contains(&q.quantile))
                            {
                                return Err(InvalidMetrics::Invalid);
                            }
                            let stale = point.flags & 1 != 0;
                            let pick = |value: Value| {
                                if stale {
                                    Value::FloatBits(STALE_NAN_BITS)
                                } else {
                                    value
                                }
                            };
                            let labels = with_attributes(&scope_base, &point.attributes)?;
                            let time = point.time_unix_nano;
                            latest = latest.max(time);
                            for quantile in &point.quantile_values {
                                let mut q = labels.clone();
                                q.insert("__name__".into(), family.clone());
                                q.insert("quantile".into(), go_float(quantile.quantile));
                                builder.push(q, time, pick(Value::float(quantile.value)))?;
                            }
                            let mut count = labels.clone();
                            count.insert("__name__".into(), format!("{family}_count"));
                            builder.push(count, time, pick(Value::Integer(point.count as i64)))?;
                            let mut sum = labels;
                            sum.insert("__name__".into(), format!("{family}_sum"));
                            builder.push(sum, time, pick(Value::float(point.sum)))?;
                        }
                    }
                    // Delta sums and histograms, exponential histograms: Alloy drops them.
                    Some(_) => {}
                    None => return Err(InvalidMetrics::Invalid),
                }
            }
        }
        // target_info for a resource with attributes, stamped at its latest point.
        if !resource_attributes.is_empty() && latest > 0 {
            let mut info: BTreeMap<String, String> = BTreeMap::new();
            for entry in resource_attributes {
                if matches!(
                    entry.key.as_str(),
                    "service.name" | "service.namespace" | "service.instance.id"
                ) {
                    continue;
                }
                let value = attribute_value(entry)?;
                if !value.is_empty() {
                    info.insert(label_name(&entry.key), value);
                }
            }
            info.extend(identity);
            info.insert("__name__".into(), "target_info".into());
            builder.push(info, latest, Value::Integer(1))?;
        }
    }
    let batch = Batch {
        tenant: tenant.into(),
        series: builder
            .catalog
            .into_iter()
            .map(|(labels, points)| Series { labels, points })
            .collect(),
        metadata: builder.metadata.into_values().collect(),
    };
    if batch.encoded_len() > limits.max_batch_bytes {
        return Err(InvalidMetrics::TooLarge);
    }
    Ok(batch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_alloy() {
        let cases = [
            (
                "http.server.request.duration",
                "s",
                Kind::Histogram,
                "http_server_request_duration_seconds",
            ),
            (
                "process.runtime.jvm.memory.allocated",
                "By",
                Kind::Counter,
                "process_runtime_jvm_memory_allocated_bytes_total",
            ),
            (
                "system.cpu.utilization",
                "1",
                Kind::Gauge,
                "system_cpu_utilization_ratio",
            ),
            ("ratio.count", "1", Kind::Counter, "ratio_count_total"),
            (
                "http.server.active_requests",
                "{request}",
                Kind::UpDown,
                "http_server_active_requests",
            ),
            ("Foo..bar", "", Kind::Gauge, "Foo_bar"),
            ("__lead_name", "", Kind::Gauge, "lead_name"),
            ("a:b.c", "", Kind::Gauge, "a_b_c"),
            ("9lives", "", Kind::Gauge, "_9lives"),
            ("total.hits", "", Kind::Counter, "hits_total"),
            ("requests_total", "", Kind::Counter, "requests_total"),
            ("duration_seconds", "s", Kind::Gauge, "duration_seconds"),
            ("latency", "ms", Kind::Gauge, "latency_milliseconds"),
            ("throughput", "1/s", Kind::Gauge, "throughput_per_second"),
            ("usage", "%", Kind::Gauge, "usage_percent"),
            ("io", "KiBy", Kind::Counter, "io_kibibytes_total"),
            ("temp", "Cel", Kind::Gauge, "temp_celsius"),
            (
                "events.rate",
                "{event}/min",
                Kind::Gauge,
                "events_rate_per_min",
            ),
            ("weird", "foo_bar", Kind::Gauge, "weird_foo_bar"),
        ];
        for (name, unit, kind, want) in cases {
            assert_eq!(
                metric_name(name, unit, kind).unwrap(),
                want,
                "{name} {unit}"
            );
        }
    }

    #[test]
    fn label_names_and_bounds_follow_alloy() {
        for (key, want) in [
            ("1st", "key_1st"),
            ("_private", "key_private"),
            ("__reserved", "__reserved"),
            ("a.b-c", "a_b_c"),
            ("Upper", "Upper"),
            ("k8s.pod.name", "k8s_pod_name"),
        ] {
            assert_eq!(label_name(key), want);
        }
        assert_eq!(le_value(1.0, LeFormat::Go), "1");
        assert_eq!(le_value(1.0, LeFormat::Prometheus3), "1.0");
        assert_eq!(le_value(0.005, LeFormat::Prometheus3), "0.005");
        assert_eq!(le_value(f64::INFINITY, LeFormat::Prometheus3), "+Inf");
        assert_eq!(go_float(0.25), "0.25");
        assert_eq!(go_float(1e-7), "0.0000001");
    }
}
