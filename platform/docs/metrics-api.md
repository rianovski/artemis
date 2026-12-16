# Metrics service: implemented subset

The documented subset has Prometheus reference and Grafana datasource tests.
This does not establish full compatibility or production readiness.
Its independent data/admin listeners default to
`127.0.0.1:9009` and `127.0.0.1:9010`. Configure separate read/write bearer keys,
or a read_write key for local development. Generate at least 32 random bytes
with a cryptographic secret generator and pass the resulting printable token
to `artemis-metrics --hash-token` through stdin; keep the token out of shell
history. Put only the verifier in a private config based on
`configs/metrics.example.toml`. `configs/metrics.toml` and `data/` are ignored.

```sh
cargo run --locked -p artemis-metrics -- --config configs/metrics.toml --check-config
cargo run --locked -p artemis-metrics -- --config configs/metrics.toml
```

The data directory is created private (0700), and existing permissive directories
are rejected. One process owns a journal at a time. The `metrics-runtime` Docker
target requires a mounted `/etc/artemis/metrics.toml`, a writable private volume
under `/var/lib/artemis`, and `data_dir` pointing inside that volume. No working
credential or real config is baked into the image. Use the authenticated TLS
gateway for public ingress; remote backend binds require explicit opt-in and
a trusted private network.

## Write and authority

`POST /api/v1/write`: protobuf `prometheus.WriteRequest`, raw Snappy block,
`Content-Encoding: snappy`, `Content-Type: application/x-protobuf` (optionally
`proto=prometheus.WriteRequest`), `X-Prometheus-Remote-Write-Version: 0.1.0`.
The same route takes remote write 2.0 (`io.prometheus.write.v2.Request`,
`Content-Type: application/x-protobuf;proto=io.prometheus.write.v2.Request`,
`X-Prometheus-Remote-Write-Version: 2.0.x`, raw Snappy): label references are
resolved through the request's symbol table (whose first entry must be
empty) and per-series metadata becomes metric metadata. Created timestamps
are ignored, as the specification allows. A 2.0 write answers 204 with
`X-Prometheus-Remote-Write-Samples-Written` and zero
`…-Histograms-Written`/`…-Exemplars-Written`; native histograms and
exemplars reject the request as in 1.0, and a reference outside the symbol
table or an odd label list returns 400.
No query parameters. A 204 follows successful journal fsync and memory publication.
Identical timestamp/value retries return 204 without appending a second record.
Conflicting values or any malformed item reject the entire request with 400.
Finite capacity returns 429; uncertain storage I/O returns 503 and marks readiness
unavailable until restart. Complete checksum corruption fails startup; an incomplete
unacknowledged tail can be truncated. Persistence across SIGKILL does not establish
hardware power-loss safety on every filesystem/controller.

The credential determines tenant and read/write role. An optional `X-Scope-OrgID`
must equal that tenant; it never grants authority. Duplicate authorization/tenant
headers, forged identity or a forbidden role fail. Gateway `upstream_token_env`
selects a separate backend write key; all such secrets resolve before workers
start. A forwarded tenant header alone never authenticates the backend. Environment
names/config are validated, header Debug output is sensitive, and secret changes
currently require restart. File/provider rotation remains a Phase 8 requirement.

Legacy metric/label names, canonical unique label sets, arbitrary UTF-8 label
values and metadata are supported. Empty label values are normalized to absence
for index semantics. Out-of-order points are sorted; exact f64 bits (including
negative zero and stale markers), i64 metric integers and nanosecond timestamps
are retained internally. Prometheus query arithmetic uses f64. Exemplars/native
histograms and remote read are not yet implemented.

## OTLP metrics mapping

`POST /v1/metrics` accepts binary OTLP protobuf with identity/gzip encoding and the
same credential-derived write authority. HTTP 200 with an empty standard export
response follows durable admission; errors use protobuf google.rpc.Status. There
is no partial batch admission. Gauge, cumulative Sum and cumulative explicit-bound
Histogram are supported; delta sums/histograms, exponential histograms, summaries
and exemplars fail explicitly. No automatic delta accumulation
or exemplar dropping occurs. No-recorded-value flag 1 maps to the stale marker.
Integer values, float bits and nanosecond times retain their stored precision.

