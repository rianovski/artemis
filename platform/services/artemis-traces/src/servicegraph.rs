//! Service graph metrics, as the hub's APM collector makes them (Alloy's
//! `otelcol.connector.servicegraph`): a client span and the server span it
//! called form an edge, counted per client, server, connection type, failure
//! and configured dimensions, with the latency each side saw. Producer and
//! consumer spans form `messaging_system` edges. An edge whose other half
//! does not arrive within the store TTL becomes a `virtual_node` edge: a root
//! server span is called by `user`, and a client span calls the first peer
//! attribute it carries (a database, a cache, a service outside tracing).

use std::collections::{BTreeMap, HashMap};

use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    common::v1::{AnyValue, KeyValue, any_value::Value},
    metrics::v1::{
        AggregationTemporality, Histogram, HistogramDataPoint, Metric, NumberDataPoint, Sum,
        metric, number_data_point,
    },
    trace::v1::{Span, span::SpanKind, status::StatusCode},
};
use serde::Deserialize;

use crate::apm::{as_string, attribute};

/// The scope Alloy's connector names its metrics with.
pub const SCOPE: &str = "traces_service_graph";
const MAX_DIMENSIONS: usize = 32;
const MAX_PEER_ATTRIBUTES: usize = 32;
const MAX_BUCKETS: usize = 64;
const MAX_ITEMS: usize = 1_000_000;
const MAX_SERIES: usize = 100_000;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServiceGraphConfig {
    /// Read from the span, then its resource, and labelled `client_<name>`
    /// or `server_<name>` from the side that carries it.
    pub dimensions: Vec<String>,
    /// Client span attributes naming the server of a virtual edge, first
    /// present wins (else `unknown`).
    pub virtual_node_peer_attributes: Vec<String>,
    /// A client span carrying this attribute is a `database` edge whose
    /// server is its value; it needs no server span.
    pub database_name_attribute: String,
    pub histogram_buckets_secs: Vec<f64>,
    /// How long half an edge waits for its other half.
    pub store_ttl_secs: u64,
    /// Waiting half edges; past it new ones are dropped.
    pub store_max_items: usize,
    /// A series not updated for this long is no longer exported.
    pub expiration_secs: u64,
    pub cardinality_limit: usize,
}

impl Default for ServiceGraphConfig {
    fn default() -> Self {
        Self {
            dimensions: vec![],
            virtual_node_peer_attributes: vec![
                "peer.service".into(),
                "db.name".into(),
                "db.system".into(),
            ],
            database_name_attribute: "db.name".into(),
            // Alloy's default latency buckets.
            histogram_buckets_secs: vec![
                0.002, 0.004, 0.006, 0.008, 0.01, 0.05, 0.1, 0.2, 0.4, 0.8, 1.0, 1.4, 2.0, 5.0,
                10.0, 15.0,
            ],
            store_ttl_secs: 2,
            store_max_items: 1_000,
            expiration_secs: u64::MAX / 1_000_000_000,
            cardinality_limit: 10_000,
        }
    }
}

