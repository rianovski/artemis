# Phase 5: VM install

The same binary runs as a systemd service on hosts outside Kubernetes
(`ARTEMIS_PLATFORM=vm`). It replaces today's Docker Compose package
(`/opt/unified-agent/vm`: Alloy + Tetragon).

## What runs

| Part | Today's VM package | Rust agent, VM mode |
|---|---|---|
| Host metrics | Alloy `prometheus.exporter.unix`, VM excludes | the agent's host collectors with the same excludes (veth/docker/cni… devices; tmpfs, /run, container and agent state mounts) |
| Docker containers | — | cAdvisor names from cgroups (`system.slice/docker-<id>.scope`, `docker/<id>`), named from Docker's `config.v2.json` |
| Journal | `loki.source.journal` | `journalctl --output=json`, cursor kept in `/var/lib/artemis-sensor/journal-cursor`; labels `service_name` (unit) and `level` |
| Log files | `/var/log/{syslog,messages,nginx/*.log}` | the same patterns (`ARTEMIS_LOG_FILES`), same positions/rotation/spool as pod logs |
| Tetragon events | Alloy file tail + JMESPath | the agent reads the export file (`event=X binary=Y`, all namespaces) |
| Tetragon metrics | Alloy scrape, Go runtime and buckets dropped | module scrape, the same drops (`_count`/`_sum` kept) |
| Profiles | Alloy `pyroscope.ebpf`, `discovery.process` | the profiler module (Alloy, trimmed), `ebpf/vm/<exe>` as today |
| SDK intake | 127.0.0.1:4317/4318 | the agent's intake on the same ports; every span gets `host.name` |
| Labels | cluster, node, environment, platform=vm, project | the same |

Flows are off on a VM (as Pixie was never on VMs).

## Install

Since 0.19.0 the package is the Linux layer of the host release
(`scripts/package-host.sh`, `registry.example.com/artemis/artemis-sensor-host`;
downloadable from Manage Observability › Hosts). `scripts/package-vm.sh`
still builds the old tarball.

```
sudo ./install.sh --cluster GROUP --project NAME --env NAME --token TOKEN \
     [--modules security,profiling|none]
```

- `--token` is a hosts token from Manage Observability › Hosts: the agent
  makes its key on the host and enrolls for the group (one token, many
  hosts, 7 days). `--certs DIR` still takes hand-made certificates.
- The agent follows Artemis Insight every minute (component `host`): pause,
  remove (exit 3, stays stopped), update (downloads its platform's layer,
  checks the sha256 from the signed answer, swaps the binary in
  `/var/lib/artemis-sensor/bin`, exits 75 for systemd to restart; back to the
  previous binary after 3 starts that never reach the hub), and renews its
  certificate.
- `artemis-sensor.service`: root with only `CAP_DAC_READ_SEARCH` and
  `CAP_SYS_PTRACE`, `ProtectSystem=strict`, writes only
  `/var/lib/artemis-sensor` and its certificates; `MemoryMax=128M`,
  `CPUQuota=50%`.
- Logs: the journal, `--log-files`, and Docker containers' json-file logs
  (`source=docker`) when the host has Docker.
- `artemis-modules.service`: Tetragon and the profiler in Docker, each with
  its own memory limit. Without Docker, or with `--modules none`, the agent
  runs alone.
- Run it again to upgrade; `--uninstall` removes the units and binary and
  keeps config and state.

Windows Servers: `docs/PHASE18_VM_WINDOWS_PLAN.md`.

## Findings

- **No inotify watches left on jump2.** `journalctl --follow` exits at
  once ("Insufficient watch descriptors"). The agent notices a follow that
  ends within 5 s and polls every 2 s with `--after-cursor` instead.
- **Port 4317 is taken while today's package runs.** The shadow used
  44317/44318; an intake that cannot bind is now a warning, not a fatal
  error, so the rest of the agent keeps running.
- **Histograms from modules** were dropped by the first module merge. Fixed;
  on a VM they become `_count`/`_sum`, matching today's bucket drop.

## Shadow (jump2, 10 minutes, 2026-10-26 17:40–17:50 UTC)

The agent ran beside today's package as `lab-vm-next`, reading
today's Tetragon (metrics and export file). The profiler module was not run
on the shadow, so today's profiler is not doubled on a production host.

[phase5-vm-parity-20261026.json](phase5-vm-parity-20261026.json)

| Check | Today | Rust agent |
|---|---|---|
| Journal lines | 376 | 376 |
| File lines | 344 | 344 |
| Tetragon lines | 10,042 | 10,031 (the last read cycle) |
| artemis-compare `--producer node` | — | 27/28 ok; `node_load1` 0.741 vs 0.78 (sampling) |
| `container_*` | none sent | 6 Docker containers, new |
| `tetragon_events_total` | 1,136 series | the same 1,136; totals 13,007,890 vs 13,007,982 |

artemis-compare reports `tetragon_events_total` 3% apart: both read the same
Tetragon counter, but 1,136 sparse series scraped every 30 s at different
moments extrapolate differently under `rate()`. The raw totals agree.

**Names the candidate does not send (217):** 215 are Alloy's own metrics
(`component="alloy-vm"`: `alloy_*`, `otelcol_*`, `prometheus_target_*`,
`loki_source_*`, and the in-process profiler's `agent_*`/`bpf_*`/
`pyroscope_*`); the agent reports itself as `artemis_sensor_*`. Artemis Insight
reads none of them. The profiler's own metrics come back under
`component="pyroscope-profiler"` once the profiler module runs. The other
two, `node_exporter_build_info` and `node_textfile_scrape_error`, are known
differences. node_exporter's collector health has 31 collectors against 46
(the 15 that do nothing on these hosts), as on Kubernetes.

artemis-compare now treats a metric the baseline does not send at all as new:
its groups are listed, and the contract's Kubernetes labels are not
required of it.

**Weight on the host:**

| | Memory | CPU (cores) |
|---|---|---|
| Today's Alloy | 538 MiB | 0.011 |
| Rust agent | 29 MiB RSS (46 MiB cgroup) | 0.007 |
| Tetragon (same in both) | 103 MiB | 0.008 |

With the profiler module (256 MiB on Kubernetes) the full package is about
390 MiB against today's 641 MiB.

## Remaining

- The enrollment token (hub change, needs your go-ahead).
- Cutover of jump2 is part of phase 6: stop `unified-agent-vm`, install
  the package with `--cluster lab-vm`.

## Addendum 2026-10-27: RUM receiver and log metadata parity

The cluster agent now serves today's Faro receiver itself (`cluster/rum.rs`,
`integrations.json` → `rum`): same port 12347, CORS, 50/s burst-100 limit,
1 MiB cap, gzip, `202 ok` (`text/plain; charset=utf-8`), and Alloy's logfmt
lines (key order, Go float/time formatting, xxh3 exception hash, source maps
fetched only from the CORS origins). Spans go to `/v1/traces` with the same
resource tags. Shadow check: one payload sent to both receivers gives 4 = 4
identical lines in Loki and the same structured-metadata keys.

Log structured metadata now matches today's on every stream class:
no `scope_name`/`scope_version`; `filename`, `log_file_name`,
`log_file_path` on pod logs, Tetragon and VM files (VM path under `/host`,
as today's containerised VM agent saw it); `stream` (stdout/stderr) on pod
logs; `job=loki.source.journal.system` on the VM journal; DBM lines named
`database-observability` through `service.name`. Checked key-by-key against
Loki for pod, Tetragon, DBM, RUM, VM file, journal and Tetragon (shadow.65).