Cumulative histograms project to classic `_bucket` series with `le`, `_count`,
and optional `_sum`, `_min` and `_max` series. Per-bucket OTLP counts become running
totals and the final bucket uses `+Inf`. Count-only distributions do not synthesize
buckets. Absent optional statistics do not become zero. Counts up to `i64::MAX`
remain exact stored integers; larger counts reject the batch. Each distribution
has at most 1024 buckets. Every projected point, series and encoded context counts
toward the backend admission budgets, so expansion cannot bypass limits.

All components share the original distribution context and
`otel_kind="cumulative_histogram"`. Bucket bounds do not fragment that context,
allowing `histogram_quantile(0.95, request_duration_bucket)` without removing
identity labels. Point attribute `le` is reserved for histogram projection.
Histogram metadata describes the base family. Optional min/max are Artemis gauge
projections. The backend does not synthesize stale markers for components omitted
in a subsequent update or for changed bucket layouts. Send a consistent layout
and explicit stale points when retiring series.

Set the optional top-level `grpc_bind` to receive
`opentelemetry.proto.collector.metrics.v1.MetricsService/Export` with identity
or gzip encoding. The listener is plaintext and loopback by default when
enabled with the example address. A non-loopback bind requires
`allow_remote_ingress = true`. Restrict remote use to a trusted private
network or terminate TLS before forwarding.

Send exactly one `authorization: Bearer TOKEN` metadata entry with write
access. The credential selects the tenant. Optional `x-scope-orgid` metadata
must agree with the credential. HTTP and gRPC share global and per-tenant
request permits, decoded byte limits, point validation and WAL durability.
The gRPC listener returns an empty export response after durable admission.
Invalid data returns `INVALID_ARGUMENT`, oversized requests or exhausted
capacity return `RESOURCE_EXHAUSTED`, and durable write failures return
`UNAVAILABLE`.

Resource, scope and point scalar attributes share the validator used by the agent:
32 entries per list, keys/strings/bytes up to 256 bytes, no duplicate keys, nested
values or unresolved string references. Resources/scopes/schema strings and metric
metadata also have explicit structural limits. Diagnostics such as dropped-attribute
counts are excluded from series identity.

Prometheus display names map non-ASCII/non-name characters to underscores and add
a leading underscore for a digit. Resource attributes receive `resource_`, scope
attributes `scope_`, and point attributes retain their mapped names. Colliding
mapped keys in one series reject the batch. Point keys beginning with `__`,
`otel_`, `resource_`, or `scope_` are reserved. Additional labels expose scope name/
version, metric kind and unit. Canonical typed original resource/scope/schema,
instrument name/unit/kind, attributes and metric metadata are preserved in bounded
hex-encoded `otel_identity_0` through `_7` context fragments. This keeps original
name/type distinctions even when their display forms coincide. Each original
context is at most 16 KiB; converted batch admission is also byte-bounded.

Description/unit/type populate the metadata API. Conflicting metadata for one
mapped family within a request rejects that request. A series has at most 128
labels including context fragments. The label projection is Artemis-specific;
it is not a full Prometheus OTLP translator/conformance claim. The official
Python SDK 1.45.2 gauge/cumulative-counter flow passes through the authenticated
gateway into two independently authorized backend tenants.

### Alloy-compatible projection

`[otlp] projection = "alloy"` writes OTLP metrics the way Grafana Alloy
1.20.1's `otelcol.exporter.prometheus` with
`resource_to_telemetry_conversion = true` does, so series match a store that
an Alloy pipeline fills today:

- **Metric names.** The name is split into words at every character that is
  not a letter or digit, then joined with `_` (`Foo..bar` → `Foo_bar`,
  `a:b.c` → `a_b_c`).
  - The unit's words are appended unless the name already has them
    (`s` → `_seconds`, `By` → `_bytes`, `1/s` → `_per_second`). A `{…}` unit
    adds nothing.
  - Cumulative monotonic sums end in `_total`; a `total` word elsewhere in
    the name moves to the end.
  - Gauges with unit `1` end in `_ratio`.
  - A name that starts with a digit gets a leading `_`.
