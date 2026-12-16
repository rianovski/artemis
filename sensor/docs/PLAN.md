# Artemis Sensor in Rust — plan

Status: **approved** (2026-10-26). Phase 8 (`docs/phase8.md`, approved 2026-11-02) removes Alloy: phases 0–1 done. Phases 0–6 are done (`docs/phase6.md`); phase 7 is done: Tetragon and the profiler (except interpreters, which Alloy keeps) are replaced, and Beyla stays a Go module (`docs/phase7.md`). Next: the hub, phase by phase with your go-ahead. Code: git repository `artemis-sensor`.

## Why

Today's agent (chart `unified-agent` 0.9.6) is a bundle of other projects,
plus the two exporters added in phase 11. Measured on lab-k3s,
2026-10-26:

| Where | Components | Memory now |
|---|---|---|
| Every node (DaemonSet) | Alloy, profiler, telemetry Alloy, pod-tags, Tetragon, Pixie PEM | ≈ 1.7 GiB (PEM alone 855 MiB) |
| Once per cluster | cluster-state (Alloy + kube-state-metrics), integrations (Alloy + exporters), Pixie control plane (7 containers), events and flows exporters | ≈ 0.9 GiB |

It installs in several steps, needs eight images, and every collector has
its own config language. The goal ([artemis-sensor-requirements]) is what
Datadog offers: **one small binary, one command to install, sane defaults,
nothing cut**, showing up in Artemis Insight by itself.

## Decision: Rust for the core

The core agent is written in Rust: one static binary (musl), no garbage
collector, steady memory, and eBPF from the same language (`aya`). Datadog
is going the same way: its Agent Data Plane and Vector are Rust.

What Rust changes compared with building on the Go OpenTelemetry Collector:

- **We write the collectors ourselves.** There is no Rust equivalent of
  kube-state-metrics, cAdvisor or node-exporter to import. These are
  mechanical: `/proc`, `/sys/fs/cgroup`, the kubelet and the Kubernetes API.
- **Go modules cannot be linked in.** Beyla (eBPF APM), the Pyroscope eBPF
  profiler and Tetragon stay what they are, as **modules** the agent
  starts and supervises. They are not rewritten in this plan.
- Building and testing need a Rust toolchain (cross-compiling to
  `x86_64-unknown-linux-musl`), and the image is `FROM scratch`, built on
  jump2 like the exporters.

Crates: `tokio`, `kube` (watch/reflector), `aya` (eBPF), `prost`/`tonic` and
`opentelemetry-proto` (OTLP), `rustls` (mTLS), `procfs`, `hyper`.

## Targets

| | Today | Target |
|---|---|---|
| Node agent memory | ≈ 1.7 GiB | < 80 MiB core; modules only when switched on |
| Cluster component memory | ≈ 0.9 GiB | < 100 MiB |
| Images | 8+ | 1, plus one per Go module until phase 7 |
| Binary | — | < 20 MB static |
| Install | several steps | `helm install artemis … --set cluster=… --set project=…` on Kubernetes; one binary + systemd on a VM |

## Resource budget (hard requirement)

The agent must not weigh on the project's cluster. It must be light and
still collect complete metrics.

**Nothing is cut to meet a number.** Every capability today's agent has
stays, and stays on by default: metrics, logs, SDK intake, flows, APM eBPF,
profiling, runtime security and Kubescape. The budget below is the target. A
release may not lose coverage. Where a capability cannot reach its budget
yet, it ships heavier and the gap is written down, rather than being dropped.
The release gates are two:

- no capability or metric is lost (the compare tool);
- the total is never above today's agent.

| | Budget (steady state) | Kubernetes settings |
|---|---|---|
| Node agent, core | ≤ 50 MiB RSS, ≤ 15m CPU on average | request 10m / 40Mi, limit 128Mi |
| Node agent with flows (eBPF) | ≤ 80 MiB, ≤ 25m | limit 160Mi |
| Node agent, full default (core, flows, APM, profiling, security) | target ≤ 400 MiB while Beyla, the profiler and Tetragon are still Go; ≤ 150 MiB once phase 7 replaces them | set per module |
| Cluster component | ≤ 100 MiB, ≤ 20m | request 10m / 64Mi, limit 192Mi |
| Kubernetes API | one cluster-wide watch per cluster; each node watches only its own pods | — |
| Network to the hub | compressed OTLP (zstd), batched | — |
| Disk | bounded queue, 256 MiB by default | — |

