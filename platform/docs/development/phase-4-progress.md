# Phase 4 CPU collector progress

Initial CPU record: 2026-11-05. The sections below retain that milestone's
kernel, namespace/thread, lifecycle/resource and five-repeat measurements.
Subsequent six-mode collection and agent integration are recorded in the
[kernel matrix](../ebpf-kernel-compatibility.md), scheduled-event section below
and [final review](cross-phase-review.md). Additional kernels and production
sizing remain unverified.

## Implemented and executed

- A real C perf-event program and Rust Aya 0.16.0 userspace loader, with the
  architectural alternative evaluated in [ADR 0009](../adr/0009-ebpf-cpu-collector.md).
  The workspace still forbids application Rust unsafe code.
- One explicit process, namespace device/inode/TGID filtering before reading stacks,
  host and namespace TGID/TID, bounded cgroup metadata and pidfd lifetime checks.
  An exiting target invalidates the entire capture. No command-line/environment
  data is collected and nothing is pinned in bpffs.
- Kernel aggregation: 4,096 count rows, 8,192 stack entries, 127 addresses/trace;
  requested frequency 1..1000 Hz, duration 1..300 s, at most 256 online CPUs.
  Object reads <=1 MiB and diagnostic output <=32 MiB. Count rows can be reduced
  to 1 and stack entries to 64. Stack failures/map drops mark `incomplete=true`;
  a real one-row pressure case verifies loss accounting. The output is a local
  diagnostic, not an invented network API.
- Effective BPF/PERFMON for setup; Docker bootstrap also uses SETUID/SETGID solely
  for identity drop. After attach, collection runs UID/GID 65532, empty capability
  sets, cleared supplementary groups and no-new-privileges. Default seccomp,
  read-only root, no SYS_ADMIN/SYS_PTRACE, no writable host mounts or sysctl changes.
- Unprivileged preflight does not load a program. Missing load capabilities and
  root bootstrap without identity-drop capabilities reject capture without output.
- Actual Linux 6.8.0-117-generic aarch64 execution in Colima: 98 user CPU samples
  in the final in-container test, an instruction in the known compiled CPU loop,
  the decoy process excluded, and an exited target's capture discarded.
- Two separate containers both run PID 1. A host-PID-view collector selects one
  namespace and excludes the other: 47 samples in the final normal case, with
  non-root/capability-free collection verified. These are correctness counts,
  not throughput or overhead results.
- Hide the collector's `/sys/kernel/btf` view with a read-only empty tmpfs: 48
  selected samples still pass namespace checks. This probe has no kernel-structure
  CO-RE relocation. It proves handling of an unreadable sysfs BTF file on this
  kernel, not execution on a kernel compiled without BTF support.
- Explicit kernel-stack attempt on the user-loop fixture: 48 selected samples,
  no kernel frames and 48 visible kernel-stack failures. Do not describe kernel
  stack collection as verified from this case. Default captures never request it.
- The later syscall-heavy fixture does observe actual kernel frames. A two-thread
  target produces both TIDs under the selected TGID. These are separate positive
  cases; the earlier user-loop result remains valid history.
- TERM/INT after attach and privilege drop discard the capture without stopping
  the target. TERM also works when the collector itself is namespace PID 1.
  Signal-hook 0.4.6 uses flag handlers without adding a worker thread; no application
  Rust unsafe code is introduced.
- Native macOS and Linux arm64: 102 Rust tests, rustfmt, all-target/all-feature
  Clippy without warnings and locked builds. Existing agent/gateway process checks,
  metrics SIGKILL/torn-tail/ENOSPC/compaction, plus concurrent tenant maintenance/
  restart checks still pass after adding the new package.

The latest [CPU validation](phase-4-cpu-result.json),
[kernel matrix](../ebpf-kernel-compatibility.md) and
[published raw experiment](../../benchmarks/results/phase4-cpu-linux-arm64-20261105/README.md)
are authoritative for these additions. Earlier [initial validation](phase-4-result.json)
and `phase-4-evidence/` remain historical source snapshots.

