# Phase 18: VM and Windows/IIS agent

Goal: one Artemis Sensor for every host outside Kubernetes (Linux VMs, with or
without Docker, and Windows Servers running IIS), managed from the same
Observability Agents tab as clusters, close to what a cluster gets.

## Status (2026-11-24, agent 0.19.0)

Built and tested here (unit and integration tests, Linux binary run in a
container); not yet run on a real VM or Windows Server.

| Item | State |
|---|---|
| 18.1 enrollment with a hosts token (file store, `install.sh --token`, `install.ps1 -Token`) | done |
| 18.2 host control, self-update with rollback, renewal | done (agent `hostctl`, hub component `host`) |
| 18.3 Docker container logs | done (`source=docker`) |
| 18.4 threat detection on VMs | on (20 MiB). Flows opt-in (`ARTEMIS_FLOWS=on`): jump2 under MemoryMax=128M ran 115-127 MiB (80-89 anon), 2.3% CPU, so not on by default; sockets no pod owns are named `<host>/<process>`. Datadog intake opt-in (`ARTEMIS_DATADOG_INTAKE_PORT=8126`; off by default, the port may clash). SBOM of Docker images on VMs on by default (0.19.3): containers read from the cgroup tree and `config.v2.json`, scanned in the sandboxed child; jump2 scanned prometheus and node-exporter with 52-59 MiB anon, 1.5% CPU. The host OS itself is scanned too (0.19.4, every 6 h, sent as `host/<name>` under its packages' hash): rpmdb.sqlite read without SQLite (jump2 Rocky 9.4: 916/916 source packages as `rpm -qa`, 23 MB, <1 s), matched to the OSV Rocky Linux / AlmaLinux feeds with rpm version order. RHEL itself (CSAF, no OSV) and Berkeley DB rpm (EL8) are not matched |
| 18.5 DBM and synthetics from a Linux VM | done (`integrations.json` in the state dir); none on Windows |
| 18.7 Windows build and service | done (`x86_64-pc-windows-gnu`, hand-written SCM service) |
| 18.8 Windows metrics (windows_exporter names) | done (PDH) |
| 18.9 IIS metrics, W3C logs, Event Log | done |
| Hub: hosts tokens, `observability_agent_hosts`, host packages, Manage Observability › Hosts | done (console) |
| Host packages `registry.example.com/artemis/artemis-sensor-host` | `scripts/package-host.sh` |
| 18.6 APM on VMs | done (0.19.5), started by the host's owner, not from the UI: `artemis-sensor host-apm enable --unit U --lang java\|nodejs\|python\|dotnet [--service S] [--restart]`, `disable`, `status`. Pulls the same pinned OTel tracer images as the cluster injector (anonymous OCI pull, digests checked) into `/opt/artemis/apm/<lang>`, writes `/etc/systemd/system/U.d/artemis-apm.conf` pointing at the agent's intake `127.0.0.1:4318`, keeps the unit's own JAVA_TOOL_OPTIONS/NODE_OPTIONS/PYTHONPATH (ours appended) and OTEL_SERVICE_NAME; restarts only with `--restart`. jump2: Java 11 and Node 16 services traced; Python refused on 3.9 (the tracer needs 3.10+); .NET not tried on a host. Docker containers: env in their compose file (below) |
| 18.10 APM .NET on IIS | 0.19.7: `artemis-sensor host-apm enable --pool NAME [--service S] [--recycle]` (also `disable`, `status`). OTel .NET 1.19.1 Windows zip mirrored at registry.example.com/artemis/autoinstrumentation-dotnet-windows (scripts/push-dotnet-windows-tracer.py), installed under Program Files\Artemis\apm\dotnet, .NET Framework assemblies put in the GAC, variables set on the pool only (appcmd, IIS 10), only that pool recycled. Not yet run on a real IIS host |
| Infrastructure host pages per platform, monitor templates | not started |

Different from the plan below:
- Windows is built with the GNU target and `cargo zigbuild` (no MSVC SDK on
  the build machines); the binary is plain Win32, nothing to install with it.
- The service runs as LocalSystem, not a virtual account: it replaces its
  own binary under `C:\ProgramData\Artemis\bin` and reads IIS log
  directories whatever their ACLs. `install.ps1` locks `C:\ProgramData\Artemis`
  to SYSTEM and Administrators.
- One token for a whole group: certificates are per host (own key), the
  group is the `cluster` label; a host's name is its lower-case hostname.
- Database monitoring is not offered on Windows/IIS hosts (user, 2026-11-24).

## Where we start (2026-11-24)

| Capability | K8s | VM Linux today | Windows today |
|---|---|---|---|
| Host metrics (node_exporter names) | yes | yes | no |
| Containers | pods | Docker via cgroups (empty without Docker) | - |
| Logs | pod logs | journal + files; **no Docker container logs** | no |
| OTLP intake (SDK) | yes | yes | no |
| eBPF security / CPU profiler | yes | yes | no |
| Threat detection, flows, HTTP/DNS capture, SBOM, languages | yes | off (`cfg.vm`) | no |
| Datadog intake :8126 | yes | off (port 0) | no |
| DBM, synthetics, RUM, posture | yes | no (`run_cluster` needs the K8s API) | no |
| Enrollment token + renew | yes (Secret) | no, `--certs` by hand | no |
| Remote control / auto-update | yes (controller) | no, re-run install.sh | no |
| APM auto-inject | webhook | no | no |

Hosts without Docker already work: `collect_docker` finds no cgroups and
sends nothing; `install.sh` skips the modules service when Docker Compose is
missing (Tetragon and the interpreter profiler are the only parts lost).

## Track A: Linux VM

**18.1 Enrollment on a VM.** `install.sh --token TOKEN` runs
`artemis-sensor enroll` with a file store (`/var/lib/artemis-sensor/certs`,
0600) instead of the K8s Secret; same CSR/one-time-token exchange, the key
never leaves the host. `artemis-sensor-renew.timer` (daily) runs `renew`.
Hub: the token gains a kind `host` (name = host group, e.g. `demo-shop-vm`);
one token can enroll many hosts of one group, each host its own certificate
(CN = group/hostname). `--certs` stays for old installs.

**18.2 Host control and auto-update.** The agent itself (no extra service)
polls the same control endpoint every minute signed with its key, as
`kind=host`: run / paused / removed / update. Update downloads the static
binary from `registry.example.com/artemis` (HTTPS), checks sha256 from the signed
control answer, swaps atomically, `systemctl restart`. Rollback: the old
binary is kept as `artemis-sensor.prev` and restored if the new one does not
check in within 5 min. UI: hosts listed under each group on the Agents tab
(platform, version, last seen, OS).

**18.3 Docker container logs.** Tail `/var/lib/docker/containers/<id>/<id>-json.log`
(json-file driver; journald driver is already in the journal), labels
`container`, `image`, `stream`, same rotation/positions/spool as pod logs.
Only when the host has Docker.

**18.4 Turn on what is only flagged off.** Flows + HTTP/DNS/DB capture
(service map with VM nodes named by host), threat detection, SBOM/vulns of
host processes and Docker images, language detection, Datadog intake :8126
(opt-in, port may clash). Each behind its env flag, on by default only after
an overhead check on jump2 (budget: agent < 128 MiB, < 5% of a core).

**18.5 DBM and synthetics from a Linux VM** (not on Windows/IIS hosts, user 2026-11-24). Split `cluster::Integrations` from the
K8s ConfigMap: on a VM the integration list comes in the control answer
(managed databases set in the UI, credentials sealed per host key as
`dbseal` does today). For DBs that sit next to the VM and no cluster can reach.

**Docker containers on a VM (18.6):** no webhook, so the compose file sets
`OTEL_EXPORTER_OTLP_ENDPOINT=http://host.docker.internal:4318` (with
`extra_hosts: ["host.docker.internal:host-gateway"]`),
`OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf`, `OTEL_SERVICE_NAME=<name>` and the
language's tracer in the image (or mounted from `/opt/artemis/apm/<lang>`).

**18.6 APM on VMs (later, optional).** systemd services: drop-in env for
OTel zero-code (Java agent, Node `--require`, Python, .NET), chosen per
service in the UI. Docker containers: no webhook, so only by documented env
in their compose file. Not in the first release.

## Track B: Windows / IIS

**18.7 Windows build.** Same crate, `x86_64-pc-windows-msvc` (cross-built
with cargo-xwin, CI later). Linux-only modules already sit behind
`cfg(target_os = "linux")`; add `host/windows/`. Runs as a Windows Service
(`windows-service` crate) as `NT SERVICE\ArtemisSensor` + Performance Monitor
Users and Event Log Readers groups (not LocalSystem). Install:
`install.ps1 -Token ... -Group ... -Project ... -Env ...` (MSI only if GPO/SCCM
needs it). Enrollment, renew, control and update as 18.1/18.2, state in
`C:\ProgramData\Artemis`.

**18.8 Windows host metrics** with windows_exporter names (so common
dashboards work): `windows_cpu_*`, `windows_memory_*`,
`windows_logical_disk_*`, `windows_net_*`, `windows_os_*`, `windows_system_*`,
`windows_service_state` (selected services), from PDH counters.

**18.9 IIS.**
- Metrics (`Web Service`, `W3SVC_W3WP`, `APP_POOL_WAS` counters):
  `windows_iis_requests_total{site,method}`, `current_connections`,
  `server_errors_total`/`not_found_errors_total`, bytes, per app pool
  `windows_iis_current_application_pool_state`, worker processes, request
  queue, uptime/recycles.
- Logs: W3C files under each site's log dir (read from IIS config, default
  `C:\inetpub\logs\LogFiles\W3SVC*`), `#Fields` header parsed, structured
  metadata `site`, `status`, `method`, `uri_stem`, `time_taken`; positions kept.
  A RED view (rate/errors/latency per site and URL) comes from these lines.
