# Phase 3 service measurements and query-planning validation

Local date: 2026-11-05. This verifies the local metrics milestone for the advertised
subset, not the complete Artemis specification or production readiness. The
[machine-readable record](phase-3-services-result.json) and
[published experiment](../../benchmarks/results/phase3-services-linux-arm64-20261105/README.md)
preserve executed evidence and limitations. Earlier dated records remain historical.

## Changes

Instant-vector selectors now retrieve one seed at/before the first evaluation
and transitions inside the evaluation window. Earlier lookback history is not
copied into every plan. Stale markers remain in the seed; matrix selectors retain
their full range. Property tests compare retained points with full indexed
selection, and query tests cover staleness/lookback/time boundaries and tenant
isolation. Point/series/byte limits charge the points actually materialized.

`--compact` opens the stopped service's volume under its exclusive writer lock,
replays, advances the configured retention floor, then checkpoints. JSON reports
remaining counts and replay/checkpoint wall time; Linux adds CPU ticks and process
peak RSS. Live-writer rejection, post-compaction queries and failure recovery are
tested. This operation expires data according to retention; it is not backup.

Optional `allocation-stats` uses pinned `stats_alloc 0.1.10` around Rust System.
The normal binary keeps the default allocator without the counting overhead.
Instrumented profiling remains separate from normal timing. Counter semantics,
native-allocation exclusions and maintenance considerations are in
[ADR 0008](../adr/0008-metrics-service-measurements.md).

## Executed checks

- Native macOS: rustfmt, all-target/all-feature Clippy with warnings denied,
  100 all-feature Rust tests, locked default build and process recovery/compaction.
  This environment uses the Xcode 26.1.1 macOS 26.1 SDK for native C dependencies.
- Linux arm64 Docker: the same 100 tests, formatter/Clippy/default build; actual
  agent/gateway lifecycle and redaction process regressions.
- Metrics process cases: 300 acknowledged points across three SIGKILLs and an
  incomplete tail; actual 1 MiB tmpfs exhaustion during append with 460 retained
  ACKs; checkpoint exhaustion with 332 retained ACKs and the previous manifest
  unchanged. All acknowledged points recover after freeing space/reopen. Counts
  before ENOSPC depend on the filesystem and are not capacity measurements.
- Offline compaction rejects a live writer, then succeeds while stopped and
  preserves all acknowledged retained points after restart, including after the
  failure cases above.
- Four concurrent writers/two readers across two authenticated tenants overlap
  scheduled checkpoint/retention. All 1,600 retained acknowledged points survive
  restart; deliberately expired points remain absent and late writes fail.
  Linux: 1,372 successful queries and one retried 429 in this run. Native: 925
  successful queries and 58 retried 429s. These scheduling-dependent counts are
  correctness observations, not throughput/tail-latency measurements.
- `make tsdb-test` again uses actual Prometheus 3.15.1 remote write, 22 instant /
  3 range reference queries, SDK 1.45.2 for two tenants, and Grafana 13.3.0 health
  plus real backend datasource frames. Values/timestamps and tenant isolation pass.
  The optional buildinfo fallback remains explicit; no fabricated Prometheus
  version or full-query/Grafana feature compatibility is claimed.
- Non-root UID 65532, read-only root, no capabilities: named-volume write ->
  SIGKILL -> replacement container -> query -> clean stop passes.
- Normal baseline: five repetitions of each receiver at 64/256/1024 series, 30
  cases. Later normal Artemis follow-up: 15 cases. Separate instrumented Rust:
  15 cases. Every query and every retained point passes pre/post-crash validation;
  Artemis also passes after offline maintenance. No failed measured case is omitted.
- The metadata-only driver addition was checked in a separate two-receiver smoke
  run with 1,280 recovered points per receiver. Future runs capture Python version
  directly. Baseline interpreter version remains explicitly unknown; its recorded
  replaced local driver image could not be reopened afterwards.
- All frozen archive/per-file hashes validate against their own measured source
  generation. Later source/doc/test changes are not compared against those hashes.

## Results and remaining boundaries

The baseline does not establish an Artemis advantage at 1,024 series. The later
planner experiment observes lower median query CPU/p99 there, with overlapping
ranges, a rebuilt driver image and unpaired timing. It is not a controlled causal
speedup estimate. The published readme and JSON retain less favorable repetitions
and smaller-case changes too.