How the design keeps to it:

- **One process per node, a small fixed pool of threads.** No sidecars in
  the default install, and nothing heavy unless it is switched on.
- **No full-cluster watch on every node.** Only the cluster component
  watches cluster-wide, so API server load does not grow with the number of
  nodes.
- **Cheap reads.** `/proc`, `/sys` and cgroup files are read into reused
  buffers, with no allocation per sample. Things that change slowly (node
  info, PVCs, uname) are read every 60 s instead of every 15 s.
- **Bounded at the edge.**
  - Series have no per-source cap yet: nothing is dropped for cardinality,
    so there is no dropped-series figure. Adding a cap would cut coverage,
    which needs its own decision.
  - Logs have a rate limit per pod.
  - eBPF maps and ring buffers have fixed sizes.
- **The agent measures itself.** It reports its own CPU, memory and limit,
  build, start time, dropped batches and log lines, and log spool size
  (`artemis_sensor_*`). Artemis Insight can then show the
  agent's overhead per cluster, and each phase's check compares it with the
  budget above.

For comparison, today's agent uses about 1.7 GiB per node and 0.9 GiB per
cluster on lab-k3s.

## Complete metrics

"Light" must not mean "less". Besides everything Artemis Insight reads today
(next section), the agent adds what Datadog's agent has and ours lacks:

- **Process list.** The top processes per host by CPU and memory, at most 20
  per node. This was out of scope in phase 11 because it needed the agent.
- **Disk I/O.** Per device, and per container from cgroup `io.stat`.
- **Network.** Per interface, plus TCP retransmits per flow (phase 3).
- **Kubelet volume stats.** PVC usage.
- **Container throttling and OOM counts.** From cgroup `cpu.stat` and
  `memory.events`.

Each one can be switched off per cluster when a project wants less, but the
default is everything.

## The contract that must not change

The hub and Artemis Insight stay as they are. The new agent sends the same
data to the same endpoints (`/agent/otlp`, `/agent/logs/otlp`, mTLS with the
existing collector certificates), with the **same metric names and labels**
`internal/artemis` reads today, among them:

- `kube_*`: pods, containers, deployments, statefulsets, daemonsets, jobs,
  cronjobs, nodes, PVCs
- cAdvisor-style `container_*`: CPU, memory and network
- node-exporter-style `node_*`: CPU, memory, filesystem, network, load,
  uname and TCP retransmits
- `artemis_pod_tags` and `artemis_pod_owner`
- `unified_k8s_event_*`
- `unified_pixie_conn_*` and `unified_pixie_http_*`
- `pg_*`, `st_*`, `redis_*`, `kafka_*` and `rabbitmq_*`
- logs with `source`, `namespace`, `pod` and `service_name`

Phase 0 freezes this list as a test fixture. Every later phase has to pass
it.

## Phases

Each phase ships and is reported on its own. Rollout is on lab-k3s only
until phase 6.

### 0. Groundwork

- New repository `artemis-sensor` (Cargo workspace), CI build, musl
  cross-build, image on `registry.example.com/platform/artemis-sensor`.
- The metric contract above as a fixture, plus a **compare tool**. It queries
  the hub for the same series from the old agent and the new one, and
  reports missing names, labels and values outside tolerance.
- **Shadow mode.** The new agent reports as cluster `lab-k3s-next`, so
  it never doubles the real workspace's numbers. The compare tool matches the
  two clusters.
- Check BTF on every node's kernel. **Done 2026-10-26:** BTF is on all 15
  nodes (4.18, 5.4, 5.14, 5.15). The cgroup mode is mixed: v1 on 6 nodes, v2
  on 9.

### 1. Node agent core (DaemonSet)

- **Host metrics.** The `node_*` series from `/proc` and `/sys`.
- **Container metrics.** `container_*` from cgroup v1 and v2. Network per pod
  comes from the pod's network namespace.
- **Pod identity.** Pod metadata comes from the kubelet or a watch scoped to
  the node. `artemis_pod_tags` and `artemis_pod_owner` follow the same rules as
  today: the `artemis.example.com/*` labels, then `app.kubernetes.io/name`,
  then the owner workload.
- **Logs.** Tail `/var/log/pods` and parse the CRI format. The namespace
  allowlist and the opt-out label work like today's Alloy rules. Send as
  OTLP logs.
- **OTLP intake for SDKs** on the node IP (`:34317/:34318`), enriched with
  pod attributes and forwarded to the hub.
