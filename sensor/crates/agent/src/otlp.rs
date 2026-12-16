//! The OTLP messages the agent sends, declared by hand with prost (only the
//! fields used), so the binary carries no generated code or gRPC stack.
//! Field numbers follow opentelemetry-proto v1.

use crate::model::{Kind, Out};
use prost::Message;

// The encoder writes this layout by hand; tests decode it with this type.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, PartialEq, Message)]
pub struct ExportMetricsServiceRequest {
    #[prost(message, repeated, tag = "1")]
    pub resource_metrics: Vec<ResourceMetrics>,
}

// The encoder writes this layout by hand; tests decode it with this type.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, PartialEq, Message)]
pub struct ResourceMetrics {
    #[prost(message, optional, tag = "1")]
    pub resource: Option<Resource>,
    #[prost(message, repeated, tag = "2")]
    pub scope_metrics: Vec<ScopeMetrics>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Resource {
    #[prost(message, repeated, tag = "1")]
    pub attributes: Vec<KeyValue>,
}

// The encoder writes this layout by hand; tests decode it with this type.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, PartialEq, Message)]
pub struct ScopeMetrics {
    #[prost(message, optional, tag = "1")]
    pub scope: Option<InstrumentationScope>,
    #[prost(message, repeated, tag = "2")]
    pub metrics: Vec<Metric>,
}

#[derive(Clone, PartialEq, Message)]
pub struct InstrumentationScope {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub version: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct Metric {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(oneof = "metric::Data", tags = "5, 7, 9, 11")]
    pub data: Option<metric::Data>,
}

pub mod metric {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Data {
        #[prost(message, tag = "5")]
        Gauge(super::Gauge),
        #[prost(message, tag = "7")]
        Sum(super::Sum),
        #[prost(message, tag = "9")]
        Histogram(super::Histogram),
        #[prost(message, tag = "11")]
        Summary(super::Summary),
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct Gauge {
    #[prost(message, repeated, tag = "1")]
    pub data_points: Vec<NumberDataPoint>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Sum {
    #[prost(message, repeated, tag = "1")]
    pub data_points: Vec<NumberDataPoint>,
    /// 2 = cumulative.
    #[prost(int32, tag = "2")]
    pub aggregation_temporality: i32,
    #[prost(bool, tag = "3")]
    pub is_monotonic: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct Histogram {
    #[prost(message, repeated, tag = "1")]
    pub data_points: Vec<HistogramDataPoint>,
    #[prost(int32, tag = "2")]
    pub aggregation_temporality: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct HistogramDataPoint {
    #[prost(fixed64, tag = "2")]
    pub start_time_unix_nano: u64,
    #[prost(fixed64, tag = "3")]
    pub time_unix_nano: u64,
    #[prost(fixed64, tag = "4")]
    pub count: u64,
    #[prost(double, optional, tag = "5")]
    pub sum: Option<f64>,
    /// Per bucket, not cumulative; one more than the bounds.
    #[prost(fixed64, repeated, tag = "6")]
    pub bucket_counts: Vec<u64>,
    #[prost(double, repeated, tag = "7")]
    pub explicit_bounds: Vec<f64>,
    #[prost(message, repeated, tag = "9")]
    pub attributes: Vec<KeyValue>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Summary {
    #[prost(message, repeated, tag = "1")]
    pub data_points: Vec<SummaryDataPoint>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SummaryDataPoint {
    #[prost(fixed64, tag = "2")]
    pub start_time_unix_nano: u64,
    #[prost(fixed64, tag = "3")]
    pub time_unix_nano: u64,
    #[prost(fixed64, tag = "4")]
    pub count: u64,
    #[prost(double, tag = "5")]
    pub sum: f64,
    #[prost(message, repeated, tag = "6")]
    pub quantile_values: Vec<ValueAtQuantile>,
    #[prost(message, repeated, tag = "7")]
    pub attributes: Vec<KeyValue>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ValueAtQuantile {
    #[prost(double, tag = "1")]
    pub quantile: f64,
    #[prost(double, tag = "2")]
    pub value: f64,
}

#[derive(Clone, PartialEq, Message)]
pub struct NumberDataPoint {
    #[prost(fixed64, tag = "2")]
    pub start_time_unix_nano: u64,
    #[prost(fixed64, tag = "3")]
    pub time_unix_nano: u64,
    #[prost(double, tag = "4")]
    pub as_double: f64,
    #[prost(message, repeated, tag = "7")]
    pub attributes: Vec<KeyValue>,
}

#[derive(Clone, PartialEq, Message)]
pub struct KeyValue {
    #[prost(string, tag = "1")]
    pub key: String,
    #[prost(message, optional, tag = "2")]
    pub value: Option<AnyValue>,
}

#[derive(Clone, PartialEq, Message)]
pub struct AnyValue {
    #[prost(string, tag = "1")]
    pub string_value: String,
}

pub fn kv(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.to_string(),
        value: Some(AnyValue {
            string_value: value.to_string(),
        }),
    }
}

/// Labels every point carries (cluster, node), and the resource that names
/// the sender.
pub struct Identity {
    pub common: Vec<(&'static str, String)>,
    pub resource: Vec<(&'static str, String)>,
    /// Send counters as monotonic sums. Off by default: today's agent
    /// delivers every series to the hub as a gauge, and the hub's Prometheus
    /// exporter drops a family that arrives with two types, so while both
    /// agents send the same names the new one must send gauges too. Queries
    /// use rate() either way.
    pub typed_counters: bool,
}

/// One family as an encoded `Metric` message.
fn attributes(common: &[KeyValue], labels: &crate::model::Labels) -> Vec<KeyValue> {
    let mut attributes = common.to_vec();
    // Empty label values are absent in Prometheus; leave them out.
    attributes.extend(
        labels
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| kv(k, v)),
    );
    attributes
}

/// One family as an encoded `Metric` message.
fn encode_family(
    name: &str,
    family: &crate::model::Family,
    common: &[KeyValue],
    id: &Identity,
    now_ns: u64,
    start_ns: u64,
) -> Vec<u8> {
    let data = match family.kind {
        Some(Kind::Histogram) => metric::Data::Histogram(Histogram {
            aggregation_temporality: 2,
            data_points: family
                .histograms
                .iter()
                .map(|(labels, h)| {
                    let mut previous = 0.0;
                    let mut bucket_counts: Vec<u64> = h
                        .buckets
                        .iter()
                        .map(|(_, cumulative)| {
                            let n = (cumulative - previous).max(0.0);
                            previous = *cumulative;
                            n as u64
                        })
                        .collect();
                    bucket_counts.push((h.count - previous).max(0.0) as u64);
                    HistogramDataPoint {
                        start_time_unix_nano: start_ns,
                        time_unix_nano: now_ns,
                        count: h.count as u64,
                        sum: Some(h.sum),
                        bucket_counts,
                        explicit_bounds: h.buckets.iter().map(|(b, _)| *b).collect(),
                        attributes: attributes(common, labels),
                    }
                })
                .collect(),
        }),
        Some(Kind::Summary) => metric::Data::Summary(Summary {
            data_points: family
                .summaries
                .iter()
                .map(|(labels, s)| SummaryDataPoint {
                    start_time_unix_nano: start_ns,
                    time_unix_nano: now_ns,
                    count: s.count as u64,
                    sum: s.sum,
                    quantile_values: s
                        .quantiles
                        .iter()
                        .map(|(q, v)| ValueAtQuantile {
                            quantile: *q,
                            value: *v,
                        })
                        .collect(),
                    attributes: attributes(common, labels),
                })
                .collect(),
        }),
        kind => {
            let points = family
                .points
                .iter()
                .map(|(labels, value)| NumberDataPoint {
                    start_time_unix_nano: start_ns,
                    time_unix_nano: now_ns,
                    as_double: *value,
                    attributes: attributes(common, labels),
                })
                .collect();
            match (kind, id.typed_counters) {
                (Some(Kind::Counter), true) => metric::Data::Sum(Sum {
                    data_points: points,
                    aggregation_temporality: 2,
                    is_monotonic: true,
                }),
                _ => metric::Data::Gauge(Gauge {
                    data_points: points,
                }),
            }
        }
    };
    Metric {
        name: name.to_string(),
        data: Some(data),
    }
    .encode_to_vec()
}

fn length_delimited(tag: u32, bytes: &[u8], buf: &mut Vec<u8>) {
    prost::encoding::encode_key(tag, prost::encoding::WireType::LengthDelimited, buf);
    prost::encoding::encode_varint(bytes.len() as u64, buf);
    buf.extend_from_slice(bytes);
}

/// Builds one export request family by family, so only one family's
/// messages exist at a time; the cluster component's 30,000 series would
/// otherwise be held twice.
pub struct Encoder<'a> {
    id: &'a Identity,
    common: Vec<KeyValue>,
    now_ns: u64,
    start_ns: u64,
    /// The `metrics` field (2) of ScopeMetrics, filled as families come.
    scope_body: Vec<u8>,
}

impl<'a> Encoder<'a> {
    pub fn new(id: &'a Identity, now_ns: u64, start_ns: u64) -> Self {
        let mut scope_body = Vec::new();
        let scope = InstrumentationScope {
            name: "artemis-sensor".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        };
        length_delimited(1, &scope.encode_to_vec(), &mut scope_body);
        Encoder {
            id,
            common: id.common.iter().map(|(k, v)| kv(k, v)).collect(),
            now_ns,
            start_ns,
            scope_body,
        }
    }

    /// Encodes and drops a cycle's (or part of a cycle's) families.
    pub fn add(&mut self, out: Out) {
        let out = if self.id.typed_counters {
            out
        } else {
            out.flattened()
        };
        for (name, family) in out.families {
            let m = encode_family(
                &name,
                &family,
                &self.common,
                self.id,
                self.now_ns,
                self.start_ns,
            );
            drop(family);
            length_delimited(2, &m, &mut self.scope_body);
        }
    }

    pub fn finish(self) -> Vec<u8> {
        let resource = Resource {
            attributes: self.id.resource.iter().map(|(k, v)| kv(k, v)).collect(),
        };
        let mut rm = Vec::with_capacity(self.scope_body.len() + 256);
        length_delimited(1, &resource.encode_to_vec(), &mut rm);
        length_delimited(2, &self.scope_body, &mut rm);
        let mut req = Vec::with_capacity(rm.len() + 8);
        length_delimited(1, &rm, &mut req);
        req
    }
}

#[cfg(test)]
pub fn encode(out: Out, id: &Identity, now_ns: u64, start_ns: u64) -> Vec<u8> {
    let mut e = Encoder::new(id, now_ns, start_ns);
    e.add(out);
    e.finish()
}

#[cfg(test)]
mod tests {
    #[test]
    fn logs_carry_service_dot_name() {
        let labels = vec![
            ("cluster", "c".to_string()),
            ("service_name", "telephony-api".to_string()),
        ];
        assert_eq!(
            service_dot_name(&labels).map(|k| k.key),
            Some("service.name".to_string())
        );
        assert!(service_dot_name(&[("cluster", "c".to_string())]).is_none());
        assert!(service_dot_name(&[("service_name", String::new())]).is_none());
    }

    use super::*;
    use crate::labels;

    #[test]
    fn counters_become_cumulative_monotonic_sums_with_every_label() {
        let mut out = Out::default();
        out.sample(
            "node_cpu_seconds_total",
            labels!("cpu" => "0", "mode" => "idle", "empty" => ""),
            5.0,
        );
        out.sample("node_load1", labels!(), 0.5);
        let id = Identity {
            common: vec![("cluster", "c".into())],
            resource: vec![("service.name", "artemis-sensor".into())],
            typed_counters: true,
        };
        let bytes = encode(out, &id, 2, 1);
        let req = ExportMetricsServiceRequest::decode(bytes.as_slice()).unwrap();
        let metrics = &req.resource_metrics[0].scope_metrics[0].metrics;
        let Some(metric::Data::Sum(sum)) = &metrics[0].data else {
            panic!("not a sum")
        };
        assert!(sum.is_monotonic && sum.aggregation_temporality == 2);
        let keys: Vec<_> = sum.data_points[0]
            .attributes
            .iter()
            .map(|a| a.key.as_str())
            .collect();
        assert_eq!(keys, ["cluster", "cpu", "mode"]);
        assert!(matches!(metrics[1].data, Some(metric::Data::Gauge(_))));
    }

    #[test]
    fn counters_are_gauges_unless_typed_counters_is_on() {
        let mut out = Out::default();
        out.sample("node_cpu_seconds_total", labels!(), 5.0);
        let id = Identity {
            common: vec![],
            resource: vec![],
            typed_counters: false,
        };
        let req = ExportMetricsServiceRequest::decode(encode(out, &id, 2, 1).as_slice()).unwrap();
        assert!(matches!(
            req.resource_metrics[0].scope_metrics[0].metrics[0].data,
            Some(metric::Data::Gauge(_))
        ));
    }
}

// --- Logs ---

#[derive(Clone, PartialEq, Message)]
pub struct ExportLogsServiceRequest {
    #[prost(message, repeated, tag = "1")]
    pub resource_logs: Vec<ResourceLogs>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ResourceLogs {
    #[prost(message, optional, tag = "1")]
    pub resource: Option<Resource>,
    #[prost(message, repeated, tag = "2")]
    pub scope_logs: Vec<ScopeLogs>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ScopeLogs {
    #[prost(message, optional, tag = "1")]
    pub scope: Option<InstrumentationScope>,
    #[prost(message, repeated, tag = "2")]
    pub log_records: Vec<LogRecord>,
}

#[derive(Clone, PartialEq, Message)]
pub struct LogRecord {
    #[prost(fixed64, tag = "1")]
    pub time_unix_nano: u64,
    #[prost(message, optional, tag = "5")]
    pub body: Option<AnyValue>,
    #[prost(message, repeated, tag = "6")]
    pub attributes: Vec<KeyValue>,
    #[prost(fixed64, tag = "11")]
    pub observed_time_unix_nano: u64,
}

/// One record: its attributes, time and line.
pub type LogRecordOut = (Vec<(&'static str, String)>, u64, String);

/// Log records under one resource, each with its own attributes (Loki keeps
/// these as structured metadata, e.g. the DBM `op`).
pub struct LogBatch {
    pub resource: Vec<(&'static str, String)>,
    pub records: Vec<LogRecordOut>,
}

pub fn encode_log_batch(b: &LogBatch, observed_ns: u64) -> Vec<u8> {
    ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: b
                    .resource
                    .iter()
                    .filter(|(_, v)| !v.is_empty())
                    .map(|(k, v)| kv(k, v))
                    .collect(),
            }),
            scope_logs: vec![ScopeLogs {
                // No scope: today's lines carry none, and Loki would keep it
                // as structured metadata on every line.
                scope: None,
                log_records: b
                    .records
                    .iter()
                    .map(|(attrs, t, line)| LogRecord {
                        time_unix_nano: *t,
                        body: Some(AnyValue {
                            string_value: line.clone(),
                        }),
                        attributes: attrs
                            .iter()
                            .filter(|(_, v)| !v.is_empty())
                            .map(|(k, v)| kv(k, v))
                            .collect(),
                        observed_time_unix_nano: observed_ns,
                    })
                    .collect(),
            }],
        }],
    }
    .encode_to_vec()
}

/// One stream: the resource labels, the attributes every record carries
/// (structured metadata, e.g. `filename`), then (time, line) pairs.
pub type LogStream = (
    Vec<(&'static str, String)>,
    Vec<(&'static str, String)>,
    Vec<(u64, String)>,
);

/// Loki's OTLP intake names a stream `unknown_service` unless it carries
/// `service.name`, over the `service_name` label it indexes; both go.
fn service_dot_name(labels: &[(&'static str, String)]) -> Option<KeyValue> {
    if labels.iter().any(|(k, _)| *k == "service.name") {
        return None;
    }
    labels
        .iter()
        .find(|(k, v)| *k == "service_name" && !v.is_empty())
        .map(|(_, v)| kv("service.name", v))
}

pub fn encode_logs(streams: &[LogStream], observed_ns: u64) -> Vec<u8> {
    ExportLogsServiceRequest {
        resource_logs: streams
            .iter()
            .map(|(labels, attrs, lines)| ResourceLogs {
                resource: Some(Resource {
                    attributes: labels
                        .iter()
                        .filter(|(_, v)| !v.is_empty())
                        .map(|(k, v)| kv(k, v))
                        .chain(service_dot_name(labels))
                        .collect(),
                }),
                scope_logs: vec![ScopeLogs {
                    scope: None,
                    log_records: lines
                        .iter()
                        .map(|(t, line)| LogRecord {
                            time_unix_nano: *t,
                            body: Some(AnyValue {
                                string_value: line.clone(),
                            }),
                            attributes: attrs
                                .iter()
                                .filter(|(_, v)| !v.is_empty())
                                .map(|(k, v)| kv(k, v))
                                .collect(),
                            observed_time_unix_nano: observed_ns,
                        })
                        .collect(),
                }],
            })
            .collect(),
    }
    .encode_to_vec()
}