- Windows Event Log: Application + System, level Warning and up (plus IIS/
  WAS/ASP.NET sources), bookmark so restarts do not resend.

**18.10 APM .NET on IIS (optional).** OTel .NET auto-instrumentation
(`Register-OpenTelemetryForIIS`, .NET Framework 4.6.2+ and .NET 6+), turned
on per app pool from the UI; exports to the agent's local intake. Needs an
IIS reset per pool, so done in a window the owner picks.

## Hub / UI (console)

- Token kind `host`, host groups on the Agents tab, control answer for hosts.
- Infrastructure: host list filter by platform (k8s / vm / windows); host page
  with Docker containers tab and IIS tab (sites, app pools, RED from W3C).
- Monitor templates: host down (no check-in), disk > 90%, app pool stopped,
  IIS 5xx rate, Windows service stopped, container restarting.

## Order and test

1. 18.1 + 18.2 (base for both tracks) - test on jump2.
2. 18.7 + 18.8 + 18.9 (Windows MVP: metrics, IIS, logs) - needs a Windows test VM.
3. 18.3, 18.4, hub UI pages and monitors.
4. 18.5, then 18.6 / 18.10 if wanted.

Release as usual: agent versions + chart, hub through pipeline 5063 (dev) then
5064 (prod).

## Open decisions (user)

1. Windows Server versions in scope (2016 / 2019 / 2022), .NET Framework or .NET Core apps.
2. How many VMs / IIS hosts, and who installs on them (us, app teams, SCCM/Ansible).
3. A Windows test VM with IIS we can use, and a Linux VM besides jump2.
4. Code signing certificate for the Windows binary (Defender/AV may block unsigned).
5. Scope of the first release: MVP = 18.1, 18.2, 18.7-18.9 + UI; the rest after.
6. Rust agent on Windows (this plan) vs a quick Alloy-for-Windows pilot first.