Artemis has per-write fsync; the VictoriaMetrics comparison has a snapshot fence
after four writes. Native HTTP ACKs are not equivalent durability. Driver encoding,
snapshot housekeeping, warm caches, CPU sampling, process-attributed I/O,
Docker/observer recovery overhead, online/offline maintenance differences and
runtime-specific allocation semantics are explicitly disclosed. Maximum capacity,
physical power-loss recovery and cold-cache behavior are not proven.

At this metrics gate the locked graph had 262 packages, no reported vulnerabilities, and one explicit
unmaintained-bincode notice. Both
[unfiltered](../security/dependency-audit-phase3-services-unfiltered-2026-11-05.json)
and [policy](../security/dependency-audit-phase3-services-policy-2026-11-05.json)
reports preserve the database snapshot and the sole accepted exception. This is
not an image vulnerability scan.

Current eBPF work is tracked in [Phase 4 progress](phase-4-progress.md).
See the [complete-project audit](completion-audit.md) for the current status
of cross-phase requirements and deployment gates.

## Counter queries

Artemis supports `rate`, `increase`, `irate`, and `resets` on scalar samples.
The planner removes stale markers and identifies reset positions once per
series. At each evaluation step, it finds the active window by binary search
and reads the endpoints and any resets inside it.

The Colima release matched Prometheus 3.15.1 on 11 counter expressions,
including missing scrapes, resets, stale markers, time boundaries, empty
windows and label grouping. Grafana 13.3.0 returned a counter rate panel
using `$__rate_interval`. Its second tenant returned an empty result for the
same expression. Formatting, workspace Clippy and 151 Rust tests passed.

A local comparison sent 60 timed requests to each backend, alternating order
after five warmup pairs. Each backend ran with a one-CPU quota on the same
Linux ARM64 Colima VM. The corpus contained 48,000 samples across 16 series.
The query used eight-second windows at 25 ms steps and returned 721 points.
Each response was checked against the expected counter rate. Artemis result
caching was disabled.

| Backend | Median | p95 |
| --- | ---: | ---: |
| Artemis | 2.324 ms | 2.599 ms |
| Prometheus 3.15.1 | 7.171 ms | 7.818 ms |

The workload measures sequential queries on warm, recently ingested data
with counters that increase steadily. Logs, runtime identity, the benchmark
driver and raw timings are under `artifacts/promql-counters`.

## Classic histogram quantiles

The backend computes `histogram_quantile` from classic cumulative bucket
series stored as Remote Write float samples. It interpolates within the target
bucket and emits an info annotation for repaired nonmonotonic bucket counts.
The `group` aggregation returns one sample with value 1 per distinct label set.

The Linux ARM64 fixture passed 14 additional instant and range comparisons
against Prometheus 3.15.1. Cases covered missing or malformed boundaries,
duplicate numeric boundaries, empty buckets, negative bounds and rounding
noise. Grafana 13.3.0 returned p95 through the Prometheus datasource and an
empty result for the second tenant. Formatting, workspace Clippy and all 153
Rust tests passed. The non-root runtime passed named-volume recovery after
SIGKILL and container replacement.

The paired Colima run used 28,800 samples across 24 bucket series. Each query
evaluated a two-second rate window at 40 ms steps and returned 804 values across
four groups. Both backends ran with a one-CPU quota. Artemis query caching was
disabled. The runner checked every value and alternated backend order over 60
timed requests per engine after five warmup pairs.

| Backend | Median | p95 |
| --- | ---: | ---: |
| Artemis | 1.636 ms | 1.919 ms |
| Prometheus 3.15.1 | 1.769 ms | 2.018 ms |

