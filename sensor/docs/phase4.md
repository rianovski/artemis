# Phase 4: modules

The agent runs today's Go modules beside it until phase 7 replaces them.
Each one is its own container in the agent's pod, with its own memory
limit. The agent configures and watches them. Nothing they produce changes
name or label.

## What runs where today

On lab-k3s, today's agent pod carries six containers. Four of them
are already replaced by the Rust agent (phases 1–3):

- agent-alloy (host and container metrics, pod scrape);
- agent-telemetry (SDK intake, pod logs, the Tetragon log pipeline);
- pod-tags;
- the Pixie PEM (flows, phase 3).

That leaves Tetragon and the eBPF profiler (Alloy `pyroscope.ebpf`).

- **Beyla** (APM eBPF) is in the chart, on by default (`agent.ebpfApm`).
  It is **off on lab-k3s** because of EDR on its nodes. Spans there
  come from SDKs only.
- **Kubescape** is a cluster-wide Deployment in `artemis-kubescape`. Its
  metrics already come through the cluster component's scrape (phase 2).

| Module | Switch | Container | Agent's part |
|---|---|---|---|
| Runtime security | `modules.security` | Tetragon 1.7.1, today's flags | reads its metrics (`component="tetragon"`); reads its export file and sends today's `source="tetragon"` log lines |
| Profiling | `modules.profiling` | Alloy 1.20.1 `pyroscope.ebpf`, trimmed | writes its targets (this node's containers, named as logs and traces name them); reads its metrics (`component="pyroscope-profiler"`) |
| APM | `modules.apm` | Alloy `beyla.ebpf` | its spans go to the agent's OTLP intake, which already applies Beyla's naming rules; off where it is off today |
| Kubescape | `modules.kubescape` | cluster Deployment, unchanged | scraped by the cluster component |

`ARTEMIS_MODULES` (`security=127.0.0.1:19112,profiling=127.0.0.1:19347`)
tells the agent which modules run and where their metrics are. Each cycle
it scrapes them and reports `artemis_sensor_module_up{module}`. Kubelet
restarts a container that dies; the agent's gauge shows the gap.

## Trimmed

- **The profiler needs no Kubernetes access.** Today it runs its own pod
  watch (`discovery.kubernetes`) and relabelling. Now the agent, which
  already lists its node's pods, writes `profile-targets.json` (file
  discovery). The file holds one entry per container: its ID, plus
  service, namespace, pod, container, project, env and version. These are
  the same rules as logs and traces.
- **The Tetragon pipeline is the agent's.** The Alloy stage that parsed the
  export file with JMESPath is gone. The agent reads the file with the
  same positions, rotation handling and spool as pod logs, and keeps only
  the allowed namespaces.
- **Alloy's usage reporting is off** in the profiler.

One finding from the shadow run: Loki keeps only one of two equal lines
with the same timestamp. A process that exits many times a minute (a
liveness probe's shell) wrote identical lines. Stamping every line of one
read with the same time lost 41% of them. Lines are now stamped one
nanosecond apart (shadow.63).

## Shadow

`deploy/shadow-modules.yaml` runs the agent with Tetragon and the profiler
on drsmoke01, beside today's agent. It uses its own ports (29112, 26789,
28118, 29347) and its own BPF pin directory (`tetragon-next`). The other
three shadow nodes run the agent alone (`deploy/shadow.yaml`).
Tetragon needs `get`/`watch` on pods and read on nodes; the profiler needs
nothing.

`scripts/modules-parity.py` compares what artemis-compare does not read from
Prometheus:

- Tetragon lines in Loki, per namespace and event;
- CPU profile seconds in Pyroscope, per service;
- each container's memory and CPU from cAdvisor.

`tetragon_events_total` goes through artemis-compare
(`--producer module:security`).

## Result (shadow.63, drsmoke01, 10 minutes)

[phase4-modules-parity-20261026.json](phase4-modules-parity-20261026.json)

| Check | Today's agent | Rust agent + modules |
|---|---|---|
| Tetragon lines in Loki (artemis-demo) | 210 | 210 |
| `tetragon_events_total` (artemis-compare, module:security) | — | ok, 2/2 groups |
| Profile CPU seconds, 16 services | 225.3 | 225.6 (1.002) |
| Raw Tetragon export, 17:06–17:13 | 498 events | the same 498 |

One service, prometheus-node-exporter (0.4% of profile CPU), is missing
from the new profiler. Profiles need about five minutes after a restart
before they match: 0.71 over the first eight minutes, then 0.98–1.00.

**Weight on the node:**

| | Memory (peak) | CPU (cores) |
|---|---|---|
| Today's agent | 1,761 MiB | 0.069 |
| Today's agent without the Pixie PEM | 893 MiB | 0.044 |
| Rust agent + Tetragon + profiler | 413 MiB | 0.036 |

| Rust side, per container | Memory | CPU |
|---|---|---|
| agent | 46 MiB | 0.013 |
| Tetragon | 111 MiB | 0.012 |
| profiler | 256 MiB | 0.011 |

Today's Tetragon uses 326 MiB with the same flags; ours uses 111 MiB, after
11 days of uptime against ten minutes. Watch it over a day.

**Against the full-default budget** (≤ 400 MiB while the modules are Go):
413 MiB at peak, 13 MiB over. The gap is the Go profiler, which phase 7
replaces.

## Remaining

- Beyla stays off on lab-k3s, as today. Its container is defined in
  the phase 6 chart; the agent's intake already takes its spans.
- prometheus-node-exporter's missing profile.
