# Benchmark strategy

The [stalled metrics queue measurement](benchmarks/results/phase1-buffer-memory-linux-arm64-20261116/README.md)
records RSS per retained point at three depths across 15 fresh processes. All
898,560 accepted points were verified after release, and full queues returned
503. This measures one-series gauges in volatile buffers plus the in-flight
request; it is not an allocator-only or universal telemetry cost.

The [off-CPU scheduler probe run](benchmarks/results/phase4-offcpu-linux-arm64-20261110/README.md)
retains seven matched control/capture pairs, per-wake durations, workload CPU,
collector CPU and RSS, and kernel accounting.
The [process lifecycle run](benchmarks/results/phase4-process-linux-arm64-20261110/README.md)
retains seven pairs with 1,120 verified child lifecycles and separate kernel
compatibility results.
The [outbound TCP run](benchmarks/results/phase4-tcp-linux-arm64-20261110/README.md)
retains seven pairs with 1,792 attributed IPv4 connections and separate
kernel compatibility results.
The [socket I/O run](benchmarks/results/phase4-network-io-linux-arm64-20261110/README.md)
retains seven paired TCP connect-and-send runs with 28,672 accounted bytes.
The [UDP DNS run](benchmarks/results/phase4-dns-linux-arm64-20261110/README.md)
retains seven pairs with 1,792 correlated responses and separate loss tests.
The [metrics spool run](benchmarks/results/phase1-metrics-spool-linux-arm64-20261110/README.md)
compares synced admission and memory admission across 14,336 exported points.

An [initial Phase 1 release-agent baseline](benchmarks/results/phase1-linux-arm64-20261104/README.md)
now includes five runs, raw latencies, process CPU/peak RSS, correctness counts, and
a hardware/image/source manifest. It measures a short, sequential, repeated-gauge
forwarding workload. A separate [paired Artemis and Alloy run](benchmarks/results/phase1-alloy-linux-arm64-20261110/README.md)
records 30 cases, 16,300,000 verified points including warmup, and raw
acceptance latencies and resource measurements for both executables.

The [Phase 8 Kubernetes load run](benchmarks/results/phase8-kubernetes-linux-arm64-20261109/README.md)
verified 2,560 writes across metrics, traces, logs and profiles. It retains
per-case latency, throttling, CRI resource snapshots and recovery records.

[Phase 6 log service measurements](benchmarks/results/phase6-logs-linux-arm64-20261109/README.md)
record 30 Artemis/Loki 3.7.9 cases, 217,600 recovered event observations and
7,500 measured queries. The report separates the native ACK window, restart
verification and the later Loki chunk flush. Raw CPU/RSS/I/O, storage snapshots,
query checksums and the source archive accompany the results.

[Phase 7 profile service measurements](benchmarks/results/phase7-profiles-linux-arm64-20261109/README.md)
record 30 Artemis/Pyroscope v1 cases, 27,840 recovered profile observations
and 4,800 timed graph queries. The report keeps the native ACK window separate
from Pyroscope's published-block boundary and includes source and raw measurements.

[Phase 5 trace service measurements](benchmarks/results/phase5-traces-linux-arm64-20261109/README.md)
record 30 Artemis/Tempo 3.1.1 cases with five repetitions at each of three
sizes. Every case verifies trace ID lookup, attribute search and all
acknowledged spans after SIGKILL. The published data separate native
acknowledgement throughput from the observed storage marker and retain the
response sizes, process CPU/RSS/I/O and recovery timings.

[Phase 4 CPU collector measurements](benchmarks/results/phase4-cpu-linux-arm64-20261105/README.md)
now retain 30 control/49/99 Hz cases across one/two workers and five repetitions,
exact finite-work checksums, paired target CPU/wall changes, collector process
CPU/RSS and separate live cgroup memory observations. Small overlapping changes
do not establish zero overhead or profiler/language superiority; other kernels
and production workloads remain unverified.

[Phase 3 service measurements](benchmarks/results/phase3-services-linux-arm64-20261105/README.md)
include five repetitions per cardinality/receiver, a pinned VictoriaMetrics
durable-epoch comparison, a later query-planner follow-up and separate optional
Rust allocation instrumentation. All 60 cases verify queries and every retained
acknowledged point after SIGKILL. Raw CPU/RSS/I/O/storage/recovery/maintenance data,
source archives and limitations are preserved. These bounded sequential workloads
do not prove maximum throughput or a general Artemis performance advantage.

A [query latency run](benchmarks/results/phase3-queries-linux-x86_64-20261224/README.md)
measures the deployed mode (TSDB store, VictoriaMetrics dialect) with one-hour
dashboard queries over 8,000 series, before and after a rewrite of the query
path, against VictoriaMetrics v1.155.0. Later runs of the same day measure
[many clients](benchmarks/results/phase3-load-linux-x86_64-20261224/README.md) and
[writes](benchmarks/results/phase3-writes-linux-x86_64-20261224/README.md).