impl ServiceGraphConfig {
    pub fn validate(&self) -> Result<(), &'static str> {
        let buckets = &self.histogram_buckets_secs;
        if self.dimensions.len() > MAX_DIMENSIONS
            || self.dimensions.iter().any(String::is_empty)
            || self.virtual_node_peer_attributes.len() > MAX_PEER_ATTRIBUTES
            || self
                .virtual_node_peer_attributes
                .iter()
                .any(String::is_empty)
            || buckets.is_empty()
            || buckets.len() > MAX_BUCKETS
            || buckets.iter().any(|b| !b.is_finite() || *b <= 0.0)
            || buckets.windows(2).any(|w| w[0] >= w[1])
            || !(1..=3_600).contains(&self.store_ttl_secs)
            || !(1..=MAX_ITEMS).contains(&self.store_max_items)
            || self.expiration_secs == 0
            || !(1..=MAX_SERIES).contains(&self.cardinality_limit)
        {
            return Err("invalid apm.service_graph");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Connection {
    Direct,
    Messaging,
    Database,
    Virtual,
}

impl Connection {
    fn label(self) -> &'static str {
        match self {
            Self::Direct => "",
            Self::Messaging => "messaging_system",
            Self::Database => "database",
            Self::Virtual => "virtual_node",
        }
    }
}

/// Half or all of an edge, keyed by trace id and the client's span id.
struct Edge {
    expires_ns: u64,
    root: bool,
    client: Option<String>,
    server: Option<String>,
    client_secs: f64,
    server_secs: f64,
    failed: bool,
    connection: Connection,
    dimensions: Vec<(String, String)>,
    peer: HashMap<String, String>,
}

type Key = Vec<(String, String)>;

struct Series {
    start_ns: u64,
    last_ns: u64,
    total: u64,
    failed: u64,
    client: Hist,
    server: Hist,
}

#[derive(Clone)]
struct Hist {
    sum: f64,
    buckets: Vec<u64>,
}

impl Hist {
    fn observe(&mut self, bounds: &[f64], seconds: f64) {
        self.sum += seconds;
        let index = bounds
            .iter()
            .position(|bound| seconds <= *bound)
            .unwrap_or(bounds.len());
        self.buckets[index] += 1;
    }
}

pub struct ServiceGraph {
    config: ServiceGraphConfig,
    store: HashMap<(Vec<u8>, Vec<u8>), Edge>,
    series: BTreeMap<Key, Series>,
    dropped: u64,
}

fn seconds(span: &Span) -> f64 {
    span.end_time_unix_nano
        .saturating_sub(span.start_time_unix_nano) as f64
        / 1e9
}

fn failed(span: &Span) -> bool {
    span.status.as_ref().map_or(0, |s| s.code) == StatusCode::Error as i32
}

impl ServiceGraph {
    pub fn new(config: ServiceGraphConfig) -> Self {
        Self {
            config,
            store: HashMap::new(),
            series: BTreeMap::new(),
            dropped: 0,
        }
    }

