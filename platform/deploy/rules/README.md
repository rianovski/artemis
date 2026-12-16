# Alert rules for Artemis' own health

`artemis-hub-health.yml` is the counterpart of the Artemis hub's
`artemis-hub-health` and `unified-backends` groups for the four Artemis
stores. vmalert evaluates it against artemis-metrics like any other rule
file and stores the result as `ALERTS`/`ALERTS_FOR_STATE`; the header of
the file lists each hub alert with no counterpart and why.

The rules read each store's admin `/metrics`, scraped by a job named
`artemis-<store>` with a `store` label (the rules match exactly these four
job names; other jobs exporting the same families are ignored):

```yaml
scrape_configs:
- job_name: artemis-metrics
  static_configs: [{targets: ["artemis-metrics:9010"], labels: {store: metrics}}]
- job_name: artemis-logs
  static_configs: [{targets: ["artemis-logs:9014"], labels: {store: logs}}]
- job_name: artemis-traces
  static_configs: [{targets: ["artemis-traces:9012"], labels: {store: traces}}]
- job_name: artemis-profiles
  static_configs: [{targets: ["artemis-profiles:9016"], labels: {store: profiles}}]
```

Two thresholds depend on the deployment and are marked `LIMIT` in the file:
the memory limit in `ArtemisStoreMemory` and the CPU limit in
`ArtemisStoreCPUSaturated`. They apply to targets without a `pod` label
only; see "Stores in Kubernetes" below.

What every store exports for these rules (`artemis_<store>_` prefix):

| Family | Type | Meaning |
|---|---|---|
| `request_duration_seconds{kind="write"\|"query"}` | histogram | HTTP data requests (gRPC ingest is counted by the accepted/rejected counters) |
| `request_server_errors_total{kind}` | counter | answers with a 5xx status |
| `healthy` | gauge | 0 after a storage failure: the store refuses writes until restarted |
| `maintenance_failures_total`, `maintenance_last_success_timestamp_seconds` | counter, gauge | retention, disk guard and merges |
| `disk_used_percent`, `disk_guard_raises_total`, `disk_guard_stuck` | gauge, counter, gauge | the disk guard; stuck = floor at an hour before now and the disk still above the low mark |
| `retention_seconds`, `disk_guard_high_percent`, `disk_guard_low_percent` | gauge | the settings in force |
| `snapshot_failures_total`, `snapshot_last_success_timestamp_seconds` | counter, gauge | online snapshots (`POST /snapshots`, see OPERATIONS.md) |

plus `process_cpu_seconds_total`, `process_start_time_seconds` and, on
Linux, `process_resident_memory_bytes` and `process_open_fds`.

## Stores run as a cluster

A store split into ingesters, distributors and queriers is scraped by the
same `artemis-<store>` job, one target per pod, with two more labels:
`role` (`ingester`, `distributor` or `querier`) and `pod`. In Kubernetes,
discover the pods and take both labels from them:

```yaml
- job_name: artemis-logs
  kubernetes_sd_configs: [{role: pod, namespaces: {names: [artemis]}}]
  relabel_configs:
  - {source_labels: [__meta_kubernetes_pod_label_app], regex: artemis-logs-cluster, action: keep}
  - {source_labels: [__meta_kubernetes_pod_container_port_name], regex: admin, action: keep}
  - {target_label: store, replacement: logs}
  - {source_labels: [__meta_kubernetes_pod_label_component], target_label: role}
  - {source_labels: [__meta_kubernetes_pod_name], target_label: pod}
```

Every role exports the families above, so the volume, disk guard,
read-only, maintenance and snapshot rules group by `(store, role, pod)` and
name the pod; a single store, with neither label, keeps the labels and
summaries it had. `ArtemisStoreDown` still means that nothing of the store
answers. Snapshots are expected from ingesters only.

The group `artemis-cluster-health` covers what only a cluster has:

| Alert | When |
|---|---|
| `ArtemisIngestersMissing` | fewer ingesters answer than the distributors write to (or, with no distributor scraped, than answered in the last hour) |
| `ArtemisDistributorsDown`, `ArtemisQueriersDown` | none of a store's distributors (writes) or queriers (reads) answers |
| `ArtemisClusterPodDown` | one distributor or querier does not answer |
| `ArtemisDistributorDropping` | a distributor dropped writes for an ingester (its spool is full or failing): data lost |
| `ArtemisDistributorRefused` | an ingester refuses a distributor's writes as invalid |
| `ArtemisDistributorBacklog` | more than 256 MiB (`LIMIT`) has waited for one ingester for 30 minutes |

Distributors export per ingester (label `ingester`, its URL):
`spool_bytes` (gauge), `delivered_records_total`, `refused_records_total`,
`retries_total` and `dropped_total` (counters). The metric store names them
`artemis_distributor_*` and its drop counter `dropped_series_total`; the
others name them `artemis_<store>_distributor_*`.

## Stores in Kubernetes

A target with a `pod` label (every cluster pod, and a single store scraped
in Kubernetes with `pod` alone) is checked against its own container's
memory limit instead of `LIMIT`: `ArtemisPodMemory` divides its
`process_resident_memory_bytes` by `container_spec_memory_limit_bytes` from
the kubelet's cAdvisor (labels `namespace="artemis"` and `pod`) and fires
above 85%. cAdvisor must be scraped for that namespace; pods without a limit
are skipped. `ArtemisStoreMemory` and `ArtemisStoreCPUSaturated` skip these
targets, and their CPU is not covered.

## On the Artemis hub

`deploy/artemis-hub/scraper.yaml` scrapes every cluster pod and the three
history stores once and sends the samples two ways: through the OTel
conversion the Hub page reads (`job="unified-agent"`,
`artemis_store="<store>-<role>"`), and through `prometheus.relabel
"artemis_health"`, which keeps only the families these rules read and sets
`job="artemis-<store>"`, `store`, `role` and `pod` (`artemis-<store>-0` for a
history store). cAdvisor memory comes from its `artemis-hub-pods` job.

`artemis-ruler` reads this file from the ConfigMap `artemis-health-rules`,
made by `deploy/artemis-hub/health-rules-config.sh`; rerun the script after
changing the rules (the ruler reloads within 30 s). The ruler ignores
annotations, so the summaries show only where a notifier renders them.

`artemis-hub-health.test.yml` tests every rule with `vmalert-tool unittest`
(a firing case each, and a healthy hub that fires nothing):

```bash
docker run --rm -v "$PWD/deploy/rules:/t" -w /t victoriametrics/vmalert-tool:v1.154.1 unittest --files=/t/artemis-hub-health.test.yml
```
