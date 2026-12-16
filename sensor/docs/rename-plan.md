# Rename: one name per role (done 2026-10-27)

Today the names come from three eras (`plc` from Pixie, `unified-` from the
POC, `artemis-` now). The hub is called `unified-cluster-agent`, which reads
as an agent. After this change, `artemis-hub` is always the hub and
`artemis-sensor` is always an agent.

## Target names (lab-k3s)

| | today | after |
|---|---|---|
| Hub namespace | `plc` | `artemis-hub` |
| Hub helm release | `unified-hub` | `artemis-hub` |
| Hub StatefulSet / pod | `unified-cluster-agent` / `-0` | `artemis-hub` / `artemis-hub-0` |
| Hub store Services | `unified-prometheus`, `unified-loki`, `unified-tempo`, `unified-pyroscope` | `artemis-prometheus`, `artemis-loki`, `artemis-tempo`, `artemis-pyroscope` |
| Hub gateway Services | `artemis-hub-gateway` (LB), `unified-hub-gateway` | `artemis-hub-gateway` (LB) only |
| Query proxy | `plc/artemis-query-proxy` | `artemis-hub/artemis-query-proxy` |
| Agent namespace | `unified-agent` | `artemis` (the install default in the POC's INSTALL.md, so AKS gets the same) |
| Agent helm release | `unified-agent` | `artemis-sensor` |
| Agent DaemonSet / pods | `unified-agent` / `unified-agent-xxxxx` | `artemis-sensor` / `artemis-sensor-xxxxx` |
| Agent cluster Deployment | `artemis-sensor-cluster` | unchanged |
| VM | systemd `artemis-sensor` | unchanged |

Unchanged:

- Metric names (`unified_pixie_*` and the rest). Artemis Insight queries
  them and the stored history uses them.
- Secret names inside the namespaces, such as `unified-hub-tls` and
  `unified-collector-tls`. They are not visible, and keeping them means
  fewer edits.
- Kubescape's own Service names (`kubescape`, `kubevuln`, `storage`, …),
  for the paused AKS target.

## No data lost

The Longhorn storage class reclaims with `Retain`. Each hub PVC is
re-pointed instead of copied:

1. Delete the old PVC; its PV stays.
2. Clear the PV's `claimRef`.
3. Create a new PVC of the same name in `artemis-hub` with `volumeName` set.

This covers Prometheus, Loki, Tempo, Pyroscope and the Alloy WAL, so history
continues.

## Everything that points at the old names

| Where | What changes |
|---|---|
| Hub chart (`generated/*`, `workload.yaml`, the "requires namespace plc" check) | Namespace, StatefulSet and Service names. Hub chart 1.0.0 (`deploy/hub-chart-1.0.0/changes.diff`), rendered and diffed against rev 66 |
| Hub TLS (`unified-hub-tls`) | SANs list `*.plc.svc`. Re-issued from the existing CA (`work/runtime-tls`) with `*.artemis-hub.svc` added and the Pixie names dropped. The edge verifies `platform.example.com`, which does not change |
| `artemis-query-proxy` (applied by hand, outside the chart) | Moves to `artemis-hub`; its config points at `artemis-*.artemis-hub.svc` |
| Grafana (`grafana/grafana`, datasources and tenant files) | URLs `unified-*.plc.svc` → `artemis-*.artemis-hub.svc` |
| `longhorn-system/artemis-hub-longhorn-metrics` NetworkPolicy | Allows `artemis-hub` instead of `plc` |
| Agent chart | DaemonSet name `artemis-sensor`; chart 0.10.4 (`deploy/chart-0.10.4/changes.diff`), installed as release `artemis-sensor` in `artemis` |
| `artemis-demo` (RUM URL `artemis-rum.unified-agent.svc`, NetworkPolicies `demo-brokers`, `demo-datastores`) | `artemis` |
| Kubescape `includeNamespaces` (`artemis-kubescape/operator`) | `unified-agent` → `artemis` |
| Edge nginx | Nothing: it targets node IPs and LB ports 8444/8445, which stay the same |
| Artemis Insight | A code comment and CLAUDE.md/AGENTS.md (`plc/artemis-query-proxy`, "hub in K3s namespace plc"); no runtime change, since core-api only uses the edge URL |
| Docs | artemis-sensor `docs/`, POC `INSTALL.md`/`RUNBOOK.md` |

## Order, and the outage

1. **Agent first; about a 1-minute gap.** Uninstall `unified-agent`, then
   install `artemis-sensor` in `artemis` straight after. Not side by side: two
   agents on one node would double every series and would contend for the
   same eBPF hooks and host ports. Then switch the demo RUM URL, the
   NetworkPolicies and Kubescape's namespace list.
2. **Hub; 2–5 minutes without ingest.** Agents spool and resend, as at
   every hub restart today.
   1. Re-issue the TLS cert.
   2. Scale the old StatefulSet to 0 and re-point the PVCs.
   3. Delete the old LB Services (ServiceLB host ports 8444/8445 cannot be
      held twice).
   4. Install `artemis-hub` and move the query proxy.
   5. Update Grafana and the Longhorn NetworkPolicy.
3. **Check.**
   - `TestLiveQueries` on every page, logs, traces and profiles included,
     and history from before the move still answers.
   - Remote write 2xx from k3s and the VM.
   - Grafana datasources answer.
   - Artemis Insight through the edge.
4. **Clean up.** Delete namespaces `plc` and `unified-agent` (after a final
   look that nothing is left in them), and the old helm releases' records.

Rollback, until step 4 (no longer possible: step 4 is done):

- Scale the old StatefulSet back up on the same PVs (re-point back).
- Re-apply the old LB Services.
- `helm rollback` the agent.

## What happened (2026-10-27)

- **Agent.** Release `artemis-sensor` rev 1 in `artemis`. The first install
  failed: the Kubescape Deployments' selectors carry the release name and are
  immutable, so those five were deleted and the install repeated. The demo
  NetworkPolicies and RUM URL were patched live to `artemis`.
- **Hub.** Release `artemis-hub` rev 1 in `artemis-hub`, chart 1.0.0.
  - Ingest stopped 04:37:49 UTC and the new pod was 6/6 at 04:39:30, so the
    gap was under 2 minutes. Agents resent what they spooled.
  - All seven PVCs were re-pointed to their old PVs, and history from before
    the move answers.
  - `unified-hub-tls` was re-signed from the same CA with the same key. The
    SANs now include `artemis-hub` and drop every Pixie name. The `plc` names
    stayed until clean-up.
  - Helm 4 installs with server-side apply. Labelling the adopted objects by
    hand made their field manager `kubectl-label`, so the install needed
    `--force-conflicts`.
  - The Kubescape Secrets (`cloud-secret`, `storage-tls`,
    `unified-target-identity`, `unified-runtime`, `unified-bootstrap-state`,
    `kubescape-admission-webhook-tls`) were copied to `artemis-hub` for the
    paused target.
- **Query proxy.** Moved to `artemis-hub`. From the edge, with the edge
  certificate, `/query/health` and a Prometheus query answer on all three
  ServiceLB nodes.
- **Grafana.** Release `grafana` rev 50. Only the four datasource URLs
  changed. The chart was rebuilt from the rev 49 release record, so the chart
  version and admin password stayed the same. All four datasources report
  healthy.
- **Checks.**
  - `TestLiveQueries` passes for lab-k3s on every page, logs, traces
    and profiles included.
  - For lab-vm every page passes until the test's fixed
    `container_memory_working_set_bytes` query, which a VM has no data for
    (a limit of the test, not of the move).
  - Remote write is 2xx from both clusters.
- **Clean-up.**
  - Namespaces `plc` and `unified-agent` were deleted, with their helm
    records.
  - ClusterRole/Binding `artemis-sensor-cluster-unified-agent` was deleted.
  - The orphan `unified-longhorn-smoke` PV and its Longhorn volume (1 GiB)
    were deleted.
