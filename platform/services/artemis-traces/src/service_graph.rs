use std::{collections::BTreeMap, fmt::Write};

use crate::{
    engine::attribute,
    model::{self, Entry, SpanId, TraceId},
};

const BUCKETS: [u64; 8] = [
    100_000_000,
    200_000_000,
    400_000_000,
    800_000_000,
    1_600_000_000,
    3_200_000_000,
    6_400_000_000,
    12_800_000_000,
];

type Key = (TraceId, SpanId);
type Traces = BTreeMap<TraceId, BTreeMap<SpanId, Entry>>;

#[derive(Default)]
pub(crate) struct Graph {
    waiting: BTreeMap<Key, Vec<SpanId>>,
    metrics: Metrics,
    /// With replication, the traces this ingester counts: those it is the
    /// first owner of, so each edge is counted by one ingester.
    owner: Option<TraceFilter>,
}

/// Which traces an ingester answers or counts for (replication).
pub(crate) type TraceFilter = std::sync::Arc<dyn Fn(&TraceId) -> bool + Send + Sync>;

#[derive(Clone, Default)]
pub(crate) struct Metrics {
    edges: BTreeMap<Edge, Counts>,
    dropped: u64,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Edge {
    client: String,
    client_namespace: String,
    server: String,
    server_namespace: String,
    kind: &'static str,
}

#[derive(Clone, Default)]
struct Counts {
    requests: u64,
    errors: u64,
    client: Histogram,
    server: Histogram,
}

#[derive(Clone, Default)]
struct Histogram {
    sum_ns: u128,
    bins: [u64; BUCKETS.len()],
}

impl Histogram {
    fn observe(&mut self, entry: &Entry) {
        let duration = entry.span.end_time_unix_nano - entry.span.start_time_unix_nano;
        self.sum_ns += u128::from(duration);
        let index = BUCKETS.partition_point(|&bound| bound < duration);
        if let Some(bin) = self.bins.get_mut(index) {
            *bin += 1;
        }
    }
}

fn parent(entry: &Entry) -> Option<SpanId> {
    matches!(entry.span.kind, 2 | 5)
        .then(|| model::id::<8>(&entry.span.parent_span_id).ok())
        .flatten()
}

impl Graph {
    pub(crate) fn from_traces(traces: &Traces, owner: Option<TraceFilter>) -> Self {
        let mut graph = Self {
            owner,
            ..Self::default()
        };
        for (trace_id, trace) in traces {
            if !graph.counts(trace_id) {
                continue;
            }
            for entry in trace.values() {
                if let Some(parent) = parent(entry)
                    && !trace.contains_key(&parent)
                {
                    graph
                        .waiting
                        .entry((*trace_id, parent))
                        .or_default()
                        .push(entry.span_id);
                }
            }
        }
        graph
    }

    pub(crate) fn insert(
        &mut self,
        trace: &BTreeMap<SpanId, Entry>,
        entry: &Entry,
        max_edges: usize,
    ) {
        if !self.counts(&entry.trace_id) {
            return;
        }
        let key = (entry.trace_id, entry.span_id);
        if let Some(waiting) = self.waiting.remove(&key) {
            for span in waiting {
                if let Some(child) = trace.get(&span) {
                    self.observe(entry, child, max_edges);
                }
            }
        }
        if let Some(parent) = parent(entry) {
            if let Some(client) = trace.get(&parent) {
                self.observe(client, entry, max_edges);
            } else {
                self.waiting
                    .entry((entry.trace_id, parent))
                    .or_default()
                    .push(entry.span_id);
            }
        }
    }

    pub(crate) fn prune(&mut self, traces: &Traces) {
        self.waiting.retain(|(trace, _), spans| {
            if let Some(entries) = traces.get(trace) {
                spans.retain(|span| entries.contains_key(span));
                !spans.is_empty()
            } else {
                false
            }
        });
    }

    pub(crate) fn counts(&self, trace: &TraceId) -> bool {
        self.owner.as_ref().is_none_or(|owner| owner(trace))
    }