The current 270-package graph has no reported vulnerabilities in the recorded
RustSec snapshot, with the existing single bincode maintenance exception:
[policy](../security/dependency-audit-phase4-measurement-policy-2026-11-05.json),
[unfiltered](../security/dependency-audit-phase4-measurement-unfiltered-2026-11-05.json).

## Measurements and limits

Thirty cases cover five repetitions of one/two worker threads at control/49/99 Hz.
All 46.8 billion measured uint64 recurrence operations pass independent exact-state
verification. Every sampling case has frames and zero aggregation/user-stack losses.
All repetitions, warmups, excluded calibration, image/compiler/environment facts
and verified frozen source remain published.

Paired wall changes range from about -1.05% to +0.58%; medians across the four
sampled groups range from -0.33% to +0.10%. These overlapping noisy observations do
not establish zero overhead, speedup or an upper bound on production perturbation.
Collector process CPU is about 12.5–12.9 ms median across each eight-second capture,
measured before final output; most kernel probe work is outside that process CPU.
Process peak RSS is about 2.29 MiB and excludes kernel maps.

A separate outside-cgroup Colima observation recorded about 9.09 MiB charged current
memory and 9.45 MiB peak with default maps. The one-row/64-stack case had 0.59 MiB
current and 3.84 MiB peak. These are single observations including kernel/file/anon
charging, not isolated map allocation or production sizing; shared RSS pages can
be charged elsewhere. The raw counters and scope are in the supplementary dataset.

## Reproduce local kernel checks

```sh
make docker-test
make profiler-test
python3 tests/integration/profiler_namespaces.py --hide-btf
python3 tests/integration/profiler_namespaces.py --kernel-stacks
```

These tests require a Linux Docker daemon that can grant BPF, PERFMON, SETUID and
SETGID. On this host that daemon is the Colima VM; macOS itself cannot execute the
probe. The runtime defaults to UID 65532 and passive `--check-kernel`. Docker clears
effective capabilities at that non-root exec here, so capture tests use the
documented short root bootstrap and verified drop. No privileged container or
unconfined seccomp flag is used. Test cleanup removes only its owned containers.

## Scheduled event telemetry

The agent schedules process lifecycle, outbound TCP, aggregated socket I/O
and UDP DNS captures via Unix sockets and sends the resulting structured
logs over OTLP. The collector validates the configured process identity,
attaches the probe and drops capabilities before reading results. The
agent limits concurrent collectors, frame and record size and capture
time. A per-capture summary carries counters, truncation and target-exit
status.

`make agent-ebpf-test` exercised all four probes on Linux 6.8 ARM64
under Colima. It checked real records in the Loki-compatible log backend
after TLS gateway forwarding, four malformed frames, capture overflow,
tenant isolation, a LogQL metric query and replay after a gateway outage
and agent SIGKILL. Separate tests passed collector cancellation on socket
disconnect and CPU/off-CPU export regression. The raw output is under
`artifacts/agent-ebpf`. See the [configuration](../../OPERATIONS.md#ebpf-event-logs).

The packaged sockets also ran all four modes on ARM64 Flatcar. After a
guest reboot, LogQL returned new process, TCP, socket I/O and UDP DNS records
as well as DNS records from the previous boot. [Flatcar drill](phase-9-progress.md).

## Further eBPF coverage

The [kernel matrix](../ebpf-kernel-compatibility.md) tracks the later CPU,
off-CPU, lifecycle, TCP, socket I/O and UDP DNS runs on Colima ARM64 and
Flatcar ARM64 and AMD64. The following extensions remain outside that evidence:

1. Broaden sustained/production workloads, resource/cgroup pressure and overhead
   characterization. Known frame-pointer C loops are not general unwinding,
   symbolization, isolated kernel CPU attribution or full memory sizing.
2. Extend the kernel matrix with additional kernels. Use an
   actual probe attachment and workload on each target.
3. Add orchestration metadata. Current container attribution covers the selected
   PID namespace and exact cgroup v2 membership.

The [complete-project audit](completion-audit.md) distinguishes the delivered
requirements from these further coverage and deployment boundaries.
