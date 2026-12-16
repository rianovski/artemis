# Artemis hub readiness: progress

Plan: [artemis-hub-readiness-plan.md](artemis-hub-readiness-plan.md). Each entry
records what was measured, with the command that reproduces it.

## R0 — test foundation

### 2026-11-24: baseline, corpus, first support measure

- Baseline commit `6bff009` holds the workspace as Codex left it. RUM is frozen
  ([rum-progress.md](rum-progress.md)).
- **Hub query corpus** (`tests/hub-corpus/`). Two sources, kept apart by each
  entry's `source`:

  - `hub`: what the hub served in 24 h, collected read-only with
    `scripts/collect-hub-corpus.sh` and normalised by `scripts/hub_corpus.py`.
  - `console-code`: every query the Artemis Insight Artemis package can send,
    recorded by `scripts/collect-console-corpus.sh`. It lays a test over the
    package with `go test -overlay` (nothing written to Artemis Insight), calls all
    88 exported `Service` methods against a recorder, once with empty answers
    and once with one fake series or trace each, so paths that need a result
    (the endpoint page's structural `>>` queries) run too. Artemis Insight commit is
    recorded beside the dumps. These carry `served = 0`, so they do not move
    the hub-weighted figure.

  | Signal | Hub queries | Times served | Artemis Insight code queries | Hub source |
  |---|---|---|---|---|
  | PromQL | 223 | 80,000 | 537 | `top_queries` on all four vmselect pods |
  | LogQL | 50 | 4,543 log lines | 102 | loki-read `metrics.go` lines |
  | TraceQL | 194 | 1,340 | 34 | query-frontend `msg="query stats"` lines |

  Both Loki and Tempo log their own split work beside the caller's request,
  and the first collection counted it: Loki's queriers log each time slice of
  a metric query with an `offset` the caller never sent (140 of 190 "queries"),
  and Tempo's queriers log each block job (`blockID`, `pagesToSearch`). The
  normaliser now keeps only what a caller asked: Loki frontend lines plus log
  queries (which only queriers log, unchanged), and Tempo's frontend
  `query stats` lines, which cover every request, not only slow ones.

  E-mail addresses, UUIDs, long hex IDs and values compared with session,
  user, trace, query-id and digest labels are replaced before writing.
  Pyroscope queries are not logged by the hub; the code dump records the
  profile calls (label values, series by `service_name`, merge).

- **Support measure** (`python3 -I tests/hub-corpus/support_check.py`): empty
  Artemis backends on loopback, every corpus query sent once with the
  parameters Artemis Insight sends. "Accepted" means Artemis parsed and planned it;
  it does not yet mean the answer matches.

  | Signal | Hub | Weighted by times served | Artemis Insight code |
  |---|---|---|---|
  | PromQL | 180 / 223 (80.7 %) | 80.4 % | 468 / 537 |
  | LogQL | 24 / 50 (48.0 %) | 64.0 % | 27 / 102 |
  | TraceQL | 70 / 194 (36.1 %) | 36.4 % | 2 / 34 |

  All three backends stayed up through the run.

  What the rejected queries use:

  - **PromQL** (112): `avg_over_time`/`max_over_time`/`sum_over_time` over
    subqueries, `label_replace`, `clamp`, `time`, `timestamp`, `absent`,
    `absent_over_time`, `predict_linear`, `deriv`, and the MetricsQL
    extensions **`tlast_over_time` and `tfirst_over_time`**, which the hub's
    VictoriaMetrics accepts and Prometheus does not. Six exceed Artemis'
    nesting budget, six fail to parse.
  - **LogQL** (101): every instant metric query (`/loki/api/v1/query`, 55):
    Artemis evaluates only constant arithmetic there (new gap **L8**);
    `quantile_over_time` over `unwrap` with `by ()` (the RUM web-vitals
    panels); `count`/`count by`/`topk` over an inner `sum by`; `or` between
    numeric label filters; `logfmt` with a field list.
  - **TraceQL** (156): **every search is rejected** because Artemis Insight sends
    `spss=3`, which Artemis does not accept (81; gap T7). Then OR, regex and
    `!= nil` in span filters (61), structural `>>` (7), metrics grouped by
    intrinsics such as `statusMessage` or by many attributes (7).

### 2026-11-25: hub-shaped data and the metrics comparison harness

- **Generator** (`tests/hub-compare/hubgen.py`): metric names, label keys and
  label values come from the PromQL corpus (319 metrics), so corpus queries
  select real series. Series 0 of every metric carries the first value seen
  for every label, so a query filtering on several labels at once finds it.
  Matcher labels always stay; grouping labels are added by how often the
  corpus groups by them, up to 30, because VictoriaMetrics drops labels past
  `-maxLabelsPerTimeseries` (40) and the series would differ on one side
  only. Counters, histograms (10 buckets), info series and gauges are
  deterministic. Scales: small 1,384 series / 333,544 samples (2 h at 30 s),
  medium 13,840 / 3.3 M. Full scale is not possible yet: see below.
- **Harness** (`python3 -I tests/hub-compare/metrics_compare.py --scale small`):
  VictoriaMetrics v1.154.1 single-node in Docker (same query engine as the
  hub's vmselect) and artemis-metrics on loopback receive the same
  remote-write bodies; every PromQL corpus query runs on both at the same
  evaluation time.

  | Verdict | Hub | Artemis Insight code | All |
  |---|---|---|---|
  | match (1e-6) | 105 | 225 | 330 |
  | close (≤ 5 %) | 2 | 12 | 14 |
  | mismatch | 3 | 2 | 5 |
  | rejected by Artemis | 43 | 69 | 112 |
  | empty on both | 70 | 229 | 299 |

  Of the 461 queries both answered, **344 agree** (match or close);
  weighted by times the hub served them, 43.5 %. Artemis stayed up.

  Differences found, all from **VictoriaMetrics' MetricsQL semantics**, which
  are what Artemis Insight reads today (new gap **M10**):

  - `rate`/`increase` over a window longer than the series' life: VM divides
    by the span the data covers (0.1/s, the true rate), Artemis by the whole
    window as Prometheus does (0.0084/s for 2 h of data in `[24h]`). The 14
    "close" results are the same effect on shorter windows. The hub's churn
    (about 150k new series an hour) makes young series common.
  - NaN results (`0/0`) are dropped by VM and returned by Artemis, which
    changes what `A or B` falls back to (4 of the 5 mismatches).

  "Empty on both" means the generator's data does not reach the query (a
  label value or metric combination it does not produce); widening that
  coverage is part of R1.

- **Metrics engine ceiling, from the code** (`services/artemis-metrics/src/engine.rs`):
  `Limits::validate` caps `max_total_series` at 100,000 and
  `max_total_points` at 1,000,000, held in memory. The hub has 1.19 M active
  series and about 400 billion samples over 30 days. M1 is therefore a
  storage-design change (on-disk blocks, compression, out-of-memory points),
  not a limit to raise; the medium scale (3.3 M samples) already exceeds it.

### 2026-11-25: logs comparison against Loki 3.6.2

Hub versions read with `kubectl get pods` (read-only): Loki 3.6.2, Tempo
2.8.3, Pyroscope 1.18.1, Alloy 1.20.1, VictoriaMetrics 1.154.1.

- **Generator** (`hubgen.log_push_bodies`): stream labels and logfmt fields
  are those the LogQL corpus selects, filters, unwraps and groups by: three
  workspaces × sources rum, mobile, dbo, app, artemis-sbom, artemis-threat,
  plus the agent's own stream. RUM lines carry the web-vitals fields
  (cls, lcp, inp, fcp, ttfb), mobile lines the app-start, frame and request
  fields. Small scale: 37 streams, 13,320 lines over 2 h.
- **Harness** (`python3 -I tests/hub-compare/logs_compare.py`): Loki 3.6.2
  single-binary with the hub's query settings (`loki.yaml`: split 10m,
  aligned steps, structured metadata, max 10,000 series) and artemis-logs
  with the hub's ten index labels get the same Loki JSON pushes.

  | Verdict | Hub | Artemis Insight code | All |
  |---|---|---|---|
  | match | 12 | 6 | 18 |
  | match apart from `detected_level` | 2 | 4 | 6 |
  | mismatch | 0 | 1 | 1 |
  | rejected by Artemis | 26 | 75 | 101 |
  | empty on both | 10 | 16 | 26 |

  Everything Artemis answers agrees with Loki **except `detected_level`**:
  Loki 3.6 reads the level out of each line and adds it to every stream as
  structured metadata, and Artemis Insight groups by it (new gap **L9**). The one
  mismatch is `sum by (detected_level)`, which Artemis answers as a single
  ungrouped series. The rejected queries are the L1–L3/L8 set from the
  support measure.

- **Logs engine ceiling, from the code** (`services/artemis-logs/src/engine.rs`):
  `Limits::validate` caps events at 400,000 in total (200,000 per tenant),
  8,192 streams and 256 MiB, and one push body at 1 MiB. The hub takes 2,500
  lines a second, about 3.3 billion over 15 days, in 485 streams. As with
  metrics, L5/L6 are a storage-design change, not a limit to raise.

### 2026-11-25: traces comparison against Tempo 2.8.3

- **Generator** (`hubgen.trace_requests`): hand-encoded OTLP protobuf (no SDK
  on either side). Five workspaces and five services from the corpus; every
  trace is a server span with a database client child and an HTTP client
  child calling the next service's server span, so structural queries and
  the service graph have edges. Resource and span attributes are the ones
  the corpus filters and groups by. Small: 2,250 traces, 9,000 spans over
  15 minutes ending now.
