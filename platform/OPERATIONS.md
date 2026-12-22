# Operations

## Current service

The default agent configuration exposes health endpoints. Enable the metrics
pipeline to collect, accept and forward metrics. The agent supports a memory
queue and an optional durable spool. The metrics backend has its own WAL,
compressed checkpoints, retention and bounded queries.

| Check | Meaning | Failure action |
| --- | --- | --- |
| /healthz returns 200 | HTTP process responds | Inspect process/container logs and resource state |
| /readyz returns 200 | Initialized; enabled pipeline has capacity and no last-export failure | Check downstream, queue budgets, worker, and drain state |
| --healthcheck exits 0 | Readiness reachable at configured address | Verify config consistency and listener accessibility |
| Process exits nonzero | Startup, signal setup, I/O, probe, or shutdown deadline failed | Read stderr/logs; correct cause before restarting |

Logs are structured JSON on stdout after logging initialization. Pre-logging
startup errors use concise stderr text. No request-body or config dump is emitted.
Compose limits JSON log disk usage to three 10 MiB files; monitor Docker's own disk
usage separately. `/metrics` is available when `[metrics]` is enabled.

When agent file collection is enabled, `/logs/metrics` reports unreadable sources,
filtered and invalid records, successful exports and dropped exports. Give the
agent read access to each configured regular file and its parent directories.
On Linux/macOS the configured log filename must not be a symlink; symlinks,
FIFOs and other non-regular targets are rejected before reading. Keep parent
directories trusted, since unscoped file sources are not a filesystem sandbox.
Rotate files by rename when possible so the agent can drain the old file before
opening the replacement. Startup offsets are controlled by `from_beginning` in
the [file collection config](configs/agent.logs.toml).
For native journald collection, the same endpoint reports failed reader polls.
Check the agent's journal read permissions and the configured exact unit.
Use a log spool to preserve the cursor across agent restarts. See
[Flatcar's journal drop-in](deploy/flatcar/README.md#native-systemd-installation).

For the trace agent, use `/traces/metrics` to distinguish filtering and
sampling from export failures. Sustained rejected requests with high buffered
item or byte counts indicate downstream lag. The tail trace limit includes
cached decisions for their configured TTL. Shutdown evaluates pending traces
with the spans already received and drains the selected batches. See the
[trace agent configuration](configs/agent.traces.toml).

## OTLP/gRPC metrics ingress

Set `grpc_bind` in `[metrics]` to enable a plaintext gRPC listener on the
agent. The same address in `[traces]` serves both signals on one port. Each
signal keeps its own request deadline and admission limits. Metrics HTTP
and gRPC requests share processing rules, queue and spool. Use a loopback
address or enable `server.allow_remote_metrics` for a trusted private network.
On a shared non-loopback address, enable `traces.allow_remote_ingress` as well.

The metrics backend has an independent optional `grpc_bind` with bearer
authentication. The agent exports through the existing OTLP/HTTP route,
including when the SDK sends gRPC. See the
[agent example](configs/agent.metrics.toml) and the
[backend metrics API](docs/metrics-api.md#otlp-metrics-mapping).

## Trace spool

Set `spool_dir` in `[traces]` to sync processed spans before acknowledging
OTLP/HTTP or OTLP/gRPC. A private writable volume must survive process and
container replacement. The native Flatcar service can use the relative path
`trace-spool` under its systemd state directory.

The spool recovers the pending tail window, cached decisions, and unsent
OTLP frames. The oldest ready frame stays queued across transient failures.
Retries back off after each attempt group, with at least one second between
groups and up to five minutes for a downstream `Retry-After`. A permanent
rejection or a valid partial success retires that frame. A crash after the
downstream accepts a frame and before the local acknowledgement is synced can
duplicate delivery. A client that retries after an admission timeout can also
duplicate a request the agent already committed.

Export completions share a WAL sync with the next admission or sampling
decision when one arrives in time. The agent otherwise schedules a sync after
2 ms or eight completed frames, whichever comes first. Frames keep their queue
reservation until the sync succeeds. The WAL format also supports rollback to
the previous agent release. `artemis_trace_spool_syncs_total` counts successful
WAL syncs and excludes checkpoint writes.

The existing item and byte limits apply to pending, queued, and in-flight
frames together. Inspect `artemis_trace_spool_recovered_spans_total` and
`artemis_trace_spool_failures_total` at `/traces/metrics`. A write failure closes
admission and marks the agent unready. Restore disk space or access and restart
with the same directory. The spool has one writer and is tied to the export
URL, bearer credential, request and queue bounds, and tail policy. Drain
before migrating those settings to a new directory.

Allow disk space for the WAL, which starts with a 16 MiB limit and scales
with larger queue settings, plus two generations of queued frames and sampling
metadata during checkpoint replacement.

## Log spool

Set `spool_dir` in `[logs]` to save file offsets, partial file and CRI records,
and journald cursors. Use a private writable directory on persistent storage.
For native Flatcar, `spool_dir = "log-spool"` resolves inside the agent's systemd
state directory. Give a container its own writable volume for the spool.

The agent syncs one pending batch per source with its reader position before
export. Transient export errors keep the batch on disk and pause that source
until retry. A restart replays the saved payload before reading newer entries.
A crash between downstream acknowledgement and the local acknowledgement
can duplicate delivery. Permanent rejection and valid OTLP partial success
retire the batch and count the rejected records.

File restart recovery checks the last 64 bytes at the saved offset. It can
resume a renamed file retained in the configured path's directory. The
search checks up to 1,024 entries. A missing file or changed offset marker
causes collection to resume from the start of the replacement and increments
`artemis_log_recovery_gaps_total`. Preserve rotated files and journald
history for the duration of an outage. With the spool enabled, journald
resumes across retained boots. With `from_beginning = false`, the first
start saves its start time before opening the journal.

Use `artemis_log_spool_pending_records` and
`artemis_log_spool_recovered_records_total` to observe delivery. On a spool
write error, the agent stops log collection and makes readiness fail.
Restore disk access or space and restart with the same directory. Each
spool has a single writer and is tied to its ordered source definitions,
record limits, export URL and bearer credential. Drain pending batches
before migrating those settings to a different spool directory.
Allow disk space for a 16 MiB WAL and both checkpoint generations during
replacement.

## eBPF event logs

Add a `[[logs.ebpf]]` entry for each Unix socket provided by a Linux
collector. Up to four entries can run concurrently. For example:

```toml
[[logs.ebpf]]
kind = "network_io"
socket = "/run/artemis-profile/network_io.sock"
service_name = "checkout"
interval_secs = 15
capture_timeout_secs = 10
```

The supported kinds are `process`, `tcp_connect`, `network_io` and `dns`.
The collector's configured PID or cgroup controls scope. The socket takes
no request payload. Connect it only to a collector managed by the host.
Captures use a 128 KiB frame limit and up to 63 event rows. Socket I/O
returns eight kernel-aggregated totals per window. Each capture includes
an `ebpf.capture` summary for counts, losses and early target exits.
With the log spool enabled, a completed batch is synced before export.
Collection for that source pauses while its pending batch retries.
The capture interval is periodic and can leave gaps between windows.

Use `artemis_log_ebpf_capture_failures_total` and
`artemis_log_ebpf_incomplete_captures_total` at `/logs/metrics`.
An unavailable or invalid collector affects agent readiness and is retried
on the next interval. The other log sources continue collecting. Process
and endpoint fields are available as JSON in Grafana Explore. For example,
`{service_name="checkout"} | event_name="network.tcp.connect" | json`.
To deploy the sockets, see the [Flatcar instructions](deploy/flatcar/README.md#ebpf-event-sockets).

## Kubernetes container logs

Enable `[logs.kubernetes]` on Linux to scan the kubelet's pod log directory.
Set `root` for a custom mount and `namespaces` to collect an allowlist of
namespaces. The agent recognizes
`<namespace>_<pod>_<uid>/<container>/<restart>.log`. It defaults to backfill
for newly discovered files. Set `max_line_bytes = 32768` and
`batch_records = 8` under `[logs.limits]` to reassemble messages up to 32 KiB.
See the [kubelet logging layout](https://kubernetes.io/docs/concepts/cluster-administration/logging/#log-locations).

The container and namespace become `service.name` and `service.namespace`.
Pod UID, pod name, namespace, container name and restart number are exported as
Kubernetes resource attributes. Set `node_name_env` to attach the node name.
The backend exposes `service_name` and `service_namespace` as default stream
labels. Pod-level metadata is available through structured metadata.
See the [OpenTelemetry attribute registry](https://opentelemetry.io/docs/specs/semconv/registry/attributes/k8s/).

The scanner defaults to 128 files and checks the directory every five seconds.
Tune `max_files` up to 240 and `discovery_interval_ms` for the node workload.
Discovery skips symlinks and caps traversal at 65,536 entries per scan.
Existing targets keep their slots while present. The agent drains an open file
and any pending batch before reusing its slot after removal. Watch
`artemis_log_kubernetes_files`, `artemis_log_kubernetes_deferred_files`
and `artemis_log_kubernetes_discovery_errors_total`. Deferred files and scan
errors affect readiness.

With the log spool enabled, each tracked CRI file has a durable position and
one pending batch. The source layout, namespace allowlist, capacity and node
name are part of the spool identity. Keep that state on the node's persistent
disk. The [DaemonSet profile](deploy/kubernetes/README.md#node-local-pod-logs)
shows the required mounts and gateway configuration.

## Metrics spool

Set `spool_dir` in `[metrics]` to enable persistence. Use a private, writable
directory on a persistent filesystem. The Flatcar agent unit can use a relative
path such as `metrics-spool` in its systemd state directory. A container needs
a volume writable by UID 65532 at the configured path. Assign a separate spool
directory to each agent.

HTTP 200 acknowledges a synced local commit after filters run. A batch remains
in the spool during transient upstream failures. The agent replays pending
batches in order after restart. Upstream acknowledgement and local removal
happen separately, so a restart between them can duplicate delivery. Valid
partial success and permanent rejection remove the batch and count rejected
points. The spool caps both queued and in-flight items and encoded bytes.

Inspect `artemis_spool_failures_total` for storage errors and
`artemis_recovered_samples_total` for startup recovery. A failed append returns
HTTP 503 and closes admission until restart. Restore free space or fix the
storage error before restarting with the same directory. An open spool is
exclusive to one agent and tied to the export URL, protocol and bearer
credential. Drain the backlog before changing any of them, then configure a
new directory. The spool keeps a WAL up to 16 MiB and checkpointed pending
batches. Allow space for both checkpoint generations during replacement.

## Pipeline diagnostics

Counters use the `artemis_` prefix and `_total` suffix. They include accepted,
filtered, aggregated, exported and dropped samples, rejected requests, export
attempts and retries, scrape failures, spool failures and recovered samples.
Gauges include buffered bytes and samples, active series, series bytes and
export health. The endpoint uses fixed metric names without user labels.

`buffered_bytes` includes admitted encoded payloads through active export/retries,
but excludes decoded request objects, HTTP/TLS state, series indexes, and allocator
overhead. It is not RSS. Active-series expiration is lazy on new admission. Readiness
initially does not probe the backend; later export failures set it false. New data
may still enter available buffer capacity so a successful export can restore it.

HTTP 200 acknowledges volatile admission. Exhausted attempts, permanent downstream
errors, and downstream partial rejection increment dropped_samples and emit warnings.
Do not treat the health endpoint as evidence that every accepted point was delivered.
Retries after ambiguous connection failure can duplicate a batch.

## Reload agent processing rules

On Unix, the agent rereads its `--config` file on `SIGHUP`. Run
`artemis-agent --config PATH --check-config`, replace the running config
atomically, then send `kill -HUP PID`. For a container with a bind-mounted
configuration directory, confirm the replacement is visible from inside the
container before running `docker compose kill -s SIGHUP artemis-agent` with the
active Compose project. Colima's shared filesystem can take a moment to show
the replacement.
The default image ships its configuration in the image. For the stock
Flatcar units, systemd snapshots the TOML as a credential at startup, so
changes to `/etc/artemis/agent.toml` take effect on service restart.

| Section | Fields that can change on reload |
| --- | --- |
| Server | `shutdown_timeout_secs` |
| Metrics | `filter` and `process` |
| Logs | `include` and `exclude` for existing file and journal sources, plus `json_attributes` for existing JSON files |
| Traces | `head_sample_ppm`, `filter`, and `resource` |

All other settings require a restart. These include enabling a pipeline,
listeners, exporters and TLS material, buffer limits, spool location, scrape
targets and relabeling, log source identity and order, tail-sampling policy,
profile targets, and logging level. Check the agent's structured logs for
`agent configuration reloaded` or `agent configuration reload rejected`.
The agent rejects the whole file if validation fails or a change needs a
restart. The file must be regular, even when reached through a symlink.

New metrics and trace submissions use the new rules. A submission already
processing and a log poll already under way finish with the rules they took
at entry. Spool entries and pending trace spans keep the data admitted before
reload. New spans for an existing trace use the new head sampling and filter.
File offsets, journal cursors and partial CRI records carry over.

## Shutdown and restart

Docker forwards SIGTERM. The agent marks readiness false, stops accepting HTTP
connections, drains within the configured deadline (10 seconds by default), and
exits successfully on a clean stop. A deadline breach is an error exit. Compose
allows 15 seconds before force-kill. Keep that margin when changing configuration.
With metrics enabled, shutdown also stops scrape production and admission, closes
the queue, and flushes buffered batches. Deadline expiry logs unexported sample
count and exits nonzero. A kill/crash loses volatile buffered data.

```sh
docker compose -f deploy/compose/compose.yaml logs --tail 100 artemis-agent
docker compose -f deploy/compose/compose.yaml restart artemis-agent
```

## Data and recovery

Agent metrics, logs, and traces can use their own durable spools. The gateway uses
an in-memory export queue per tenant and signal, with shared per-tenant rate and
byte limits. The metrics backend fsyncs a WAL before remote-write 204 and
recovers acknowledged points across process/container replacement. Its data volume
is durable state, unlike disposable Cargo caches. Hourly checkpoint blocks retain
the default seven days of points and a persisted floor rejects older writes.

On a metrics storage I/O error, writes return 503, readiness becomes unavailable,
and the writer must reopen before writes resume. Free disk space, preserve the
whole data directory, then restart the same binary/config against the same volume.
Startup validates all complete frames/checkpoints; checksum corruption fails closed.
Only an incomplete final WAL record is automatically truncated. Do not delete the
WAL or manually edit a manifest to force startup: that can discard acknowledged data.
Use the [metrics API/storage contract](docs/metrics-api.md) for exact limits and
failure semantics. The offline backup procedure below acquires the writer lock.

## Offline journal backup and restore

Stop the backend cleanly and retain its version and tenant configuration. Run
the backup utility with access to the private data directory. Choose a new
destination under a private backup parent on persistent storage.

```sh
python3 scripts/artemis_backup.py backup /var/lib/artemis/profiles /backup/profiles-2026-11-10
python3 scripts/artemis_backup.py verify /backup/profiles-2026-11-10 --kind profiles
python3 scripts/artemis_backup.py restore /backup/profiles-2026-11-10 /var/lib/artemis/profiles-restored --kind profiles
```

The utility takes the journal's exclusive lock, copies the WAL, the
manifest's referenced segments and everything under `blocks/` (sealed log and
trace blocks) and `tsdb/` (the metrics TSDB), records each SHA-256 and syncs
the new backup. Leftover `*.tmp` files of an unfinished write are left out;
the store deletes them on open.
Restore verifies the bundle before publishing a private directory. It requires
a fresh destination and checks the expected kind when supplied. Keep backup
bundles and their configuration credentials under the same access controls
as the source profiles.

Point the same service version and tenant configuration at the restored
directory. Give the runtime UID ownership of the restored files, wait for
readiness, and query a known record from the backup window before switching
traffic. Backend startup validates journal records and applies configured
retention. Verify the retention period and clock before reopening a historical
backup. The restore drill has passed on macOS and Linux arm64 for the profile
backend. The same drill also passed for metrics, traces and logs on both
platforms. Run the four-backend drill with make backup-test.

## Online snapshots

A running store takes a consistent snapshot of itself on request, without
stopping writes, on its admin port with the admin token
(`admin_token_sha256` in its configuration):

```sh
curl -fsS -X POST -H "Authorization: Bearer $ADMIN" http://127.0.0.1:9014/snapshots   # take one
curl -fsS http://127.0.0.1:9014/snapshots                                             # list
curl -fsS -X DELETE -H "Authorization: Bearer $ADMIN" http://127.0.0.1:9014/snapshots/20261126T020000Z
```

The snapshot lands in `<data_dir>/snapshots/<UTC time>`: immutable files
(journal segments, sealed log and trace blocks, TSDB blocks and checkpoints)
are hard links, so it costs almost no space until the store deletes the
originals; files still growing (the journal's `wal.log`, the TSDB's active
WAL segment) are copied up to the length they had when the snapshot began.
`snapshot.json` lists every file with its size and SHA-256. It holds every
write acknowledged before the request, and of writes racing it a prefix,
never a later write without an earlier one. A metrics snapshot waits (up to
a minute) for a running TSDB cut, checkpoint or compaction to end, because
those delete files outside the store's lock.

Copy a snapshot off the volume (for example with the Longhorn or object-store
backup already in place), then verify and restore it with the same utility:

```sh
python3 scripts/artemis_backup.py snapshot-verify /var/lib/artemis/logs/snapshots/20261126T020000Z --kind logs
python3 scripts/artemis_backup.py snapshot-restore /backup/logs/20261126T020000Z /var/lib/artemis/logs-restored --kind logs
```

Verification refuses a changed byte, a missing or extra file, a link, and a
different kind; restore writes a fresh private directory without
`snapshot.json`, which the store opens as its data directory. Delete old
snapshots through the API: they share blocks with the live data, so they
grow as the store moves on. Each store exports
`artemis_<store>_snapshot_failures_total` and
`artemis_<store>_snapshot_last_success_timestamp_seconds`; the rules
`ArtemisSnapshotFailed` and `ArtemisSnapshotMissing` (no snapshot for 7 hours,
for a schedule every 6) are in `deploy/rules`. `make backup-test` also runs
`tests/integration/online_snapshot.py`, which snapshots each store under
continuous writes and restores it.

## Encryption at rest

Metrics, traces, logs and profiles can encrypt what they write to their data
directory with AES-256-GCM. It is off until a key file is given:

```sh
(umask 077; openssl rand -hex 32 > storage-keys)
ARTEMIS_STORAGE_KEY_FILE=storage-keys artemis-metrics --config metrics.toml
```

With the Helm chart, put the file in a Secret and name it:

```sh
kubectl create secret generic artemis-storage-keys --from-file=keys=storage-keys
helm upgrade ... --set encryption.existingSecret=artemis-storage-keys
```

**Keep a copy of the key file somewhere other than the cluster and its
backups.** Data written with a lost key cannot be recovered by anyone, and
snapshots hold the same encrypted files.

Existing data stays readable. New blocks, checkpoints, log records and the
cluster queues are encrypted from the first start with a key. Older files stay
as they are until compaction replaces them or retention deletes them, so the
whole directory is encrypted once the retention period has passed.

- **Check:** each store logs `encryption at rest is on` with the key's id when
  it starts. `--check-config` also reads the key file.
- **Replace a key:** put the new key on the first line and keep the old one
  below it, then restart. Remove the old key after the retention period and
  after the last snapshot that needs it is gone. A store that meets a file
  whose key is missing refuses to start, names the key's id and changes
  nothing.
- **Going back:** a version without encryption cannot read encrypted data.
  Removing the key has the same effect. Take a snapshot before turning it on.

Not encrypted: `manifest.json`, `meta.json` and `settings.json`, file and
directory names (which hold tenant names and time ranges), `artemis-rum`'s
database and session replays, and data in memory. Use encrypted volumes as
well where those matter. The agent's trace, log and metrics spools follow the
same variable.

## Resource inspection

### Offline metrics compaction

Stop `artemis-metrics` cleanly, retain its exact configuration and volume, then run
the same binary/version with exclusive access:

```sh
artemis-metrics --config /etc/artemis/metrics.toml --compact
```

The command acquires the normal writer lock, validates/replays storage, advances
the persisted retention floor according to the configured retention and current
clock, then publishes a checkpoint. It rejects a data directory held by a running
writer. This operation expires old points; verify the retention configuration and
clock before executing it. It is not a backup or a version downgrade.

Successful JSON output includes sequence, remaining series/point counts, replay
and checkpoint wall times. Linux also reports process CPU ticks and peak RSS;
unavailable observations are null. CPU ticks need the system's `CLK_TCK` to become
seconds. Any I/O or corruption failure exits nonzero; preserve the directory and
investigate before reopening. Start the service with the same volume after success.

### Process budgets

Use `docker stats` and `docker inspect` to confirm configured constraints in the
actual runtime. Record RSS and CPU only with a workload/environment manifest. The
Compose limits are not measured production sizing. Native tests do not prove
container constraints or process privilege enforcement.

## Gateway

`artemis-gateway` uses a separate data/admin listener. `/healthz`, `/readyz`, and
`/metrics` are administrative only. Tenants are configured with SHA-256 verifiers
for random bearer keys, explicit OTLP upstream routes, and independent rate/queue/
inflight/byte budgets. Keep plaintext keys out of argv, config and logs. The
`--hash-token` helper reads a client key from stdin without logging its plaintext.

401 means bad/missing/ambiguous credentials, 403 an unauthorized route or supplied
tenant-identity header, 429 tenant rate limit, and 503 admission/backpressure/drain.
A 502/504 may have ambiguous delivery; the client must tolerate duplicates on retry.
No successful response is synthesized before the upstream has responded. Upstream
partial success remains unchanged. A stopped/cancelled client is not proof that an
already-sent upstream request was discarded.

Gateway counters and current encoded-byte/request charges are on its admin metrics
endpoint with labels from the finite configured tenant list. Audit records contain
configured tenant, path and status; no raw credentials or payloads. Configuration
reload/rotation is not implemented yet: restart after replacing verifier mappings.