- **Label names.** Every character other than a letter, digit or `_`
  becomes `_`. A name starting with a digit gets `key_`; one starting with a
  single `_` gets `key` (`__x` stays as it is). Attributes with an empty
  value are left out.
- **Resource attributes and `target_info`.** Every resource attribute
  becomes a label on every series.
  - `job` is `service.namespace/service.name` (or `service.name` alone);
    `instance` is `service.instance.id`.
  - A resource with attributes also gives `target_info` (value 1): its
    attributes other than `service.*`, plus `job` and `instance`, stamped at
    the resource's latest point.
- **Histograms and summaries.** Histograms become `_bucket` (with `le`),
  `_sum` and `_count`; summaries carry `quantile` and have `_sum` and
  `_count`. Bounds and quantiles are written as Go's
  `FormatFloat(v, 'f', -1, 64)` writes them.
- **Dropped.** Delta sums, delta histograms and exponential histograms are
  dropped, as Alloy drops them. No `otel_kind`, `otel_unit` or
  `otel_identity_*` labels are written.

Further settings, all off by default, replay a typical `prometheus.relabel`
stage after the exporter:

```toml
[otlp]
projection = "alloy"
scope_name_label = true              # otel_scope_name from the scope's name
exported_job_instance = true         # job/instance copied to exported_job/exported_instance
drop_target_info_without_job = true  # target_info of a resource without service.name
le_format = "prometheus3"            # integer le written "5.0" (default "go": "5")
[otlp.static_labels]                 # set last, replacing labels of the same name
job = "unified-agent"
instance = "127.0.0.1:19091"
collector_hub = "artemis-hub"
```

That example is the Artemis hub's `alloy.lb` metrics pipeline.

The scope version is never written as a label. When an OTTL transform in
front of the exporter adds `otel_scope_version`, Alloy 1.20.1 passes nothing
on but `target_info`, so no store an Alloy pipeline fills holds it.

`tests/hub-compare/otlp_metrics_compare.py` sends the same requests to Alloy
1.20.1 (writing into VictoriaMetrics) and to Artemis, then compares every
series and its value. The requests have the artemis-sensor's shapes (gauges,
counters, histograms, summaries) plus naming edge cases.

## Read API

GET or `application/x-www-form-urlencoded` POST:

- `/api/v1/query`: `query`, optional `time` (default server time).
- `/api/v1/query_range`: `query`, `start`, `end`, positive `step`.
- `/api/v1/labels`, `/api/v1/label/NAME/values`: optional `match[]`, `start`, `end`.
- `/api/v1/series`: required `match[]`, optional `start`, `end`.
- These three list the series with a sample in the range, within the query
  limits (`max_series`, `max_input_points`). Without `start` they cover the
  last day, as VictoriaMetrics does. A TSDB store answers them from its
  index (head chunk bounds, block chunk indexes) without decoding samples,
  at chunk precision; in a cluster each ingester sends only the names or
  values asked for, once each.
- `/api/v1/metadata`: optional `metric`.

