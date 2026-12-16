# Observability phase 12: the remaining Datadog gaps (2026-10-27)

Goal: Artemis plus Artemis Insight replaces Datadog entirely.

User decisions, 2026-10-27:

- Alerting (monitors, notifications, monitors as code) waits.
- Everything else is done.
- AKS goes last.

## Where things stand

| | Today |
|---|---|
| Agent coverage | lab-k3s: **1 of 15 nodes** (`agent.canaryNode: node-drsmoke01`). lab-vm: 1 VM. |
| Logs | Pod logs from `unified-proof` and `artemis-demo` only (`ARTEMIS_LOG_NAMESPACES`, an allowlist). |
| Retention | Prometheus 8 d / 8 GB, Loki and Tempo 7–8 d, Pyroscope 8 d. |
| Storage | Longhorn, 3 replicas on ddvsntr01, drsentry and drsmoke01. drsmoke01 is the limit (75 GiB free). |
| Hub | One pod, one node (ddvsntr01). If that node is lost, `scripts/artemis hub-failover` moves it by hand. Agents spool ≤ 1 h. |
| Error tracking | From TraceQL metrics, max 24 h. |
| Processes | No live process list. |
| Anomalies | None. |
| Cloud | No Azure integration. |

## Status (2026-10-27)

| Phase | State |
|---|---|
| 12.1 Agent on every node | Done: DaemonSet on all 15 nodes. |
| 12.2 Logs from every namespace | Done: all namespaces with exclude list and opt-out annotation; credentials masked; per-pod rate limit. Payloads are split at 1 MiB and spooled payloads older than 1 h are dropped (shadow.79), which ended Loki's 503s. |
| 12.3 Storage and retention | Done: raw Prometheus 30 d; `artemis-prometheus-lt` federates every 5 min and keeps 400 d (hub chart 1.2.0, `prometheus.longTerm`); Artemis Insight reads `/lt` past 29 d and offers 90 d, 180 d and 1 y. |
| 12.4 Hub failover | Done: affinity to ddvsntr01/drsentry; cordon test came back in about 85 s with history intact. |
| 12.5 Live processes | Done: `artemis_process_*` (top 30 by CPU and by memory per node, arguments masked); Infrastructure → Processes. |
| 12.6 Anomalies and forecasts | Done: Overlay in the metric explorer (anomaly band, forecast line); "Disk full in" on Hosts. |
| 12.7 Error tracking past 24 h | Done: the hub's Alloy writes `traces_errors_calls_total` (`hub.errorMetrics`); ranges past 24 h read it. |
| 12.8 Azure | Done: `artemis-azure` (hub chart `azure`, own pod) reads Azure Monitor every 5 min with the existing read-only service principal (38 subscriptions: VMs, AKS, PostgreSQL, Redis, App Gateway, load balancers, Key Vault; storage accounts left out); Artemis Insight Integrations › Azure, administrators only. Not on Hosts: Azure VMs belong to no workspace. |
| 12.9 AKS | Done: chart 0.10.5, Rust agent shadow.79, namespace `artemis` on AKS demo-prod (3 nodes; values `deploy/agent-demo-prod.json`, canary first). Agent memory limit 512 MiB there (≈150 MiB steady, 227 MiB at start). Workspace `demo-prod/demo-prod` appeared by itself; hub writes all 2xx. Cortex XDR runs on these nodes: no kills seen. Then (chart 0.10.6, agent shadow.83): Beyla (`artemis-beyla` DaemonSet, propagation off), canary on vmss00000n first, then on all 3 nodes (no XDR kills or restarts; ≈380 MiB each), gives Beyla spans for app-a-v3, app-b-v3, prod, rocketchat and stream-wrapper; the agent's HTTP capture matched nothing on kernel 6.6 until the recvmsg-flags and kretprobe-maxactive fixes (`docs/phase7.md` 7c). 2026-10-28: agent shadow.86 (dual-stack DNS answers matched to their queries) and hub chart 1.2.1 (service map names databases and outside hosts instead of "unknown"). |
| Cloud databases (2026-10-29) | Azure: `artemis-azure` also reads MySQL flexible servers (per resource: Azure Monitor has no cross-resource metrics for them), Azure SQL databases and Cosmos DB accounts (hub values `deploy/hub-values.json`, chart unchanged at 1.2.1); Artemis Insight shows them under Integrations › Azure and, for administrators, as "Cloud databases" on Integrations › Databases. Outside the cluster: the agent's PostgreSQL integration connects over TLS when the DSN says `sslmode=require` (or `verify-ca`/`verify-full`), Redis with `tls: true`; certificates and host names are verified against the public roots or the PEM in `caEnv` (Amazon RDS needs its CA bundle). Chart 0.10.7 maps `caEnv`, `tls` and Redis `passwordEnv`; image shadow.87 (sha256:2147b71c…). Not rolled out yet: it goes out with the first managed database to watch. AWS (CloudWatch) waits for read-only IAM credentials. |

