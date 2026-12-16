# Logs service

`artemis-logs` accepts Loki push and OTLP logs. New records become visible
after a successful journal commit. Start from `configs/logs.example.toml`,
configure a bearer token verifier, and run
`cargo run --locked -p artemis-logs -- --config configs/logs.toml`.
Generate the verifier with `artemis-logs --hash-token` and supply the token
on stdin.

| Listener | Default | Interface |
| --- | --- | --- |
| HTTP | `127.0.0.1:9013` | Loki push, OTLP/HTTP and Loki query endpoints |
| gRPC | `127.0.0.1:4319` | `opentelemetry.proto.collector.logs.v1.LogsService/Export` |
| Admin HTTP | `127.0.0.1:9014` | `/healthz`, `/readyz`, `/metrics` |

HTTP and gRPC require a bearer credential with the appropriate read or write
role. An optional `X-Scope-OrgID` must match the authenticated tenant.
Remote binding requires explicit configuration. Run these listeners inside
a private network or behind authenticated TLS infrastructure.

## Ingest

`POST /loki/api/v1/push` accepts Loki JSON with string nanosecond timestamps
and optional structured metadata, or raw Snappy-compressed protobuf with
`Content-Type: application/x-protobuf`. JSON accepts gzip. Loki pushes return
204 after journal sync.

