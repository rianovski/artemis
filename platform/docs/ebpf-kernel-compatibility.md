# eBPF kernel and privilege matrix

These entries describe executed cases. Kernel compatibility requires successful
probe loading, attachment and collection in the target environment.

## CPU capture

| Environment / condition | Observed result |
| --- | --- |
| Colima VZ, Ubuntu 24.04.4, Linux 6.8.0-117-generic aarch64 | Real perf-event attachment, known user-loop instruction and selected process capture pass |
| Same kernel, two target threads | Both namespace TIDs observed under the selected TGID |
| Same kernel, syscall-heavy target | Actual kernel stack frames observed when explicitly requested |
| Same kernel, two containers both PID 1 | Selected namespace included; other namespace excluded |
| Same kernel, sysfs BTF file hidden by read-only empty tmpfs | CPU capture still works; this probe has no kernel-structure CO-RE relocation |
| Same kernel, no BPF/PERFMON capabilities | Explicit rejection without diagnostic capture |
| Same kernel, root bootstrap lacks SETUID/SETGID | Explicit rejection before attachment |
| Same kernel, count map reduced to one entry | Visible aggregation drops and `incomplete=true`; no fabricated complete profile |
| Same kernel, target exits | Capture discarded using original pidfd lifetime |
| Same kernel, attached collector gets TERM/INT | Capture discarded and collector exits; target survives |
| Native macOS arm64 | Linux-required response; no simulated kernel collection |
| Flatcar 6.12.114 aarch64 on QEMU | Real CPU attachment and sample collection verified in the [Phase 9 run](development/phase-9-progress.md) |
| Flatcar 6.12.114 x86_64 on QEMU TCG | All six modes attached in the guest. CPU sampling recorded 194 samples across two threads. [AMD64 results](development/phase-9-amd64-result.json) |

The tested kernel has `perf_event_paranoid=4`, `unprivileged_bpf_disabled=2` and
`kptr_restrict=1`. Tests leave those settings unchanged. Load/attach needs effective
BPF and PERFMON. The Docker bootstrap additionally needs SETUID/SETGID to switch
all UID/GID slots to 65532 and clear supplementary groups. The single-threaded
collector then clears effective/permitted/inheritable capabilities and sets
no-new-privileges. Map retrieval continues through its owned descriptors.

No SYS_ADMIN, SYS_PTRACE, privileged-container switch or unconfined seccomp is used.
Default Docker seccomp works in this local daemon configuration. Proc/status/
namespace access must be available for the selected target during setup; arbitrary
different-UID or hidden-proc access is not silently granted. Namespace matching and
an open pidfd prevent publishing a capture for a reused numeric PID. Nonzero or
unavailable time namespace offsets currently fail explicitly.

The probe requires perf-event/BPF syscall and helper support, software CPU-clock
events, namespace PID helper, stack-trace/hash/array maps and pidfds. Static maps
encode a 127-frame stack value; stricter kernel stack-depth or memory policy may
reject creation. Resource configuration can reduce count rows (1..4096) and stack
entries (64..8192), never raise their upper limits. There is no automatic kernel
policy modification. An attachment or map error fails capture and releases owned
descriptors; nothing is pinned for later processes.

