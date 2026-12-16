# Artemis Helm chart

Runs the four Artemis stores (metrics, logs, traces, profiles) as one
StatefulSet each, with one persistent volume per store. Tested end to end on
k3s by `tests/kubernetes/helm_lab.py`. That test covers install, upgrade,
rollback, snapshots, NetworkPolicy and uninstall; its last result is in
`tests/kubernetes/results/helm-lab.json`.

## Install

```bash
# Verifiers, never the tokens themselves, go into values.
TOKEN_SHA=$(printf %s "$TENANT_TOKEN" | sha256sum | cut -d' ' -f1)
ADMIN_SHA=$(printf %s "$ADMIN_TOKEN" | sha256sum | cut -d' ' -f1)
kubectl -n artemis create secret generic artemis-admin --from-literal=token="$ADMIN_TOKEN"
helm install artemis deploy/helm/artemis -n artemis \
  --set "credentials[0].tenant=artemis" \
  --set "credentials[0].tokenSha256=$TOKEN_SHA" \
  --set "credentials[0].access=read_write" \
  --set admin.tokenSha256=$ADMIN_SHA \
  --set admin.existingSecret=artemis-admin \
  --set snapshots.enabled=true
```

Images default to `registry.example.com/artemis/artemis-<store>:v<version>`, the
`FROM scratch` images that `scripts/build-images.sh` builds and pushes (the
same way as `artemis-rw-bridge`). Pin `stores.<name>.image.digest` in
production.

## Each store gets

| Object | Name | Notes |
|---|---|---|
| Secret | `<release>-<store>-config` | the generated TOML; it passes `artemis-<store> --check-config` |
| StatefulSet | `<release>-<store>` | one replica, restricted securityContext, read-only root, probes on `/healthz` and `/readyz` on the admin port |
| Service | `<release>-<store>` | data port (and gRPC for logs and traces) |
| Service | `<release>-<store>-admin` | `/metrics`, `/settings`, `/snapshots` |
| NetworkPolicy | `<release>-<store>` | data from `networkPolicy.dataFrom`, admin from `networkPolicy.adminFrom` and the snapshot job, DNS egress |

A change to the config makes the pod restart, through a checksum annotation.

PVCs are kept on uninstall, because Helm never deletes a StatefulSet's volume
claims. Delete them by hand to drop the data.

## Snapshots

With `snapshots.enabled`, a CronJob (`snapshots.schedule`, default every six
hours at :17) does the following for each store:

1. waits for the store to answer;
2. calls `POST /snapshots` on its admin port;
3. deletes all but the newest `snapshots.keep`.

Snapshots stay on the store's own volume under `snapshots/`. To take one off
the node, copy it out with `kubectl cp`, then check it with
`scripts/artemis_backup.py snapshot-verify`. Restore with `snapshot-restore`
into an empty volume. See `OPERATIONS.md` › Online snapshots.

`deploy/rules/artemis-hub-health.yml` raises two alerts:

- `ArtemisSnapshotFailed` when a snapshot fails;
- `ArtemisSnapshotMissing` when none has succeeded in 7 h.

## NetworkPolicy

The chart's policy is on by default and denies everything not listed.
`dataFrom` and `adminFrom` take ordinary NetworkPolicy peers. Traces may
reach the metrics data port, for span metrics.

Some policy controllers admit a newly started pod a few seconds late. k3s's
kube-router is one of them. For that reason the snapshot job waits for each
store before calling it.

## Values

See `values.yaml`.

- `stores.<name>.extraConfig` is TOML appended to the generated config.
  Metrics defaults to the VictoriaMetrics dialect and the TSDB engine.
- `retentionSecs` defaults to the hub's current retention:
  - VictoriaMetrics: 30 d
  - Loki: 15 d
  - Tempo: 7 d
  - Pyroscope: 15 d