- **Two facts about Tempo that shaped the harness**: spans older than the WAL
  `ingestion_time_range_slack` are filed under their arrival time, so search
  misses backfilled data (the hub sets 1 h; the harness 3 h), and TraceQL
  metrics answer zero for backfilled spans even with the generator's slack
  widened. Trace data is therefore a short window sent as it ends.
- **Harness** (`python3 -I tests/hub-compare/traces_compare.py`):

  | Verdict | Hub | Artemis Insight code | All |
  |---|---|---|---|
  | match | 1 | 0 | 1 |
  | match once Artemis' buckets move back one step | 23 | 1 | 24 |
  | mismatch | 3 | 1 | 4 |
  | rejected by Artemis | 124 | 31 | 155 |
  | empty on both | 43 | 0 | 43 |
  | Tempo refused (`by` with 8 values) | 0 | 1 | 1 |

  Every metrics query both answer has the same series and the same totals.
  The differences:

  - **T8**: Artemis labels each bucket one step later than Tempo; shifted
    back 60 s, 24 of 28 agree exactly.
  - **T9**: grouping by the intrinsic `name` comes back as `span:name` from
    Artemis and `name` from Tempo (the 4 mismatches).
  - All 81 searches are still rejected (T7, `spss`), so search results are
    not compared yet.

- **Traces engine ceiling**: `Limits::validate` caps spans at 200,000 in total
  and tenant memory at 128 MiB. 18,000 hub-shaped spans already hit the
  128 MiB accounting (429 "span/accounted bytes"), about 7 KB per span. One
  request may carry at most 256 `ResourceSpans`. The hub takes 531 spans a
  second, about 46 million a day.

## 2026-11-25 — R0 closed; TraceQL parity (T1 most, T7, T8, T9)

- **R0 closed.** Corpus, small/medium generators and the three harnesses
  are in. The full-scale driver moves to R4: the engine ceilings measured
  above mean hub scale cannot be ingested until storage is redesigned, so
  the driver is only useful alongside that work.
- **T7**: search accepts `spss` (default 3) and every trace carries Tempo's
  `spanSet`/`spanSets` (matched spans with the attributes the query compared
  or selected, and the match count) and `serviceStats` (spans and error
  spans per service across the whole trace).
- **T1** (all but structural): `( … || … )` groups whose alternatives may be
  `&&` conjunctions, `||` at the top of the braces, anchored `=~`/`!~`
  (Rust `regex`, 1 MiB compiled limit), `!= nil`/`= nil`, `| select(…)`,
  and the `statusMessage` intrinsic. A plain conjunction stays a list, so
  every equality on an indexed attribute can still use the index; groups
  never do.
- **T8**: buckets are `[start + i·step, start + (i+1)·step)` labelled by
  their start, as Tempo labels them.
- **T9**: a series is labelled by the attribute as the query wrote it
  (`name`, not `span:name`).
- **Harness** (`traces_compare.py`, small):

  | Verdict | Before | Now |
  |---|---|---|
  | match | 1 | 63 |
  | match by count (both returned `limit` traces) | 0 | 9 |
  | match after shifting one step | 24 | 0 |
  | mismatch | 4 | 0 |
  | rejected by Artemis | 155 | 4 |
  | empty on both | 43 | 151 |
  | Tempo refused | 1 | 1 |

  72 of 76 answered queries agree. The 4 rejections are structural `>>`
  queries in Artemis Insight code (`endpoint.go`) that the hub never served in the
  sampled logs; they are the rest of T1. Many queries are now empty on both
  sides because the generator only fills five workspaces' clusters; the
  harness compares them as agreeing on nothing, not as proof.

- **T1 finished**: structural `{A} >> {B}` and `{A} > {B}` chains (up to 8
  selectors) in search and metrics. The last selector's spans are the
  result; `visit` walks each one's parents within the trace (at most 256,
  which also ends a parent cycle). The generator now names every fourth
  root span after its service so the endpoint page's structural queries
  (`name="checkout"`) have data. All four agree with Tempo, quantiles
  included.
- **Harness now**: 78 match, 10 match by count, 0 mismatch, 0 rejected,
  139 empty on both, 1 Tempo refused: **88 of 88 answered agree**.

## 2026-11-25 — LogQL parity (L1, L3, L8, L9)

- **L1/L8**: `| unwrap` with `sum_over_time`, `avg_over_time`,
  `min_over_time`, `max_over_time` and `quantile_over_time` (Prometheus
  interpolation), each with its own `by`/`without`; vector aggregations
  `sum`, `count`, `max`, `min`, `avg`, `topk`, `bottomk`, nested up to 8
  deep, step by step. `sum` straight over a count-like or `sum_over_time`
  aggregation still runs inside the engine. Instant queries take the same
  expressions.
- **L3**: label filters with `and`, `,`, `or`, parentheses and numeric
  comparisons. A numeric comparison drops a line without the label and
  keeps a non-numeric one with `__error__="LabelFilterErr"`, as Loki does.
- **L9** and two version differences, all measured on Loki 3.6.2 and 3.7.9
  in Docker and kept behind `[loki_compat]` (off by default):
  - `detected_level` structured metadata at ingest (`discover_log_levels`):
    a level label or metadata field as written, else the JSON/logfmt line's
    level normalised, else `unknown`; no keyword search.
  - `service_name` from Loki's default label list (`discover_service_name`).
  - A parsed field named like structured metadata **replaces** it on 3.6.2
    but becomes `<name>_extracted` on 3.7.9 (`metadata_collision`). The
    compat suite pins 3.7.9 and the hub runs 3.6.2, so the default stays
    `suffix` and the hub sets `replace`.
  - Non-categorized results now carry structured metadata in the stream
    labels, as Loki's do.
  - One Loki quirk is not copied: a filter on a metadata field that a later
    full `logfmt` overwrites with a different value drops the line in 3.6.2.
- **L2** (`line_format`, `label_format`) appears in neither Artemis Insight code nor
  the hub's access log, so it is left out.
