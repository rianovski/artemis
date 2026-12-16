# Phase deliverable evidence index

Reviewed 2026-11-16 against the original master prompt. Its 64 named phase
deliverables contain 63 applicable items after the owner removed Hyper-V. Each
row identifies implementation and the observation supporting it. This index
does not replace the cross-phase benchmark/security/compatibility review in
[the completion audit](completion-audit.md), and does not certify an unspecified
production environment. Protocol compatibility remains the explicitly tested
incremental subset permitted by the specification.

Historical milestone records retain their original dates. The current test
and binary refreshes are in [CI validation](ci-validation.md),
[OTLP histograms](phase-1-validation.md#otlp-histograms) and
[Flatcar release validation](phase-9-progress.md). Hosted CI has not run.

## Phase 0

[Executed evidence](validation.md).

| ID | Requirement | Implementation / observed evidence |
| --- | --- | --- |
| 0.1 | Technical architecture | [ARCHITECTURE.md](../../ARCHITECTURE.md) — Independent agent, gateway and four stores; shared libraries and trust boundaries. |
| 0.2 | Initial repository structure | [Cargo.toml](../../Cargo.toml) — Eleven implemented workspace members; no empty proposed crates. |
| 0.3 | Architecture Decision Records | [0001-incremental-workspace.md](../../docs/adr/0001-incremental-workspace.md) — Fourteen ADRs cover dependencies, protocols, persistence, measurements and eBPF. |
| 0.4 | Development setup | [DEVELOPMENT.md](../../DEVELOPMENT.md) — Pinned native/container workflows and macOS toolchain workaround. |
| 0.5 | Docker development environment | [compose.yaml](../../deploy/compose/compose.yaml) — Colima Docker execution, development mounts, runtime and benchmark profiles. |
| 0.6 | Coding standards | [CONTRIBUTING.md](../../CONTRIBUTING.md) — Stable/safe Rust, formatting, Clippy, bounded queues, errors and review rules. |
| 0.7 | Testing strategy | [testing.md](../../docs/development/testing.md) — Unit/property/process/API, compatibility, failure and kernel layers. |
| 0.8 | Benchmark strategy | [BENCHMARKS.md](../../BENCHMARKS.md) — Reproducibility, hardware/workload manifests, raw data and comparison boundaries. |

## Phase 1

[Executed evidence](phase-1-validation.md).

| ID | Requirement | Implementation / observed evidence |
| --- | --- | --- |
| 1.1 | Rust agent binary | [main.rs](../../services/artemis-agent/src/main.rs) — Current ARM64/AMD64 binary executes under native Flatcar units. |
| 1.2 | Prometheus scraper | [scraper.rs](../../services/artemis-agent/src/telemetry/scraper.rs) — Actual scrape source and Prometheus comparison; relabel and classic distributions. |
| 1.3 | OTLP metrics ingestion/export | [grpc.rs](../../services/artemis-agent/src/telemetry/grpc.rs) — Official SDK HTTP/gRPC, typed histogram, verified downstream and replay. |
| 1.4 | Configuration system | [lib.rs](../../crates/artemis-config/src/lib.rs) — Strict bounded TOML and opt-in pipelines; startup and reload checks. |
| 1.5 | Basic filtering | [model.rs](../../services/artemis-agent/src/telemetry/model.rs) — Name/label filters checked against decoded upstream captures. |
| 1.6 | Bounded batching | [pipeline.rs](../../services/artemis-agent/src/telemetry/pipeline.rs) — Item/byte/sample limits, timed batching, overload and retry tests. |
| 1.7 | Health endpoints | [lib.rs](../../services/artemis-agent/src/lib.rs) — Actual HTTP liveness/readiness and lifecycle process checks. |
| 1.8 | Docker deployment | [agent_runtime.py](../../tests/integration/agent_runtime.py) — Distroless binary, real UID, read-only root, limits and clean stop. |

## Phase 2

[Executed evidence](phase-2-validation.md).

| ID | Requirement | Implementation / observed evidence |
| --- | --- | --- |
| 2.1 | Telemetry routing | [lib.rs](../../services/artemis-gateway/src/lib.rs) — SDK routes reach two independent configured upstream collectors. |
| 2.2 | Authentication | [lib.rs](../../crates/artemis-auth/src/lib.rs) — Invalid bearer, forged tenant and unauthorized route tests. |
| 2.3 | Rate limiting | [limiter.rs](../../services/artemis-gateway/src/limiter.rs) — Per-tenant burst/refill and healthy-tenant isolation. |
| 2.4 | Backpressure | [gateway.rs](../../services/artemis-gateway/tests/gateway.rs) — Stalled route/tenant, admission bounds and deadline release. |
| 2.5 | Buffering | [lib.rs](../../services/artemis-gateway/src/lib.rs) — Bounded request/byte queues; volatile buffering is documented. |
| 2.6 | Retry policies | [gateway.rs](../../services/artemis-gateway/tests/gateway.rs) — Transient retry, permanent/partial responses and cancellation contracts. |
| 2.7 | Integration tests | [gateway_smoke.py](../../tests/integration/gateway_smoke.py) — Compiled process deadlines/redaction; official SDK plus Collector routing. |

## Phase 3

[Executed evidence](phase-3-services-validation.md).

| ID | Requirement | Implementation / observed evidence |
| --- | --- | --- |
| 3.1 | Prometheus remote-write ingestion | [remote_write.rs](../../crates/artemis-protocol/src/remote_write.rs) — Actual Prometheus remote writer and authenticated tenant readback. |
| 3.2 | WAL | [lib.rs](../../crates/artemis-storage/src/lib.rs) — Synced acknowledgement, SIGKILL and truncated/corrupt WAL checks. |
| 3.3 | Memtable | [engine.rs](../../services/artemis-metrics/src/engine.rs) — Mutable series storage with admission/cardinality/retention limits. |
| 3.4 | Persistent storage | [segment.rs](../../crates/artemis-storage/src/segment.rs) — Checksummed compressed hourly checkpoints and volume replacement. |
| 3.5 | Basic indexing | [engine.rs](../../services/artemis-metrics/src/engine.rs) — Tenant series/label indexes, bounded selection and consistency tests. |
| 3.6 | Basic query API | [query.rs](../../services/artemis-metrics/src/query.rs) — 96 instant/28 range reference expressions plus histogram queries. |
| 3.7 | Grafana datasource compatibility | [tsdb_e2e.py](../../tests/compatibility/tsdb_e2e.py) — Actual Grafana datasource health, query frames and tenant isolation. |
| 3.8 | Crash recovery tests | [metrics_smoke.py](../../tests/integration/metrics_smoke.py) — SIGKILL/torn tail and append/checkpoint ENOSPC; retained ACK readback. |

## Phase 4

[Executed evidence](phase-4-progress.md).

| ID | Requirement | Implementation / observed evidence |
| --- | --- | --- |
| 4.1 | Initial eBPF program | [cpu.bpf.c](../../eBPF/cpu/cpu.bpf.c) — Actual perf-event probe attachment and nonzero known-process samples. |
| 4.2 | Rust userspace collector | [linux.rs](../../services/artemis-profiler/src/linux.rs) — Aya collector with kernel preflight, bounded maps and capability drop. |
| 4.3 | CPU profiling | [profiler_e2e.py](../../tests/compatibility/profiler_e2e.py) — Known CPU loop, two threads, real samples and pprof pipeline. |
| 4.4 | Process attribution | [profiler_namespaces.py](../../tests/integration/profiler_namespaces.py) — Two namespace PID-1 targets: selected namespace included, decoy excluded. |
| 4.5 | Benchmark results | [README.md](../../benchmarks/results/phase4-cpu-linux-arm64-20261105/README.md) — Thirty control/49/99 Hz cases; later five probe modes have paired runs. |
| 4.6 | Kernel compatibility documentation | [ebpf-kernel-compatibility.md](../../docs/ebpf-kernel-compatibility.md) — Executed Linux 6.8 ARM64 and Flatcar 6.12 ARM64/AMD64 matrix. |

## Phase 5

[Executed evidence](phase-5-progress.md).

| ID | Requirement | Implementation / observed evidence |
| --- | --- | --- |
| 5.1 | OTLP ingestion | [server.rs](../../services/artemis-traces/src/server.rs) — Official SDK HTTP/gRPC and TLS gateway paths. |
| 5.2 | Span storage | [engine.rs](../../services/artemis-traces/src/engine.rs) — Durable tenant span journal, selective indexes and retention. |
| 5.3 | Trace retrieval | [tempo.rs](../../services/artemis-traces/src/tempo.rs) — Trace-ID/search lookup verified before and after crash. |
| 5.4 | Grafana compatibility | [traces_e2e.py](../../tests/compatibility/traces_e2e.py) — Grafana trace/search/metric frames, typed reference and service graph. |
| 5.5 | Benchmark results | [README.md](../../benchmarks/results/phase5-traces-linux-arm64-20261109/README.md) — Thirty paired Tempo cases; 427,520 recovered span observations. |

## Phase 6

[Executed evidence](phase-6-progress.md).

| ID | Requirement | Implementation / observed evidence |
| --- | --- | --- |
| 6.1 | Log ingestion | [server.rs](../../services/artemis-logs/src/server.rs) — Loki JSON/Snappy and official SDK OTLP HTTP/gRPC. |
| 6.2 | Structured storage | [engine.rs](../../services/artemis-logs/src/engine.rs) — Tenant records/labels, WAL and compressed hourly checkpoints. |
| 6.3 | Filtering | [parsers.rs](../../services/artemis-logs/src/parsers.rs) — Label/content/JSON/logfmt/regexp and correlation filters. |
| 6.4 | Query API | [query.rs](../../services/artemis-logs/src/query.rs) — 19 Loki log and 12 metric reference queries. |
| 6.5 | Grafana compatibility | [logs_e2e.py](../../tests/compatibility/logs_e2e.py) — Actual Grafana log/metric frames, labels and tenant isolation. |

## Phase 7

[Executed evidence](phase-7-progress.md).

| ID | Requirement | Implementation / observed evidence |
| --- | --- | --- |
| 7.1 | pprof ingestion | [wire.rs](../../services/artemis-profiles/src/wire.rs) — Real Go pprof and Connect protobuf, six sample types. |
| 7.2 | Profile storage | [engine.rs](../../services/artemis-profiles/src/engine.rs) — Tenant journal/checkpoints, retention, SIGKILL and disk faults. |
| 7.3 | Profile retrieval | [rpc.rs](../../services/artemis-profiles/src/rpc.rs) — Raw profile, range graphs and differences with exact values. |
| 7.4 | Symbolization | [stack_profile.rs](../../services/artemis-profiler/src/linux/stack_profile.rs) — Embedded executable/shared-library ELF symbols and stored pprof names. |
| 7.5 | Grafana compatibility | [profiles_e2e.py](../../tests/compatibility/profiles_e2e.py) — Six Pyroscope reference cases and ten actual Grafana frames. |

## Phase 8

[Executed evidence](phase-8-progress.md).

| ID | Requirement | Implementation / observed evidence |
| --- | --- | --- |
| 8.1 | Security review | [threat-model.md](../../docs/security/threat-model.md) — Current boundary/control review, dependency policy, recorded image scans. |
| 8.2 | Load testing | [load.py](../../tests/kubernetes/load.py) — 2,560 verified writes; later three outage runs verify 12,288 writes. |
| 8.3 | Failure testing | [resilience.py](../../tests/kubernetes/resilience.py) — Four outages, explicit rejection/retry and recovery; backend disk/crash drills. |
| 8.4 | Backup and recovery | [storage_backup.py](../../tests/integration/storage_backup.py) — Each backend restores checkpoint plus WAL; unsafe inputs rejected. |
| 8.5 | Kubernetes deployment | [README.md](../../deploy/kubernetes/README.md) — Restricted Kind pods, enforced allow/deny policy, TLS and PVC identity. |
| 8.6 | Operational documentation | [OPERATIONS.md](../../OPERATIONS.md) — Spools, diagnostics, reload, shutdown, compaction, backup/restore and budgets. |

## Phase 9

[Executed evidence](phase-9-progress.md).

| ID | Requirement | Implementation / observed evidence |
| --- | --- | --- |
| 9.1 | Native Linux binaries | [linux-release.Dockerfile](../../deploy/docker/linux-release.Dockerfile) — Seven current ELF binaries and six objects per architecture; manifest checks. |
| 9.2 | Container deployment profiles | [README.md](../../deploy/flatcar/README.md) — Native and Docker service profiles; six Docker units tested on Flatcar ARM64. |
| 9.3 | System service integration | [artemis@.service](../../deploy/flatcar/artemis@.service) — Six current native units start again after ARM64 and AMD64 guest reboot. |
| 9.4 | Resource management | [validate_release_metrics.py](../../tests/flatcar/validate_release_metrics.py) — DynamicUser, CPU quota, 512 MiB and 64-task limits checked for six units. |
| 9.5 | Hyper-V validation | Removed by the owner; no Hyper-V execution claimed. |
| 9.6 | Installation and upgrade documentation | [validate_upgrade.py](../../tests/flatcar/validate_upgrade.py) — Documented installer; four-backend upgrade/rollback and live-switch rejection. |
