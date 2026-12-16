# Phase 1 — the node agent (2026-10-26)

## What runs

DaemonSet `artemis-sensor-next` in namespace `unified-agent` on lab-k3s,
pinned to `node-drsmoke01`, the one node today's agent runs on
(`deploy/shadow.yaml`). It reports as cluster `lab-k3s-next`, so nothing
is counted twice in the real workspace.

One process does everything, each part on its own cadence:

| Part | What | Cadence |
|---|---|---|
| Host | node_exporter's names, labels and units for the 31 collectors (the 29 with data on this node, plus xfs and nfs) (cpu, stat, meminfo, loadavg, filesystem, diskstats, netdev, netclass, netstat, sockstat, softnet, schedstat, pressure, processes, vmstat, filefd, entropy, conntrack, arp, udp_queues, uname, os, time, timex, dmi, hwmon, thermal_zone, powersupplyclass, selinux) | 30 s |
| Containers | cAdvisor's names from the cgroup filesystem (v1 and v2): CPU, CFS throttling, memory usage, working set and RSS, limits, quota, period; network per pod from its sandbox | 30 s |
| Pod tags | `artemis_pod_tags`, `artemis_pod_owner` (the old kube-state-metrics + relabel rules) | 30 s |
| Pod scrape | pods annotated `prometheus.io/scrape`, with `up` and `scrape_*` per target | 30 s |
| Logs | `/var/log/pods` of the allowed namespaces (`unified-proof`, `artemis-demo`; pods labelled `artemis.example.com/logs=sdk` skipped), CRI parsing, today's six redaction rules | 2 s |
| SDK intake | OTLP traces on the node IP, gRPC and HTTP (protobuf), pod metadata and Artemis tags added, spans untouched | as they come, sent every 2 s |
| Self | `artemis_sensor_*`: memory, CPU, series, payload, durations, export/log/intake counters | 30 s |

The shadow listens on 44317/44318 because today's agent holds 34317/34318.

## Resource use (measured)

| | Today's node agent | Rust agent (shadow) |
|---|---|---|
| Memory | ≈ 1.7 GiB (Alloy ×2, profiler, pod-tags, Tetragon, Pixie PEM) | 13 MiB idle, 22 MiB at its 10-minute peak |
| CPU | ≈ 78m | ≈ 4m |
| Binary / image | several images | one static binary, about 3 MB |

The comparison is not like for like yet: profiling, runtime security and
flows are still modules of the old agent (phases 3 and 4). For the part phase
1 replaces (agent-alloy, agent-telemetry and pod-tags, about 285 MiB and 24m
CPU), the Rust agent uses about a thirteenth of the memory and a sixth of the CPU, and sends more (logs, traces and scrapes are in the same process).

## Comparison with today's agent

`artemis-compare --producer node --match 'node="node-drsmoke01"' --coverage …`
checks the contract metrics and also every name the old agent sends on the
node (`node_*`, `container_*`, `artemis_pod_*`, scraped `unified_*`, `up`,
`scrape_*`).

- Every name is present, and every metric has exactly the old agent's label
  keys.
- Logs: the same lines arrive in Loki from both agents (2 and 2 in the
  checked window, from `demo-postgres`; the SDK-logging demo pods are
  skipped by both).
- Gauges agree within 5 % on their 10-minute average, counters on their
  10-minute rate. Small values have an absolute floor (2 MiB, 1 KiB/s, 5
  millicores) so quiet containers do not fail on sampling noise.
- The old agent has been wrong about one thing all along:
  `contract/known-differences.json` explains it, and the Rust agent reads
  the correct value.
  - Any tmpfs mounted after node_exporter started is invisible to it. That
    covers sandbox shm and kubelet secret and projected volumes.
  - For those it reports the parent filesystem (the 156 GB root disk, or
    `/run`) instead.
  - The Rust agent mounts the host with HostToContainer propagation and
    reports the real size (64 MiB to 512 MiB).

## What we learned about the hub

The hub's metrics bridge (an OpenTelemetry Collector with a Prometheus
exporter) drops a metric family that arrives with two types. Today's agent
delivers every series as a gauge, counters included. The Rust agent
therefore sends gauges too (`ARTEMIS_TYPED_COUNTERS=false`, the default).
Queries use `rate()` either way. Typed counters can be switched on once the
old agent is gone.

The edge accepts any certificate from the Artemis CA and does not tie
`cluster` to the certificate, which is what makes shadow mode possible.

## Not done in phase 1

- **Collectors checked on other node types.** Without a shadow there, the
  agent's `host` mode was run once on a Rocky 9, a Rocky 8 and an Ubuntu
  20.04 node, and compared with the node-exporter already running on each.
  - XFS, the NFS client, conntrack statistics, hwmon sensors and CPU guest
    time were added from that comparison.
  - So were three metrics of newer node_exporter versions:
    `node_network_receive_nohandler_total`,
    `node_os_support_end_timestamp_seconds` and
    `node_filesystem_mount_info`.
  - mdadm, cpufreq, rapl, edac, bonding, nvme and zfs have no data on any
    node of this cluster. They are added when a cluster that has them gets
    the agent; the coverage check there names them.
- **OTLP/JSON on the SDK intake.** Only protobuf is accepted, which is what
  the SDKs send by default; JSON gets 415. The old collector accepted both.
- **https scrape targets.** These fail as they do today, since there is no CA
  to verify pod certificates. They are reported as `up 0`.
- **Tetragon runtime events** (`source="tetragon"` log lines). They belong
  to the security module, phase 4.