- **Generator**: RUM, mobile and database lines carry `kind`/`op` as
  structured metadata (the hub's queries filter on them before any parser),
  RUM events have event names, mobile has `session`, application lines name
  the endpoint and carry trace IDs.
- **Harness** (`logs_compare.py`, small, with the hub's `[loki_compat]`):

  | Verdict | Before | Now |
  |---|---|---|
  | match | 18 | 143 |
  | differs only by `detected_level` | 6 | 0 |
  | mismatch | 1 | 0 |
  | rejected by Artemis | 101 | 0 |
  | empty on both | 26 | 9 |

  **143 of 143 answered agree**, 90.9 % of hub-served queries. Five of the
  nine empty ones match `queryid` against `<hexid>` placeholders left by the
  corpus redaction; four need field combinations the generator does not
  produce.

## 2026-11-25: metrics M3 and M10 (R2)

- **M3**: every function and form Artemis Insight sends now plans: `label_replace`,
  `label_join`, the `*_over_time` family (`max`, `min`, `stddev`, `stdvar`,
  `quantile`, `present`, `absent`), `changes`, `deriv`, `predict_linear`,
  `clamp*`, `round`, logs, `time()`, `timestamp`, `absent`, `sort*`,
  aggregations `quantile`, `stddev`, `stdvar`, and subqueries. MetricsQL's
  `tlast_over_time`/`tfirst_over_time` are registered with the parser. The
  syntax budget went from 128 to 512 punctuation marks and the plan from 128
  to 512 nodes, which the three longest SLO queries needed.
- **M10**: `dialect = "victoriametrics"` drops NaN points and computes
  `rate`/`increase` as rollupDerivFast/rollupDelta do, from the sample
  before the window (fetched with five extra minutes) and VictoriaMetrics'
  counter-reset removal. Prometheus stays the default.
- **Harness** (`metrics_compare.py`, small, VictoriaMetrics dialect):

  | Verdict | Before | Now |
  |---|---|---|
  | match | 330 | 378 |
  | close (within 5 %) | 14 | 0 |
  | mismatch | 5 | 0 |
  | rejected by Artemis | 112 | 0 |
  | empty on both | 299 | 382 |

  **378 of 378 answered agree exactly**, 53.4 % of hub-served queries. The
  rest return nothing on both sides because the generator writes none of
  their metrics; covering them is generator work, not engine work.

- **Generator coverage**: every metric now draws a label's values from one
  shared list (most filtered first), so series *i* of every metric carries
  the same cluster, namespace and pod and `on (...)` joins meet; and each
  distinct selector the corpus uses gets a series that satisfies all its
  matchers. 1804 series, 434 764 samples. Result: **666 of 666 answered
  agree exactly**, 94 empty on both, **77.0 % of hub-served queries**. The
  empty ones are alert expressions that fire only on unhealthy values
  (`== 0`, `== 1` on a robustness gauge, `absent(... > 0)`), which healthy
  synthetic data never reaches.

## 2026-11-25: R1 — M2 remote write 2.0

- `POST /api/v1/write` takes `io.prometheus.write.v2.Request` beside 1.0.
  The decoder in `artemis-protocol` resolves the symbol table into the 1.0
  request the engine already validates, so both versions share one write
  path, limits and rejection rules. Per-series metadata becomes metric
  metadata (both versions number metric types alike); created timestamps
  are dropped. The 204 carries the 2.0 written-count headers.
- What the Artemis Sensor sends (`artemis-sensor/crates/agent/src/remote_write.rs`,
  `ARTEMIS_METRICS_WRITE=remote`): one float sample per series, sorted label
  refs, symbol 0 empty, no histograms, exemplars or metadata. The test sends
  that shape plus metadata.

## 2026-11-25: R1 — P1 and P2 profiles

- New harness `tests/hub-compare/profiles_compare.py`: Pyroscope 1.18.1 (self-
  profiling off) and artemis-profiles receive the same agent-shaped
  `push.v1` requests (Connect `application/proto`, gzip body, gzipped pprof,
  `__delta__="false"`, `otel_scope_*`, cluster, node, service_name) for
  every type Artemis Insight queries: process_cpu, memory (4 sample types), wall,
  offcpu, goroutine, block, mutex. Then ProfileTypes, LabelNames,
  LabelValues, Series, SelectMergeStacktraces (total and value per stack)
  and SelectSeries run on both.
- The push route existed already (P1's row was stale), but found three gaps:
  - a push of more than 16 series was refused; the agent sends one series
    per profiled container on its node in one request. Now 256, still
    bounded by 4 MiB.
  - `wall`, `offcpu`, `delay` and `contentions` sample types were refused
    (P2). Now accepted.
  - discovery lacked Pyroscope's per-type labels (`__profile_type__`,
    `__type__`, `__unit__`, `__period_*__`, `__service_name__`), so Grafana's
    `{__profile_type__="…"}` discovery found nothing; and `__delta__` was
    stored. Both now as in Pyroscope.
- Result: **48 of 48 checks agree** (flame graph totals and stacks, series
  points, every discovery call).

Next: M9 (Alloy-compatible OTLP metrics labels), L4.

## 2026-11-25: R1 — M9 Alloy-compatible OTLP metrics

- What the hub's OTLP metrics path really carries (read-only, vmselect):
  - Only `target_info` from `artemis-sensor` (58) and `artemis-sensor-cluster`
    (7). The agent's data comes over remote write 2.0
    (`crates/agent/src/remote_write.rs`, labels made identical to this path
    on purpose).
  - The 23,319 series with `otel_scope_version` come from alloy-apm's own
    scrape pipeline.
  - No SDK app sends OTLP metrics today.
- Found while building the reference: `alloy.lb`'s transform copies the scope
  version into `otel_scope_version`, and with that statement Alloy 1.20.1
  passes nothing on but `target_info`. Reproduced in Docker; it matches the
  hub. Alloy also passes only `target_info` for points stamped a minute in
  the past, so the harness sends its rounds live.
- `[otlp] projection = "alloy"` (`services/artemis-metrics/src/otlp/alloy.rs`)
  covers:
  - Alloy's naming: words, unit suffixes, `_total`, `_ratio`, label
    `key_`/`key` prefixes.
  - Resource attributes as labels, `job`/`instance` from `service.*`, and
    `target_info`.
  - Summaries, which the Artemis projection still refuses.
  - Delta and exponential data dropped.
  - Then optional relabel settings: `scope_name_label`,
    `exported_job_instance`, `drop_target_info_without_job`, `le_format`,
    `static_labels`.
- New harness `tests/hub-compare/otlp_metrics_compare.py`:
  - Alloy 1.20.1 runs the hub's `alloy.lb` metrics block (without the scope
    version statement, see above) into VictoriaMetrics 1.154.1. Artemis gets
    the same requests directly.
  - The requests are agent-shaped (gauges, counters, histograms, summaries,
    service.* resource) plus SDK shapes and naming edge cases.
  - Result: **53 of 53 series agree in labels and value**, and
    `/api/v1/series` agrees.

## 2026-11-25: R1 — L4 OTLP log attributes as Loki indexes them

- `tests/hub-compare/loki.yaml` now carries the hub's `otlp_config` block
  unchanged: ten indexed resource attributes, `ignore_defaults: true`,
  everything else as structured metadata, log attributes `loki.*` dropped.
- What Loki 3.6.2 does with that config, observed with the new harness:
  - Structured metadata names have no prefixes (`k8s.pod.name` →
    `k8s_pod_name`); the scope gives `scope_name`/`scope_version`.
  - Records add `severity_text`, `severity_number`, `trace_id`, `span_id`,
    and `observed_timestamp` only when set. A kvlist body becomes JSON.
  - Metadata named like a stream label becomes `<name>_extracted`.
  - Service-name discovery runs on OTLP streams (`container` →
    `service_name`), except for a resource with `service.name`: that stream
    gets no `service_name` label and no `unknown_service`.
- `[otlp] mapping = "loki"` and `drop_log_attributes` in
  `services/artemis-logs/src/otlp.rs` do the same; `Projected.named` tells
  discovery (`compat::apply_except`) which streams to skip.
- Found on the way, and fixed: a metric query whose end is off the step grid
  got one step past the end. Loki (`align_queries_with_step: true`, as on
  the hub) moves both ends *down* to the grid; Artemis moved the end up.
  `logs_compare.py` never saw it because its ends were already aligned.
- New harness `tests/hub-compare/logs_otlp_compare.py`: artemis-sensor shapes
  (pod logs, mobile, RUM without an app, a bare kube-system pod) plus an
  SDK resource with scope, severity, trace context and typed attributes,
  sent to Loki 3.6.2 and to artemis-logs. Result: **11 of 12 queries agree**
  and the twelfth (`unknown_service`) is empty on both. `logs_compare.py`
  still agrees on 143 of 143 answered queries.

## 2026-11-25: R1 done — the real Artemis Sensor in a lab

- New harness `tests/hub-compare/agent_lab.py`. The real `artemis-sensor`
  (0.19.8, the linux/amd64 musl build) runs in a container as a VM install
  with remote-write metrics. A small edge passes each request unchanged to
  both sides and answers the agent with the reference's status:
  - metrics → `artemis-rw-bridge` (built from its git HEAD, 24aa4cf) →
    VictoriaMetrics 1.154.1, and artemis-metrics;
  - logs → Loki 3.6.2 with the hub's `otlp_config`, and artemis-logs with
    the Loki mapping;
  - traces → Tempo 2.8.3, and artemis-traces.
  A file in the container gets log lines; an SDK-shaped app sends traces to
  the agent's intake, which enriches and forwards them.
- Three differences found, two fixed:
  - **Logs:** the agent sends `service_name` (from the file's name) without
    `service.name`. Loki drops that attribute and discovers a name, so the
    hub shows these streams as `unknown_service`. Checked read-only on the
    hub: `{platform="vm",source="file"}` streams are all `unknown_service`.
    The Loki mapping now drops it too; `logs_otlp_compare.py` gained that
    case (13/14, one empty on both).
  - **Traces:** Artemis wrote `"status":{"code":"STATUS_CODE_UNSET","message":""}`
    where Tempo leaves the field out. Now left out.
  - **Metrics:** values differ only past the 15th significant digit;
    VictoriaMetrics stores floats as decimals. Compared to a relative 1e-12.
    Not changed in Artemis.
- Result over 60 s: **508 of 508 series** (282 names) agree in labels and
  last value, **3 of 3 log queries** (streams, metadata, lines, error
  filter, counts by service and level) and **12 of 12 traces** (every span
  with resource, attributes, status and parent). No request refused.
- Loki answers OTLP logs with 204, artemis-logs with 200. The agent treats
  both as sent.
- **Profiles are not in the lab:** the agent's profiler samples with
  `perf_event_open` and unwinds x86-64 stacks, which cannot run under
  emulation on this arm64 host. `profiles_compare.py` covers agent-shaped
  pushes (48/48). A run with the real profiler needs a Linux x86-64 host and
  moves to R5's agent tests (X5).

## 2026-11-25: R3 — T2 span metrics

- The hub's APM collector config (`alloy.apm` in `unified-hub-config`, read
  only) is now in the repo as `tests/hub-compare/alloy-apm.alloy`. Only what
  reaches hub components changed: scrapes left out, local Tempo and
  VictoriaMetrics. Alloy needs `--stability.level=public-preview` for its
  file queue, as the hub's pod runs it.
- On the hub's VictoriaMetrics (read only) the pipeline stores 33.6k
  `traces_span_metrics_*` series, 1.6k `traces_service_graph_*` and 1.1k
  `traces_errors_*`.
- New `[apm]` in artemis-traces (`src/apm.rs`): span metrics generators as
  Alloy's spanmetrics connector, sent as OTLP to artemis-metrics, whose Alloy
  projection (M9) names and labels them. Two generators reproduce the hub's
  `apm` and `errors` connectors.
- New harness `tests/hub-compare/apm_compare.py`: hub-shaped spans (HTTP
  servers and clients, database and cache clients, Kafka producer/consumer,
  `peer.service`, errors with long messages, canary secrets) go to Alloy and
  to artemis-traces. Result: **165 of 165 span metric series agree** in
  labels and values. Error metrics: 4 of 5. The fifth carries the status
  message that the hub redacts first (`token=[REDACTED]`); that is T4.


## 2026-11-25: R3 — T4 span redaction

- New `[redact]` in artemis-traces (`src/redact.rs`): resource attributes
  dropped by name, span attributes dropped by a key pattern, and pattern
  replacements in span attributes, event attributes and the status message.
  It runs on every request before storage and before span metrics, as the
  hub's `sanitize` transform runs before Tempo and the connectors.
- `apm_compare.py` now gives artemis-traces the hub's sanitize rules and also
  compares the stored traces (Tempo behind Alloy against artemis-traces).
  Result: span metrics 165/165, **error metrics 5/5**, **stored traces 12/12
  agree**.
- The canary is still in one attribute per trace in both stores: the hub's
  rules leave a Redis `db.statement` like `GET session:<secret>` alone. That
  is the hub's rule set, not an Artemis gap; noted for the migration.


## 2026-11-25: R3 — T3 service graph, T6 decided

- New `[apm.service_graph]` in artemis-traces (`src/servicegraph.rs`), as
  Alloy's servicegraph connector: edges from client/server and
  producer/consumer pairs, `database` edges, and `virtual_node` edges after
  the store TTL (`user` for root servers, the first peer attribute for
  clients). Its metrics go out in the same OTLP flush as span metrics.
- Reference behaviour found with the hub's config: Alloy emits virtual edges
  only when spans arrive after the TTL, so the harness now sends one internal
  span 12 s after the last round. Artemis also expires at each flush.
- `apm_compare.py` result: span metrics 180/180, error metrics 5/5,
  **service graph 314/314**, stored traces 12/12, all agree.
- T6: one artemis-traces instance takes all of a hub's traces, so no trace-id
  routing is needed. Sharding later would need it in front.

R3 is complete: every series group and the stored traces agree with Alloy
running the hub's config. One caveat on "no canary reaches storage": a
secret in a Redis `db.statement` key (`GET session:<secret>`) passes the
hub's own rules, so it is stored on the hub and here alike. Closing it is a
rule change (one more `[[redact.replace]]`), to decide with the migration,
not a missing Artemis feature.


## 2026-11-25: R4 — load driver and baseline

- New crate `crates/artemis-load` (binary `artemis-hub-load`): remote-write
  1.0 traffic shaped like the hub's, sent unchanged to any number of
  targets. Series templates come from the hub's PromQL corpus
  (`tests/hub-compare/hub_profile.py`, 1,804 templates). The driver repeats
  them to `--series` slots and writes each slot every `series / rate`
  seconds. Churn needs no state: each slot keeps one identity for
  `series / churn-per-hour` hours, with phases spread over that lifetime.
  `--speedup` writes data time faster than wall time and ends at now, for
  accelerated retention runs. Defaults are the hub's numbers (1.19 M series,
  156 k samples/s, 150 k new series/h).
