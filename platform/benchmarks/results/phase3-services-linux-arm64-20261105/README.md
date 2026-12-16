# Phase 3 single-node metrics measurements

Local Linux arm64 experiment on 2026-11-05. Thirty normal baseline cases compare
Artemis with VictoriaMetrics v1.155.0; fifteen later Artemis cases measure a query
planner change; fifteen separate instrumented cases observe Rust allocations.
Each cardinality/engine has five independent repetitions. All cases passed every
query check and full point verification before/after SIGKILL; Artemis also passed
full verification after offline compaction. These are bounded development workloads,
not production sizing or a platform-wide performance claim.

## Workload and environment

- Apple M5 host, 24 GiB RAM, macOS Darwin 27.0.0; Colima VZ VM with four vCPUs
  and about 3.81 GiB visible RAM, Ubuntu 24.04.4, Linux 6.8.0-117-generic aarch64.
- Each SUT: two CPU quota, 1 GiB, 128 PIDs, UID 65532, read-only root, no
  capabilities, no published network ports. Separate driver: one CPU, 256 MiB,
  64 PIDs, same loopback/PID namespace and a separate cgroup. No core affinity.
- Overlayfs on a Colima ext4 virtual disk; physical device type unknown. Host
  background activity is uncontrolled. No concurrent task builds/other workload
  containers ran during measurements. Filesystem caches were not dropped.
- Rust 1.99.1, LLVM 23.1.1, release thin LTO/one codegen unit. Upstream executable
  is unchanged from the pinned official image, commit
  `3fec2f72414d00d1acda807c8818d7af90cc966d`, built with Go 1.27.3 according to
  its embedded build information. Image IDs/digests are preserved per experiment.
- One authenticated tenant, one-day retention, native compression, query cache
  disabled. Four warmup + 128 measured epochs, each four requests with one point
  per series. Cardinalities: 64/256/1024. Half monotonic counters, half quantized
  gauges, five sorted labels. Stored points per case: 33,792/135,168/540,672.
- Wire checksums agree across every repetition and receiver within each experiment.
  Later experiments have new timestamp bases. Every sample timestamp/value is
  verified. Queries: 1,000 requests, rotating instant selector, instant aggregation
  and 16-step range aggregation. Each response is checked.
- Baseline engine order alternates per repetition. The optimized and instrumented
  follow-ups are Artemis-only, later runs, rather than paired concurrent A/B trials.
  The fixture image was rebuilt between baseline and follow-up. Follow-up Python
  is 3.11.2. Baseline driver image ID is retained, but its interpreter version was
  not captured and that replaced local image can no longer be opened. Do not infer
  baseline interpreter equality or a controlled causal effect from the follow-up.

## Normal baseline

Medians across all five repetitions are below. `summary.json` retains per-run
values and min/median/max for every metric. Query quantiles use nearest rank in
each repetition, then a median across repetitions; they are not pooled.

| Receiver | Series | Achieved samples/s | Process CPU s/M samples | Ingest peak RSS MiB | Durable epoch p50 ms | Query mix p99 ms | Post-maintenance logical B/point |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| artemis | 64 | 99,065 | 2.44 | 7.1 | 1.515 | 0.145 | 1.270 |
| victoria | 64 | 31,178 | 10.68 | 44.5 | 4.284 | 0.343 | 0.183 |
| artemis | 256 | 144,044 | 1.91 | 14.4 | 2.899 | 0.288 | 1.349 |
| victoria | 256 | 86,015 | 3.20 | 44.8 | 4.694 | 0.356 | 0.211 |
| artemis | 1024 | 150,779 | 2.12 | 57.7 | 9.689 | 2.405 | 1.318 |
| victoria | 1024 | 152,102 | 1.32 | 49.7 | 6.811 | 0.850 | 0.234 |

An epoch completes after four writes. Artemis fsyncs before every HTTP 204.
VictoriaMetrics performs `/snapshot/create` after the four writes; the pinned
implementation flushes pending/in-memory data to files before returning. Snapshot
cleanup is outside epoch latency but inside ingestion phase CPU/I/O/wall time.
Native HTTP ACK times have different durability contracts and remain separate in
the raw data. This fence incurs upstream snapshot work; it is not normal buffered
VictoriaMetrics throughput. See [the design decision](../../../docs/adr/0008-metrics-service-measurements.md).

