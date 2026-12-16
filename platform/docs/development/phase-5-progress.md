# Phase 5 trace backend progress

`artemis-traces` provides a single node service with OTLP protobuf ingestion over
HTTP and gRPC, tenant-scoped durable spans and trace ID lookup. Search supports
time bounds and resource/span string equality. Sampling uses a stable hash of
tenant and trace ID. Retention checkpoints preserve the cutoff across restarts.
The service graph exposes retained client/server gauges and optional
Prometheus metrics for Grafana Service Map. See the
[API contract](../traces-api.md) and [storage ADR](../adr/0010-trace-journal-and-selective-indexing.md).

The trace writer only acknowledges new retained data after the journal syncs.
HTTP and gRPC use the same tenant and global admission budgets. The gRPC
interceptor reserves a slot before decoding. Dropping a request releases the
slot unless a blocking commit still owns it. Shutdown waits for those commits
within its deadline. Conflicting span identities reject a batch atomically.

| Verification | Local evidence |
| --- | --- |
| Workspace checks | Formatting, all-target/all-feature Clippy, locked build and 115 Rust tests on macOS arm64 and Linux arm64. Thirteen tests cover the trace engine and server. |
| SDK and Grafana | SDK 1.45.2 exports gzip HTTP through the authenticated gateway and gzip gRPC directly. Grafana 13.3.0 and its bundled Tempo datasource 13.3.0 check health, trace ID frames and search frames in two tenants. Tests check span IDs, parent links, events and isolation. |
| Process recovery | Three SIGKILL cycles with a torn WAL tail and offline compaction. Linux tests verify 120 acknowledged spans in the regular case, 124 on append ENOSPC, and 120 on checkpoint ENOSPC. A failed checkpoint leaves the old manifest published. |
| Hardened runtime | Linux image runs as UID/GID 65532 with read-only root and no capabilities. A named volume preserves four acknowledged spans after SIGKILL and container replacement. |
| Dependency audit | 291 packages against the RustSec snapshot dated 2026-11-08. Zero vulnerability advisories and one unmaintained dependency notice for bincode 2.0.1, excluded by the existing policy. |

Run `make check`, `make test`, `make docker-test`, and `make traces-test`.
The test network and runtime volume are temporary. Docker ran in Colima on
Linux arm64 kernel 6.8.0-117-generic. See the [recorded result](phase-5-result.json)
for the exact images and evidence paths.