- Checked against VictoriaMetrics 1.154.1: 50,000 slots give exactly 50,000
  series; 300,000 samples accepted with no failure.
- **Baseline, current artemis-metrics** with its largest allowed limits
  (100 k series, 1 M points, 128 MiB state per tenant): with hub-shaped
  series (up to 33 labels) it refuses writes (429) after about 73,000
  samples, about 18,000 series. The engine keeps every sample in a
  `BTreeMap` in memory, charged 128 bytes each, behind a journal with
  snapshots. One million points is about six seconds of the hub's traffic.
  Tuning cannot close that gap: M1 needs a new storage engine (compressed
  chunks, on-disk blocks, a compact index).

Hub numbers read for the design (vmselect, read only): 1.61 M series
written today, 1.36 M in the last hour, **29.1 M over the 30-day
retention**, about 14 label pairs per series.

## 2026-11-25: R4 — storage design and S1 (chunks)

- Design in `docs/development/r4-metrics-storage.md`: head in memory for
  active series (interned symbols, postings, Gorilla chunks), WAL truncated
  at block cuts, immutable 2 h blocks on disk compacted to 24 h, retention by
  whole blocks, queries over head and blocks. Built in steps S1–S7 beside the
  current engine.
- S1: `artemis-metrics/src/tsdb/chunk.rs`, Prometheus' XOR chunk encoding
  (120 samples, delta-of-delta timestamps, XOR values). Bit-exact round trips
  including NaN, the stale marker, ±Inf, -0.0 and large time jumps. Measured:
  0.38 B/sample for a flat series, **1.77 B/sample for hub-shaped values with
  a few ms of scrape jitter**. That is against 128 B charged per sample
  today.


## 2026-11-25: R4 — S2 head

- `artemis-metrics/src/tsdb/head.rs`: interned label symbols, series holding
  symbol-id pairs plus an open chunk and closed chunks, postings per label
  pair, a label-set hash for writes. Same rules as the current engine: a
  repeated sample is a duplicate, a different value at a stored timestamp is
  a conflict; a sample older than the series' last one and not stored is
  refused as out of order (the current engine accepts any order).
  `truncate_before` drops chunks already written to a block and the series
  left empty, then rebuilds the lookup tables.
- Matchers give the same ids as the current engine (`=`, `!=`, `=~`, `!~`,
  missing label as ""), resolved through postings first.
- `examples/head_memory.rs`, hub-shaped series with one hour of 30 s
  samples: **200 k series 973 B RSS each, 1 M series 998 B each (952 MiB)**;
  34 M appends/s on one thread with the series ids known. At the hub's
  1.61 M series that is about 1.6 GiB for the head.
- The WAL moves to S3. The current journal writes every label with every
  batch and caps the WAL at 256 MiB; at the hub's rate that is a checkpoint
  every few minutes. The new WAL writes a series' labels once and samples as
  (ref, t, v), and is truncated when a block is written.


## 2026-11-25: R4 — S3a WAL

- `artemis-metrics/src/tsdb/wal.rs`: segments of `[len][crc32][payload]`
  frames. Series records carry labels once; sample records carry
  `(ref, t, v)`, zstd-compressed; chunk records appear only in checkpoints.
  Every append is fsynced before it returns.
- A checkpoint (`<seq>.ckpt`, written to a temporary file and renamed) holds
  the head as series plus chunk records and replaces every older segment.
  Replay = checkpoint + later segments. Replaying a record already in the
  checkpoint is harmless: series restore once, samples come back as
  duplicates.
- A torn frame at the end of the last segment (a crash mid-write) is cut off
  and writing continues; damage anywhere else refuses to open.
- `Head::checkpoint_records` / `restore_series` / `restore_chunk` rebuild an
  identical head (labels, samples, matchers, ids), and appending continues
  where it stopped.

Next: S3b, blocks (writer, memory-mapped reader, cutting the head).

## 2026-11-25: R4 — S3b blocks

- `artemis-metrics/src/tsdb/block.rs`: a block is a directory
  `<min>-<max>-<level>` holding `chunks`, `index` (sorted symbols, series as
  symbol-id pairs plus chunk list, delta-coded postings per label pair, the
  postings table, a table of contents with CRC32) and `meta.json`. It is
  written into `<name>.tmp`, fsynced, renamed, and the parent directory
  fsynced.
- Reading uses positioned reads instead of memory maps: the workspace keeps
  `unsafe_code = "forbid"`, and `read_at` leaves the files in the page cache
  just the same. An open block keeps one offset per symbol and one entry per
  label pair on the heap. Symbols are found by binary search, `=` by the
  postings table, `=~` by scanning one label name's values; every matcher is
  then checked against the series' labels, so `!=` and empty matches agree
  with the head.
- `cut_head` moves only whole chunks ending before the cut into a block and
  truncates the head, so no sample is in both.
- A damaged table of contents is refused on open.

Next: S4, queries across head and blocks behind `storage = "tsdb"`.

## 2026-11-25: R4 — S4 queries across head and blocks

- `artemis-metrics/src/tsdb/store.rs`: per tenant a head, its blocks and
  metadata, one WAL for all tenants, a `LOCK` file. `Engine` uses it when
  `[limits] storage = "tsdb"`; every public `Engine` call dispatches to it,
  so the HTTP server, PromQL engine and OTLP path are unchanged.
- Ingest is checked in full before anything is written (labels, floor,
  conflicts, order, limits), then logged (series records once, then
  `(ref, t, v)`), then applied. The head is cut into a 2 h block once it
  spans a block plus an hour, and the WAL is checkpointed after the cut.
- Selection merges every overlapping block and the head per label set,
  keyed by timestamp, so a sample replayed into the head after a crash
  between block write and checkpoint is returned once.
- Retention deletes whole blocks before the floor, truncates the head, and
  filters the rest at query time.
- Suites: `ARTEMIS_METRICS_TEST_STORAGE=tsdb cargo test -p artemis-metrics`
  runs the engine, HTTP, OTLP and query suites on the TSDB. All pass; two
  engine tests that assert sub-millisecond times and integer values exactly
  are journal-only (documented difference). A store test writes six hours,
  cuts blocks, reopens, applies retention and reopens again.
- Hub corpus (`metrics_compare.py --storage tsdb`, 1,804 series, 2 h):
  666/666 answered queries match VictoriaMetrics 1.154.1, the same verdicts
  as the journal engine.

Next: S5, compaction 2 h → 24 h and retention by block at accelerated time.

## 2026-11-25: R4 — S5 compaction and retention by block

- `block::Writer` streams a block (series in label order, the series
  section buffered in a temporary file); `block::write` and
  `block::compact` both use it. `compact` merges sources a series at a time
  and keeps one sample per timestamp.
- The store merges a day's 2 h blocks into one level-1 block once the cut
  has passed the day's end, then deletes the sources; leftovers of a crash
  in between are deleted on open.
- Accelerated test: 30 days of 3 series at one sample a minute, an hour per
  write. 28–30 level-1 blocks plus at most 12 level-0 blocks remain, every
  sample is stored once and returned once; retention to the last 7 days
  leaves at most 19 blocks, and the same after reopening.
- Both storage modes pass every artemis-metrics suite; workspace clippy is
  clean.

Next: S6, the full-scale run (1.6 M series, 156 k samples/s, churn) with
`artemis-hub-load` against VictoriaMetrics: RAM, CPU, disk.

## 2026-11-25: R4 — S6 full scale, steady state

Same load to each, run separately on one laptop (10 cores, 24 GiB):
`artemis-hub-load` with 1.6 M series, 156 k samples/s, 150 k new series
per hour, 10 minutes, 16 workers, 4,000-sample batches. VictoriaMetrics
1.154.1 single-node in Docker (4 CPUs, 4 GiB); Artemis native.

| | Artemis tsdb, first run | Artemis tsdb, after fixes | VictoriaMetrics |
|---|---|---|---|
| Samples accepted | 94.4 M, 0 failures | 94.4 M, 0 failures | 94.4 M, 0 failures |
| Rate | 155.5 k/s | 156.9 k/s | 158.5 k/s |
| Resident memory | 1.2–2.4 GiB | 1.7–2.4 GiB | 1.0–1.3 GiB |
| CPU | 417 s | 204 s | 199 s |
| Write latency p50 / p99 / max | 172 ms / 2.2 s / 7.3 s | 125 ms / 208 ms / 3.8 s | 16 ms / 340 ms / 1.6 s |
| Driver lag | 6.4 s | 11 ms | 3.2 s |
| Disk | 566 MB (WAL) | 565 MB (WAL) | 749 MB |

