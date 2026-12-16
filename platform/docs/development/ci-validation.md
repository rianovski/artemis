# CI coverage and runtime validation

The workflow now checks all four storage backends, the agent ingestion paths,
and operations in separate jobs. It runs actionlint 1.7.12 and the existing locked
RustSec audit. The Docker workspace suite remains independent from compatibility
tests. Five compatibility groups run ingestion, metrics, traces, logs and profiles
with `fail-fast: false`. Operations check the agent runtime, gateway TLS, file-log
forwarding and four-backend backup/restore.

The previous runtime step tried to run `sh` inside distroless, which has no shell.
The replacement `make agent-runtime-test` uses the agent's built-in health probe,
external HTTP readiness, Docker configuration and the actual process UID. The
fixture also checks read-only configuration, dropped capabilities, CPU/memory/PID
limits, no-new-privileges and clean shutdown. Docker's `top` adapter requires a
PID column; the first local attempt exposed this and the corrected probe passed.

## Executed checks

- Actionlint passed the final workflow without diagnostics.
- The current release agent ran as UID 65532 with a read-only root, no mounts
  shadowing configuration, all capabilities dropped, half a CPU, 128 MiB memory
  and a 64-PID limit. External readiness reported collection disabled by default.
  SIGTERM exited successfully.
- `make gateway-tls-test file-logs-test backup-test` passed on macOS ARM64. TLS
  covered connection admission and invalid trust/hostname/key handling. Five
  structured file records survived forwarding, rotation and truncation checks.
  Each backend restored a checkpoint record and a later WAL record, with live
  lock, wrong kind, destination collision, checksum and symlink rejections.
- `make traces-test logs-test profiles-test` passed on Colima Linux ARM64 using
  current release binaries. Tempo 3.1.1 checks include 20 TraceQL metric reference
  cases and Grafana trace/search/metric frames. Loki 3.7.9 checks include 19 log
  and 12 metric reference queries, JSON/logfmt/regexp and Grafana frames. Pyroscope
  2.4.3 checks include six real Go pprof sample types, six reference cases and ten
  Grafana frames. Tenant isolation, SIGKILL/torn-tail recovery, offline compaction,
  append/checkpoint ENOSPC and persistent-volume runtime probes passed.
- The [OTLP histogram run](phase-1-validation.md#otlp-histograms) separately covers
  the current metrics binary, SDK gRPC recovery and Grafana metrics queries.
- Cargo audit passed against RustSec commit
  `02e2517f457a359fc6d3440ea4560c8ea188fee8` from November 15, 2026.
  The lockfile contains 299 packages and no reported vulnerability advisories.
  The existing `RUSTSEC-2025-0141` maintenance exception still applies; this is
  not a claim that the graph has no maintenance risk.

Raw command output, image IDs, source hashes and the audit JSON are under
`artifacts/ci-coverage`. All disposable test containers and networks were removed;
the pre-existing Phase 8 Kind control plane was left running.

## Completion boundary

These results verify the changed CI commands locally. The repository has no Git
remote, so no hosted workflow execution is claimed. They do not substitute for
the kernel, Kubernetes policy, Flatcar and comparative performance gates. The
master prompt contains 64 phase deliverables; the owner's removal of Hyper-V
leaves 63 applicable phase deliverables, in addition to the cross-phase component
requirements. An extracted inventory is saved with the raw evidence. No count
of completed requirements is inferred from test counts or workflow configuration.
