# Traces service

`artemis-traces` accepts binary OTLP traces over HTTP and gRPC. Retained spans
become visible after a successful WAL commit. A separate HTTP listener serves
health, readiness and process counters.

Build with `cargo build --release --locked -p artemis-traces`. Copy
`configs/traces.example.toml` to `configs/traces.toml`. Generate a random bearer
token, feed it to `artemis-traces --hash-token` on stdin and put the resulting
verifier in the config. Set a separate read credential for Grafana if it shares
the service with exporters. Start with
`target/release/artemis-traces --config configs/traces.toml`.

| Listener | Default | Routes |
| --- | --- | --- |
| HTTP | `127.0.0.1:9011` | `POST /v1/traces`, trace lookup, search, graph and `/api/echo` |
| gRPC | `127.0.0.1:4317` | `opentelemetry.proto.collector.trace.v1.TraceService/Export` |
| Admin HTTP | `127.0.0.1:9012` | `GET /healthz`, `GET /readyz`, `GET /metrics` |

Use `Authorization: Bearer <token>` with HTTP and `authorization` metadata
with gRPC. Each credential maps to a single tenant and read/write permission.
An optional `X-Scope-OrgID` must equal that tenant. Send OTLP/HTTP with
`Content-Type: application/x-protobuf` and optional `Content-Encoding: gzip`.
gRPC supports identity and gzip. Plain HTTP and gRPC listeners default to
loopback. Remote listeners require an explicit config opt-in and should sit
behind private network or authenticated TLS infrastructure. Keep admin private.

## Writes and recovery

A write validates the batch, applies the configured trace-ID sampling rate,
deduplicates identical spans, then fsyncs the retained new data before returning
success. The service returns a failure for malformed input, conflicting span
identities, spans older than the retention floor, or exhausted resource limits.
Profile-only dictionary references are ignored with a warning and zero rejected
spans. Sampling is an intentional policy and has a separate counter. An expired
client or server deadline can leave delivery ambiguous after the commit starts.
Retry with the same trace and span IDs and identical data.

The wire request and decoded message are capped at 1 MiB by default. HTTP body
reads have a deadline. The gRPC transport also applies that configured duration
to the full RPC. HTTP and gRPC share global and per-tenant admission. A blocking
commit keeps its slot even after an RPC times out. A failed storage write makes
the service unready. Use `--healthcheck` to check the configured readiness listener.
Use `--compact` with the service stopped to checkpoint and prune. Restart replays
the manifest and WAL and applies the current retention cutoff. See
[ADR 0010](adr/0010-trace-journal-and-selective-indexing.md).

## Query subset

Use a tenant's read token for these routes.

| Route | Response |
| --- | --- |
| `GET /api/echo` | Grafana Tempo datasource health probe |
| `GET /api/traces/<32-hex-id>` | Tempo JSON with `batches`, or `application/protobuf` with that `Accept` header |
| `GET /api/v2/traces/<32-hex-id>` | Tempo trace response envelope around the retained spans |
| `GET /api/search` | JSON trace summaries for a bounded TraceQL selector |
| `GET /api/search/tags`, `GET /api/v2/search/tags` | Discovered tag names, grouped by scope in v2 |
| `GET /api/search/tag/<tag>/values`, `GET /api/v2/search/tag/<tag>/values` | Discovered values, including type in v2 |
| `GET /api/metrics/query_range`, `GET /api/metrics/query` | TraceQL time series or instant aggregates |
| `GET /api/service-graph/metrics` | Prometheus text gauges for retained client/server pairs, errors and server duration sum |
| `GET /api/service-graph/prometheus` | Opt-in Prometheus counters and latency histograms for Grafana Service Map |

Trace ID lookup returns all retained spans for the ID. With optional Unix-second
`start` and `end` it reads only the stored blocks within an hour of that range,
which is faster and may leave out spans of a trace that lasts longer. JSON uses base64 span and trace IDs and represents
non-finite doubles with the protobuf JSON strings. The v2 JSON trace envelope
uses `trace.resourceSpans`. Use protobuf to preserve exact floating-point bit patterns.
The lookup is complete for the current retained data. A trace can still receive
more spans after it is read.