Fixes found by profiling (`sample`) the first run:
- remote-write bodies were decompressed and parsed while holding the engine
  lock; they are now decoded first, so writers only queue to apply;
- the head's byte count walked every series twice per write for the limit
  check (30× the cost of ingest itself); writes now keep a running estimate
  that is re-measured at every cut, retention and open, and `accounting()`
  still reports the exact figure.

Memory is about 1.5 KiB per active series including request buffers, well
inside the 20 GiB budget. Each write is fsynced before it is acknowledged,
which is most of the p50 gap to VictoriaMetrics (which acknowledges before
its data reaches disk). Blocks do not appear in ten minutes; a run long
enough to cut and compact at this rate follows.

## 2026-11-25: R4 — S6 full scale through block cuts

A 2.5-hour run at the hub's rate (1.6 M series, 156 k samples/s, 150 k new
series per hour) wrote 1.40 billion samples with no failures, p50 126 ms and
p99 196 ms. The first block held 1.66 M series and 380 M samples in 2.94
bytes per sample (chunks 2.44, index 0.50). It also found three problems:

- the cut ran inside the write that made it due: writes stalled for up to
  36 s;
- the cut gathered every sample it moved, and the checkpoint copied the
  head: resident memory peaked at 7.5 GiB;
- retention ran every minute (the floor always advances) and checkpointed
  the whole head each time.

Fixes:
- cuts, WAL checkpoints and compaction are jobs (`Store::next_job`,
  `Job::run`, `Store::finish_job`). The server runs them on one background
  thread from its maintenance tick and holds the engine lock only to start
  and finish each; tests and tools without a server still run them inline;
- head chunks are shared (`Arc<[u8]>`), so a cut and a checkpoint take them
  without copying; a cut writes them into the block as they are, labels as
  symbol ids into a shared symbol table;
- the WAL is cut when the cut finishes, and the checkpoint for that segment
  is written by `wal::write_checkpoint` without the log, while writes go to
  the new segment;
- retention truncates and checkpoints the head only when a chunk ends
  before the floor.

Accelerated run after the fixes (same wall-clock rate, data time 4×, 40
minutes, two cuts on the background thread): 374 M samples, no failures,
p50 125 ms, p99 182 ms, max 331 ms (before: 36 s), driver lag 12 ms, peak
resident memory 3.8 GiB (before: 7.5 GiB). Finishing a cut still holds the
lock for about 2 s (the head rebuild and taking the checkpoint records);
writing the checkpoint (1–2.6 s) does not hold it.

A store test runs the jobs by hand and writes between each job's run and
its finish: nothing is lost, before or after reopening.

Verdict for the 20 GiB budget: met with room to spare. At the hub's scale
Artemis holds 2–4 GiB against VictoriaMetrics' 1–1.3 GiB, uses the same CPU
(204 s against 199 s per 10 minutes), answers writes with a lower p99 and a
higher p50 (every write is fsynced before it is acknowledged), and stores
blocks in 2.94 bytes per sample.

Next: S7, query performance on the hub corpus at full scale.

## R4 S7 — queries at the hub's scale (2026-11-25)

Per-query limits are configurable (`[query]`: series, input points and
bytes, output points, work), defaults unchanged; the hub's largest
histogram has 447 k series, so a hub deployment raises them.

`tests/hub-compare/query_scale.py` loads hub-load data into VictoriaMetrics
1.154.1 and the TSDB and runs the whole corpus against both. Its first small
run (20 k series, churn 150 k/h) found 30 range queries that disagreed —
correctness, not speed. All were MetricsQL edges that the hubgen
comparison (continuous series, no churn) never reaches:

- a bare selector's window in the victoriametrics dialect is the step
  widened to the series' tolerated gap, not five minutes, so a stopped pod
  leaves the dashboard after one interval (Artemis kept it for five
  minutes); the gap is measured from two samples kept before the first
  evaluation;
- a counter dip of less than an eighth adds the dip back and later samples
  compare with the raw value (Artemis flattened it and lost later
  increases: this also made 14 answers "close" instead of equal);
- `increase` of a lone sample uses it as its baseline; `deriv` of one sample
  is 0 and `-x` is `0 - x`, so `x / -deriv(...)` of a new series is +Inf.

After the fixes: 656 match, 103 empty on both, 0 close, 1 mismatch: a
`histogram_quantile` over hub-load's non-cumulative buckets, where both
engines have the same bucket rates and a last-digit rounding moves the
quantile to another bucket (real buckets are cumulative). The hubgen
comparison stays 666/666 on both storages. Latency at this size is the same
as VictoriaMetrics (p50 1 ms).

Full scale (`query_scale.py` defaults: 1.6 M series, churn 150 k/h, 30
minutes at the hub's wall-clock rate = two hours of data, 281.6 M samples,
no failures on either target), every corpus query against both at one time:

| | p50 | p95 | p99 | max | total |
|---|---|---|---|---|---|
| VictoriaMetrics 1.154.1 | 7 ms | 69 ms | 157 ms | 323 ms | 12.5 s |
| Artemis (TSDB) | 2 ms | 120 ms | 808 ms | 1.99 s | 24.0 s |

- Answers: 211 match, 549 empty on both, no mismatch, none rejected under
  the hub `[query]` limits. The many empty answers come from the load's
  41 s data interval (4× time-lapse), which leaves `[1m]` windows with one
  sample; both engines agree on them.
- Median per-query ratio 0.38 (Artemis faster on most queries); the tail is
  `histogram_quantile` over the span-metrics histogram (0.8–2 s against
  0.1–0.3 s), where Artemis decodes every bucket series' chunks serially.
- Memory: 1.0 GiB before the queries, 1.8 GiB peak while running them.

Verdict: hub dashboards are served within 2 s at the hub's scale with the
same answers as VictoriaMetrics. Possible later work, not needed for the
budget: evaluate large histogram selections in parallel or cache decoded
chunks between steps.

**2026-11-26, p95 brought level with VictoriaMetrics.** Readiness condition 4
asks for a corpus p95 no slower than the reference, which 120 ms against
69 ms was not. A profile of the slowest queries (macOS `sample`) put most of
the time in step-by-step evaluation, not in reading chunks: every step
cloned every input series' labels and regrouped them through a `BTreeMap`,
and searched each series' points through `Option<Timestamp>` with `i128`
conversions. Three changes, each checked at 666/666 against VictoriaMetrics
(`metrics_compare.py`):

- An aggregation directly over `rate`/`increase`/… or a plain selector
  works out each input series' group once per query and adds into an array
  at each step (662d458, 8400322).
- Each counter series keeps its point times as plain nanoseconds (662d458).
- A subquery keeps its inner expression's answers by instant: its instants
  are multiples of its step, so consecutive outer steps share all but the
  newest (8400322; tested against an oracle that asks the inner expression
  at every instant itself, which catches a wrong lookup).

| Full scale, same load | p50 | p95 | p99 | max | total |
|---|---|---|---|---|---|
| VictoriaMetrics 1.154.1 | 6 ms | 61 ms | 131 ms | 316 ms | 10.9 s |
| Artemis before | 2 ms | 120 ms | 808 ms | 1.99 s | 24.0 s |
| Artemis after 662d458 | 2 ms | 103 ms | 235 ms | 1.13 s | 14.2 s |
| Artemis after 8400322 | 2 ms | **60 ms** | 202 ms | 745 ms | 11.7 s |

Answers unchanged (211 match, 549 empty on both), memory 0.8 GiB before the
queries and 2.0 GiB at peak. The tail left is a 24-hour
`max_over_time(timestamp(…))` and subqueries over `histogram_quantile`.

## R4 L6 — logs sealed into blocks, at the hub's rate (2026-11-25)

Design: `docs/development/r4-logs-traces-storage.md`. Built: block files in
`artemis-storage` (`block.rs`), sealing, queries across the head and blocks,
retention by block (commit fa8675e). The Loki comparison stays 143/143 with
sealing off and on (`logs_compare.py --seal`, 8 blocks).

`tests/hub-compare/logs_load.py` pushes the hub's rate for 20 minutes
(2,518 lines/s, 485 streams, 328-byte lines that carry random trace, span
and request IDs, so they compress worse than real ones) with a 128 MiB head:

| | |
|---|---|
| Lines | 3,024,000, no push refused |
| Push latency | p50 9 ms, p99 160 ms, max 173 ms |
| Resident memory | 111 MiB peak |
| Blocks | 20 (one a minute), each seal ~150 k events in ≤ 164 ms |
| Disk | 105.7 B/line, 3.1× over raw |
| 15 days at the hub's rate | ~321 GiB on local disk |
| Queries (whole window) | narrow selector + filter 5 ms, broad latest 100 lines 7 ms |

Fixed on the way, both only visible at this rate:

- The head's 200 k event limit filled in ~80 s, long before `seal_bytes`,
  and pushes were refused (429). A head at three quarters of an event limit
  is now sealed whole (ddfe1fa).
- The minute's retention pass rewrote a full head as 1,181 separately
  fsynced snapshot segments, ~10 s under the engine lock (one push of 11 s).
  Retention now checkpoints only when the floor cuts the head, and segments
  are packed near the 1 MiB record limit (674501e).

zstd level (measured on the same synthetic lines): level 19 saves 10–20 %
over level 3 and only with larger frames; the random IDs are about half of
the compressed bytes. Real hub lines should compress better; a read-only
sample from the hub's Loki will replace this estimate.

