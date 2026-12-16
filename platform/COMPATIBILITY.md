# Compatibility ledger

This ledger lists the tested protocol and Grafana datasource subsets. Run
`make docker-test`, `make metrics-test` and `make traces-test` for local checks.

Phase 2 adds an authenticated OTLP HTTP gateway. `make gateway-test` verifies an
official SDK against two independently routed upstream Collectors, credential and
tenant-header rejection, route authorization, rate limits and response semantics.
Phase 3 adds remote-write v1 routing and explicit separate backend credentials.
`make tsdb-test` exercises Prometheus 3.15.1, SDK 1.45.2 and Grafana 13.3.0's
bundled Prometheus plugin 13.2.4. See [ADR 0005](docs/adr/0005-authenticated-tenant-gateway.md).

| Interface | Current support | Evidence / limitations |
| --- | --- | --- |
| GET /healthz | HTTP 200 JSON | Process smoke and router tests |
| GET /readyz | 200 ready / 503 unavailable | Pipeline capacity, export health, worker, and drain checks |
| GET /metrics | Self metrics, when the metrics pipeline is enabled | Prometheus text counters/gauges; no query/data-source API |
| Prometheus text scraping | Legacy ASCII-name gauge/counter/untyped and classic histogram/summary components | Real Docker scrape source -> upstream Collector, parser/property tests. Classic distribution reference and replay evidence in [Phase 1](docs/development/phase-1-validation.md#classic-histogram-and-summary-scraping) |
| OTLP metrics HTTP receive/export | Binary protobuf gauge/sum and explicit-bound histogram subset; gzip receive and response decoding | Python SDK 1.45.2 -> Artemis -> Collector 0.164.0 for scalars. Histogram SDK, processing, query and recovery evidence in [Phase 1](docs/development/phase-1-validation.md#otlp-histograms) |
| Agent metrics spool | Optional synced admission and FIFO replay for OTLP/HTTP or scrape-only remote write | SIGKILL, graceful shutdown, torn tail, disk exhaustion, checkpoint and Prometheus replay checks. [Spool contract](docs/adr/0013-agent-metrics-spool.md) |
| Agent metric processing | Exact-name rename, unit and scale, gauge or aligned sum aggregation within a request or scrape | Model and HTTP admission checks, plus processed remote-write replay to Prometheus 3.15.1 after SIGKILL. [Metric rules](docs/agent-metric-processing.md) |
| Prometheus remote write | Metrics backend v1 protobuf/raw Snappy subset | Actual Prometheus 3.15.1 -> authenticated gateway -> durable backend; recovery/validation tests |
| Prometheus query API / PromQL | Metrics backend bounded subset, including float counter functions, classic histogram quantiles, `group`, vector joins, comparisons, set operators, selector time modifiers and ranking | 96 instant and 28 range expressions match Prometheus 3.15.1, alongside five join and three ranking error cases. Grafana verifies counter, histogram quantile, vector join, time modifier and ranking frames with two-tenant isolation. [API guide](docs/metrics-api.md) |
| OTLP gRPC | Metrics, trace and log backends accept binary Export with identity/gzip. Agent metrics and traces can share a gRPC listener. | Backend credentials select tenants. Agent metrics and trace exporters use OTLP/HTTP. See the [metrics SDK validation](docs/development/phase-1-validation.md#metrics-otlp-grpc-validation). |
| OTLP JSON ingestion | Not implemented | HTTP receive requires binary protobuf |
| OTLP traces HTTP | Durable backend with identity/gzip | Tenant authentication, span ID deduplication, replay and exact timestamps. [Trace API](docs/traces-api.md) |
| OTLP logs | Durable HTTP/gRPC backend with metadata projection | SDK 1.45.2, exact event timestamps, correlation metadata and tenant isolation. [Logs API](docs/logs-api.md) |
| Agent logs | Text, JSON and CRI files, node-local Kubernetes discovery, Linux journald and OTLP/HTTP export | TLS forwarding, rotation, structured metadata, Kind DaemonSet replay and Flatcar journald restart. [Agent validation](docs/development/phase-1-validation.md) |
| Agent eBPF events | Process lifecycle, outbound TCP, aggregated socket I/O and UDP DNS through Unix sockets and OTLP/HTTP | Real kernel captures, TLS forwarding, log spool replay and tenant-scoped LogQL. [Phase 4 evidence](docs/development/phase-4-progress.md#scheduled-event-telemetry) |
| Agent traces | OTLP/HTTP protobuf and OTLP/gRPC ingress, OTLP/HTTP export | SDK gzip on both listeners, shared admission, resource processing, head/tail decisions and durable read-back through the TLS gateway. [Trace agent validation](docs/development/agent-traces-validation.md) |
| Loki push / query / LogQL | JSON and raw Snappy protobuf push, bounded stream and label queries, `json`, `logfmt` and named-capture `regexp` stages, and instant/range log counts and byte rates | 31 Loki 3.7.9 query comparisons and Grafana log and metric frames. [Phase 6 evidence](docs/development/phase-6-progress.md) |
| Tempo retrieval / trace data source | Trace ID v1/v2, typed TraceQL search and tag discovery | Grafana 13.3.0 trace ID and search frames and tag discovery for two tenants. Five checks match Tempo 3.1.1. [Phase 5 evidence](docs/development/phase-5-progress.md#traceql-search-and-tag-discovery) |
| Tempo TraceQL metrics | Instant and range count, rate, sum, mean, min, max, histogram and approximate quantiles with scoped grouping and trace exemplars | Twenty query cases matched Tempo 3.1.1. Grafana 13.3.0 returned rate, histogram and quantile frames. [Phase 5 evidence](docs/development/phase-5-progress.md#traceql-metrics) |
| Grafana Service Map | Request and error counters and latency histograms for paired client/server and producer/consumer spans | Prometheus 3.15.1 scraped a tenant-scoped endpoint and Grafana 13.3.0 rendered the edge in Explore. [Phase 5 evidence](docs/development/phase-5-progress.md#grafana-service-map) |
| pprof / Pyroscope data source | CPU, off-CPU, allocation, live-heap, Go goroutine and thread creation pprof plus documented unary Connect operations | Go runtime and Linux eBPF pprof, Pyroscope 2.4.3 graph/diff reference checks, and Grafana 13.3.0 plugin 13.0.8 frames for two tenants. [Phase 7 evidence](docs/development/phase-7-progress.md) |
| eBPF collectors | CPU, blocked off-CPU, process lifecycle, outbound TCP, socket I/O and UDP DNS diagnostics | Colima ARM64 6.8 and Flatcar 6.12 ARM64 and AMD64 guest kernels, with stack, attribution, byte accounting, DNS correlation and loss tests. [Kernel compatibility](docs/ebpf-kernel-compatibility.md) |

## Prometheus scrape subset

Accept `text/plain` using the legacy text grammar: ASCII metric/label names, UTF-8
label values with backslash, double-quote, and newline escaping, gauge/counter/untyped
values, classic histogram/summary components, and optional positive epoch-millisecond timestamps. Unspecified type becomes
gauge. Untimestamped values use one scrape timestamp. Counter becomes cumulative
monotonic OTLP Sum with unknown start time (zero). NaN/Inf values are preserved.

Classic distributions retain their scalar series names and labels. Histogram
`_bucket` and distribution `_count` become cumulative monotonic sums. Distribution
`_sum` and summary quantile samples become gauges, preserving sums that decrease
when observations are negative. Bucket samples require a numeric non-NaN `le`;
summary samples require a `quantile` between zero and one. Boundary label spelling
is preserved, without Prometheus 3's canonical-number rewriting. Each component
counts toward sample and series budgets and follows normal filtering, processing,
relabeling and optional spool admission. The scraper does not reconstruct a
composite histogram or validate consistency across a complete family.

Bodies must end in newline. Duplicate samples/labels, late/duplicate TYPE metadata,
invalid escapes, quoted UTF-8 names, OpenMetrics, negative/zero
explicit timestamps, reserved `__` labels, or source `job`/`instance` labels reject
the entire scrape. Conflicting source job and instance labels fail validation.
Per-target `metric_relabel_configs` apply after adding job and instance and before
filtering and cardinality accounting. The supported actions are `replace`,
`keep`, `drop`, `labelkeep`, `labeldrop`, `labelmap`, `hashmod`,
`keepequal`, `dropequal`, `lowercase` and `uppercase`. Rules run in order with anchored
patterns and capture replacements. `replace` accepts a fixed target label,
capture templates such as `rack_${1}`, or `__name__` for metric renaming.
Invalid expanded names skip the replacement. Overlong names reject the scrape.
Each target accepts up to 16 rules. Duplicate
series after relabeling and oversize expanded labels reject the scrape.
`hashmod` requires a positive unsigned 64-bit modulus and uses the final eight
MD5 bytes in big-endian order, matching Prometheus. `labelmap` copies labels
from a snapshot taken before the rule. Generated names must pass the agent's
label validation. Equality actions compare concatenated source values with
the target value, treating missing labels as empty strings.
Case conversion uses simple Unicode character mappings. Temporary reserved
labels and UTF-8 label names remain outside this subset. The reference fixture
uses Prometheus's legacy name validation.
[Relabeling validation](docs/development/phase-1-validation.md#additional-scrape-relabel-actions)
Target discovery relabeling, scrape `up` synthesis and cross-request aggregation
remain open. Within-request aggregation is described in the [metric rules](docs/agent-metric-processing.md).

Set `metrics.exporter_protocol = "prometheus_remote_write"` and point
`exporter_url` at the receiver's write path to forward scraped scalar samples
as remote-write 1.0 protobuf with raw Snappy. This scrape-only mode serves health
and self metrics and disables `/v1/metrics` intake. It preserves sample values,
sorts labels, omits empty label values and writes Unix timestamps at millisecond
precision. The exporter uses the existing bounded volatile queue and finite
retries, or the optional durable spool. Classic distribution components use float
series. Stale-marker synthesis, metadata, native histograms and remote-write 2.0
remain outside the sender subset.

## OTLP metrics subset

This section describes the agent. The metrics backend has a distinct durable
OTLP gauge/cumulative-sum/cumulative-histogram subset and explicit label projection described in
[the backend API guide](docs/metrics-api.md#otlp-metrics-mapping). The agent is
volatile by default, with optional durable admission, and accepts some records,
such as delta sums/exemplars, that this backend
explicitly rejects. Passing the SDK gauge/cumulative-counter flow does not imply
every agent-supported record is accepted by every backend.

POST `/v1/metrics` requires `application/x-protobuf`. Content-Encoding may be absent,
identity, or gzip. Compressed and decoded bytes have independent limits. Success is
HTTP 200 with ExportMetricsServiceResponse and unset partial_success. Empty protobuf
requests succeed. Errors use the code/message portion of the standard google.rpc.Status
wire format, without details. Unsupported media/encoding returns 415; malformed or
unsupported data 400; limits 413; body timeout 408; series budget 429; full/draining/
inflight budget 503. There is no inbound partial admission: configured filters are
intentional processing, then all retained points enter the buffer together or none do.

Gauge and delta/cumulative Sum support integer/double points, nonzero timestamps,
start <= end, flags 0/1, up to 8 validated exemplars, and up to 32 unique scalar
attributes per list. Scalar strings/bytes and keys are <=256 bytes, names <=256,
descriptions <=1024, units <=64. Resource/scope/schema metadata is preserved; canonical
identity ignores attribute ordering. Explicit processing rules can rename, scale
and aggregate accepted points.

Explicit-bound Histogram accepts delta/cumulative temporality, up to 1024 buckets
per point, strictly increasing finite boundaries, bucket counts whose checked sum
equals count, and optional sum/min/max. Count-only distributions may omit both
bucket arrays. Bounds/count shape, times, flags, attributes and exemplars are
validated before filters. Histograms retain their OTLP form through export and
spooling. One distribution point counts as one agent sample and series, while
encoded bytes account for the buckets. Rename, unit/scale and aligned `sum`
aggregation are supported by [metric processing](docs/agent-metric-processing.md).

Exponential histogram, summary, nested array/map attributes, profile
string-table references, and resource entity references are unsupported. Unsupported
records reject the whole request even if a filter would remove them. Unknown protobuf
fields follow Prost's normal discard behavior. OTLP JSON is unsupported. Optional
gRPC intake and durable buffering have [SDK and replay evidence](docs/development/phase-1-validation.md#metrics-otlp-grpc-validation).
Use the gateway for authenticated TLS ingress.

Export uses the exact URL, protobuf, verified HTTPS or explicit local HTTP, and bounded
replies. Connection/transport failures and 429/502/503/504 retry within budgets; other
permanent responses do not. Retry-After seconds/date are honored or the batch is
abandoned when outside budget. Downstream partial success is counted and never
retried. Duplicates are possible on ambiguous retries. See
[ADR 0004](docs/adr/0004-metrics-agent-pipeline.md).

## Agent traces

Enable `[traces]` to receive binary OTLP on `/v1/traces`. Set `grpc_bind` for a
separate OTLP/gRPC listener. Both accept identity and gzip and share the same
predecode request budget. Keep ingress on loopback or set
`allow_remote_ingress = true` for a trusted private listener.

The resource processor sets string attributes and removes named keys before
the exact service allowlist and span name filter. Head sampling uses the lower
64 trace ID bits with a parts-per-million threshold. An optional tail policy
waits from the first accepted fragment for that trace. It retains a trace on
matching error status, minimum observed duration, or fallback sample rate.
Later fragments reuse the cached decision until its TTL expires. Trace IDs
should be uniformly distributed for the configured sampling rate to hold.

The sampler is local to one agent. Route all fragments of a trace to the same
agent for a shared decision. Pending frames, queued frames and in-flight export
share the item and byte limits. Tracked trace IDs include pending and cached
decisions. An over-budget submission returns HTTP 503 or gRPC UNAVAILABLE
without admitting any of its spans. A successful response acknowledges
admission or configured filtering and sampling. Admission uses memory by
default. With `spool_dir`, the agent syncs admitted spans before returning
success and restores the tail window, decisions and queued frames on restart.
Graceful shutdown decides pending traces and attempts to drain selected spans
within the shutdown deadline. Unsent durable frames remain queued across
restarts. See the [example config](configs/agent.traces.toml) and
[trace spool operations](OPERATIONS.md#trace-spool).

## Agent file logs

Enable `[logs]` and configure up to eight `[[logs.file]]` sources by absolute
path. On Linux/macOS the final filename must be a regular file, not a symlink;
parent directories remain trusted. Each source has a configured name emitted as `service.name`. The reader
starts at the end unless `from_beginning = true`. It reads complete newline-ended
records, follows rename rotation and resumes from zero when it observes
truncation. Plain text and newline-delimited JSON objects are supported. JSON
lines retain the original body, with selected top-level scalar fields exported
as `json.*` attributes. `include` and `exclude` match literal substrings. Oversize,
invalid UTF-8 and malformed JSON records are counted and discarded.

For a configured Kubernetes container log file, set `format = "cri"`.
The parser reads RFC 3339 nanosecond timestamps and stdout/stderr tags, joins
partial fragments per stream, and emits `log.iostream`. Configure at least
16,512 line bytes to fit containerd's 16 KiB fragments plus their headers.
The assembled message is subject to the same line limit. Use
`max_line_bytes = 32768` and `batch_records = 8` for messages up to 32 KiB.
Use `[logs.kubernetes]` on Linux for bounded node-local discovery of kubelet
CRI files. It derives namespace, pod, UID, container and restart number from
the kubelet path and accepts the node name from an environment variable.
The [DaemonSet profile](deploy/kubernetes/README.md#node-local-pod-logs)
mounts the logs read-only and preserves the spool on node storage.

On native Linux with `/usr/bin/journalctl`, an explicit `[[logs.journal]]`
source follows one exact systemd service. It exports the message and timestamp,
with unit and priority attributes. `from_beginning` controls retained-history
backfill, and the same literal filters apply to the message. On a reader
disconnect, the running agent resumes after the last parsed cursor. Enable
the log spool to recover that cursor after process restart. Grant the service journal read permissions before enabling
the source. The Distroless runtime images do not ship `journalctl`. See the
[Flatcar setup](deploy/flatcar/README.md#native-systemd-installation).

The worker sends one bounded batch at a time as OTLP/HTTP protobuf. The default
limit is 32 records of up to 8 KiB per line. Files hold unread data while an export
is in flight. Each delivery attempt uses up to three HTTP requests on transient
errors. With `spool_dir`, the worker saves the encoded batch and its cursor
before export and retains it across retries and restart. A final partial line
waits for a newline.
Readiness includes the configured sources and last export outcome. Log counters
are exposed at `/logs/metrics`. See the [spool operations](OPERATIONS.md#log-spool)
and [example config](configs/agent.logs.toml).

## Health and version semantics

Health JSON includes status, service, version, `milestone: "phase-1"`, and
telemetry_enabled. That flag reflects whether `[metrics]` is configured. Without a
pipeline, `/metrics` and `/v1/metrics` return 404. Readiness starts optimistic once
the worker exists; it does not probe downstream. Failed export makes it false until
a later batch succeeds. Health stays live while downstream is unavailable. HEAD is
supported on health GET routes; unsupported methods return 405 and unknown routes
404. On Unix the agent accepts `SIGHUP` for
[processing rule changes](OPERATIONS.md#reload-agent-processing-rules).
Health payloads remain an initial internal API.

Record exact upstream component versions, fixtures, commands, deviations, and test
results when adding support. Passing a few queries must never be called full PromQL
or LogQL conformance. No MetricsQL extensions are implemented.
