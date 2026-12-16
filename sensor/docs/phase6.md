# Phase 6: cutover (2026-10-27)

The Rust agent now runs under the real names on both targets. Pixie, Tetragon,
the profiler and Kubescape are unchanged (phase 7 replaces Tetragon and the
profiler; Pixie stays for TLS).

## lab-k3s

Helm release `unified-agent`, chart `artemis-sensor` **0.10.0** (rev 28; rev 25
is the last 0.9.6). New value `agent.rust.enabled=true`:

| Before (0.9.6) | After (0.10.0) |
|---|---|
| DaemonSet containers `agent-alloy`, `agent-telemetry`, `pod-tags` | one container `artemis-sensor` (flows off, Pixie keeps them) |
| Deployment `artemis-cluster-state` (kube-state-metrics + Alloy) | Deployment `artemis-sensor-cluster` |
| Deployment `artemis-integrations` (Alloy + kafka_exporter) | the same Deployment (kafka_exporter stays a sidecar) |
| `k8s-events-exporter` (kubectl) | the same Deployment; old manifest in `deploy/rollback/` |
| Service `artemis-rum` → Alloy | Service `artemis-rum` → `artemis-sensor-cluster`, same port |

The chart changes are copied in `deploy/chart-0.10.0/` (templates and the
values diff against 0.9.6). The package itself is
`work/artemis-charts-0.10.0/artemis-sensor`, built from the 0.9.6 package that
was deployed, so the Kubescape subchart is kept. The cluster component's
`integrations.json` is built from the same `agent.integrations` values the
Alloy template used, plus the Pixie query-export scrape `artemis-cluster-state`
did.

**Rollback:** `helm rollback unified-agent 25`, then
`kubectl apply -f deploy/rollback/k8s-events-exporter.deployment.json`.

Two things on the way:

- The old pod's Pixie PEM did not stop within 10 minutes (kubelet
  `KillContainer` deadline). It was force-deleted; the new PEM started
  normally.
- The demo NetworkPolicies (`artemis-demo/demo-brokers`, `demo-datastores`)
  admit the integrations pod by label, so `artemis-sensor-cluster` was added
  beside `artemis-integrations` (kept for rollback). Until then DBM, Redis and
  kafka_exporter got "connection refused".

## jump2 (lab-vm)

`unified-agent-vm` (Compose: Alloy + Tetragon) is stopped and disabled. The
package is installed with `--cluster lab-vm --modules security,profiling`:
`artemis-sensor.service` on 127.0.0.1:4317/4318 and `artemis-modules.service`
(Tetragon and the trimmed profiler Alloy). The host used
`config.no-ebpf-apm.alloy`, so there was no Beyla to keep.

**Rollback:** `install.sh --uninstall`, then
`systemctl enable --now unified-agent-vm`.

## Verification

Snapshots of everything each cluster sent in 10 minutes before and after
(Prometheus and Loki series APIs):

- **lab-vm:** no metric name, label key or log class lost; 36 new names
  (agent self-metrics, Docker container metrics, a few node collectors).
- **lab-k3s:** every log class and log label key kept. 141 metric
  names gone, all self-metrics of the replaced processes (`alloy_*`,
  `otelcol_*`, `loki_*`, Alloy's Go runtime, the in-process profiler's
  `agent_*`/`bpf_*` that Alloy re-exported) plus the embedded exporters'
  `node_exporter_build_info`, `node_textfile_scrape_error` and
  `postgres_exporter_build_info`; no dashboard or rule reads any of them.
  Label keys lost are the OTel receiver's scrape attributes (`http_scheme`,
  `server_port`, …) and Alloy's build labels on `redis_exporter_build_info`.
  `database_observability_connection_info` lacked the `unknown` provider
  labels and printed `engine_version` 16.10.0 for today's 16.1; fixed in
  shadow.66 and checked live.
- Series counts that fell are activity-dependent (`tetragon_events_total`
  label combinations, Pixie connections) or the replaced processes' own.

Memory on the node: `artemis-sensor` 30 MiB where `agent-alloy`,
`agent-telemetry` and `pod-tags` were limited to 1.4 GiB (requests 408 MiB).
On the VM the agent is 33 MiB, Tetragon 145 MiB and the profiler 418 MiB,
against 641 MiB for today's Compose package.

The shadow workloads (`deploy/shadow*.yaml`, cluster `lab-k3s-next`)
are removed; the manifests stay for the next cluster.
