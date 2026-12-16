# Testing strategy

## Current CI coverage

The GitHub workflow separates locked dependency auditing, actionlint 1.7.12,
the Linux Docker workspace suite, five compatibility groups and operations.
Compatibility groups exercise SDK/Collector ingestion and gateway isolation,
agent spools and trace processing, metrics/Grafana, Tempo, Loki and Pyroscope.
Operations run the distroless agent runtime, TLS, file-log forwarding and all
four backend restores. The groups reuse build layers within each job, and an
independent failure does not cancel the other compatibility groups.

`make agent-runtime-test` starts a disposable container on a random loopback
port and uses the built-in health probe, external readiness, Docker inspection
and actual process UIDs. It checks read-only configuration, dropped capabilities,
no-new-privileges, CPU/memory/PID limits and clean shutdown. It does not require
a shell inside the production image. This replaces a stale CI command that
attempted to execute `sh` inside distroless.

Hosted execution remains unverified until this repository has a remote and an
actual workflow run. Local command results are tracked separately under
`artifacts/ci-coverage`. eBPF attachment/kernel validation, Kubernetes network
policy drills, Flatcar lifecycle and comparative benchmarks remain separate
environment-specific gates; a hosted software CI pass cannot substitute for them.

## Phase 0 executable checks

- Configuration unit tests: safe defaults, strict unknown-field handling, address and
  timeout boundaries, input size cap, parse-error redaction, and checked-in examples.
- Axum integration tests: real JSON health contract, readiness transitions, rejected
  health writes, and missing telemetry routes.
- Python process smoke test: compiled CLI, real TCP/HTTP, working/failing probes,
  occupied port failure, missing/oversized/non-UTF-8/invalid configs, JSON lifecycle
  logs, and clean SIGTERM/SIGINT exits. Standard library only.
- Docker test target: format, lint, unit/API tests, build, and process smoke on Linux.
- CI runtime smoke: image build, Compose readiness, external HTTP response, UID, and
  a non-writable configuration. Validate isolation with actual inspect output before
  release; native tests cannot prove the Compose limits.
- Advisory audit: committed Cargo.lock checked against RustSec. The single
  scoped maintenance exception is documented in
  [the dependency ledger](../security/dependency-exceptions.md); other warnings
  and vulnerability findings fail the configured audit.

`make check` and `make test` run native checks. `make docker-test` runs the container
suite. The phase-specific checks below describe the original implementation
milestones. Current cross-platform evidence is linked from the
[completion audit](completion-audit.md).

## Phase 1 executable checks

- Model/parser tests: exact integer preservation, timestamps, escaped labels,
  unsupported types, duplicate/invalid labels and samples, name/label filtering,
  gzip expansion caps, retry status/date/jitter budgets.
- Proptest: arbitrary text never panics; arbitrary i64 values survive protobuf
  serialization; sorted label identity is invariant under reordering.
- Real HTTP downstream tests: bounded queued/inflight bytes, item capacity,
  cardinality/TTL, atomic rejection, timer and shutdown flush, request batch merging,
  partial success without retry, permanent/malformed/oversized replies, connection
  recovery, slow downstream, timeout/drop accounting, and readiness recovery.
- Router tests: protobuf success/errors, invalid media/body/size, self metrics.
- `make agent-traces-test` sends `SIGHUP` to the running Linux agent. It checks
  rejection of invalid and restart-only settings, and reload across durable
  metrics, file logs and HTTP/gRPC traces.
- `make metrics-test`: Python SDK 1.45.2 -> Artemis -> Collector 0.164.0 -> official
  protobuf capture receiver; also a real Prometheus text source. Checks integer/
  double gauge/sum values, timestamps, labels, resource/scope, filtering, gzip,
  unsupported/malformed/oversized input, and body-read timeout.
- Release baseline: five independent process runs with fixed warmup/measurement
  windows, raw request latencies, process CPU/peak RSS, and receiver-verified counts.
  It is a short initial baseline, not an isolated upstream performance comparison.

## Cross-phase checks and remaining extensions

The original agent follow-ups now have local evidence for relabeling, classic
distributions, typed explicit-bound histograms, gRPC, persistent spools and TLS
failure/custom-root handling. See [Phase 1 validation](phase-1-validation.md).
Broader conformance, additional OTLP kinds and long-duration production resource
tests remain extensions to the tested contracts.

Storage checks cover property tests for serialization and indexing, deterministic replay,
checksums and truncated records, duplicate/out-of-order semantics, partition and
retention boundaries, crash after each acknowledgement boundary, disk-full errors,
compaction consistency, backup/restore, and recovery-time measurement.

Compatibility checks use version-pinned upstream clients and Grafana data sources, reference
query fixtures, explicitly advertised grammar subsets, and documented deviations.
No frontend screenshot is evidence of full backend query semantics.

Security/reliability checks exercise tenant identity spoofing and isolation, decompression and query
budgets, credential redaction, TLS verification failures, network partitions,
resource exhaustion, and kernel/capability fallback for optional eBPF collectors.

Performance evidence includes reproducible release builds, correctness checks, workload/hardware
manifests, raw measurements, repeated runs, and upstream baselines per BENCHMARKS.md.