The benchmark driver, raw timings and fixture output are under
`artifacts/promql-histograms`. [API guide](../metrics-api.md#read-api)

## PromQL vector matching

Float instant vectors support arithmetic, comparisons with optional `bool`,
and the set operators `and`, `or`, and `unless`. Matching supports `on`,
`ignoring`, `group_left` and `group_right`. Ambiguous pairings fail with
HTTP 422. Joins index the one side by its matching labels for each evaluation
and account for matching and label copying in the query work budget.

The Docker fixture passed 28 additional instant and range comparisons and
five ambiguity checks against Prometheus 3.15.1. Grafana 13.3.0 returned
three capacity ratios for alpha and an empty frame for beta. Formatting,
workspace Clippy and 154 Rust tests passed. The Linux ARM64 runtime also
passed named-volume recovery after SIGKILL.

The local comparison used one CPU per backend and disabled the Artemis query
cache. A range join over 24,960 float samples returned 23,040 values over 120
steps. The runner verified all labels, timestamps and values, and alternated
backend order for 30 timed HTTP requests per engine after five warmups each.
Timings include client JSON decoding.

| Backend | Median | p95 |
| --- | ---: | ---: |
| Artemis | 25.65 ms | 42.16 ms |
| Prometheus 3.15.1 | 11.48 ms | 27.41 ms |

Prometheus was faster on this join. Raw timings, the benchmark driver and the
runtime logs are under `artifacts/promql-vector-matching`. The interoperability
fixture runs with `make tsdb-test`.

### Range response assembly

Range evaluation now detects duplicate label sets while collecting each step
into the result series. It sorts the completed series once and moves their
value arrays directly into the JSON response. A regression test verifies that
a series first appearing at a later step still causes a duplicate-label error
when an expression removes its metric name.

A paired run compared the previous metrics image, the
revised metrics image and Prometheus on the same range join described above.
Each backend had one CPU, and the Artemis caches were disabled. All 23,040
values and their labels and timestamps were verified on each request. The
runner alternated backend order across 30 timed requests after five warmups.
Timings include HTTP and client JSON decoding.

| Backend | Median | p95 |
| --- | ---: | ---: |
| Artemis before range assembly change | 20.68 ms | 23.75 ms |
| Artemis after range assembly change | 15.87 ms | 20.36 ms |
| Prometheus 3.15.1 | 7.61 ms | 12.76 ms |

The revised Artemis median was 23% lower in this local comparison.
Prometheus remained faster. The full 64 instant and 14 range compatibility
expressions, five join error cases, Grafana frames and tenant checks passed
again. Formatting, workspace Clippy and 155 Rust tests passed. The driver,
raw timings, source hashes and environment are recorded under
`artifacts/promql-range-assembly`.

## Selector time modifiers

Instant and range selectors support positive and negative `offset`, fixed
Unix timestamps with `@`, and `@ start()` or `@ end()`. Selection planning
loads the shifted window, and counter functions use the same shifted bounds
for extrapolation. Instant vector output retains the query evaluation time.
Raw range vector output retains the stored sample timestamps. The labels
and series endpoints continue to require plain `match[]` selectors.

The Linux ARM64 Docker run matched Prometheus 3.15.1 on 16 additional instant
and 11 additional range expressions. Cases include both modifier orders,
negative and fractional timestamps, negative offsets, fixed range anchors,
stale markers, counter rates and comparisons with historical values.
Grafana 13.3.0 returned the current-to-end ratio and verified tenant isolation.
The complete fixture now covers 80 instant and 25 range expressions, plus
five join errors.

Formatting, workspace Clippy and 156 Rust tests passed. A regression test
checks output timestamps, original range sample timestamps and overflow
rejection. Raw logs, image identity and source hashes are under
`artifacts/promql-time-modifiers`. Run `make tsdb-test` for the current
interoperability fixture.

## Ranking aggregations

The metrics backend supports `topk` and `bottomk` with `by` and `without`
grouping. It selects candidates before sorting the retained samples, charges
the work budget and preserves instant-query value order within each group.
Range queries choose candidates at each evaluation step. Ties use label order
and may select different series from another engine.

The Linux ARM64 fixture matched Prometheus 3.15.1 on 16 additional instant
and three range expressions, including fractional and negative parameters,
NaN samples, infinities, empty input and nested aggregation. It also matched
three error cases for NaN and overflowing parameters. Grafana 13.3.0 returned
the two highest values for alpha and an empty result for beta.

Formatting, workspace Clippy and 160 Rust tests passed. The current reference
fixture covers 96 instant and 28 range expressions. Raw logs, source hashes
and the image identity are under `artifacts/promql-ranking`.