Search accepts `q`, `start`, `end`, `limit` and `spss`. The default `q={}` matches any
retained span. For example, URL-encode
`{ resource.service.name = "checkout" && span.http.route = "/orders" }`
as the `q` parameter. Predicates must all match one span and its resource. Time
bounds select spans whose interval overlaps the query. The default limit is 20,
with a maximum of 1,000. The service returns matches in trace ID order and
summarizes the full retained trace. Strings use JSON escapes. Attribute
predicates support strings, integers, finite floats and booleans. The span
intrinsics `name`, `duration`, `status`, and `kind` also accept a `span:`
prefix, and `statusMessage` holds the status message. Equality and
inequality work on all supported types. Ordered comparisons work on numbers
and duration. `=~` and `!~` take a regular expression anchored to the whole
value, as in Tempo; `!= nil` and `= nil` test whether an attribute is present.
Conditions combine with `&&` and `||`, and parentheses group them. A trailing
`| select(a, b)` names extra attributes to return. Structural chains
`{A} >> {B}` (B has an ancestor matching A) and `{A} > {B}` (B's parent
matches A) work in search and metrics, up to 8 selectors; the results are
the last selector's spans. For example:

```traceql
{ resource.service.name = "checkout" && status = error && duration >= 100ms }
{ (kind = server || kind = consumer) && span.http.route =~ "/orders/.*" } | select(resource.service.version)
```

Each trace carries Tempo's `spanSet` and `spanSets`: up to `spss` (default 3)
matched spans, each with its ID, name, start, duration and the attributes the
query compared or selected, plus `matched`, the number of matching spans
found. `serviceStats` counts spans and error spans per service across the
whole trace. Only equality on an indexed attribute outside an `||` group uses
the selective index.

Tag discovery accepts the same selector as `q`, along with `start`, `end`,
`limit` and `maxStaleValues`. Name discovery accepts `scope=resource`,
`scope=span` or `scope=intrinsic`. Use a scoped identifier such as
`resource.service.name` or `span.http.status_code` for v2 values.
The service caps each discovery scope at 1,000 results and applies the same
scan budget and selective indexes as trace search. A positive
`maxStaleValues` ends discovery after that many consecutive matching spans
add no new values. Event, link and instrumentation attributes are outside
this subset.