    pub fn series(&self) -> usize {
        self.series.len()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    pub fn observe(&mut self, request: &ExportTraceServiceRequest, now_ns: u64) {
        for resource_spans in &request.resource_spans {
            let resource = resource_spans
                .resource
                .as_ref()
                .map_or(&[][..], |r| r.attributes.as_slice());
            let Some(service) = attribute(resource, "service.name").map(as_string) else {
                continue;
            };
            for scope in &resource_spans.scope_spans {
                for span in &scope.spans {
                    self.span(resource, &service, span, now_ns);
                }
            }
        }
        self.expire(now_ns);
    }

    fn span(&mut self, resource: &[KeyValue], service: &str, span: &Span, now_ns: u64) {
        let kind = SpanKind::try_from(span.kind).unwrap_or(SpanKind::Unspecified);
        let (client_side, messaging) = match kind {
            SpanKind::Client => (true, false),
            SpanKind::Producer => (true, true),
            SpanKind::Server => (false, false),
            SpanKind::Consumer => (false, true),
            _ => return,
        };
        let parent = if client_side {
            span.span_id.clone()
        } else {
            span.parent_span_id.clone()
        };
        let key = (span.trace_id.clone(), parent);
        if !self.store.contains_key(&key) && self.store.len() >= self.config.store_max_items {
            self.dropped += 1;
            return;
        }
        let ttl = self.config.store_ttl_secs.saturating_mul(1_000_000_000);
        let edge = self.store.entry(key.clone()).or_insert_with(|| Edge {
            expires_ns: now_ns.saturating_add(ttl),
            root: key.1.is_empty(),
            client: None,
            server: None,
            client_secs: 0.0,
            server_secs: 0.0,
            failed: false,
            connection: Connection::Direct,
            dimensions: vec![],
            peer: HashMap::new(),
        });
        if messaging {
            edge.connection = Connection::Messaging;
        }
        edge.failed |= failed(span);
        let side = if client_side { "client" } else { "server" };
        for dimension in &self.config.dimensions {
            if let Some(value) =
                attribute(&span.attributes, dimension).or_else(|| attribute(resource, dimension))
            {
                edge.dimensions
                    .push((format!("{side}_{dimension}"), as_string(value)));
            }
        }
        if client_side {
            edge.client = Some(service.to_string());
            edge.client_secs = seconds(span);
            for name in &self.config.virtual_node_peer_attributes {
                if let Some(value) = attribute(&span.attributes, name) {
                    edge.peer.insert(name.clone(), as_string(value));
                }
            }
            if !messaging
                && let Some(database) =
                    attribute(&span.attributes, &self.config.database_name_attribute)
            {
                edge.connection = Connection::Database;
                edge.server = Some(as_string(database));
                edge.server_secs = seconds(span);
            }
        } else {
            edge.server = Some(service.to_string());
            edge.server_secs = seconds(span);
        }
        if edge.client.is_some() && edge.server.is_some() {
            let edge = self.store.remove(&key).expect("edge just updated");
            self.complete(edge, now_ns);
        }
    }

    /// Half edges past the TTL: a root server is called by `user`, a client
    /// calls its peer; anything else is dropped.
    fn expire(&mut self, now_ns: u64) {
        let expired: Vec<_> = self
            .store
            .iter()
            .filter(|(_, e)| e.expires_ns < now_ns)
            .map(|(k, _)| k.clone())
            .collect();
        for key in expired {
            let mut edge = self.store.remove(&key).expect("listed key");
            edge.connection = Connection::Virtual;
            if edge.client.is_none() && edge.root {
                edge.client = Some("user".into());
                self.complete(edge, now_ns);
            } else if edge.server.is_none() && edge.client.is_some() {
                edge.server = Some(
                    self.config
                        .virtual_node_peer_attributes
                        .iter()
                        .find_map(|name| edge.peer.get(name).filter(|v| !v.is_empty()))
                        .cloned()
                        .unwrap_or_else(|| "unknown".into()),
                );
                self.complete(edge, now_ns);
            }
        }
    }

    fn complete(&mut self, edge: Edge, now_ns: u64) {
        let mut key: Key = vec![
            ("client".into(), edge.client.unwrap_or_default()),
            ("server".into(), edge.server.unwrap_or_default()),
        ];
        if edge.connection != Connection::Direct {
            key.push(("connection_type".into(), edge.connection.label().into()));
        }
        key.push(("failed".into(), edge.failed.to_string()));
        let mut dimensions = edge.dimensions;
        dimensions.sort();
        dimensions.dedup_by(|a, b| a.0 == b.0);
        key.extend(dimensions);
        crate::apm::bound_values(&mut key);
        if !self.series.contains_key(&key) && self.series.len() >= self.config.cardinality_limit {
            self.dropped += 1;
            return;
        }
        let empty = Hist {
            sum: 0.0,
            buckets: vec![0; self.config.histogram_buckets_secs.len() + 1],
        };
        let series = self.series.entry(key).or_insert_with(|| Series {
            start_ns: now_ns,
            last_ns: now_ns,
            total: 0,
            failed: 0,
            client: empty.clone(),
            server: empty,
        });
        series.last_ns = now_ns;
        series.total += 1;
        if edge.failed {
            series.failed += 1;
        }
        let bounds = &self.config.histogram_buckets_secs;
        series.client.observe(bounds, edge.client_secs);
        series.server.observe(bounds, edge.server_secs);
    }

    pub fn metrics(&mut self, now_ns: u64) -> Vec<Metric> {
        self.expire(now_ns);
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
        let counter = |name: &str, value: fn(&Series) -> u64| Metric {
            name: name.into(),
            data: Some(metric::Data::Sum(Sum {
                data_points: self
                    .series
                    .iter()
                    .filter(|(_, s)| value(s) > 0)
                    .map(|(key, s)| NumberDataPoint {
                        attributes: attributes(key),
                        start_time_unix_nano: s.start_ns,
                        time_unix_nano: now_ns,
                        value: Some(number_data_point::Value::AsInt(
                            i64::try_from(value(s)).unwrap_or(i64::MAX),
                        )),
                        ..Default::default()
                    })
                    .collect(),
                aggregation_temporality: AggregationTemporality::Cumulative as i32,
                is_monotonic: true,
            })),
            ..Default::default()
        };
        let histogram = |name: &str, side: fn(&Series) -> &Hist| Metric {
            name: name.into(),
            unit: "s".into(),
            data: Some(metric::Data::Histogram(Histogram {
                data_points: self
                    .series
                    .iter()
                    .map(|(key, s)| HistogramDataPoint {
                        attributes: attributes(key),
                        start_time_unix_nano: s.start_ns,
                        time_unix_nano: now_ns,
                        count: s.total,
                        sum: Some(side(s).sum),
                        bucket_counts: side(s).buckets.clone(),
                        explicit_bounds: self.config.histogram_buckets_secs.clone(),
                        ..Default::default()
                    })
                    .collect(),
                aggregation_temporality: AggregationTemporality::Cumulative as i32,
            })),
            ..Default::default()
        };
        let mut out = vec![counter("traces_service_graph_request_total", |s| s.total)];
        let failed = counter("traces_service_graph_request_failed_total", |s| s.failed);
        if matches!(&failed.data, Some(metric::Data::Sum(sum)) if !sum.data_points.is_empty()) {
            out.push(failed);
        }
        out.push(histogram("traces_service_graph_request_server", |s| {
            &s.server
        }));
        out.push(histogram("traces_service_graph_request_client", |s| {
            &s.client
        }));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry_proto::tonic::{
        resource::v1::Resource,
        trace::v1::{ResourceSpans, ScopeSpans, Status},
    };

    const S: u64 = 1_000_000_000;

    fn kv(key: &str, value: &str) -> KeyValue {
        KeyValue {
            key: key.into(),
            value: Some(AnyValue {
                value: Some(Value::StringValue(value.into())),
            }),
            ..Default::default()
        }
    }

    fn span(
        kind: SpanKind,
        id: u8,
        parent: Option<u8>,
        millis: u64,
        attrs: &[(&str, &str)],
    ) -> Span {
        Span {
            trace_id: vec![7; 16],
            span_id: vec![id; 8],
            parent_span_id: parent.map(|p| vec![p; 8]).unwrap_or_default(),
            kind: kind as i32,
            start_time_unix_nano: 1_000,
            end_time_unix_nano: 1_000 + millis * 1_000_000,
            attributes: attrs.iter().map(|(k, v)| kv(k, v)).collect(),
            ..Default::default()
        }
    }

    fn request(groups: Vec<(&str, Vec<Span>)>) -> ExportTraceServiceRequest {
        ExportTraceServiceRequest {
            resource_spans: groups
                .into_iter()
                .map(|(service, spans)| ResourceSpans {
                    resource: Some(Resource {
                        attributes: vec![
                            kv("service.name", service),
                            kv("k8s.namespace.name", "shop"),
                        ],
                        ..Default::default()
                    }),
                    scope_spans: vec![ScopeSpans {
                        spans,
                        ..Default::default()
                    }],
                    ..Default::default()
                })
                .collect(),
        }
    }

    fn edges(graph: &mut ServiceGraph, now_ns: u64) -> Vec<(Key, u64)> {
        let metrics = graph.metrics(now_ns);
        let Some(metric::Data::Sum(sum)) = &metrics[0].data else {
            panic!()
        };
        sum.data_points
            .iter()
            .map(|p| {
                let key = p
                    .attributes
                    .iter()
                    .map(|kv| (kv.key.clone(), as_string(kv.value.as_ref().unwrap())))
                    .collect();
                let Some(number_data_point::Value::AsInt(v)) = p.value else {
                    panic!()
                };
                (key, v as u64)
            })
            .collect()
    }

    fn label(key: &Key, name: &str) -> Option<String> {
        key.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
    }

    #[test]
    fn direct_messaging_database_and_virtual_edges() {
        let mut graph = ServiceGraph::new(ServiceGraphConfig {
            dimensions: vec!["k8s.namespace.name".into()],
            virtual_node_peer_attributes: vec![
                "peer.service".into(),
                "db.namespace".into(),
                "db.system".into(),
            ],
            store_ttl_secs: 10,
            ..Default::default()
        });
        let mut failing = span(SpanKind::Server, 2, Some(1), 30, &[]);
        failing.status = Some(Status {
            code: StatusCode::Error as i32,
            message: String::new(),
        });
        graph.observe(
            &request(vec![
                (
                    "frontend",
                    vec![
                        span(SpanKind::Server, 9, None, 50, &[]),
                        span(SpanKind::Client, 1, Some(9), 40, &[]),
                    ],
                ),
                (
                    "orders",
                    vec![
                        failing,
                        span(SpanKind::Producer, 3, Some(2), 5, &[]),
                        span(
                            SpanKind::Client,
                            4,
                            Some(2),
                            5,
                            &[("db.namespace", "shop"), ("db.system", "postgresql")],
                        ),
                        span(SpanKind::Client, 5, Some(2), 5, &[("db.name", "orders-db")]),
                    ],
                ),
                (
                    "billing",
                    vec![span(SpanKind::Consumer, 6, Some(3), 20, &[])],
                ),
            ]),
            0,
        );
        // Before the TTL only the complete edges are counted.
        let early = edges(&mut graph, S);
        assert_eq!(early.len(), 3);
        let direct = early
            .iter()
            .find(|(k, _)| label(k, "server").as_deref() == Some("orders"))
            .unwrap();
        assert_eq!(label(&direct.0, "failed").as_deref(), Some("true"));
        assert_eq!(label(&direct.0, "connection_type"), None);
        assert_eq!(
            label(&direct.0, "client_k8s.namespace.name").as_deref(),
            Some("shop")
        );
        assert_eq!(
            label(&direct.0, "server_k8s.namespace.name").as_deref(),
            Some("shop")
        );
        assert!(
            early
                .iter()
                .any(|(k, _)| label(k, "connection_type").as_deref() == Some("messaging_system"))
        );
        assert!(
            early
                .iter()
                .any(|(k, _)| label(k, "server").as_deref() == Some("orders-db")
                    && label(k, "connection_type").as_deref() == Some("database"))
        );
        // After it: the root server's caller and the database peer.
        let late = edges(&mut graph, 11 * S);
        assert_eq!(late.len(), 5);
        let user = late
            .iter()
            .find(|(k, _)| label(k, "client").as_deref() == Some("user"))
            .unwrap();
        assert_eq!(label(&user.0, "server").as_deref(), Some("frontend"));
        assert_eq!(
            label(&user.0, "connection_type").as_deref(),
            Some("virtual_node")
        );
        assert_eq!(label(&user.0, "client_k8s.namespace.name"), None);
        assert!(
            late.iter()
                .any(|(k, _)| label(k, "server").as_deref() == Some("shop"))
        );
        let failed = graph.metrics(11 * S);
        assert_eq!(failed[1].name, "traces_service_graph_request_failed_total");
    }

    #[test]
    fn store_limit_and_settings() {
        let mut graph = ServiceGraph::new(ServiceGraphConfig {
            store_max_items: 1,
            ..Default::default()
        });
        graph.observe(
            &request(vec![(
                "a",
                vec![
                    span(SpanKind::Client, 1, None, 1, &[]),
                    span(SpanKind::Client, 2, None, 1, &[]),
                ],
            )]),
            0,
        );
        assert_eq!(graph.dropped(), 1);
        assert!(ServiceGraphConfig::default().validate().is_ok());
        let bad = ServiceGraphConfig {
            histogram_buckets_secs: vec![],
            ..Default::default()
        };
        assert!(bad.validate().is_err());
    }
}
