# Metrics service experiment

This experiment measures a single native remote-write/query receiver, bypassing
the gateway. Read [ADR 0008](../docs/adr/0008-metrics-service-measurements.md) for
the durable-epoch boundary and observation limits before interpreting results.

Run on an otherwise idle Colima/Docker host. The coordinator refuses to start with
active containers and owns/cleans only its randomly named containers and volumes.
Do not build images or run other workloads during measurements. Each output path
must be new so an earlier experiment cannot be silently overwritten.

```sh
make metrics-benchmark-build
make metrics-benchmark-smoke BENCHMARK_OUTPUT=artifacts/service-smoke
python3 benchmarks/metrics_service.py --output artifacts/service-normal
python3 benchmarks/summarize_metrics_service.py artifacts/service-normal > artifacts/service-normal/summary.json

docker build --target allocation-service -t artemis-metrics-allocation:phase3 -f deploy/docker/metrics-benchmark.Dockerfile .
python3 benchmarks/metrics_service.py --output artifacts/service-allocations --engines artemis --allocation-profile --artemis-image artemis-metrics-allocation:phase3
python3 benchmarks/summarize_metrics_service.py artifacts/service-allocations > artifacts/service-allocations/summary.json
```

Normal and instrumented Rust runs remain separate. Capture source archives and
image IDs before changing code or rebuilding mutable tags. The manifest records
configuration, driver hashes, clock base and workload parameters. Per-case files
include sanitized container limits/image ID, exact verifier-only configuration,
metadata, idle/ingest/query resources, recovery verification and maintenance output.
The plaintext random credential is passed only through the process environment;
server logs are checked for leakage before publishing. Review artifacts before
copying them into `benchmarks/results/`.

The defaults are five repetitions, 64/256/1024 series, four warmup epochs,
128 measured epochs and 1,000 queries per case. Engine order alternates per
repetition. All points are checked individually before/after SIGKILL, and Artemis
is checked again after offline compaction. Every query result is checked. Errors
preserve a failure log and terminate the experiment; do not discard a failed case
and present the surviving repetitions as a complete run.

`summary.json` preserves per-run values and reports min/median/max across all
repetitions. Quantiles use nearest rank within each repetition. Native HTTP ACK
latencies have different durability semantics; use the disclosed epoch boundary
for a comparison. Achieved ingest phase rates include driver encoding and snapshot
housekeeping, so they do not establish maximum receiver throughput. Runtime
allocation counters, recovery observer overhead and maintenance scopes remain
explicitly different as described in the ADR. Neither virtual disk write counters
nor warm-cache query results establish physical device or cold-start performance.

## Query latency without Docker

`metrics_query_native.py` compares queries only, on any Linux host with at least
three CPUs. It starts each server itself, pinned to two CPUs, in a fresh
directory. Repeat `--artemis` to compare builds; their answers must have equal
checksums in the report.

```sh
cargo build --release --locked -p artemis-metrics
python3 benchmarks/metrics_query_native.py \
  --artemis after=target/release/artemis-metrics \
  --victoria /path/to/victoria-metrics-prod \
  --output artifacts/queries.json
```

It asks in the deployed mode (`tsdb`, `victoriametrics`) and in the default
journal store. The journal skips the 8,000-series data set, which is past its
limit of samples.