- **Prometheus scrape** of annotated pods on the node.
- **Export.** A disk-backed queue (bounded), retries, and reload of the
  certificate without a restart.
- **Check.** The compare tool is clean for every `node_*`, `container_*` and
  `artemis_pod_*` series. Logs and SDK traces show up in Artemis Insight under
  the shadow cluster.

### 2. Cluster component (one Deployment)

- **Kubernetes state.** The `kube_*` subset above, from watches. This
  replaces kube-state-metrics.
- **Kubernetes events.** Same series as `k8s-events-exporter`, which it
  replaces, with the same masking.
- **Integrations.** Scrape the database and queue exporters that are
  configured. Database observability (`st_*` from `pg_stat_statements`,
  query samples as `source="dbo"` logs) is read directly from PostgreSQL with
  a read-only user. This replaces Alloy's `database_observability`.
- **Check.** The compare tool is clean for `kube_*`, `pg_*` and `st_*`.
  Kubernetes, Database and Event Stream pages match the old agent on the
  shadow cluster.

### 3. Network flows with eBPF (`aya`), replacing Pixie

- **Kernel hooks.** TCP connect, accept and close, bytes from
  `tcp_sendmsg`/`tcp_cleanup_rbuf`, and **retransmits** from the
  `tcp_retransmit_skb` tracepoint. Retransmits are something Pixie cannot
  give us here.
- **Naming the ends.** The local pod comes from the cgroup id, the remote
  pod or service from the cluster component's IP map. Addresses outside the
  cluster are folded into external or unresolved, as today.
- **Request latency.** Kept at Pixie's level for HTTP; the other protocols
  come in later steps.
- **Kernels without BTF** get BTF files shipped with the agent (BTFHub), so
  they keep latency and retransmits. Only where that fails do flows fall back
  to `/proc/net/tcp` and conntrack, and the page says which nodes have less.
- **Pixie stays until the new flows match it.** It is removed only when the
  compare tool shows the new flows cover everything Pixie gave.
- **Check.** Network › Flows looks the same on the shadow cluster. Then
  Pixie is removed from lab-k3s: ≈ 1.4 GiB less memory per cluster,
  most of it per node.

### 4. Modules (on by default)

APM eBPF (Beyla), profiling (Pyroscope eBPF), runtime security (Tetragon)
and Kubescape keep doing what they do today, on by default. The agent starts
and supervises each one, with its own memory limit and configuration trimmed
to what Artemis Insight reads. Each can be switched off per cluster
(`modules.apm=false`, …).

### 5. VM install

The same binary as a systemd service for hosts outside Kubernetes. It covers
host metrics, Docker containers via cgroups, file logs and SDK intake.
Install is one script with the cluster/project name and a one-time
enrollment token. This replaces today's Docker Compose package.

### 6. Cutover

- On lab-k3s, switch the new agent from the shadow name to the real
  cluster name and remove the old components in the same release.
- **Rollback** is `helm rollback` to the old chart. The hub and the stored
  data are untouched.
- Other clusters follow one at a time. AKS demo-prod stays paused until
  you say otherwise.

### 7. Replace the Go modules where it pays

Each module is replaced only when the compare tool shows the replacement
covers all of it. The order is by memory saved:

1. **Tetragon** (≈ 300 MiB per node) becomes Rust eBPF for process exec, file
   and network events, with the same `tetragon_events_total` series and
   activity logs.
2. **The profiler** (≈ 270 MiB per node) becomes a Rust eBPF CPU profiler
   that sends to the same Pyroscope ingest.
3. **Beyla APM** is protocol parsing (HTTP, gRPC, SQL, Redis, Kafka) plus
   trace context propagation. It is the largest piece and goes last. It stays
   in Go if the Rust version cannot match it.

Where a replacement falls short, the Go module stays. Nothing is cut.

## The hub

The hub is the shared receiving side, in K3s namespace `artemis-hub` since
the 2026-10-27 rename (`docs/rename-plan.md`; namespace `plc` before). It used about
**4.1 GiB** (measured 2026-10-26):

- **Pixie Cloud, ≈ 2.0 GiB.** About 15 services, Elasticsearch (1.3 GiB),
  Postgres and NATS, plus a 16 GiB metadata volume.
- **Stores.** Prometheus (590 MiB), Tempo (460 MiB), Loki (190 MiB) and
  Pyroscope (180 MiB).