Multiple match[] filters form a union; other duplicate parameters fail. JSON
response shapes follow the [Prometheus HTTP API](https://prometheus.io/docs/prometheus/latest/querying/api/).
Unix seconds are parsed with decimal arithmetic, or use RFC3339. Steps also
accept Prometheus durations. Evaluation timestamps preserve nanoseconds; very
large numeric inputs outside the supported query time range fail.

The implementation uses `promql-parser 0.11.1` for grammar and Artemis evaluation:

- Instant and range selectors; `=`, `!=`, fully anchored `=~`/`!~` label matchers.
- Positive and negative `offset` durations shift the selector's data window.
  `@` fixes the selection time to a Unix timestamp, `start()`, or `end()`.
  In range queries, `start()` and `end()` use the request boundaries for every
  step. When combined, the offset is applied relative to the `@` time.
  Instant vector output retains the query evaluation timestamp, while raw
  range vectors retain the original sample timestamps.
  [Prometheus time modifiers](https://prometheus.io/docs/prometheus/latest/querying/basics/#offset-modifier)
- Number literals, parentheses, unary minus, and float arithmetic
  `+ - * / % ^ atan2` on scalars and instant vectors. Comparisons
  `== != < <= > >=` filter instant vectors or return 0/1 with `bool`.
  Scalar comparisons require `bool`. Arithmetic drops metric names.
- Vector matching uses matching labels by default, or explicit `on` and
  `ignoring` lists. Use `group_left` and `group_right` for joins with
  multiple series on one side. Ambiguous matches fail the query. Set
  operators `and`, `or`, and `unless` keep matching or unmatched series
  with their original labels and values.
  [Prometheus operators](https://prometheus.io/docs/prometheus/latest/querying/operators/)
- `sum`, `count`, `avg`, `min`, `max`, `group`, `stddev`, `stdvar` and
  `quantile(φ, …)`, with `by`/`without` grouping.
- `topk(k, vector)` and `bottomk(k, vector)` retain the complete labels of
  the selected series. `by` and `without` divide the candidates into groups.
  Instant query results are ordered by value within each group. Range queries
  choose series independently at each step. NaN samples rank after numeric
  samples. Fractional `k` values are truncated, and `k < 1` returns no samples.
  NaN and overflowing positive parameters return an error. Equal values use
  label order to break ties, so the chosen series among ties can differ from
  another engine.
- Instant functions: `vector`, `scalar`, `abs`, `ceil`, `floor`, `sqrt`,
  `exp`, `ln`, `log2`, `log10`, `sgn`, `round`, `clamp`, `clamp_min`,
  `clamp_max`, `time()`, `timestamp`, `absent`, `sort`, `sort_desc`.
  `label_replace` (anchored regex, `$1`/`${name}` expansion, an empty result
  removes the label) and `label_join` keep the metric name.
- Range functions: `last_over_time`, `count_over_time`, `sum_over_time`,
  `avg_over_time`, `min_over_time`, `max_over_time`, `stddev_over_time`,
  `stdvar_over_time`, `quantile_over_time`, `present_over_time`,
  `absent_over_time`, `changes`, `deriv`, `predict_linear` (least squares
  as in Prometheus), and MetricsQL's `tlast_over_time` and
  `tfirst_over_time` (the time of the last or first sample in seconds). All
  but `last_over_time` drop the metric name.
- Subqueries `expr[range:step]`, with `offset` and `@`. Inner steps are
  aligned to multiples of the step. Without a step, a range query uses its
  own step and an instant query 5 minutes (VictoriaMetrics' default).
- `rate`, `increase`, `irate`, and `resets` on float-compatible counter samples.
  `rate` and `increase` adjust for decreases and extrapolate over the window.
  `irate` uses the two newest samples. `resets` counts decreases.
  Each function supports instant and range queries. Use
  `sum by (job)(rate(http_requests_total[$__rate_interval]))` in Grafana.
- `histogram_quantile` over classic cumulative buckets received through
  Remote Write or projected from OTLP histograms. It groups on the labels other than `le`, interpolates within
  the selected bucket, and drops `le` and the metric name from the result.
  Use this expression in a Grafana latency panel.

  ```promql
  histogram_quantile(0.95, sum by (job, le) (rate(http_request_duration_seconds_bucket[$__rate_interval])))
  ```

  The HTTP response includes an info annotation when the function repairs
  nonmonotonic bucket counts and warnings for invalid quantile fractions or
  missing or invalid `le` labels. Classic buckets require `+Inf` and at least
  one other boundary. Missing buckets or zero observations can return `NaN`.
  [Prometheus histogram functions](https://prometheus.io/docs/prometheus/latest/querying/functions/#histogram_quantile)
- Five-minute lookback; stale markers suppress instant samples; range windows
  exclude their left boundary and ignore stale markers.
- `dialect = "victoriametrics"` in the config follows MetricsQL where it
  parts from Prometheus, for a drop-in replacement of VictoriaMetrics:
  NaN points are left out of every result (so `A or B` falls back to `B`
  where `A` is NaN), and `rate`/`increase` do not extrapolate. They start
  from the last sample before the window when it is no older than about one
  scrape interval (VictoriaMetrics' getMaxPrevInterval), else from the
  window's first sample; `rate` divides by the time actually covered.
  Counter resets are removed the VictoriaMetrics way (a drop under an eighth
  is jitter). `increase` without any earlier sample counts from zero when the
  first value is small. The default is `prometheus`.

Vector matching fill modifiers, `rate` over a subquery, native histogram
samples and other histogram functions remain outside this subset. Counter
functions infer resets from sample values. Prometheus start-timestamp features
are outside this subset.
Unknown endpoints currently return an explicit unsupported error. Unsupported
parameters such as `limit`/`timeout` do not customize the fixed service budgets.
The test stack compares 96 instant and 28 range expressions with Prometheus 3.15.1,
and verifies actual Grafana 13.3.0 datasource health and backend frames using its
bundled Prometheus plugin 13.2.4. Grafana's optional buildinfo heuristic receives
an unsupported-endpoint error and falls back; Artemis does not claim a fake
Prometheus server version. Health and the tested queries still succeed. This
does not establish dashboards/alerting/exemplars or full PromQL compatibility.

## Resource and lifecycle bounds

Defaults: batch 1 MiB/4096 series/16384 points; per tenant 10000 active series,
100000 points, 32 MiB accounted state and 4096 metadata entries. Global limits:
100000 series, 1000000 points, 128 MiB accounted state, 32 tenants. A series has
at most 128 labels, 256-byte names and 4096-byte values. State accounting charges
series/index/metadata and 128 bytes per point; it is a conservative admission
measure, not an RSS guarantee. Snapshot construction and payload bytes each
have separate bounded budgets. Excessive partition/fragment amplification can
reject a checkpoint without deleting the acknowledged WAL.

Eight inflight requests, two per tenant, 2-second body deadline, 1 MiB compressed
and decoded bodies. Synchronous disk/query work runs in a bounded blocking pool;
permits remain charged until it finishes, including after caller cancellation.
The current engine serializes reads/writes under one mutex, so a slow operation
can delay other tenants within those bounds. Strong scheduling isolation and
performance claims require further work/measurement.

Queries: 4096-byte expressions, nesting 32, 128 syntax punctuation/nodes, linear
regex compiled-size bounds, 100000 input/output points, 10000 selected series,
16 MiB input accounting, 11000 range evaluations, 2 million evaluation work
units, 8 MiB serialized response, 30-day selector windows. Range data is prefetched
before stepping. Instant-vector selectors keep the latest point at/before the
first evaluation, including stale markers, plus later points inside the evaluation
window; they do not materialize irrelevant earlier lookback history. Matrix
selectors keep the full requested window. URI/forms are limited to 8192 bytes. Large results error rather
than silently truncate.

Query cache defaults to 8 MiB/64 entries globally, 2 MiB/16 entries per tenant,
and 1 MiB maximum encoded response per entry, with additional key/accounting
charges. `[cache]` config controls these bounds and `enabled`. Keys include the
authenticated tenant, path and canonical parameters. Every write/metadata/retention
generation change invalidates the cache. Instant queries without explicit time
bypass caching. Only successful results are cached; fixed limits/authorization
are checked first. Cache hit/miss counters appear on the admin metrics endpoint.

Hourly immutable snapshot blocks replace covered WAL via an atomic manifest;
metrics checkpoint payloads use Zstandard level 3, falling back to raw when the
complete compressed file would not be smaller. The WAL stays uncompressed.
Readers support raw v1 and compressed v2; decoded size/window limits and migration
rules are in [ADR 0007](adr/0007-compressed-checkpoints.md). Every 60 seconds retention advances
the persisted floor (default seven days), checkpoints retained points and removes
obsolete segments/index entries. Late points before the floor fail. A failure
does not publish the new in-memory state. Backup/restore APIs remain pending;
[bounded service measurements](../benchmarks/results/phase3-services-linux-arm64-20261105/README.md)
record storage/comparison/recovery observations and their limits. Offline
`--compact` requires the stopped service's volume and exclusive writer lock;
see [operations](../OPERATIONS.md). `/healthz`, `/readyz`, `/metrics` are admin-only. SIGTERM
and SIGINT stop admission and drain with a deadline; blocking runtime teardown
also has a bound. A timed-out delivery may have committed and should be retried
idempotently after recovery.
