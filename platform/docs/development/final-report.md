# Artemis: phase 0–9 delivery report

Completed review: 2026-11-17. Version: 0.1.0, local workspace delivery.

The 63 applicable phase deliverables are implemented and have local evidence.
The original list contains 64 items; Hyper-V validation was removed by the owner.
The [deliverable index](phase-deliverables.md) maps each item to implementation
and observations. The [cross-phase review](cross-phase-review.md) covers the
remaining architecture, agent, storage, eBPF, API, benchmark, security and
engineering requirements against the original specification.

This delivery follows the specification's incremental compatibility contract.
It does not claim full PromQL/LogQL/TraceQL parity, every upstream API or a
certified production deployment. Grafana remains the external dashboard,
Explore and alerting frontend. No Docker Desktop or Hyper-V is required.

## Delivered components

| Component | Result |
| --- | --- |
| Agent | Prometheus scrape/relabel and remote-write output; OTLP HTTP/gRPC metrics/traces; file/JSON/CRI/journald logs; processing, head/tail sampling, bounded queues and optional durable spools; processing-rule reload. |
| Gateway | TLS, bearer credentials, tenant authorization/routing, rate/request/byte budgets, per-signal admission, retries and audit events. |
| Metrics | Remote write and OTLP, synced WAL, indexed series, compressed hourly checkpoints, retention, query cache and tested Prometheus/Grafana query interfaces. |
| Traces | HTTP/gRPC OTLP, durable spans, selective indexes, trace lookup/filtering/sampling/retention, service graphs and tested Tempo/Grafana interfaces. |
| Logs | Loki push and OTLP, durable structured streams, selective labels, bounded LogQL/parsers, retention and tested Grafana interfaces. |
| Profiles | pprof/Connect CPU, allocation, heap, goroutine/thread snapshots and CPU/off-CPU eBPF; durable retrieval, ranges, comparisons, symbols and tested Pyroscope/Grafana interfaces. |
| eBPF collector | CPU, off-CPU, lifecycle, outbound TCP, socket I/O and UDP DNS; namespace/cgroup attribution, bounded resources, privilege drop and agent scheduling. |
| Operations | Docker/Compose, restricted Kubernetes profile, backup/restore, native ARM64/AMD64 bundles, Flatcar systemd/Docker profiles, upgrade/rollback, limits and runbooks. |

## Verification

- The final recorded Rust suite passed 169 tests; formatting and Clippy passed.
  The current source hashes covered by the latest CI/OTLP manifests still match.
  Workflow syntax and the changed CI commands passed locally. No hosted workflow
  execution is claimed: this repository has no remote.
- Actual Prometheus, official OpenTelemetry SDK and Grafana datasource checks
  cover the advertised metrics subset, including 96 instant/28 range reference
  expressions and 12 additional typed-histogram reference queries. Current
  Tempo/Loki/Pyroscope runs verify trace/log/profile frames and tenant isolation.
- All four backends have SIGKILL, torn-tail, append/checkpoint ENOSPC and persistent
  volume recovery evidence. Backup/restore verifies a checkpoint record plus a
  later WAL record and rejects live locks, wrong kinds, collisions and corruption.
- Kubernetes validation covers restricted pods, TLS/trust, enforced network
  policies and PVC-preserving replacement. The original load run verified 2,560
  writes; three later outage drills verified 12,288 writes across four backends.
- Current ARM64 and AMD64 releases passed four-backend upgrade/rollback and a
  typed histogram drill through agent crash/replay, TLS, backend restart and guest
  reboot. All six native service instances retained DynamicUser and configured
  CPU/memory/task limits. ARM64 uses QEMU HVF; AMD64 uses a QEMU TCG x86-64 guest,
  not physical x86 hardware. Six current AMD64 BPF modes attached and collected.
- The November 15 RustSec snapshot reports zero vulnerability advisories with the
  documented bincode maintenance exception. The earlier image review reports
  zero High/Critical and 34 Medium/12 Low findings per recorded ARM64 image.
  Those results apply to their recorded dates/digests; they are not an independent
  penetration test or a blanket claim for every newer image.