- **metrics-bridge (560 MiB).** An OpenTelemetry Collector that turns the
  agents' OTLP into Prometheus data.
- **Other.** Hub Alloy, the gateway and the query proxy.

The same rule as the agent applies: **nothing Artemis Insight shows is lost,
and the hub is never heavier than today.** The hub is shared, so every hub
phase needs your explicit go-ahead before it is rolled out. It changes only
after the agent phase it depends on.

### H1. Remove Pixie Cloud (after agent phase 3)

Once our flows cover what Pixie gave on every cluster that sends to the hub,
Pixie Cloud has nothing left to serve. It is removed from the hub, with its
volumes kept for a week before they are deleted. Saving: about 2 GiB of
memory and 16 GiB of disk. Artemis Insight does not change.
*Done 2026-10-27, by the user's choice to give up in-cluster TLS content
(`docs/hub-h1.md`): Pixie is gone from the agent, the hub and the edge.
The hub pod went from 3.9 GiB to 1 GiB, the node agent pod lost the PEM
(709 MiB), and its 29 GiB of volumes were deleted the same day.*

### H2. Trim what stays

- **metrics-bridge.** The Rust agent can send metrics in the form Prometheus
  stores directly (remote write, compressed). The bridge then shrinks to a
  pass-through, or goes once nothing else uses it.
  *Done 2026-10-27: the bridge is removed, and agents and hub Alloy write by
  remote write 2.0, and Loki, Tempo and Pyroscope keep the 7 days the
  pages offer (`docs/hub-h2.md`).*
- **Stores.** Retention, compaction and cache sizes are tuned to how far
  back the pages actually read. Nothing is shortened below what Artemis Insight
  offers today (the 7-day ranges).

### H3. A Rust store, tested with dual-write

This replaces Prometheus, Loki and Tempo only if a Rust store does
everything they do for us. The candidates are GreptimeDB and OpenObserve
(metrics, logs and traces in one) and Quickwit (logs and traces). Their
PromQL, OTLP and trace support has to be proven in this phase, not assumed.
*Done 2026-10-27, gate failed (`docs/hub-h3.md`): GreptimeDB v1.2.1
answered 301 of 411 page queries like Prometheus and was 2× slower;
OpenObserve v1.1.2 answered 133. Prometheus, Loki and Tempo stay.*

- **Dual-write.** The Rust agent sends to the old hub and to the candidate at
  the same time, from one cluster.
- **Store adapter in Artemis Insight.** `internal/artemis` gets one adapter per
  store. Metrics stay PromQL. Logs and traces get a second implementation if
  the candidate does not speak LogQL or Tempo's API. Profiles stay on
  Pyroscope unless the candidate covers them.
- **Gate.** Every Observability page returns the same answers from both
  stores, queries are not slower, and memory and disk are lower. If any of
  that fails, the current stores stay.

### H4. Cutover

The agents switch to the new store. The old stores stay read-only for their
retention period, so history is not lost. Rollback is pointing the agents
back.
*Not done: H3 found no store that passes.*

## Risks

- **Rewriting kube-state-metrics and cAdvisor semantics** (counter resets,
  cgroup v1 versus v2 paths, container restarts). The compare tool is the
  guard; no cutover happens without it clean.
- **EDR on some nodes** (Cortex XDR) has killed eBPF and memfd processes
  before. eBPF stays switchable; the core works without it.
- **Old kernels.** On kernels without BTF, the agent ships BTF files for
  those kernels (BTFHub) so eBPF still works. Only where that fails is the
  `/proc` fallback used, and that gap is reported, not hidden.
- **Upkeep.** The agent becomes ours to maintain. Upstream fixes in Alloy or
  kube-state-metrics no longer arrive for free.

## Questions for you

1. ~~Rust core, Go modules opt-in?~~ Answered: Rust core; Beyla, the
   profiler and Tetragon stay on by default as Go modules, and phase 7
   replaces them with Rust only where the replacement covers everything.
2. ~~Should Pixie be removed in phase 3, or kept as an opt-in module?~~
   Answered: our own eBPF flows replace Pixie in phase 3 with at least the
   same data (plus retransmits), so nothing is lost. Pixie Cloud leaves the
   hub after that.
3. Where should the repository live: a new `artemis-sensor` repo on git, or
   inside the existing agent source?
4. Is shadow mode as cluster `lab-k3s-next` acceptable? It shows up as
   a second workspace in Artemis Insight while the comparison runs.
