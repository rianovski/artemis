# Phase 6 log backend progress

`artemis-logs` accepts Loki JSON or Snappy protobuf pushes and binary OTLP
logs over HTTP and gRPC. The service journals an accepted batch before
acknowledging it. It supports selective label indexes, bounded log queries,
structured metadata filters, and Zstandard checkpoints with a durable
retention floor. See the [logs API](../logs-api.md) and
[storage ADR](../adr/0011-log-streams-and-indexes.md).

| Verification | Local evidence |
| --- | --- |
| Rust checks | Workspace formatting, all-target/all-feature Clippy, locked builds and 124 Rust tests passed on macOS and Linux arm64 during this milestone. Nine targeted Rust tests and the process smoke check passed on macOS after the response encoding correction. The corrected release image passed the Linux tests below. |
| Reference queries | Four selectors returned the same timestamps and lines as pinned Loki 3.7.9. The fixtures cover stream matching, substring and regex filtering, and an SDK event mapped to `service_name`. |
| SDK and Grafana | OpenTelemetry SDK 1.45.2 sent gzip HTTP logs through the gateway and gzip gRPC logs directly. Grafana 13.3.0 with Loki plugin 13.2.2 passed datasource health and returned log frames for both tenants. The test checked absence of the other tenant's lines. |
| Crash and disk failure | Linux recovered five acknowledged entries across SIGKILL and a torn WAL tail. Separate append and checkpoint ENOSPC cases recovered the same entries. The failed checkpoint preserved the previous manifest. Offline compaction and restart preserved the records and structured metadata. |
| Runtime volume | The release runs as UID/GID 65532 with read-only root, no capabilities and no new privileges. A named volume retained the acknowledged event across SIGKILL and container replacement. |
| Paired service benchmark | Thirty local Artemis/Loki cases on fresh volumes checked 217,600 recovered event observations and 7,500 timed query results. The runner recorded each engine's native ACK boundary, restart verification, storage and process resources. Fifteen Loki cases also confirmed local chunk publication. [Report and raw results](../../benchmarks/results/phase6-logs-linux-arm64-20261109/README.md) |
| Dependency audit | The 292-package lockfile returned zero vulnerability advisories against the RustSec snapshot with 1,422 advisories. The existing policy excludes the unmaintained bincode 2.0.1 notice, which appears in the unfiltered result. |

The Grafana integration exposed a response-shape requirement. A categorized
entry includes a third metadata object and its response advertises
`data.encodingFlags`. The corrected runtime emits both fields. The direct
reference response and the Grafana error from the first attempt remain
recorded. See [Loki's pinned encoder](https://github.com/grafana/loki/blob/v3.7.9/pkg/util/marshal/query.go).

Run `make check`, `make test`, `make docker-test` and `make logs-test`.
The successful final compatibility run used the rebuilt log runtime with
the already built SDK fixture. See the [recorded result](phase-6-result.json)
for image IDs, the recovery records and command logs.

On 2026-11-13 the release passed ten query comparisons with Loki 3.7.9,
including six for the JSON parser. The test compared lines and timestamps,
flattened fields, field collisions, duplicate keys and JSON parser errors.
Grafana returned the filtered log and the extracted `http_status` value in
its log frame. A separate check compared categorized parsed fields and
stored fixture metadata. Loki also added its own `detected_level` metadata.
The native log suite passed ten Rust tests. The local release output and
source hashes are under `artifacts/logql-json`.

The log metric evaluator supports instant and range counts, byte totals and
per-second rates, with optional `sum` grouping. It applies the pipeline once
per candidate event and records two changes for the steps that event affects.
The range evaluation reuses those changes across overlapping windows and
enforces budgets for the scan, parser, working state and response.

Ten metric queries matched Loki 3.7.9 on labels, timestamps and values.
The fixtures checked overlapping and empty windows, window boundaries,
unaligned request times, UTF-8 byte counts, grouping and parsed labels.
Both backends rejected an unhandled parser error. Grafana 13.3.0 returned
a metric frame, and the tenant isolation and existing log frame checks
also passed. The workspace passed 149 Rust tests. The updated Linux
arm64 runtime recovered a persisted record after SIGKILL and replacement.

The warm Colima comparison used 16,384 JSON events in eight streams, 131
steps per query and 30-second windows. Both services had one CPU and a
512 MiB limit. The driver sent 60 timed requests per query per engine,
alternated request order and verified each sample against the input corpus.

| Query | Artemis p50 / p95 | Loki 3.7.9 p50 / p95 |
| --- | ---: | ---: |
| Count all logs | 0.604 / 0.708 ms | 4.973 / 26.260 ms |
| Count text-matched errors by shard | 0.820 / 1.185 ms | 4.878 / 7.201 ms |
| Parse and count JSON errors by shard | 4.940 / 5.666 ms | 6.910 / 8.874 ms |

These measurements cover sequential queries against recently ingested data
on a local Linux arm64 VM. The driver, raw timings, image ID and
integration output are under `artifacts/logql-metrics`. Additional
LogQL operators, parsers and production deployment requirements remain
tracked in the [completion audit](completion-audit.md).

## Logfmt and regexp parsers

The Linux ARM64 release matched Loki 3.7.9 on nine additional log queries
and two count queries grouped by extracted fields. The fixture checked quoted
values, aliases, empty fields, malformed records, named captures, collisions
with existing labels and chaining with JSON. Grafana 13.3.0 returned extracted
fields from both parsers and the other tenant returned no matching events.
All 153 Rust tests passed. The non-root runtime recovered an acknowledged
record after SIGKILL and container replacement.

The paired benchmark used the same 16,384 log entries across eight streams
on Colima Linux ARM64. Each backend had a one-CPU quota and a 512 MiB limit.
Each query counted events with status 503 over 30-second windows at one-second
steps. The driver alternated request order, took 60 measurements per case and
engine after eight warmups, and verified all 1,048 values in each response.

| Parser | Artemis p50 / p95 | Loki 3.7.9 p50 / p95 |
| --- | ---: | ---: |
| `logfmt` | 5.253 / 5.585 ms | 5.989 / 8.409 ms |
| `regexp` | 3.107 / 5.781 ms | 17.537 / 30.251 ms |

The driver, raw timings and fixture output are under `artifacts/logql-parsers`.
See the [LogQL query guide](../logs-api.md#query).
