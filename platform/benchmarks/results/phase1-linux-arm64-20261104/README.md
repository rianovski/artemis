# Initial Phase 1 release-agent baseline

Measured on 2026-11-04, Linux arm64 in Colima on an Apple M5 macOS host. These are
initial local forwarding measurements, not an upstream performance comparison.

Five independent agent processes each received a 1-second warmup followed by a
3-second measured interval. One sequential producer submitted 100 gauge points per
protobuf request, covering 100 fixed series and repeated values/timestamps. The
receiver independently decoded, counted, and checked numeric values. All 11,999,000
points offered across warmup and measurement were accepted, exported, and verified;
the agent reported zero dropped points in every run.

The producer and receiver shared a 2 CPU / 512 MiB container with the child agent.
This can bottleneck the generator and is not the separated-load-generator design
required for an upstream comparison. Request latency/throughput measure volatile
admission; delivery count is checked separately. wait4 CPU/peak RSS cover each
agent's entire lifetime, including warmup and drain, rather than only its measured
window. No durable storage, scrape load, high-cardinality, or mixed query work ran.

## Files

- [Summary of all runs](summary.json): measurements and sample standard deviation;
  no fastest-run selection.
- [Full raw JSON, gzip compressed](ingestion.raw.json.gz): every measured request
  latency and each run's counters/CPU/peak RSS.
- [Manifest](manifest.json): exact build/run commands, image ID, host/VM/container
  configuration, SSD/APFS identification, dataset checksum, and source hashes.
- [Container-visible environment](environment.json): kernel/toolchain/lockfile facts.
- [Harness source](../../ingestion.py): exact deterministic payload and process logic.
- [Measured source archive](source.tar.gz): immutable files matching the manifest's
  source hashes, saved before development of subsequent phases. Use this archive
  for exact historical reproduction after the working tree changes.

## Reproduce

From the repository root:

```sh
docker build -f deploy/docker/Dockerfile --target pipeline-benchmark -t artemis-pipeline-benchmark:dev .
docker run --rm --cpus 2 --memory 512m --pids-limit 128 artemis-pipeline-benchmark:dev > artifacts/phase1-ingestion-baseline.json
```

Create `artifacts/` first if needed. The image pins the Rust compiler/base digests,
Cargo.lock, and upstream Python test package versions. Debian development apt
packages and transitive Python resolutions may change across image rebuilds, so the
actual image ID and source/lock hashes are part of this run's evidence.

Read raw data using Python's standard library, for example
`json.load(gzip.open(path, "rt"))`. Before comparisons or optimization claims, extend
to isolated generator/receiver resources, longer windows, cardinality/size sweeps,
offered-load saturation curves, failure workloads, and an equivalent pinned Alloy
configuration. No performance superiority or production sizing is inferred here.