See [CI evidence](ci-validation.md), [release evidence](release-20261115-result.json),
[security review](../security/threat-model.md) and the linked phase records for
commands, source/image identities, observed results and limitations.

## Efficiency results

| Measured workload | Observed result | Scope |
| --- | --- | --- |
| Durable trace forwarding, grouped WAL sync | 43,959 vs 27,480 verified spans/s for the prior Artemis path: about 60% higher. Alloy with fsync recorded 22,781 spans/s. | Five repeats per configuration, sequential healthy export, tail sampling disabled. [Raw results](../../benchmarks/results/phase1-trace-wal-linux-arm64-20261111/README.md). |
| Range response assembly | Median 20.68 → 15.87 ms: about 23% lower. Prometheus recorded 7.61 ms and remained faster. | One paired range join, one CPU per backend, warm data, cache disabled. [Raw results](../../benchmarks/results/phase3-range-assembly-linux-arm64-20261114/README.md). |
| OTLP gauge forwarding vs Alloy | Largest case: Artemis median peak RSS 28.8 MiB vs 211.2 MiB; process CPU 0.631 s vs 1.181 s. | Five repeats, 100 gauges/request and healthy sequential export; process lifetime includes warmup/startup. [Comparison](../../benchmarks/results/phase1-alloy-linux-arm64-20261110/README.md). |
| Current stalled metrics buffer | Median added RSS 25.41, 21.66 and 20.76 bytes/retained point at three depths; all 898,560 accepted points verified after release. | Fifteen cases, one gauge series, volatile queue plus in-flight request; not a universal event size. [Measurements](../../benchmarks/results/phase1-buffer-memory-linux-arm64-20261116/README.md). |

The broader [benchmark corpus](../../BENCHMARKS.md) includes VictoriaMetrics,
Tempo, Loki and Pyroscope comparisons, codec experiments, allocation/compaction
observations and six probe workloads. Seven frozen source archives were verified
against all their recorded member hashes during this audit. Raw optimization
results previously held in scratch artifacts are now included under
`benchmarks/results`. Data correctness, acknowledgement boundaries and less
favorable outcomes remain visible. Rust alone is not the performance claim.

## Packages and use

The latest complete Linux bundles are:

- [ARM64](../../artifacts/release-20261115/artemis-linux-arm64.tar.gz)
- [AMD64](../../artifacts/release-20261115/artemis-linux-amd64.tar.gz)

Each contains seven executables, six BPF objects, configs, systemd files and
checksums. [The release record](release-20261115-result.json) records both archive
hashes and every executable hash. Follow the [Flatcar runbook](../../deploy/flatcar/README.md)
for installation and stopped-service upgrade/rollback; use the
[Kubernetes runbook](../../deploy/kubernetes/README.md) for the restricted profile.
Packages remain local artifacts and have not been published or signed.

For development, use the [Colima/Docker setup](../../DEVELOPMENT.md). `make up`
starts the opt-in agent runtime with collection disabled; configure telemetry
explicitly. `make tsdb-test`, `make traces-test`, `make logs-test` and
`make profiles-test` run disposable compatibility stacks. They are test commands,
not deployment commands for retained production data.

## Remaining product boundaries

Full query-language/type coverage, native/exponential histogram support, remote
object storage, replication, additional kernels and arbitrary managed/JIT or
external-debug-symbol unwinding are not advertised. Memory-only admission can
lose data on crash, retries can duplicate data according to signal semantics,
and gateway queues alone are not a durable store. [COMPATIBILITY.md](../../COMPATIBILITY.md)
and [OPERATIONS.md](../../OPERATIONS.md) define the actual contracts.

A real production rollout still needs its chosen network/CNI, trust and secret
configuration, workload capacity and recovery-objective acceptance. Hosted CI
needs a configured repository remote. These deployment/extension boundaries do
not represent unfinished numbered phase deliverables; no additional environment
was requested or silently certified. No commit, remote push or deployment to an
external host was performed. Disposable validation guests/containers were stopped;
the pre-existing Kind control plane was left untouched.