`POST /otlp/v1/logs` and `POST /v1/logs` accept binary OTLP with optional
gzip and return the standard OTLP protobuf response. gRPC supports identity
and gzip. The limits are 4 MiB for wire and decoded bytes, 4,096 entries per
batch and 256 KiB per line (Loki's default `max_line_size`). Requests that fail validation or a storage budget
do not partially commit.

OTLP projects the resource attributes in `otlp.indexed_resource_attributes`
onto stream labels when their values are bounded, nonempty strings. The
defaults are service name, service namespace and deployment environment.
Other resource and scope attributes become structured metadata with
`resource_` and `scope_` prefixes. Log attributes, trace and span IDs,
severity and observed time also remain available as metadata. Names are
normalized to the Loki label grammar. Colliding names reject the request.
String bodies remain text and structured bodies become JSON. The event
timestamp uses the source timestamp, observed timestamp or receipt time,
in that order. Integer body values remain exact decimal JSON numbers.

`otlp.mapping = "loki"` names everything as Loki 3.6 does with an
`otlp_config` whose `resource_attributes` set `ignore_defaults: true`, index
a list of attributes and keep the rest as structured metadata (the hub's
`artemis-loki-config`):

```toml
[otlp]
mapping = "loki"
indexed_resource_attributes = ["cluster", "namespace", "pod", "container", "node",
  "service_name", "source", "platform", "project", "env"]
drop_log_attributes = "^loki\\..*"   # whole-key regular expression
```

- Resource and scope attributes lose the `resource_`/`scope_` prefixes
  (`k8s.pod.name` → `k8s_pod_name`). The scope's name and version are
  `scope_name`/`scope_version`.
- The observed time is `observed_timestamp`, set only when the record has
  one.
- Structured metadata named like one of the stream's labels is kept as
  `<name>_extracted`.
- A resource attribute named `service_name` is dropped when the resource
  has no `service.name`, as Loki does (the Artemis Sensor's VM file logs show
  as `unknown_service` on the hub).
- No `service_name` label is added. Pair the mapping with
  `loki_compat.discover_service_name`: Loki runs that discovery on OTLP
  streams too, except for a resource that has `service.name`, so such a
  stream gets neither a discovered name nor `unknown_service`.
- `drop_log_attributes` drops log attributes whose whole key matches, as
  Loki's `log_attributes` `action: drop` does. Patterns are at most 256
  bytes.

`indexed_resource_attributes` may then name `service_name` itself, as the
hub's list does.

### Loki compatibility

The `[loki_compat]` section turns on behaviour that Loki adds at ingest or
that differs between Loki versions. All of it is off by default.

```toml
[loki_compat]
discover_log_levels = true
discover_service_name = ["service", "app", "application", "app_name", "name",
  "app_kubernetes_io_name", "container", "container_name", "k8s_container_name",
  "component", "workload", "job", "k8s_job_name"]
metadata_collision = "replace"   # or "suffix" (the default)
```

`discover_log_levels` adds `detected_level` structured metadata to every
event that has none, as Loki 3 does: a `level`, `severity` or `lvl` stream
label or metadata field (or `severity_text`) is used as written; otherwise a
JSON or logfmt line's level field is normalised to `trace`, `debug`, `info`,
`warn`, `error`, `critical` or `fatal`; otherwise `unknown`. Free text is not
searched for keywords. `discover_service_name` adds a `service_name` stream
label from the first listed label present, or `unknown_service`.

`metadata_collision` decides what a parser does with a field named like
structured metadata. Loki 3.7 returns it as `<name>_extracted` (`suffix`);
Loki 3.6 replaces the metadata field with the parsed value (`replace`). A
field named like a stream label is always `<name>_extracted`. Without the
`categorize-labels` flag, query results carry stream labels, structured
metadata and parsed fields as one label set, as Loki does.

The store preserves intentional duplicate entries. A client that retries
after an ambiguous acknowledgement can add an additional copy. Retention
commits a monotonic floor before dropping old entries. Use `--compact`
with the writer stopped for an offline checkpoint.

## Query

| Route | Supported result |
| --- | --- |
| `GET /loki/api/v1/query_range` | Log streams with inclusive start, exclusive end, direction and a global line limit, or a matrix of log metrics |
| `GET /loki/api/v1/labels` | Label names for a time range |
| `GET /loki/api/v1/label/<name>/values` | Label values for a time range |
| `GET /loki/api/v1/series` | Stream label sets for one or more `match[]` selectors |
| `GET /loki/api/v1/query` | Instant log metrics and constant-vector arithmetic, including Grafana datasource health |
| `GET /loki/api/v1/index/stats` | `{streams, chunks, entries, bytes}` for a stream selector over a range |
| `GET /loki/api/v1/index/volume` | Bytes per group as an instant vector at `end` (`limit`, `targetLabels`, `aggregateBy=series\|labels`) |
| `GET /loki/api/v1/index/volume_range` | Bytes per group and `step` as a matrix, the same parameters as `volume` |

The LogQL subset accepts label equality and regex matchers, substring and
regex line filters, and string filters on structured metadata. For example,
`{service_name="checkout"} |= "order" | severity_text="ERROR"`.
Label regexes match the full value. Line regexes are unanchored.
Use `{app="checkout"} | json | level="error" | http_status=~"5.."`
to filter JSON logs in Grafana Explore. The bare `json` stage extracts
strings, numbers and booleans, joins nested keys with underscores, and skips
arrays and nulls. The first duplicate wins. A field that collides with a
stream label gets the `_extracted` suffix; one that collides with stored
metadata does too unless `loki_compat.metadata_collision = "replace"`. Parsed fields
remain query-time data and are kept out of the stream index.

Malformed input and per-record parser limits add `__error__="JSONParserErr"`.
Use `| __error__=""` to exclude those records.

```logql
{app="checkout"} | logfmt --strict status, request_id | __error__="" | status=~"5.."
{app="access"} | regexp `(?P<method>[A-Z]+) (?P<path>\S+) (?P<status>\d+)` | status="503"
```

`logfmt` extracts key/value pairs, including quoted values with escapes. It
skips malformed pairs by default. `--strict` stops at the first malformed
pair and adds `LogfmtParserErr` and `__error_details__`. `--keep-empty`
keeps empty values. Select fields or rename them with `logfmt key, alias="key"`.
`regexp` extracts named captures. A line with no match stays in the result
with no captures. Later stages can filter those lines using the capture labels.
Fields extracted by earlier stages keep their values on collisions.

The service accepts one JSON stage per query and bounds extraction to 64
fields per line, 16 JSON object levels, 128-byte names, and 4 KiB per value.
Each parser stage charges the bytes it reads against a shared 64 MiB query budget.
The `categorize-labels` response flag includes structured metadata and
extracted `parsed` fields alongside the timestamp and line. Without this flag,
parsed fields appear in the result stream labels. Numeric timestamps use
integer nanoseconds or decimal seconds. RFC3339 is also accepted. Named JSON
expressions, other parsers, tailing, rules and administrative Loki APIs remain
outside this subset. See the
[Loki log query reference](https://grafana.com/docs/loki/latest/query/log_queries/).

`| drop a, b` and `| keep a, b` remove labels from the result and from
metric groups: parsed fields, stream labels and structured metadata alike.
A name may carry a matcher (`| drop level="debug"`), which then removes the
label only where it matches. `drop` removes what it names, `keep` everything
else.

The index endpoints count a selector's streams over `[start, end)`. Bytes are
the encoded event bytes (line and structured metadata) before compression,
the same before and after the head is sealed. Volume groups default to the
label names the selector names; `targetLabels` picks others, and
`aggregateBy=labels` gives one group per label name. With replication each
stream is counted once.

### Metrics from logs

`count_over_time` and `bytes_over_time` count events and UTF-8 line bytes.
`rate` and `bytes_rate` divide those totals by the window length in seconds.
Each accepts the log pipeline above with a duration immediately after the
selector or at the end of the pipeline. After `| unwrap name`, the pipeline's
numeric field is the sample: `sum_over_time`, `avg_over_time`,
`min_over_time`, `max_over_time` and `quantile_over_time(φ, …)` (Prometheus
interpolation) aggregate it per window and accept `by (...)` or
`without (...)` after the closing parenthesis. The unwrapped label leaves the
series labels; a value that is not a number adds
`__error__="SampleExtractionErr"`.

Vector aggregations `sum`, `count`, `max`, `min`, `avg`, `topk(k, …)` and
`bottomk(k, …)` take `by (...)` or `without (...)` and nest up to 8 deep.
They work step by step, as Prometheus' do. `sum` directly over a count,
rate, bytes or `sum_over_time` aggregation runs inside the engine, so the
per-stream series are never built.

```logql
sum by (service_name) (rate({app="checkout"} | json | __error__="" | level="error" [5m]))
topk(5, count by (app_version) (sum by (app_version, session_id) (count_over_time({app="mobile"} | logfmt | session_id!="" [1h]))))
quantile_over_time(0.75, {app="web"} | logfmt | type="web-vitals" | unwrap lcp | __error__="" [15m]) by ()
```

Label filter stages combine matchers and numeric comparisons (`>`, `>=`,
`<`, `<=`, `==`, `!=` against a number) with `and`, `,`, `or` and
parentheses. As in Loki, a numeric comparison drops a line whose label is
absent and keeps a line whose value is not a number with
`__error__="LabelFilterErr"`.

An evaluation at time `t` counts events in `(t - window, t]` and omits
samples for empty windows. Range requests with distinct bounds align the
start down and the end up to the step, matching Loki's split-query frontend.
Set `step` to seconds or a duration of at least 1 ms. The default is one second
or the range divided by 250 and rounded down to whole seconds, whichever is
larger. The service allows 11,001 points per series and bounds visited events,
parser input bytes, working state and response size. A remaining parser error
fails the metric query. Binary operators between expressions, offsets and
`unwrap` conversions such as `duration()` and `bytes()` remain outside this
subset. [Loki metric queries](https://grafana.com/docs/loki/latest/query/metric_queries/).