A [Phase 3 codec experiment](benchmarks/results/phase3-codecs-linux-arm64-20261104/README.md)
now measures raw/LZ4/Zstandard encoding/decoding and payload sizes in five
independent Linux arm64 processes. It is a checkpoint payload microbenchmark,
not TSDB throughput, disk amplification, recovery latency or a VictoriaMetrics
comparison. The separate service experiment above supplies those bounded observations.

## Environment capture

```sh
mkdir -p artifacts
python3 benchmarks/environment.py > artifacts/environment.json
```

For the container-visible environment:

```sh
docker compose -f deploy/compose/compose.yaml --profile benchmarks build benchmark
docker compose -f deploy/compose/compose.yaml --profile benchmarks run --rm --no-deps benchmark > artifacts/container-environment.json
```

The script records OS/kernel, architecture, CPU model and visible core count, visible
memory, compiler/Cargo, lockfile checksum, and Git revision when available. It does
not measure throughput, memory usage, or latency. It emits `null` for unknown storage
device type, container limits, workload, and measurements. Supply actual host,
storage, VM/hypervisor, quota, memory limit, and image digest in the run manifest;
container-visible memory/CPU may reflect the host rather than cgroup limits.

## Initial baseline and later comparisons

The original forwarding baseline and later Alloy, VictoriaMetrics, Tempo, Loki
and Pyroscope comparisons are linked above. eBPF measurements compare matched
control/capture workloads. The original command below remains reproducible;
use each later result's harness and frozen source to reproduce that experiment.
Separate-load scraping, saturation and longer production workloads are additional
experiments, not conclusions established by the short forwarding baseline.

Reproduce the existing forwarding baseline with:

```sh
docker build -f deploy/docker/Dockerfile --target pipeline-benchmark -t artemis-pipeline-benchmark:dev .
docker run --rm --cpus 2 --memory 512m --pids-limit 128 artemis-pipeline-benchmark:dev > artifacts/phase1-ingestion-baseline.json
```

Its producer/verifier share a container with the child agent, so those data are an
initial development reference rather than the isolated comparison defined below.

Use a separate load generator and receiver. Record offered, accepted, exported,
persisted, and rejected event counts so loss or invalid data cannot look faster.
Compare equivalent durability, compression, retention, tenant/cardinality settings,
batching, request limits, and query semantics. Validate output correctness first.

## Reproducibility protocol

Every run needs a versioned manifest with CPU model/core assignment, RAM, physical
storage type and filesystem, OS/kernel, Rust version, Cargo.lock hash, upstream
versions, image digests, architecture, container CPU/RAM/PID limits, dataset checksum,
generator seed/version, exact commands/configuration, and raw output. Fix clocks,
timestamp distribution, series cardinality, label lengths, signal mix, and event
sizes in the workload. Document warm/cold filesystem and query-cache conditions.

Start with fixed warmup and measurement intervals, at least five independent runs,
and a fixed workload sweep; report all repetitions, failures, variance, and confidence
intervals where useful. Do not select only the fastest run. Keep generator/receiver
resources out of the measured service budget and report their bottlenecks separately.
Do not commit invented or manually prefilled measurements.

## Required measurements

| Category | Metrics |
| --- | --- |
| CPU | idle, ingest, query, compaction, profiling; CPU seconds per million accepted samples |
| Memory | RSS, peak RSS, heap allocation rate, bytes per active series/buffered event, compaction peak |
| Storage | samples/s, active series, bytes/sample, compression ratio, WAL and compaction write amplification, disk use |
| Latency | end-to-end and query p50/p95/p99; p99.9 only with enough observations |
| Reliability | abrupt-kill replay, recovery duration, disk-full response, network recovery, stalled downstream/backpressure/retries |
| Correctness | accepted versus durably recovered counts, duplicates/order semantics, query reference results |

The current codec microbenchmark uses an explicit timing loop with round-trip
validation and independent processes; [ADR 0007](docs/adr/0007-compressed-checkpoints.md#benchmark-harness-review-2026-11-17)
records the choice relative to Criterion. Use property tests to protect hot-path
invariants. Custom load generators cover
system behavior, constrained resources, mixed ingest/query loads, and tail latency.
Do not add a synthetic benchmark that merely times a placeholder function.

Publish `manifest.json`, `environment.json`, exact service/generator configs, raw
CSV/JSON/histograms, logs, and a short analysis under a versioned run directory.
`artifacts/` is ignored for scratch output; intentionally reviewed public results
belong in `benchmarks/results/<run-id>/` only once measured and scrubbed of secrets.