Use Grafana's Tempo datasource in HTTP mode with the traces HTTP URL and a
secure `Authorization` header. Tests cover datasource health, trace-by-ID frames,
HTTP trace search frames and tag discovery through the Grafana datasource
proxy. Streaming and span pruning remain separate work.
[Tempo search API](https://grafana.com/docs/tempo/latest/api_docs/).

### TraceQL metrics

Append an aggregation to the same span selector used for search. These
queries operate on retained spans and use the configured trace search indexes.

```traceql
{ resource.service.name = "checkout" } | rate() by (span.http.status_code)
{ resource.service.name = "checkout" && status = error } | avg_over_time(span:duration)
{ resource.service.name = "checkout" } | quantile_over_time(span:duration, .5, .95, .99)
{ resource.service.name = "checkout" } | histogram_over_time(span:duration) by (span.http.status_code)
```

`rate()` and `count_over_time()` count matching spans. Rate divides the count
by the interval in seconds. `sum_over_time`, `avg_over_time`, `min_over_time`,
and `max_over_time` take a numeric attribute or span duration. Span duration
results use seconds. The optional `by (...)` clause accepts up to five scoped
attributes.

`histogram_over_time` emits one `__bucket` series per occupied power-of-two
bucket. Counts are per bucket. `quantile_over_time` accepts multiple fractions
from 0 to 1 and emits one `p` series per fraction. Quantiles are approximate and
use the same bucket interpolation as Tempo 3.1.1. Both functions support span
duration and integer attributes, with up to four grouping attributes. Span
durations are bucketed in nanoseconds and returned in seconds. Values below
2 (2 ns for durations), missing attributes and float attributes are skipped.

Both endpoints accept `q` or `query`, and `start` and `end` in Unix seconds,
Unix nanoseconds or RFC3339. `since` sets the default range when `start` is
absent. Range queries also accept `step` in seconds or as a duration and
return samples keyed by the start of each bucket, as Tempo 2.8 keys them;
each bucket holds span starts in `[t, t + step)`. They align the range to the
step and include the bucket before the aligned start. Series labels name each
grouping attribute as the query wrote it (`name`, `span:name`,
`resource.service.name`). Instant queries aggregate span starts in
`[start, end)`. Empty buckets
return zero for count, rate, histogram and quantiles and are omitted for sum,
average, min and max. Histogram and quantile queries require at least one
observation in the window to emit a series.

The service bounds the span scan, group labels, series, buckets and total
samples. Use `maxSeries` to request a lower series limit and `exemplars`
to set the range response's trace-link budget. Artemis returns up to one
trace exemplar per populated series bucket and caps the total at 1,024.
Aggregations use the spans retained by the backend's sampling policy.
Comparison pipelines and extrapolation for sampled spans remain outside this
subset. [Tempo metrics functions](https://grafana.com/docs/tempo/latest/metrics-from-traces/metrics-queries/functions/).

### Grafana Service Map

Set `service_graph_enabled = true` in the trace backend config. Each accepted
client/server or producer/consumer parent-child pair updates request and error
counters and two latency histograms. An error status on either span counts as
one failed request. Labels include `client`, `server`, `connection_type` and
the available `service.namespace` values. Retries with identical span IDs add
no observations. The generator uses retained, sampled spans and pairs in either
arrival order while both sides are available. Virtual and database edges are
outside this subset.

Prometheus scrapes the running counters with a tenant read token. Keep the
Prometheus data source tenant-scoped, since the scrape response carries only
the tenant selected by that token and the samples carry service labels.

```yaml
scrape_configs:
  - job_name: artemis-service-graph
    scheme: https
    metrics_path: /api/service-graph/prometheus
    authorization:
      credentials_file: /run/secrets/artemis-traces-read-token
    static_configs:
      - targets: [traces.example.org]
```

In Grafana, link that Prometheus datasource in the Tempo datasource's **Service
graph** setting. For provisioned datasources, set
`jsonData.serviceMap.datasourceUid` to the Prometheus datasource UID. Open the
Tempo datasource in Explore and select **Service Map**.
[Grafana Service Map setup](https://grafana.com/docs/tempo/latest/metrics-from-traces/service_graphs/enable-service-graphs/).

The scrape copies the current edge metrics and formats them outside the storage
lock. It reads no retained traces.
Prometheus stores the time series history. Artemis counters reset when the
process restarts. An unmatched retained child can still pair with its parent
when the parent arrives after restart. `limits.max_graph_edges` caps edge label
sets per tenant at 256 by default. Pairs for additional label sets increment
`artemis_trace_graph_dropped_pairs_total` while existing edges continue to count.
The retained-span gauges are available separately at `/api/service-graph/metrics`.

Run `make traces-test` for the SDK, gateway, Grafana, Prometheus and Linux recovery fixtures.

## Span metrics

`[apm]` makes metrics from the spans of one tenant, as Alloy's
`otelcol.connector.spanmetrics` does, and sends them every flush as OTLP to a
metrics backend. Pointed at artemis-metrics with `[otlp] projection =
"alloy"`, they are stored under the names and labels the hub stores
(`traces_span_metrics_calls_total`, `traces_span_metrics_duration_seconds_*`,
`otel_scope_name="spanmetricsconnector"`).

```toml
[apm]
tenant = "hub"
metrics_endpoint = "http://127.0.0.1:9009/v1/metrics"   # artemis-metrics OTLP
token_env = "ARTEMIS_APM_TOKEN"     # bearer token of the metrics tenant
flush_interval_secs = 5

[[apm.span_metrics]]                # the hub's "apm" connector
namespace = "traces.span.metrics"
dimensions = ["k8s.cluster.name", "k8s.namespace.name", "artemis.project",
  "deployment.environment.name", "service.version", "http.response.status_code",
  "http.status_code"]
histogram_buckets_secs = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1, 2, 5, 10]
cardinality_limit = 10000
expiration_secs = 600

[[apm.span_metrics]]                # the hub's "errors" connector
namespace = "traces.errors"
dimensions = ["k8s.cluster.name", "artemis.project", "artemis.error.message", "http.status_code"]
histogram_buckets_secs = []         # no duration histogram
cardinality_limit = 3000
expiration_secs = 600
errors_only = true
error_message_attribute = "artemis.error.message"
error_message_max_bytes = 200
```

How a series is made:

- Every series is keyed by `service.name`, `span.name`, `span.kind` and
  `status.code`, then each dimension that has a value. A dimension is looked
  up in the span's attributes, then the resource's.
- Each series has a cumulative call counter and, unless the buckets are
  empty, a duration histogram in seconds (upper bounds inclusive). The
  resource is empty, as the hub's `keep_keys(attributes, [])` leaves it.
- `errors_only` keeps only spans with an error status.
  `error_message_attribute` copies the status message, cut to
  `error_message_max_bytes` at a character boundary, into that dimension.
- Past `cardinality_limit`, new combinations count in one series labelled
  `otel.metric.overflow="true"`. A series not updated for `expiration_secs`
  is no longer sent.
- Spans count when the request arrives, beside storage, so sampling and
  duplicate spans do not change the metrics. The state is in memory: a
  restart starts the counters again, as a restarted collector does.
- A failed send loses nothing: the next flush sends the cumulative values
  again. `/metrics` counts `artemis_traces_apm_exports_total` and
  `artemis_traces_apm_export_failures_total`.

### Service graph metrics

`[apm.service_graph]` adds the metrics of Alloy's servicegraph connector,
sent in the same flush (scope `traces_service_graph`). The hub's settings:

```toml
[apm.service_graph]
dimensions = ["k8s.cluster.name", "k8s.namespace.name", "artemis.project", "deployment.environment.name"]
virtual_node_peer_attributes = ["peer.service", "db.namespace", "db.name", "service.peer.name",
  "server.address", "net.peer.name", "db.system.name", "db.system"]
store_ttl_secs = 10
store_max_items = 10000
# database_name_attribute = "db.name", histogram_buckets_secs = Alloy's
# 0.002 … 15 s, expiration_secs and cardinality_limit as for span metrics
```

- A client span (key: its trace and span id) and the server span whose
  parent it is make one edge; producer and consumer spans make a
  `connection_type="messaging_system"` edge. A client span carrying
  `database_name_attribute` is a `database` edge on its own.
- Each edge counts in `traces_service_graph_request_total`, in
  `…_request_failed_total` when either span has an error status, and in the
  `…_request_client_seconds` and `…_request_server_seconds` histograms.
  Labels: `client`, `server`, `connection_type` (left out for a direct edge),
  `failed`, and `client_<dimension>` / `server_<dimension>` from the side
  that carries it.
- Half an edge waits `store_ttl_secs`. After that it becomes a
  `virtual_node` edge: a root server span is called by `user`, and a client
  span calls its first peer attribute (else `unknown`), with 0 s for the
  missing side. Other half edges are dropped.
- Alloy turns half edges into virtual ones only when later spans arrive.
  Artemis also does it at each flush, so a quiet service's last calls are not
  held back until the next request.
- Spans of one trace must reach the same artemis-traces instance, as they
  must reach the same collector on the hub (where alloy-lb routes by trace id).

## Redaction

`[redact]` removes and masks secrets in every tenant's spans before they are
stored or counted by `[apm]`, as the hub's collector does
(`otelcol.processor.transform "sanitize"`). With the hub's rules:

```toml
[redact]
drop_resource_attributes = ["process.command_args", "process.command_line"]
drop_span_attributes_matching = "(?i).*(authorization|cookie|password|passwd|secret|token|api[_.-]?key).*"

[[redact.replace]]
target = "span_attribute"            # span_attribute, event_attribute or status_message
attribute = "db.query.text"
pattern = "'[^']*'"
replacement = "'?'"

[[redact.replace]]
target = "status_message"            # takes no attribute
pattern = "(?i)(bearer\\s+|password[=: ]+|passwd[=: ]+|token[=: ]+|secret[=: ]+|api[_-]?key[=: ]+)[^\\s,;\"']+"
replacement = "${1}[REDACTED]"
```

The hub also masks numbers and quoted strings in `db.query.text` and
`db.statement`, values in `url.query` and `url.full`, and secrets in the
`exception.message` and `exception.stacktrace` event attributes;
`tests/hub-compare/apm_compare.py` holds the full list.

- Rules run in order. A replacement touches only string values, as OTTL's
  `replace_pattern` does; `$1` and `${1}` name capture groups.
- Patterns use Rust's regex syntax, which accepts the hub's patterns. One
  difference: `\b` is Unicode-aware, so a number next to a non-ASCII letter
  is not a separate word as it is in Go.
- `artemis_traces_redacted_values_total` counts removed attributes and
  changed values.
- Only what the rules name is touched. With the hub's rules a secret in a
  Redis `db.statement` (`GET session:<secret>`) is kept, on the hub and here.