Phase rate includes driver encoding and housekeeping. CPU excludes the driver and
is process-attributed; two seconds of post-ingest background settling are recorded
separately. RSS is sampled every 10 ms, not allocator heap size. Logical bytes
count unique regular inodes, not physical device usage. Process `write_bytes` and
`wchar` amplification use plain protobuf bytes as denominator and exclude virtual
disk/filesystem journal costs; `wchar` also includes logs. All raw counters remain
available. No p99.9 or strong per-family tails are claimed.

At 1,024 series the baseline does not show an Artemis ingest/CPU/RSS/query/storage
advantage. Smaller cases have different tradeoffs. The counter/gauge corpus is
highly compressible; its bytes/point do not represent arbitrary telemetry.

## Query planner follow-up

The planner now keeps the latest point before the first instant-vector evaluation
plus later transitions in the evaluation window. Matrix selectors still retain
their full windows. Stale markers, exact time boundaries and tenant/resource
limits remain tested. This avoids copying irrelevant lookback history.

| Series | Baseline query CPU s / 1,000 | Follow-up CPU s / 1,000 | Baseline p99 ms (min–max) | Follow-up p99 ms (min–max) |
| ---: | ---: | ---: | ---: | ---: |
| 64 | 0.06 | 0.05 | 0.145 (0.134–0.229) | 0.139 (0.132–0.176) |
| 256 | 0.11 | 0.10 | 0.288 (0.263–0.324) | 0.298 (0.235–0.755) |
| 1024 | 0.62 | 0.47 | 2.405 (1.476–4.314) | 1.436 (1.307–4.325) |

The 1,024-series median query CPU and p99 are lower, but ranges overlap and
256-series p99 did not improve. Ingest code is unchanged; its observed 64-series
phase rate nevertheless fell from about 99k to 66k samples/s between experiments.
These unpaired results expose environmental/driver variability and do not estimate
a statistically established speedup. Keep all repetitions rather than selecting
a favorable run.

## Recovery, maintenance and allocations

Controller SIGKILL/start/readiness medians in the baseline span about 0.17–0.34 s.
They include Docker and observer startup. Separate process-start-to-observed-ready
values remain in JSON; neither is pure replay or cold-cache recovery. Every stored
point was verified after recovery, including all warmup points. Process kills do
not prove physical power-loss behavior.

Artemis offline compaction records replay/checkpoint wall times, Linux CPU ticks,
child CPU and its own post-exec process peak RSS. VictoriaMetrics online forced
merge records a successful new completion log plus zero active merges, logged
duration and a two-second process CPU observation window. These maintenance scopes
differ and must not become a direct compaction-cost ratio. Before/after logical
bytes and all maintenance observations are in each case directory.

The `allocations/` experiment uses the optional Rust System allocator wrapper and
is excluded from normal timing tables. Counters/rates are runtime-specific: Rust
net reallocations differ from Go TotalAlloc/Mallocs and neither includes native
codec allocations. Snapshot observation intervals include warmup/background work,
metrics requests and idle waits for the asynchronous Go metric cache. No direct
cross-language allocation ratio or retained-heap estimate is asserted.

## Raw evidence and reproduction

- [Baseline manifest](baseline/manifest.json), [summary](baseline/summary.json),
  [environment](baseline/runtime-environment.json), [image IDs](baseline/images.json).
- [Follow-up manifest](optimized/manifest.json) and [summary](optimized/summary.json).
- [Allocation manifest](allocations/manifest.json) and [summary](allocations/summary.json).
- Each experiment includes case configs, all raw epoch/query latencies, process
  counters, logs, verification/recovery/maintenance output and a frozen source
  archive with per-file/archive SHA-256 manifest. Every frozen hash was checked
  against that archive, not the newer worktree. No failed measured cases were
  removed or replaced. Source archives predate later metadata/test/doc additions.
- [Harness instructions](../../metrics-service.md) and [benchmark policy](../../../BENCHMARKS.md).
  Use the frozen source for the measured generation; current sources have advanced.

The combined experiments cover 60 cases and 14,192,640 acknowledged retained
points across independent fresh databases. Repeated correctness checks do not
increase that count. These data do not validate amd64, hosted CI, production
workloads, maximum throughput, a full PromQL implementation or later project phases.