Then (53fdf25) reads are answered from a snapshot taken under the engine
lock — copies of the matching head streams in the read's range and shared
handles to the sealed blocks — and run after the lock is released; an open
block stays readable after retention deletes its file. `max_visited_events`
may be set up to 50 M (the metric path decodes one frame at a time, so the
bound is CPU). Same 20-minute run, with a reader repeating the hour's
`sum by (service_name) (count_over_time({source="app"} |= "error" [5m]))`
for the last two minutes:

| | |
|---|---|
| Push latency, whole run | p50 9 ms, p99 160 ms, max 176 ms |
| Push latency while the reader runs | p50 6 ms, p99 146 ms, max 146 ms (168 pushes) |
| The hour's metric query | 562 runs, p50 217 ms, max 346 ms, no errors |
| After the load | 10-minute count 136 ms, 1-hour count 231 ms |
| Resident memory | 135 MiB peak |

Compaction (454b7e9): maintenance merges the sealed blocks of the oldest
hour that ended an hour before the newest event, one hour a pass, written
without the engine lock and swapped in under it (a late seal into a merged
hour is merged again). A merged block keeps every input's replay coverage
and names the files it replaces, so a crash before they are deleted is
resolved on open; `--compact` merges everything due. Merged frames hold at
most 8,192 events of one stream. Blocks also free their frame keys once the
labels are interned: a minute's block holds 83 KB of footer instead of
149 KB.

The same 20 minutes at 9× data time (three hours of data at the hub's line
rate) merged two hours while pushes and the hour-long metric query ran:

| | |
|---|---|
| Merges | 2 → 1 block in 0.38 s, 7 → 1 in 1.0 s (off the lock) |
| Push latency | p99 153 ms, max 173 ms; while querying max 154 ms |
| The hour's metric query | 1,389 runs, p50 84 ms, max 223 ms |
| Blocks left | 13 (from 22), 1.9 MB of footers |

At the hub's real rate an hour is ~60 blocks (~1 GB compressed); by the
measured cost (~0.15 s a block) a merge takes ~9 s off the lock. Fifteen
days are then ~360 hourly blocks: footers in the tens of MB instead of
~3 GB.

## R4 T5 — traces sealed into blocks, at the hub's rate (2026-11-25)

Design: `docs/development/r4-logs-traces-storage.md` ("Traces (T5)").
Built: sealing idle traces (or the whole head near a limit) into block
files, reads across the head and the blocks, replay that keeps each span
once after a crash between block and checkpoint, retention by block
(1cc0e9b), hourly merges with `--compact` and `/metrics` gauges (0a32aa6).
The Tempo comparison stays 88/88 with sealing off and on
(`traces_compare.py --seal`, 23 blocks).

`tests/hub-compare/traces_load.py` pushes the hub's rate for 20 minutes
(531 spans/s, ~450 bytes a span with random trace, span and request IDs; a
third of the traces send their last span one push later) with a reader
repeating an hour-long `quantile_over_time` and a search for the last two
minutes. Three runs, fixing what each showed:

| | Run 1 (f85cf07) | Run 2 (d75f471) | Run 3 (f5cbcee) |
|---|---|---|---|
| Spans | 634,084, none refused | same | same |
| Push latency | p99 553 ms | p99 106 ms | p99 104 ms |
| Push latency while the reader runs | p99 1.37 s | p99 927 ms | **p99 94 ms** |
| Seal (71 blocks, one every ~17 s) | up to 840 ms, growing | p50 91 ms, max 101 ms | p50 89 ms, max 156 ms |
| Footers in memory | 34.7 MB | 0.78 MB | 0.78 MB |
| Disk | 91.5 B/span | 64.9 B/span (6.9× over raw) | same |
| 15 days at the hub's rate | ~59 GiB | ~42 GiB | ~42 GiB |
| Resident memory | 95 MiB | 66 MiB | 96 MiB |
| Hour-long TraceQL metrics | 0.95 s | 0.93 s | 0.9 s (off the lock) |
| Trace by ID (200 sampled) | p50 5 ms, all whole | same | same |

Fixed on the way, all only visible at this rate:

- The head's byte charge (512 bytes per index posting) filled the tenant
  byte limit in ~25 s, before any trace was idle for 30 s, and pushes were
  refused. Three quarters of a byte limit now seals the whole head
  (f85cf07), as three quarters of a span limit did.
- An indexed search stopped as soon as no head span had the value, though
  blocks did; a resent span could be in two blocks and count twice. Both
  fixed in daf5856.
- Exact postings cost ~490 KB of memory per 17-second block, nearly all for
  near-unique values (URL paths with IDs, client addresses, pod names): tens
  of GB over 15 days. Each frame now has a bloom filter of its index keys
  (10 bits a key), freed from the raw metadata once decoded (d75f471).
- Seals slowed as blocks accumulated: checking sealed spans against every
  older block decoded frames for the trace bloom's false positives. Only
  blocks whose time span covers the span are checked now (d75f471).
- Reads held the engine lock for up to a second. Searches, tag lookups,
  TraceQL metrics and trace by ID now run on a snapshot: the head traces in
  the read's range and shared handles to the blocks (f5cbcee).

Run 4 replays three hours of data time in the same 20 minutes
(`--speedup 9`, still 531 spans/s on the wire), so hours settle and merge
under load. It found that merging every block of an hour at once read 200
inputs and reached 431 MiB; merges now take at most 32 blocks (5f6a4a0) and
merge an hour's seals with each other before touching the hour's merged
block, which would otherwise be rewritten on every pass (6d98465; a late
trace sealed into a merged hour merges back into one block, b56354f).
Frames also group spans by resource and scope, so a resource-only filter
skips whole groups without decoding them (bd3b372).

| | Run 4 (6d98465, 9× data time) |
|---|---|
| Spans | 634,084, none refused |
| Push latency | p99 93 ms; p99 76 ms while the reader runs |
| Merges | 8, 32 inputs in 154–174 ms, the largest 511 ms |
| Resident memory | max 111 MiB, 54 MiB at the end |
| Disk | 65.1 B/span (6.9× over raw), ~42 GiB for 15 days |
| Hour-long TraceQL metrics | 0.16–0.31 s; three hours 0.47 s |
| Search, full window | 82–86 ms indexed or not |
| Trace by ID | p50 8 ms, max 20 ms, all whole |

391 blocks remain at the end: at 9× data time seals arrive faster than one
merge pass a minute, which the real rate (one seal every ~17 s, about 210 an
hour against 32 merged a minute) does not.

How far TraceQL metrics must reach: Artemis Insight answers ranges over 24 hours
from span metrics in Prometheus, and Tempo's 168 hours is only its cap, so
the practical target is 24 hours. At ~0.7 µs a span that is ~46 million
spans, ~30 s on one core. Frames are now decoded in parallel, up to eight
at a time and visited in order (a batch starts at one frame and doubles, so
a search that stops early decodes little more than it reads). On the same
three hours (`--minutes 5 --speedup 36`, 158,884 spans) TraceQL metrics went
from 77 to 39 ms for an hour and from 115 to 45 ms for the whole window, with
push p99 unchanged (70 → 78 ms) and searches unchanged; 24 hours projects to
~13 s. The visit itself is still one thread. Real span compression still needs a read-only sample from
the hub's Tempo.

## R5 — M7, L7, P4, X2: retention and disk guard at runtime (2026-11-26)

The hub's control plane sets retention per signal and a disk guard (high
85 %, low 75 % for Pyroscope) while the stores run. Artemis read retention
from its config file at start only. Now every store (metrics b859d6c, logs
cfdb117, traces f003ece, profiles 272c8f3) serves its settings on the admin
listener:

- `GET /settings` returns `{"retention_secs": …, "disk_guard": {"high_pct":
  …, "low_pct": …} | null}`.
- `PUT /settings` with the same JSON replaces them. It needs
  `Authorization: Bearer <token>` matching the new `admin_token_sha256` in
  the config; without that setting the settings are read-only (403). A bad
  body is 400 and changes nothing.
- Saved settings go to `settings.json` in the data directory (temporary
  file, fsync, rename, directory fsync) and win over the config file's
  `retention_secs` after a restart, also for the offline `--compact`.
- The next maintenance pass applies them. Retention only ever raises the
  floor, so a longer retention keeps what is left and a shorter one drops
  the older data. The disk guard reads the filesystem holding the data
  directory (`statvfs`, counted as `df` does); at or above `high_pct` it
  raises the floor in up to 48 steps until use is at most `low_pct`, never
  past an hour before now, and logs a warning.
- `/metrics` adds `artemis_<signal>_retention_seconds`,
  `_disk_guard_high_percent`, `_disk_guard_low_percent`,
  `_disk_used_percent` and `_disk_guard_raises_total`.
- Profiles gained `allow_remote_admin`, as the other stores have, so a
  settings client in another pod can reach it.

