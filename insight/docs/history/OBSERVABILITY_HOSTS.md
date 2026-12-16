# Observability: hosts (VMs and Windows Servers)

Phase 18 of the Artemis Sensor (`artemis-sensor/docs/PHASE18_VM_WINDOWS_PLAN.md`).
The agent runs on Linux VMs (with or without Docker) and on Windows Servers
(IIS), managed from Manage Observability › Hosts.

## How it fits the cluster model

- A **host group** is a row of `observability_agent_clusters` with
  `platform = 'hosts'`; its name is the `cluster` label of the hosts' data.
  Pause, resume, remove, automatic updates and "update to" work as for a
  cluster.
- A **hosts token** (`observability_enroll_tokens.kind = 'hosts'`) lives 7
  days and enrolls any number of hosts of the group; each host sends its own
  CSR (its key never leaves it) and its lower-case hostname.
- Each host is a row of `observability_agent_hosts` (OS, version, Docker,
  IIS sites, last report). "Forget" drops a host taken out of service; its
  certificate stays valid until the group is removed.
- The agent asks `/api/public/artemis/control` itself every minute with
  `component: "host"`. The answer carries the group's state and, when a
  newer release is due, `update {version, url, sha256, size}`: the layer of
  its OS in `registry.example.com/artemis/artemis-sensor-host:vX.Y.Z` (one image
  index, linux/amd64 and windows/amd64). The agent checks the sha256,
  swaps its binary and restarts; it rolls back after 3 starts that never
  reach the hub.
- `GET /api/v1/observability/agent-package?os=linux|windows` streams the
  newest package to an administrator (hosts that cannot reach the registry).
  `ARTEMIS_HOST_PACKAGE` overrides the repository.
- No database monitoring from Windows hosts; Linux VMs can run it like a
  cluster.

## Infrastructure and monitors

- Windows Servers join a workspace's hosts through
  `windows_system_system_up_time{cluster,project}`; the hosts list, host map
  (Group by / filter Platform) and host monitors read windows_exporter's
  names after `or`.
- The host page of a Windows Server shows its volumes, interfaces, watched
  services and IIS (sites, application pools, requests by site); a Linux VM's
  shows its Docker containers (cAdvisor's names without a pod).
- Monitor templates: `iis_app_pool_stopped`, `iis_worker_failures`,
  `windows_service_stopped`; host CPU, memory, disk and "stopped reporting"
  cover Windows. IIS 5xx comes from the W3C logs (Logs, `source=iis`,
  `level=error`), not from a counter.