The Tempo 3.1.1 reference uses `batches` in v1 JSON and
`trace.resourceSpans` in v2, with base64 IDs. Its monolithic ingestion
acknowledges live-store admission. The [published comparison](../../benchmarks/results/phase5-traces-linux-arm64-20261109/README.md)
records 30 cases with identical wire payloads, 427,520 span observations
verified after SIGKILL, 15,360 measured ID lookups and 3,840 measured
attribute searches. It separates native acknowledgement from the observed
storage marker and reports response payload differences. The fixed
timestamp corpus and verified backend block ranges resolved the preliminary
Tempo search mismatch. See the [pinned live store source](https://github.com/grafana/tempo/blob/v3.1.1/modules/livestore/live_store.go).

The local Phase 5 service and benchmark gates are verified for the documented
subset. The completion audit continues to track broader agent trace
processing, production security and operational requirements.

## TraceQL search and tag discovery

The trace backend supports typed attribute comparisons and the span name,
duration, status and kind intrinsics. It exposes v1 and v2 tag endpoints
through the same tenant-scoped visitor used by search. Filtered discovery
can use the existing selective string indexes, and shared resource
contexts are inspected once per request. A regression test confirms
indexed discovery succeeds with a one-span scan budget while the broad
query is rejected.

The Linux ARM64 release exercised tag names and values through the
Grafana 13.3.0 datasource proxy for both tenants. Its Tempo plugin
returned frames for typed searches. Four typed tag values and one
compound search matched a pinned Tempo 3.1.1 instance ingesting the same
OTLP spans. All 152 workspace tests passed. The updated runtime recovered
four acknowledged spans after SIGKILL and container replacement.

On Colima ARM64, two selectors matched the same 96 of 12,000 spans and
returned the same five typed values. Over 50 requests per case after
warmup, the indexed service selector took 0.107 ms median and 0.120 ms
p95. The unindexed span selector took 0.375 ms median and 0.449 ms p95.
This compares two query paths within Artemis on one warm workload.
See the [API guide](../traces-api.md#query-subset), driver and raw timings
under `artifacts/traceql-discovery`.

## TraceQL metrics

The instant and range endpoints support count, rate, sum, mean, min and max
over retained spans. Range evaluation places each matching span in one
bucket, retains populated aggregation cells, and expands zero-filled count
and rate series when constructing the response. The query reuses the
tenant-scoped trace search index. Exemplars carry a trace ID for lookup.

The ARM64 release matched Tempo 3.1.1 in twelve comparisons using the same
OTLP spans. The fixture covered right-edge timestamps, empty range buckets,
typed group labels, grouped rates and duration in seconds. Grafana 13.3.0
returned time-series frames for rate grouped by status code. The integration
also checked tenant isolation, response budgets and trace lookup by exemplar.
All 152 Rust tests passed.

The paired Colima run measured 50 requests per engine per query after
warmup, using a fixed corpus of 8,000 spans, two-second buckets and one CPU
per service. Every returned sample was checked. The workload uses warm
local storage and sequential requests.

| Query | Artemis p50 / p95 | Tempo 3.1.1 p50 / p95 |
| --- | ---: | ---: |
| Rate grouped by HTTP status | 0.858 / 1.216 ms | 4.628 / 6.470 ms |
| Mean span duration | 0.678 / 0.790 ms | 2.959 / 3.128 ms |

The benchmark driver, raw measurements and integration output are under
`artifacts/traceql-metrics`. See the [API guide](../traces-api.md#traceql-metrics).

### Histograms and quantiles

The instant and range endpoints also accept `histogram_over_time` and
`quantile_over_time` over durations and integer attributes. The query counts
spans in occupied `(time interval, value bucket)` cells. Quantile evaluation
walks the occupied bins once per interval for all requested percentiles. The
response budget counts expanded series and zero-filled samples before allocating
those samples.

The release matched Tempo 3.1.1 in eight additional instant and range cases for
durations and integer attributes, including grouping and multi-quantile output.
Grafana 13.3.0 returned histogram and quantile frames. The integration checked
invalid quantile fractions, expanded series limits and the exemplar budget.
All 153 Rust tests passed, and the hardened runtime recovered four acknowledged
spans after SIGKILL and container replacement.

The paired Colima Linux ARM64 run sent the same 8,000 spans to both services
with one CPU per backend, two status-code groups and ten duration buckets.
It measured 50 sequential queries per engine after five warmups and checked
all returned values across 40 two-second intervals plus the initial zero point.

| Query | Artemis p50 / p95 | Tempo 3.1.1 p50 / p95 |
| --- | ---: | ---: |
| Histogram grouped by status code | 0.958 / 1.399 ms | 3.477 / 5.184 ms |
| p50, p95 and p99 grouped by status code | 0.925 / 1.358 ms | 2.635 / 3.248 ms |

The benchmark driver, raw timings and compatibility output are under
`artifacts/traceql-distributions`. See the [API guide](../traces-api.md#traceql-metrics)
and [Tempo 3.1.1 bucket evaluation](https://github.com/grafana/tempo/blob/v3.1.1/pkg/traceql/engine_metrics.go).

## Grafana Service Map

The opt-in trace generator pairs client/server and producer/consumer spans after
WAL commit. It counts each newly matched pair once across duplicate OTLP
exports. A retained child can pair after restart when its parent arrives later.
The scrape copies bounded per-tenant edge metrics and formats them outside the
storage lock. Prometheus stores the samples across restarts of the trace backend.

The integration fixture checked request and error counts, server latency
histograms, tenant isolation and Grafana Prometheus query frames. In Grafana
13.3.0 Explore, the browser rendered the `checkout` → `payments` node graph with
the `shop` namespace and a mean server latency of 25 ms. Prometheus 3.15.1
scraped the Artemis endpoint and evaluated Grafana's edge queries. All 153
workspace Rust tests passed. The hardened Linux runtime recovered four
acknowledged spans after SIGKILL and container replacement. See the
[setup guide](../traces-api.md#grafana-service-map).

The Colima Linux ARM64 run added up to 12,000 spans representing a single edge
in the second tenant of the integration fixture. It measured 100 sequential
requests per endpoint after five warmups and checked the edge count in every
response. The runtime and HTTP client ran in separate containers. The two
endpoints expose different metric types. The retained gauges scan stored spans,
and the scrape endpoint reads running counters and histograms.

| Added spans | Prometheus scrape p50 / p95 | Retained gauges p50 / p95 |
| ---: | ---: | ---: |
| 64 | 0.242 / 0.272 ms | 0.237 / 0.268 ms |
| 4,096 | 0.241 / 0.277 ms | 0.315 / 0.383 ms |
| 12,000 | 0.249 / 0.270 ms | 0.481 / 0.527 ms |

The benchmark driver, raw timings and browser evidence are under
`artifacts/service-graph`.