    pub(crate) fn owner(&self) -> Option<TraceFilter> {
        self.owner.clone()
    }

    pub(crate) fn snapshot(&self) -> Metrics {
        self.metrics.clone()
    }

    fn observe(&mut self, client: &Entry, server: &Entry, max_edges: usize) {
        let kind = match (client.span.kind, server.span.kind) {
            (3, 2) => "",
            (4, 5) => "messaging_system",
            _ => return,
        };
        let service = |entry| {
            attribute(entry, true, "service.name")
                .filter(|name| !name.is_empty() && name.len() <= 256)
        };
        let (Some(client_name), Some(server_name)) = (service(client), service(server)) else {
            return;
        };
        let namespace = |entry| attribute(entry, true, "service.namespace").unwrap_or("");
        let (client_namespace, server_namespace) = (namespace(client), namespace(server));
        if client_namespace.len() > 256 || server_namespace.len() > 256 {
            return;
        }
        let key = Edge {
            client: client_name.into(),
            client_namespace: client_namespace.into(),
            server: server_name.into(),
            server_namespace: server_namespace.into(),
            kind,
        };
        let full = self.metrics.edges.len() >= max_edges;
        let edge = match self.metrics.edges.entry(key) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) if !full => {
                entry.insert(Counts::default())
            }
            _ => {
                self.metrics.dropped += 1;
                return;
            }
        };
        edge.requests += 1;
        edge.errors += u64::from([client, server].iter().any(|entry| {
            entry
                .span
                .status
                .as_ref()
                .is_some_and(|status| status.code == 2)
        }));
        edge.client.observe(client);
        edge.server.observe(server);
    }
}

impl Metrics {
    pub(crate) fn exposition(&self) -> String {
        let mut output = String::from(concat!(
            "# TYPE traces_service_graph_request_total counter\n",
            "# TYPE traces_service_graph_request_failed_total counter\n",
            "# TYPE traces_service_graph_request_client_seconds histogram\n",
            "# TYPE traces_service_graph_request_server_seconds histogram\n",
            "# TYPE artemis_trace_graph_dropped_pairs_total counter\n",
        ));
        let _ = writeln!(
            output,
            "artemis_trace_graph_dropped_pairs_total {}",
            self.dropped
        );
        for (edge, counts) in &self.edges {
            let mut labels = format!(
                "client=\"{}\",server=\"{}\",connection_type=\"{}\"",
                escape(&edge.client),
                escape(&edge.server),
                edge.kind,
            );
            for (key, value) in [
                ("client_service_namespace", &edge.client_namespace),
                ("server_service_namespace", &edge.server_namespace),
            ] {
                if !value.is_empty() {
                    let _ = write!(labels, ",{key}=\"{}\"", escape(value));
                }
            }
            let _ = writeln!(
                output,
                "traces_service_graph_request_total{{{labels}}} {}",
                counts.requests
            );
            let _ = writeln!(
                output,
                "traces_service_graph_request_failed_total{{{labels}}} {}",
                counts.errors
            );
            for (side, histogram) in [("client", &counts.client), ("server", &counts.server)] {
                let mut cumulative = 0;
                let name = format!("traces_service_graph_request_{side}_seconds");
                for (bound, count) in BUCKETS.into_iter().zip(histogram.bins) {
                    cumulative += count;
                    let _ = writeln!(
                        output,
                        "{name}_bucket{{{labels},le=\"{}\"}} {cumulative}",
                        bound as f64 / 1e9
                    );
                }
                let _ = writeln!(
                    output,
                    "{name}_bucket{{{labels},le=\"+Inf\"}} {}",
                    counts.requests
                );
                let _ = writeln!(output, "{name}_count{{{labels}}} {}", counts.requests);
                let _ = writeln!(
                    output,
                    "{name}_sum{{{labels}}} {}.{:09}",
                    histogram.sum_ns / 1_000_000_000,
                    histogram.sum_ns % 1_000_000_000
                );
            }
        }
        output
    }
}

pub(crate) fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}
