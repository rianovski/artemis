# Phase 9 Linux and Flatcar validation

## Refreshed release validation, November 15–16

The `release-20261115` bundles rebuild all seven Linux binaries and six BPF
objects for ARM64 and AMD64, including typed OTLP histograms and the current
query engine. Each archive passed all 48 manifest hashes and ELF target checks.
Both ran in separate disposable Flatcar 4757.2.3 QEMU guests with Linux 6.12.114.
ARM64 used HVF; AMD64 used TCG on the ARM64 host.

On each architecture, two records per backend survived candidate upgrade and
rollback. Live activation was rejected, and enabled unit links kept their stable
path. A separate histogram drill accepted a batch while the gateway was stopped,
killed the agent, and verified spool replay through a freshly configured TLS
gateway. Bucket counts, count/sum/min/max and the median survived a backend
restart and guest reboot. The previous release read the new stored scalar
components; the candidate was then reactivated and its quantile checked again.
All six services retained DynamicUser, one CPU, 512 MiB and 64-task limits.

The new AMD64 profiler also executed all six modes: CPU recorded 195 samples,
off-CPU completed 659 intervals, lifecycle captured fork/exec/exit, TCP recorded
established and refused connections, socket I/O recorded send/receive bytes,
and DNS captured IPv4/IPv6 responses. Every collector reported zero effective
capabilities after attachment. These are functionality observations under
emulation, not throughput or overhead benchmarks. The guest was shut down after
validation; its overlay and the earlier ARM64 overlay remain available.

The [release result](release-20261115-result.json) records archive/binary hashes,
lifecycle results and probe captures. Commands and raw output are under
`artifacts/release-20261115`; the reusable host-side lifecycle probes are
`tests/flatcar/validate_upgrade.py` and
`tests/flatcar/validate_release_metrics.py`. Historical kernel, Docker-profile
and collection evidence below retains its original scope.

## Earlier validation

| Gate | Executed evidence |
| --- | --- |
| Linux release bundles | Seven ELF binaries plus the CPU BPF object were exported for Linux arm64 and amd64 with Rust 1.99.1 and the workspace lockfile. The native Flatcar guest ran arm64. Colima's Linux amd64 emulation ran all seven version commands, agent and gateway process smoke, and a verified snapshot/WAL restore for each backend. |
| Native Flatcar | Flatcar 4757.2.3 booted an ARM64 QEMU guest with Linux 6.12.114 and systemd 260.4. Six instances reached readiness. Each used a dynamic UID, a one-CPU quota, 512 MiB memory cap and 64 tasks. All six started again after reboot from the enabled systemd units. |
| Package and lifecycle | The installer rejected an invalid archive digest and an amd64 bundle on ARM64. It rejected activation with live instances. Two separately built sets of 0.1.0 binaries ran through upgrade and rollback. Two records remained readable from each of the four backends at both steps. The boot links stayed on the stable systemd unit path. |
| Native TLS | Systemd loaded the gateway certificate/key and agent CA. An unauthenticated TLS request was denied and an untrusted certificate was rejected. A metric accepted by the agent was exported through the TLS gateway and read back from the metrics backend. |
| Docker profile | The guest's Docker Engine 28.2.2 ran all six verified Phase 8 arm64 images under systemd. Inspected limits were one CPU, 512 MiB and 64 PIDs per container, with UID/GID 65532, read-only root and all capabilities dropped. The metrics instance restarted and became ready. All six containers were removed on stop. |
| CPU profiler | The native Flatcar guest loaded and attached the CPU probe to a running process. It matched 199 samples and dropped the collector to UID 65532 with zero effective capabilities. The run recorded 171 kernel-stack failures and zero user-stack failures. |

The later AMD64 Flatcar 4757.2.3 QEMU TCG run booted an x86-64 kernel and installed
the bundle with all six BPF objects. The six native services reached readiness
and started again after a guest reboot with the configured resource limits.
A metric forwarded through the TLS gateway remained queryable after a backend
restart and guest reboot. All six probe modes attached and collected in the
guest kernel. See the [AMD64 result](phase-9-amd64-result.json).

The owner removed Hyper-V from the release criteria on 2026-11-11. The
[initial result](phase-9-result.json) records the local artifacts and validation
scope of the first Flatcar run.
The later agent bundles passed another four-backend
upgrade/rollback and a CRI collection drill under native systemd. The journald
drop-in also passed a live reader restart with exact data recovery. See the
[agent collection record](agent-collection-evidence/result.json) and
[validation instructions](phase-1-validation.md).

The optional [profile socket units](../../deploy/flatcar/README.md#periodic-ebpf-profiles)
passed native ARM64 Flatcar testing with a capability-limited root target and a
dedicated nonroot service account. After a target restart, the collector
recorded the new PID. After a guest reboot, the enabled units resumed capture
and both prior profiles remained queryable. The installer refused a release
switch while the profile socket was active. The
[pipeline result](agent-profile-pipeline-result.json) records the two release
archive checksums and distinguishes the AMD64 executable smoke from native
ARM64 systemd testing.

The optional [agent log spool](agent-log-spool-result.json) passed an ARM64
Flatcar upgrade that resumed a saved journald cursor from an earlier boot.
A second drill with a fresh spool verified SIGKILL, guest reboot, replay
through the TLS gateway, exact unit filtering and an agent restart after
acknowledgement. Both Linux packages passed checksum and executable checks.

The [eBPF event sockets](../../deploy/flatcar/README.md#ebpf-event-sockets)
passed a native ARM64 Flatcar drill on Linux 6.12.114 and systemd 260.4.
The collector ran as the fixture service user with BPF and PERFMON for
attachment. The agent retained an empty capability bounding set and
connected to group-owned mode 0660 sockets. An active socket prevented
release switching. After reboot, all four enabled sockets returned to
listening, fresh records from every probe reached the log backend over
the TLS gateway, and 17 DNS records from before reboot remained readable.
The guest archive used new agent, profiler, gateway and logs binaries and
reused the prior metrics, traces and profiles binaries. Evidence is under
`artifacts/agent-ebpf`.