The shared part (validation, saving, the token check, the guard's stepping)
is `artemis_storage::settings`, unit-tested with a scripted disk. Each store
has an HTTP test: data three hours old is answered, a PUT without the token
or with a tenant token is 403, a PUT with retention 3600 s drops the old data
at the next maintenance and keeps the new, and a reopened store reports the
saved settings.

## R5 — M5: vmalert on Artemis (2026-11-26)

vmalert 1.154.1 (the hub's image digest) runs the hub's rules with Artemis
as datasource, remote-read and remote-write target, with the hub's flags
(`-evaluationInterval=30s`, `-notifier.blackhole`). The rules are copied
from the hub's `artemis-vmalert-rules` ConfigMap (read from an Artemis Insight
backup) into `tests/hub-corpus/vmalert/`: `artemis-rules.yml` (27 alerts,
16 records), `artemis-hub-health.yml` (18 alerts), `artemis-apm-rollup.yml`
(1 record); all pass `vmalert -dryRun`.

Two things stopped vmalert, both fixed:

- vmalert posts `/api/v1/query` with the parameters in the URL and an empty
  body. Artemis answered 415 (it wanted a form body), so every rule failed.
  A query POST now takes its parameters from the URL, a URL-encoded form
  body, or both; any other body is still 415.
- On start vmalert restores each alert with a `for` from
  `default_rollup(ALERTS_FOR_STATE{...}[3600s])`. `default_rollup` is
  MetricsQL; Artemis now answers it as VictoriaMetrics does (checked against
  VM 1.154.1): the last sample in the window, metric name kept.

vmalert first writes with VictoriaMetrics' own remote-write protocol, gets
415 and downgrades to Prometheus remote write for good, as it does against
Prometheus; one block is re-sent, nothing is lost.

`tests/hub-compare/vmalert_compare.py` feeds VM and Artemis the same
hub-shaped load in real time (200 k series, 10 k samples/s), runs one
vmalert on each after 6 minutes, compares after 10 more, then restarts both
vmalerts. Everything vmalert writes carries `artemis_vmalert="1"`
(`-external.label`), because the hub profile has `ALERTS` series of its
own. Result (`results/vmalert-compare.json`):

| | VictoriaMetrics | Artemis |
|---|---|---|
| rules (47 alerting, 18 recording) healthy | 65 | 65 |
| same state and sample count as VM | | 65 / 65 |
| recorded series identical | | 18 / 18 |
| alerts pending or firing | 136 | 136, the same set |
| `ALERTS` / `ALERTS_FOR_STATE` stored | 136 / 136 | identical |
| after restart: alerts back, `activeAt` kept | 136, 132 | 136, 132 |

The four whose `activeAt` moves on both are `ArtemisHubDiskGuardPruning`,
which has no `for`; vmalert restores state only for rules with one, so it
starts them again at the first evaluation.

M5 is met with vmalert kept as it is: point `-datasource.url`,
`-remoteRead.url` and `-remoteWrite.url` at Artemis and add the three
`-*.bearerToken` flags. A ruler inside Artemis stays a later option.

## R5 — X3: Artemis' own health, alerts equivalent to the hub's (2026-11-26)

Every store's admin `/metrics` now carries what the hub's health alerts read
from Tempo, Loki, VictoriaMetrics and Pyroscope (`artemis_storage::ops`,
shared through the settings `Runtime`):

- `artemis_<store>_request_duration_seconds{kind="write"|"query"}`
  (histogram, buckets up to 60 s) and `_request_server_errors_total{kind}`,
  from a middleware on each data router; the kind comes from the path (a
  profile upload is a POST to the profile list).
- `_healthy`: 0 once a storage failure made the store refuse writes (the
  counterpart of `vm_storage_is_read_only`).
- `_maintenance_failures_total`, `_maintenance_last_success_timestamp_seconds`:
  retention, disk guard and merges, which is where Tempo's compactor and
  blocklist poller live in Artemis.
- `_disk_guard_stuck`: the guard raised the floor to an hour before now and
  the disk is still above the low mark (the hub's `artemis_disk_guard_stuck`).
- `process_cpu_seconds_total`, `process_start_time_seconds`, and on Linux
  `process_resident_memory_bytes` and `process_open_fds`.

`deploy/rules/artemis-hub-health.yml` holds 17 alerts: volume filling/full,
guard pruning/stuck, store down, read-only, maintenance failing, requests
failing, slow queries, memory, CPU, and ingest stalled or refused per store.
Its header lists the hub alerts with no counterpart and why (object store,
Tempo's reader autoscaling, Alloy and Longhorn). `deploy/rules/README.md`
has the scrape jobs the rules expect (`artemis-<store>`, label `store`).

Tested two ways:

- `deploy/rules/artemis-hub-health.test.yml`, `vmalert-tool unittest`: a
  firing case per rule at full `for` durations, with the summaries, and a
  healthy hub that fires none. It caught one design fault: "maintenance has
  not succeeded" was `time() - last_success`, which depends on the
  evaluator's clock; it is now `changes(last_success[30m]) == 0`.
- `tests/hub-compare/artemis_health_rules.py`, live: the four stores as
  built, vmagent 1.154.1 scraping them into artemis-metrics, vmalert 1.154.1
  evaluating the rules on Artemis (`for` shortened). As started, exactly
  `ArtemisTracesNotStored` and `ArtemisProfileIngestionStalled` fire (no
  spans, no profiles yet; this disk is 79% used, under both volume marks).
  Then one span reaches traces, the traces guard is set under the disk's
  use, profiles is stopped and logs get a push with a bad token: the trace
  alert clears and `ArtemisDiskGuardPruning{store="traces"}`,
  `ArtemisDiskGuardStuck{store="traces"}` (18 raises, stuck = 1),
  `ArtemisStoreDown{store="profiles"}` and `ArtemisLogIngestionDiscards`
  fire. No rule errors on Artemis. Result in
  `results/artemis-health-rules.json`.

Not driven live: read-only (needs a storage failure), slow queries, memory
and CPU; the unit tests cover their logic, and the live run shows their
families are exported (memory only on Linux).

## R5 — X4: online snapshots (2026-11-26)

Each store snapshots itself while it keeps taking writes, like
VictoriaMetrics' `/snapshot/create`: `POST /snapshots` on the admin port (admin
token), `GET /snapshots` to list, `DELETE /snapshots/{name}`
(`artemis_storage::snapshot`, `Runtime::snapshots`). Under the store's lock it
hard-links what never changes again, writes manifests from memory and opens
growing files with their current length; after the lock it copies those
prefixes, hashes everything into `snapshot.json` and renames the partial
directory into place. Files the store deletes meanwhile stay readable through
the links and handles.

- logs, traces: journal plus every sealed block. A block sealed but not yet
  checkpointed is already handled on open (`through`), so the lock is enough.
- profiles: the journal.
- metrics: the journal and, with the TSDB, `state.json`, the newest WAL
  checkpoint and the segments after it (the active one copied to its flushed
  length) and every live block's files. Cuts, checkpoints and compactions run
  outside the lock and delete files, so a snapshot waits for a running one.

Restore and verify: `scripts/artemis_backup.py snapshot-verify` and
`snapshot-restore` (every listed file present with its size and SHA-256,
nothing else, no links; a fresh private directory without `snapshot.json`).
Alerts: `artemis_<store>_snapshot_failures_total` and
`_snapshot_last_success_timestamp_seconds` feed `ArtemisSnapshotFailed` and
`ArtemisSnapshotMissing` (no snapshot in 7 h; a restart resets the time to 0,
which counts as a change, so it delays the alert instead of firing it), the
counterparts of `UnifiedBackupFailed`/`Missing`. 19 alerts in all; the
vmalert-tool unit tests pass.

Tested:

- unit: a journal snapshot reopens with what was written when it began while
  the journal appends and checkpoints (`crates/artemis-storage/tests/snapshot.rs`);
  logs and traces engines snapshot, then keep ingesting, sealing, merging and
  applying retention that deletes linked blocks, and the restored copy answers
  every query exactly as an engine fed only the first part does; metrics
  through the HTTP API, journal and TSDB (a block, the checkpoint and the WAL
  in the snapshot), including a write after the snapshot that the copy lacks.
- live (`tests/integration/online_snapshot.py`, the built binaries): a writer
  thread writes continuously while the snapshot is requested; the restored
  store holds every write acknowledged before the request and an unbroken
  prefix of the racing ones. Metrics journal 116 acknowledged / 117 restored of
  188, metrics TSDB 123 / 124 of 197, logs 115 / 116 of 184, traces 102 / 103
  of 168, profiles 116 / 118 of 184. A flipped byte and a stray file fail
  verification; a request without the admin token is refused.

Found on the way: the offline drill (`tests/integration/storage_backup.py`)
fails for logs at this commit and the one before. Since L6 a compacted log
journal is empty because the data sits in sealed blocks, and the offline
utility copies only the journal: an offline backup of logs or traces would
miss every sealed block, and one of a TSDB metrics store every sample (all
under `tsdb/`). Fixed in the next commit: the utility now takes `blocks/` and
`tsdb/` (without locks and `*.tmp` leftovers) and verify checks them like the
journal. The drill expects two files for a compacted log journal (its records
stay in the WAL) and gained a TSDB metrics case: backup, verify, restore and
read back, a changed segment byte and a stray file rejected. Online snapshots
already included both.

## R5 — X5: restarts under the real agent's load (2026-11-26)

`tests/hub-compare/agent_restart.py` runs the real `artemis-sensor` 0.19.11
(linux/amd64 musl, in a container as a VM install, 5 s interval) against
Artemis only (metrics on the TSDB), through an edge that answers 503 while a
store is down, as the hub's edge does for a backend it cannot reach. A log
file gets a numbered line every second and an SDK-shaped app sends a trace
every two seconds. Over 200 s each store is restarted like a pod (SIGTERM,
then a new process on the same data directory):

- metrics: down 4 s (under one interval), then at once;
- logs and traces: down 30 s each, then at once.

What the agent does with a failed send, read from its source: logs and
traces go to a spool on disk (256 MiB each) and are sent oldest first once
the backend answers; a failed remote-write batch is kept for one retry at the
next cycle and dropped if that fails too. So metrics survive an outage
shorter than one interval, logs and traces any outage their spool holds. The
hub's VictoriaMetrics restarts meet the same rule.

Result (`results/agent-restart.json`):

- every stop is a clean exit 0 within 5 ms; an immediate restart answers again
  after 0.31 s (WAL and head replay included), far under the interval;
- metrics: one write answered 503 during the 4 s outage and was retried; no
  gap longer than one interval (max 5.01 s) in any of the 27 agent series;
- logs: 191 of 191 numbered lines stored, none twice, after 15 answers of 503;
- traces: 95 of 95 traces complete with both spans, after 4 answers of 503
  (the agent spools and retries with backoff).

Not covered: the agent's profiler (x86-64 only, see R1), and an outage longer
than one interval for metrics, which loses batches by the agent's design,
the same against the hub.

## R5 — X1: Helm chart, tested on k3s (2026-11-26)

`deploy/helm/artemis` installs the four stores into a namespace of their own.
Each store gets:

- a StatefulSet with one replica, one PVC, a restricted securityContext and a
  read-only root;
- a config Secret, generated from values; every rendered config passes
  `--check-config`;
- a data Service and an admin Service;
- a NetworkPolicy that denies anything not listed.

There is also an optional snapshot CronJob, which calls `POST /snapshots` on
each store and keeps the newest N. See the chart's README.

`tests/kubernetes/helm_lab.py` starts k3s v1.31.4 in a container and uses its
own kubeconfig. The namespace enforces Pod Security `restricted`. It then runs
the following (result in `tests/kubernetes/results/helm-lab.json`):

1. install, and write one record per store: a metric, a log line, a trace and
   a profile. All four read back.
2. upgrade, with double the retention and a new memory limit. All four pods
   restart and the records survive; the config holds the new retention.
3. rollback to revision 1. The records survive and the retention is back.
4. two CronJob runs with `keep = 1`. Each store holds exactly one snapshot,
   and the snapshot failure counter stays 0.
5. NetworkPolicy, probed from pods inside the cluster:

   | From | To | Result |
   |---|---|---|
   | client | data | 401 (reached, no token) |
   | other pod | data | blocked |
   | client | admin | blocked |
   | scraper | admin | 200 |

6. uninstall. All four PVCs are kept.

Found along the way: k3s's policy controller (kube-router) admits a new pod
only a few seconds after it starts. Until then the pod's connections are
refused in 0 ms. The snapshot job's pod is always new, so it now waits up to
a minute for each store's `/readyz` before calling it. The lab's probe pods
wait 10 s before probing, so "blocked" means refused by the policy, not by
that delay.

With X1, every R5 item is done.

## 2026-11-26 — R0–R5 status

Every roadmap item has a section above. Two IDs are covered under other
headings:

- M4 (query performance at the hub's scale) is "R4 S7";
- L5 (logs scale and query) is "R4 L6".

One item was open, and is the owner's decision:

- X6 (remote repository, image pipeline to Harbor). Only half of it is done:
  the baseline commit `6bff009` exists and all work since is committed
  locally. A remote, a push and a pipeline were left out on purpose, because
  this round was local-only and touched nothing outside this machine. The
  chart already expects images named `<registry>/artemis-<store>:<tag>`.

## 2026-11-26 — X6: release images

`scripts/build-images.sh` releases the stores the way the hub's other
components are released (`artemis-rw-bridge`, `artemis-sensor`):

1. it builds static `x86_64-unknown-linux-musl` binaries locally;
2. it builds one `FROM scratch` image per store on jump2, which cannot
   reach Docker Hub;
3. it pushes `registry.example.com/artemis/artemis-<store>:v<workspace version>`
   and prints each digest.

A tag already in the registry is never pushed again. Each image is 2–4 MB
compressed. With `--local`, the script builds the images in local Docker
only. The chart now defaults to these images.

The k3s lab runs the same `linux/amd64` images, under emulation on an arm64
machine. It found one bug: `/metrics` panicked in every store. Reading RSS
used `rustix::param::page_size()`. In a static build, rustix gets the page
size from the aux vector, and it panics when neither `PR_GET_AUXV` nor
`/proc/self/auxv` is available, as under QEMU. RSS now comes from `VmRSS` in
`/proc/self/status`, which is already in kB.

The glibc images never hit this, because there rustix asks libc. With the
fix the whole lab passes on the release images.

Two fixes to the lab itself:

- k3s containers are now removed with their volumes. 51 leaked k3s volumes
  had filled the Docker VM to disk pressure.
- Admin ports are now read from a pod inside the cluster, not through
  `kubectl port-forward`. Under emulation, port-forward dropped the
  connection.

**Released 2026-11-26** (the owner's choice).

- Repository: `https://git.example.com/observability/artemis`, beside
  `artemis-sensor`. Branch `main` is pushed with the whole history.
- Images, all pullable from the registry:

| Image | Digest |
|---|---|
| `registry.example.com/artemis/artemis-metrics:v0.1.0` | `sha256:f67a5a498e5582cd306d948e43dc4cae36d4074f18b2e7deac7eeee2ad076781` |
| `registry.example.com/artemis/artemis-logs:v0.1.0` | `sha256:b5e269fd8b06ec3b9c9b761e51a748a67b4e576a3d45df1f303375ce681a2350` |
| `registry.example.com/artemis/artemis-traces:v0.1.0` | `sha256:9b7d33753af54ed7fce7f5e98c8a7612281a41a6fd343f1fb5de36ddbdf91d66` |
| `registry.example.com/artemis/artemis-profiles:v0.1.0` | `sha256:cf4a6c30a25a7503fcfc22466a3fcd41f93a5a86bb6538be35fe937eabffa3b6` |

X6 is done, which closes R0–R5. A pipeline that builds and pushes on every
push to `main` is not set up. Releases are made with the script, the same
way `artemis-rw-bridge` is released.

## 2026-11-26: release v0.2.0

Block format 2 for metrics and the logs line limit (see
`disk-efficiency-plan.md`). Built and pushed with `scripts/build-images.sh`:

| Image | Digest |
|---|---|
| `registry.example.com/artemis/artemis-metrics:v0.2.0` | `sha256:27be3b0f2e21781dbf3d4e7725bf5546c23aaec3219b23d28830ef5e762c8b37` |
| `registry.example.com/artemis/artemis-logs:v0.2.0` | `sha256:b42bc105497c67ebf89d377b89f5ba21f892be21041925867553c964f4db895b` |
| `registry.example.com/artemis/artemis-traces:v0.2.0` | `sha256:d4ed2f964ceec7956217848ec31300358916bcfe8502e9f0a944fa50c2daff57` |
| `registry.example.com/artemis/artemis-profiles:v0.2.0` | `sha256:b4be456a5a38f8ff2751a2acc3910d286e3b0b534425e57a758560aa1f1fa13d` |

## 2026-11-26: profiles on disk and Pyroscope's ingest rules (branch `profiles-on-disk`)

The M2 profiles stage failed on Artemis' side
([artemis-hub-migration-plan.md](artemis-hub-migration-plan.md) §3, M2).
Design and full results: [profiles-on-disk.md](profiles-on-disk.md).

- **Rules, read from Pyroscope v1.18.1 (`dd2622d`).** Labels follow
  `ValidateLabels`: empty values dropped, at most 30 names (`__delta__`
  counted), names ≤ 1024 bytes, values ≤ 2048, `.` → `_`, then duplicates
  (a sanitized name with the same value merges, another value is 400).
  Stacks deeper than **1000** frames are **cut, not refused**, keeping the
  root side (`LocationId[len-1000:]`, the leaf is index 0); the hub's ~290
  are untouched. Also Pyroscope's 4 MiB, 16,000-sample, 100-label and
  65,535-byte symbol limits.
- **Storage.** A bounded head (sealed at 32 MiB or 300 s) behind the journal;
  per-tenant block files merged per hour; queries read head and blocks.
  The 429 now only means sealing fell behind.
- **Hub-scale test**, `ARTEMIS_HUB_SCALE_HOURS=24 cargo test --release -p
  artemis-profiles --test hub_scale -- --nocapture`: 3.72 M profiles at
  43/s, all accepted; RSS 211 → 232 (peak) → 220 MiB over 24 h; 1,064
  profiles/s ingest; 9,478 B/profile on disk.
- **Pyroscope comparison**, `python3 -I tests/hub-compare/profiles_compare.py`:
  60 / 60 match, including Alloy-shaped pushes and five refused pushes.
- **Not met yet: disk.** 15 days at 9.5 KB/profile is ~470 GiB against a
  20 Gi volume; the disk guard keeps the store running with ~15 h. Symbol
  and stack deduplication per block is the next step (see the design note).


## 2026-11-27: profile symbols and stacks once per frame (branch `profiles-on-disk`)

Follows the disk item above. Design: [profiles-on-disk.md](profiles-on-disk.md)
("Symbols once a frame", "Downloads").

- **Format 2.** A sealed frame (one series, up to 4096 of its profiles)
  keeps strings, resolved frames and stacks once; a profile keeps its
  samples as sorted stack-ID differences and values (counts when every
  value is a multiple of the period). Head and journal keep raw pprof.
  Merges move stacks between tables; flame graphs read the tables, never
  a pprof. Format 1 blocks (tests only) are refused on open.
- **24 h hub-scale run:** disk grows 41.1 MiB per hub hour (278 B/profile,
  was ~1.36 GiB), ~14.5 GiB for 15 days, inside the 20 Gi volume on
  synthetic profiles. RSS 219 MiB peak, 212 MiB at hour 24. One-service
  merge 207 → 32 ms; SelectSeries over a day of all CPU 50 → 2.8 s. Ingest
  1,064 → 545 profiles/s (13× the hub), as a seal now parses each pprof.
- **Pyroscope comparison:** 60 / 60 match, answered from 9 sealed blocks.
- **Changed behaviour:** a sealed profile downloads as a pprof rebuilt from
  the tables (same stacks, values, times, period; no sample labels or
  unknown sample types).
- **Open:** confirm the disk rate on a captured hour of the hub's real
  profiles.
