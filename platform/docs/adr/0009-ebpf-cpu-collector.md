# ADR 0009: Isolated Aya userspace collector and bounded CPU aggregation

Date: 2026-11-05. Status: local CPU milestone verified with bounded measurements;
broader eBPF coverage and agent/profile integration remain open.

## Tooling decision

Use exactly pinned Aya 0.16.0 for Linux userspace, with a small C eBPF program
compiled by Clang. The actual downloaded package requires Rust 1.98; the workspace
uses 1.99.1. The userspace loader uses safe map/perf APIs and fixed byte-array keys;
the workspace prohibition on application Rust unsafe code remains in place.
Clang/libbpf headers are build tools, without a libbpf userspace runtime dependency.

[Aya](https://aya-rs.dev/book/) supports loading and managing eBPF without a runtime
LLVM/BCC/libbpf dependency. Its Rust eBPF route would additionally introduce a
kernel Rust build toolchain and unsafe kernel helper boundary. C is permitted by
the project specification and keeps this initial program's bounded helper/map
operations small. The C source is BSD-2-Clause, separately licensed in its folder;
the kernel license declaration permits its GPL-compatible helper usage. The rest
of the project retains its existing license.

[libbpf-rs](https://github.com/libbpf/libbpf-rs/tree/master/libbpf-rs) is the evaluated
alternative: maintained Rust interfaces around libbpf and libbpf-cargo build tooling.
It is appropriate for C/CO-RE programs, but adds its native libbpf/ELF/zlib linkage
and build surface. Choose Aya provisionally for the safe userspace API and smaller
runtime linkage. This is an architectural comparison, not an executed performance
comparison or a permanent claim that one loader is faster. Revisit for later probes.

## Capture and identity

The standalone `artemis-profiler` process isolates elevated setup from the normal
agent/gateway/backend. It targets one explicit process, not an implicit system-wide
profile. Per-CPU software CPU-clock perf events trigger a program that filters by
the target's PID namespace device/inode and namespace TGID before reading stacks.
Both initial host and namespace TGID/TID are retained; cgroup text is bounded
process metadata, without command-line/environment collection.

Userspace opens a pidfd before resolving process identity, checks it through the
capture and after detaching, and rejects the entire capture when the original
process exits. This prevents publishing a profile from numeric PID reuse. Start
ticks add identity metadata/checks; their finite clock precision alone is not a
unique lifetime guarantee. The namespace FD remains open during capture. Nonzero
or unavailable time namespace offsets currently fail explicitly.

Counts aggregate in a 4,096-entry hash map; a separate 8,192-entry stack map holds
up to 127 addresses per trace. No per-sample ring-buffer traffic is necessary for
this CPU collector. Stack helper errors and aggregation drops remain visible;
missing stacks never become invented frames. Kernel stacks require an explicit
flag and default off. Sampling requests are 1..1000 Hz, duration 1..300 seconds,
online CPUs 1..256, object input <=1 MiB and diagnostic JSON <=32 MiB. Frequency
is requested, not a guarantee of an exact sample count or measured CPU nanoseconds.

`--max-rows` and `--stack-entries` can reduce those capacities to 1 and 64,
respectively. Upper bounds cannot be raised. Helper failures or aggregation loss
mark the diagnostic incomplete. Real one-row pressure validates loss accounting.
`--notify-ready` emits a stderr event only after attachment and privilege drop,
allowing the parent to release a paused workload without folding setup into its
work timer. Process CPU and peak RSS are observed before final output, with their
scope named explicitly.

## Privileges and failure

Load/attach requires effective CAP_BPF and CAP_PERFMON. Docker may clear effective
capabilities at non-root exec. The tested bootstrap starts UID 0 with only those
two plus SETUID/SETGID, attaches, clears groups, switches all UID/GID slots to
65532, sets no-new-privileges and clears every capability set. Sampling/map drain
then continue without elevated capabilities. The single-thread check is required
because rustix credential changes affect the calling Linux thread. A failure to
drop privileges rejects capture and closes/unloads all owned descriptors.

No SYS_ADMIN, SYS_PTRACE, host sysctl changes, bpffs pins, writable root or
unconfined seccomp are requested. Default Docker seccomp is used in the local
kernel tests. Target proc/namespace files must be readable during setup; arbitrary
different-UID/hidden-proc access is not silently granted. The runtime image defaults
to unprivileged preflight, so capture needs explicit launch privileges.

`--check-kernel` reports BTF, pidfd, capabilities and kernel policy without loading
a program, explicitly marking itself preflight only. This program has object BTF
map definitions and no kernel-structure CO-RE relocation; observed kernel BTF
availability is not proof that every future probe is supported. Actual load/attach
errors fail closed. Unsupported native platforms report Linux required. Signal or
error cleanup releases owned FDs; nothing is pinned across process lifetime.

Signal-hook 0.4.6 is pinned with default features disabled. Flag handlers for
TERM/INT keep the collector single-threaded, work as namespace PID 1 and discard
cancelled captures. Kernel tests cover cancellation after privilege drop while
leaving an independent target alive. No application unsafe signal handler is added.

## Current boundary

Output is a local diagnostic capture used to verify kernel execution, process
identity and raw frames. It is not a custom network ingestion protocol or a
profiles backend. Standard pprof export/ingestion, symbolization, agent pipeline
integration, off-CPU/network/TCP/DNS, container orchestration metadata and broader
kernel coverage remain tracked. The [30-case experiment](../../benchmarks/results/phase4-cpu-linux-arm64-20261105/README.md)
preserves paired target changes, process observations and separate charged-memory
data. Its small noisy differences do not prove zero overhead, isolated kernel CPU
cost, production sizing or superiority over another profiler.