Requested sample frequency is not an exact observed rate. Unsupported/failed user
or kernel stack walks stay visible, and incomplete captures are marked. A pure
user-space loop can yield no kernel frames; the separate syscall-heavy case is
the positive kernel-stack evidence. Frame-pointer fixtures do not prove unwinding
for arbitrary native, JIT, managed or optimized binaries. Use `--pprof` to
export CPU or off-CPU addresses and counts. See
[capture and upload instructions](profiles-api.md#upload-an-ebpf-capture).

Add real execution records to this matrix before advertising another kernel,
architecture or deployment profile. [Phase 4 progress](development/phase-4-progress.md)
and the [full audit](development/completion-audit.md) retain the remaining work.

## Off-CPU capture

Run `artemis-profiler --pid PID --off-cpu` to aggregate interruptible and
uninterruptible wait intervals. The typed `sched_switch` hook requires kernel
BTF and the scheduler tracepoint signature. It runs across CPUs and records
the selected process's host and namespace thread IDs. By default it captures
user stacks. Add `--kernel-stacks` for kernel frames.

`--off-cpu-sample-ppm` selects eligible switch-outs before collecting stacks.
`--max-pending-threads`, `--max-rows` and `--stack-entries` bound the maps.
The output accounts for starts, completed intervals, intervals still pending
at stop and explicit losses. Sum times across threads when reporting blocked
CPU demand. These durations can exceed wall time. Runnable and preempted
intervals fall outside this mode.

Kernel 6.8.0-117-generic on Colima verified two target threads pinned to
different CPUs, decoy exclusion, a known userspace wait frame, kernel frames,
sampling, both map pressure paths and clean failure on cancellation and
target exit. The Flatcar 6.12.114 ARM64 QEMU guest observed 675 completed
intervals with both frame types and zero effective collector capabilities.
An unavailable BTF or attachment fails the individual diagnostic command.
The separate CPU capture mode keeps its own requirements. See the
[off-CPU evidence](../benchmarks/results/phase4-offcpu-linux-arm64-20261110/README.md).

## Process lifecycle capture

Run `artemis-profiler --pid PID --process-events` to stream fork, exec and exit
events for threads of the selected process into a bounded ring. Add
`--process-cgroup` to include events in the selected process's exact cgroup v2
membership and PID namespace. Child cgroups fall outside that scope. The
collector checks the selected process's start time and retains events already
observed if its pidfd signals exit.

The JSON output contains monotonic timestamps, host and namespace thread and
process IDs, a short command name, and raw kernel exit status on exit records.
Fork records identify the child host TID. The probe collects no arguments or
executable paths. `--ring-bytes` accepts powers of two from 16 KiB to 4 MiB and
`--max-events` caps retained records at 1–65,536. Kernel ring pressure, source
read failures and the userspace record limit have separate counters.

The Colima 6.8 ARM64 test verified PID isolation, eight cgroup-scoped children,
raw exit status and both loss paths. The Flatcar 6.12.114 ARM64 guest verified
PID-scoped fork, exec and exit with privileges dropped after attach. The
[process lifecycle measurements](../benchmarks/results/phase4-process-linux-arm64-20261110/README.md)
record the exact kernels, binaries and workload.

## Outbound TCP connection attempts

Run `artemis-profiler --pid PID --tcp-connect` to time outbound IPv4 and IPv6
TCP attempts from SYN_SENT to established or closed. Connections that fail
before SYN_SENT fall outside this capture. The kernel records the initiating
thread, its cgroup and the destination when the attempt starts. It correlates
completion by a socket cookie, so completion in a different kernel context
keeps the initiating thread's identity. Output contains address and port
metadata. Socket cookies and packet content stay out of the output.

`--tcp-cgroup` selects exact cgroup v2 membership within the target PID
namespace. `--tcp-sample-ppm` samples starts before reserving space.
`--max-pending-connections`, `--ring-bytes` and `--max-events` cap pending
state, ring bytes and retained events. The counters separate sampling,
connection attempts pending at stop, and losses in the kernel or collector.

Colima 6.8 ARM64 verified IPv4 and IPv6, a refused connection, initiating
thread and cgroup attribution, exclusion of a decoy, sampling and pending
map pressure. Flatcar 6.12.114 ARM64 verified an established and a refused
IPv4 connection. See the [TCP measurements and compatibility results](../benchmarks/results/phase4-tcp-linux-arm64-20261110/README.md).

## Socket I/O totals

Run `artemis-profiler --pid PID --network-io` for eight totals split by
IPv4 or IPv6 socket, TCP or UDP, and send or receive. Add `--network-cgroup`
for exact cgroup v2 membership in the target PID namespace. The probe attributes
calls to the executing task and keeps fixed-size per-CPU counters. It reads
no packet payload.

The byte count is the successful socket call's return value capped by the
requested size. Receives with `MSG_PEEK` or `MSG_ERRQUEUE` are excluded.
Zero-byte successes and negative returns have distinct call counters.
This covers the `inet{,6}_{sendmsg,recvmsg}` paths. Packet headers,
retransmissions and other kernel socket paths fall outside the totals.
Both IPv4 and IPv6 functions must be available as BTF attachment targets.

Colima 6.8 ARM64 verified all eight totals, failed nonblocking reads, UDP
truncation, zero-length datagrams, decoy exclusion and cgroup child attribution.
Flatcar 6.12.114 ARM64 verified TCP send and receive totals for a local HTTP
request. See the [socket I/O measurements](../benchmarks/results/phase4-network-io-linux-arm64-20261110/README.md).

## DNS over UDP

Run `artemis-profiler --pid PID --dns` to time standard DNS queries on UDP
port 53. Use `--dns-port` for a resolver on another port and `--dns-cgroup`
for exact cgroup v2 membership in the target PID namespace. The probe matches
IPv4 or IPv6 queries to responses using the socket cookie, both endpoints and
transaction ID. Each event contains the initiating process and thread, resolver
address and port, elapsed time, base RCODE and the truncation flag. The probe
reads the fixed DNS header and leaves names, answers and transaction IDs out of
the output.

The interval starts in the IP send path and ends when the response reaches UDP
receive-queue admission. The probe covers cleartext UDP with contiguous headers.
It skips IPv6 extension headers, visible IPv4 fragments and GSO/GRO aggregates.
TCP and encrypted DNS fall outside this mode. Reuse of an outstanding key
marks its response ambiguous. `--dns-max-age-ms` defaults to 5,000 and caps
reported response age. Pending entries remain until a response or capture stop.
`--max-pending-dns`, `--ring-bytes` and `--max-events` bound state and retained
output. Separate counters report ambiguity, late responses and pressure losses.

Colima 6.8 ARM64 verified the response flags, PID and cgroup scope, incorrect
peer and transaction IDs, duplicate and late responses, map pressure and both
ring and collector limits. Flatcar 6.12.114 ARM64 and AMD64 verified IPv4 and
IPv6 responses with distinct RCODEs. See the
[DNS measurements](../benchmarks/results/phase4-dns-linux-arm64-20261110/README.md).