## Phases

### 12.1 Agent on every node (lab-k3s)

- Drop `canaryNode`. The DaemonSet then runs on all 15 nodes, control planes included (no taints today).
- Footprint measured on drsmoke01: about 300 MiB and 20m CPU per node (Rust agent 107 MiB, profiler 191 MiB).
- Gate:
  - every node Ready;
  - hub ingest 2xx;
  - hub memory and series checked after 1 h;
  - no node over 85 % memory because of the agent.

### 12.2 Logs from every namespace

- Agent: `ARTEMIS_LOG_NAMESPACES=*` means all namespaces, with an exclude list (`ARTEMIS_LOG_EXCLUDE_NAMESPACES`) and the pod annotation `artemis.example.com/logs: "false"` to opt out, as in Datadog.
- Credential-shaped values are masked in the agent before sending, with the same pattern set as Secret Intake: tokens, passwords in URLs and keys, bearer headers.
- Per-pod rate limit, so one noisy pod cannot flood the hub. A dropped-lines counter shows when the limit is hit.
- Gate:
  - Loki ingest rate and disk measured for 1 h before the retention is decided;
  - the Logs page lists the new namespaces.

### 12.3 Storage and retention

Targets, close to Datadog's defaults:

| Store | Target |
|---|---|
| Metrics | 30 d raw, plus 13 months at 5 min resolution |
| Logs | 15 d |
| Traces | 15 d |
| Profiles | 15 d |

- The long-term metrics come from recording rules that the hub's Prometheus writes to a second, downsampled TSDB. They do not come from a new store, because H3 kept Prometheus.
- Volumes move to a Longhorn class with 2 replicas, on the nodes with the large disks (ddvsntr01 540 GiB, drsentry 687 GiB). Volume sizes are set from the 12.1 and 12.2 measurements.
- Artemis Insight offers the longer ranges. Range queries past 30 d read the downsampled store.

### 12.4 Hub failover without a person

- Today the StatefulSet is pinned to one node.
- It gets node affinity to a small set of hub nodes instead. Longhorn replicas follow the volume, so Kubernetes reschedules the pod by itself when the node fails.
- The edge already lists backup nodes for 8444 and 8445.
- Gate: cordon and drain the hub's node; the hub is back and ingesting with no manual step, and history is intact.

### 12.5 Live processes

- Agent: per node, the top processes by CPU and memory from `/proc` (command name and arguments with credentials masked, user, pod/container), every 30 s, as metrics with bounded cardinality (top 50 per node).
- Artemis Insight: a Processes tab under Infrastructure, with the host and pod side panels linking to it.

### 12.6 Anomalies and forecasts

- In the metric explorer and dashboards, an "anomaly" band (rolling mean ± k·σ over the same hour of the past days) and a "forecast" line (`predict_linear`).
- Both are computed in `internal/artemis/queries.go` from the existing data. They are on demand and need no new store.
- Disk-full forecasts are shown on the Hosts page.

### 12.7 Error tracking past 24 h

- Recording rules keep error counts per service, endpoint and exception type in Prometheus. Error Tracking then covers the same range as the other pages, and still opens the sample traces Tempo holds.

### 12.8 Azure

- Azure Monitor metrics for the resources the team runs (AKS, VMs, App Gateway, Key Vault, storage), read with an existing service principal where one fits.
- They are shown as an Azure integration and on the Hosts page. Read-only.

### 12.9 AKS (last)

- Install `artemis-sensor` on AKS demo-prod (namespace `artemis`; the paused `plc` install is removed).
- This follows `docs/INSTALL.md` as a new user would, and becomes the first production cluster.

## Out of scope (for now)

Monitors and alerting, notifications, monitors as code.

| Mobile intake (2026-10-30) | Built, not rolled out | `cluster/mobile.rs`, chart 0.10.8 (`integrations.mobile`), image `v0.1.0-shadow.88@sha256:bf93ba7be65578a67cbd81a819ff27d538b2fc41e8d74f92df5adc8119253da8`. Needs: app keys in `integrations.secret`, agent rollout, and an edge route for `artemis-mobile:12348`. |
