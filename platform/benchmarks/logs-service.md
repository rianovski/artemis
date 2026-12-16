# Paired Artemis and Loki log service benchmark

This measures the single-node Loki push and query APIs against Loki 3.7.9. Run on a dedicated Docker host or Colima VM with at least four logical CPUs and 4 GiB RAM. Both services have a two-CPU quota and 1 GiB memory limit. The driver has a separate one-CPU quota and 256 MiB memory limit. The harness rejects unrelated running containers.

## Reproduce

From the repository root, build the release source and runtime targets together and prepare the Python driver image.

```sh
docker buildx bake --load -f - <<'EOF'
{"group":{"default":{"targets":["source","runtime"]}},"target":{"source":{"context":".","dockerfile":"deploy/docker/Dockerfile","target":"builder","tags":["artemis-logs-source:phase6"]},"runtime":{"context":".","dockerfile":"deploy/docker/Dockerfile","target":"logs-runtime","tags":["artemis-logs:phase6-benchmark"]}}}
EOF
docker compose -f deploy/compose/logs-test.yaml build test
docker pull grafana/loki:3.7.9@sha256:0db216b630ae1f348a1584c67f3cead8b4c1fc839169a39501db664744158e28
python3 benchmarks/logs_service.py --output artifacts/log-service-benchmark
python3 benchmarks/summarize_logs_service.py artifacts/log-service-benchmark > artifacts/log-service-benchmark/summary.json
```

The runner verifies source hashes in the builder image and confirms the release binary hash against the runtime image. The driver image supplies Python's standard library. The workload scripts are mounted from the checked source tree. The result includes the input source archive, image identifiers, runtime configuration, raw timings, and environment facts.

## Workload and measurement boundaries

- Each case starts with an empty named volume. The default matrix runs five independent repetitions for each of 8, 64 and 256 measured streams on both engines, alternating order. Each stream has 64 unique nanosecond timestamps, deterministic text and two structured metadata fields. Four extra streams warm up each service.
- Requests contain four complete streams and use identical gzip JSON bytes for both engines. A single persistent HTTP loopback client sends requests serially. Throughput covers the measured ACK window and excludes corpus generation and warmup. Artemis syncs its WAL before returning 204. Loki uses its native ACK with WAL enabled and filesystem TSDB v13. Artemis uses bearer authentication, and Loki runs in single-tenant mode on private loopback.
- After the ACK window, the driver samples volume size and exits. The controller sends SIGKILL, restarts the same container on the same volume, then checks every retained stream label, timestamp, line and both input metadata fields against the corpus. The process-crash experiment retains VM and host filesystem caches.
- Query measurement follows exhaustive recovery checks and 32 untimed queries. Each case measures 250 requests across exact stream selectors, substring filters, label regex, structured metadata filters and empty results. The driver checks each result and records its canonical checksum, response bytes and client round trip. The driver verifies the scheduled queries and result checksums match across all paired runs.
- The separate Loki flush starts after the recovery and query measurements. It polls the flushed-chunk counter and checks the corresponding chunk files. The timing includes the polling interval and metrics transfer. Artemis checkpoints into Zstd segments on startup. The storage samples capture each engine's whole volume at the stated lifecycle point, including any WAL and index files.

The results describe a small, warm, sequential workload with one tenant. The test measures process recovery and local file publication. A power-loss experiment would require a separate failure boundary. The two engines have different persistence policies, and the post-recovery bytes include different file layouts. RSS is sampled from the target process and CPU time uses Linux tick resolution. Short cases may round CPU use to zero. The source archive and raw timings support comparisons at the measured sizes and runtime configurations.

Upstream references are the [Loki WAL documentation](https://grafana.com/docs/loki/latest/operations/storage/wal/) and the [v3.7.9 flush handler](https://github.com/grafana/loki/blob/v3.7.9/pkg/ingester/flush.go).
