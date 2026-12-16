# Observability → Artemis Insight, artemis-hub → Artemis Insight k3s (plan)

Status (2026-11-11): **Track H done: the hub runs on the Artemis Insight k3s.**
Status (2026-11-13): **Track S started** (product owner: move the module now,
into Artemis Insight branch `development`, by this plan). S0–S4 are done (S3/S4 on
console-dev, in parallel with Artemis Insight). Since 2026-11-13 06:08 UTC
Artemis Insight **production** serves the module too (every group, run 1623426;
import live, query certificate accepted). **S5 is done (2026-11-13 06:33
UTC, Artemis Insight run 1623462): Artemis Insight production is the control plane.** The
edge's `/agent/{enroll,renew,control}` and its revoked-list sync
(`artemis-revoked-sync`) point at `https://console.example.com`, and the hub's
`hub.control.url` too (helm `--reuse-values --set`, chart 1.6.19). Artemis Insight's
Manage Observability, enrollment and hub settings no longer reach any agent:
change them in Artemis Insight. **S6 step 1 (2026-11-13):** Artemis Insight's Observability
and Manage Observability pages hand over to Artemis Insight (same address), and
Artemis Insight no longer runs monitors, notifications or security signals
(`OBSERVABILITY_RUNNERS_ENABLED=true` brings them back). **S6 step 2 (2026-11-13, Artemis Insight run 1623523):**
Artemis Insight retraces mobile crash stacks (R8/dSYM from git artifacts or uploads,
volume `console-mobile-symbols`, token `ARTEMIS_MOBILE_TFS_PAT`) and serves
the SDK mirror and debug-file uploads; the drsecops edge sends
`console.example.com/api/public/{sdk/,artemis/mobile/symbols}` there
(site `console`, backup in `/etc/nginx/backup/`), so released SDKs need no new
version. **S6 step 3 (2026-11-13): done, track S complete.** Artemis Insight
production no longer imports (`ARTEMIS_OBSERVABILITY_IMPORT_*` removed from
its values), and Artemis Insight's Observability code is gone: `internal/artemis`, every
`/api/console/observability/*` and `/api/public/{artemis,sdk}/` route,
the Observability web views, the n8n alerts workflow copy and the symbols
nginx location. Left: the hand-off page (`ObservabilityMovedView`), the
permission ids, and every `observability_*` table (never dropped). Artemis Insight keeps the live status in its own `docs/OBSERVABILITY.md`.

Decided by the product owner on 2026-11-11:

- The whole Observability module moves to Artemis Insight (`console`); Artemis Insight
  becomes its home.
- Artemis Insight keeps serving it in parallel until Artemis Insight has proved parity.
- Artemis Insight first shows **APM and Infrastructure** only; the other groups are
  built and moved but hidden until switched on.
- `artemis-hub` moves from lab-k3s to the Artemis Insight k3s.

Two tracks, independent of each other: **H** (the hub) and **S** (the
application). H can start now. S's production cutover depends on Artemis Insight's
own F1 (sign-in, roles, teams).

## What was checked (2026-11-11, read-only)

### The hub today (lab-k3s, namespace `artemis-hub`)

| | Now |
|---|---|
| CPU / memory in use | about 1.3 cores, 23 GiB across 35 pods |
| VictoriaMetrics | 3 × 200Gi claimed, **about 11G used each** (30 days) |
| Tempo | 100Gi claimed, about 28G used (15 days) |
| Pyroscope / Loki / Alloy / vulns | 50Gi + 4 × 10Gi + 2 × 10Gi + 10Gi claimed; Loki chunks live in SeaweedFS S3 |
| Storage classes | Longhorn (expandable), `artemis-vmstorage` |
| Ways in | edge nginx on drsecops: `platform.example.com` → ServiceLB :8444 (gateway, agents) and :8445 (query proxy, core-api) |

### The Artemis Insight k3s

**Correction (2026-11-11):** the table below and the H0 findings describe the
k3s reached from jump host 5 (`itaglnx01`, nodes `10.248.142.x`/`10.252.142.x`).
That is **not** the Artemis Insight cluster: it has no `console` namespace. Artemis Insight
deploys to the k3s whose API is `https://10.0.1.13:6443` (pipeline 4956,
kubeconfig only in the secret `KUBECONFIG_BASE64` of variable group
`vg-console-alert-management`). The product owner remembers 6 nodes of about
500 GB each. That cluster has not been inspected yet: `robot` is refused on
10.0.1.13, so H0 waits for a kubeconfig or SSH access to it. Decided for
it: Longhorn, with iSCSI installed by Longhorn's installer DaemonSet.

The cluster inspected by mistake:

| | Now |
|---|---|
| Version | k3s v1.29.5 (the hub runs on 1.32 today) |
| Nodes | 4 masters (8 CPU / 24 GiB each), 2 idle workers `itaglnx04`/`draglnx04` (16 CPU / 32 GiB, about 197G disk each, Rocky 10, kernel 6.12), 2 test nodes (62G disk), `dgx02` (40 CPU / 256 GiB, 1.8T, **serves the on-prem LLM** PipeMedic and Secret Intake use) |
| Storage | `local-path` only: no Longhorn, **no volume expansion**, a volume lives on one node's disk |
| Load balancing | ServiceLB (svclb) as on lab-k3s |
| Warnings | `draglnx01` has disk pressure; `itaglnx01` runs at 44 % CPU / 57 % memory |

### How agents reach things

Every installed agent knows one hostname, `platform.example.com`
(chart `gateway.domain`):

- data → `/agent/` on the edge → hub gateway :8444
- enrollment, renewal and the cluster controller → `https://platform.example.com/agent/{enroll,renew,control}`
  (`ARTEMIS_ENROLL_URL`), which the edge proxies to Artemis Insight core-api
- hub-control → `ARTEMIS_HUB_CONTROL_URL` + `/api/public/artemis/hub-control`
  (a hub chart value)

So **neither move needs an agent release**: both are edge upstream changes.
That is the main reason the plan is safe to run in parallel.

### Artemis Insight today

React 18 + Go modular monolith + its own PostgreSQL, preview/scaffold. Azure
SSO and a cookie session exist (`internal/auth`), but a session carries one
`role` and no team membership. Team tables exist (migration 0006). Its own
rules apply to anything added: domain → application → ports/adapters,
smoke tests before "done", its `DESIGN.md` tokens, and a background job that
must stay single-writer across replicas.

## Track H: artemis-hub to the Artemis Insight k3s

**H0. Prepare the cluster** (needs the Artemis Insight cluster owner's agreement).
- Namespace `artemis-hub`; place the hub on `itaglnx04` and `draglnx04`
  (node label + nodeSelector). Never on `dgx02` (LLM) or the masters.
- Storage: **Longhorn** (product owner, 2026-11-11), as on lab-k3s, so
  volumes replicate and hub-control can still grow them. It needs `open-iscsi`
  (and `iscsid` running) on the nodes that hold replicas. Longhorn is
  installed with its default disk path and its default storage class off, so
  `local-path` stays the cluster default and nothing else changes.
  Replicas and the hub go only on the nodes labelled for it.
- Capacity, from real use × 3 headroom: about 100G VictoriaMetrics, 90G
  Tempo, 30G Pyroscope. This fits on two 197G disks today; growth needs more
  disk on those nodes.
- Check that hub chart 1.6.8 runs on k3s 1.29: PVC fields and the
  NetworkPolicy API.
- Network: the drsecops edge must reach the two nodes' ServiceLB ports, and
  the nodes must reach SeaweedFS (Loki), Harbor and Azure (exporter).
- Locate `artemis-prometheus-lt` (13-month store) and size its copy.

**H0 findings on the wrong cluster (kept for reference; read-only, through `kubectl debug node`):**

- `itaglnx04` and `draglnx04` are **not idle**. They run CI build agents
  (`osp-agent-mobile/build-mobile-hybrid-*`, `lab-agents/build-aks-*`)
  and a docker auto-prune job.
- Neither has `iscsi-initiator-utils`, `nfs-utils` or `cryptsetup`, and
  `iscsid` is inactive. We have no SSH to them: `robot` is refused.
- Disk: one 197G root volume group (40G + 160G disks), 75–78G used by
  builds, about 110G free each. Longhorn keeps 25 % of a disk free, so about
  65G is schedulable on each.
- The hub holds about 80G today. vmstorage runs `replicationFactor=1`, so
  Longhorn replicas are its only copy.
- Two Longhorn replicas therefore **do not fit** beside the builds on the
  root disk.

**Blocker:** H0 needs a dedicated data disk on each worker (300G or more,
mounted at `/var/lib/longhorn`) and the iSCSI packages installed. Both need
the nodes' owner or Longhorn's privileged installer DaemonSet.

**H0 done on the Artemis Insight k3s (2026-11-11):**

| | |
|---|---|
| Cluster | API `10.0.1.13`, k3s v1.36.5, 6 nodes (`storage1/2/3` in zone `pdc`, `dr-storage1/2/3` in `drc`), each 8 CPU / 16 GiB / 474G root with about 385G free |
| Already on it | ClickHouse (6 × 200Gi local-path), Postgres, the Artemis Insight app |
| Host prerequisites | `iscsi-initiator-utils`, `nfs-utils` and `cryptsetup` already installed on all six; `iscsid.socket` active, so no installer DaemonSet was needed |
| Longhorn | 1.12.1, Helm release `longhorn` in `longhorn-system`. Values in the scratch record `longhorn-console-values.yaml`: not the default class (`local-path` stays default), 2 replicas, zone soft anti-affinity, 25 % minimum free, 30 % reserved on the default disk. Every node is tagged `artemis-hub` for the chart's `artemis-vmstorage` class. A test volume attached healthy with replicas in both zones and was deleted. |
| SeaweedFS | 4.01, chart `seaweedfs-4.0.401`, release `seaweedfs` in `seaweedfs`, for the hub only. 3 masters, 3 volume servers (150Gi local-path each, SeaweedFS replication `001`), 1 filer (a single filer avoids the split-metadata problem), 2 S3 gateways, ClusterIP only. Auth is on: identity `admin`, and `artemis-loki` limited to bucket `artemis-loki`, whose keys are in `artemis-hub/artemis-hub-s3`. Write, read, list and delete were tested, and another bucket is refused. |
| Buckets that stay | The old SeaweedFS also holds `knowledge-management`, `console-*`, `loki-ibm-prod`, `loki-prod`, `smart-contract-tfstate`, `mlflow-artifacts` and `unified-agent-backup` (61 GB). They belong to Artemis Insight and others and are not part of the hub move. The old Loki bucket `artemis-loki` (12 GB) is not copied: the dual-write period refills it. |

**H1. Install the second hub.** Same chart and the same CA and server
certificates, so the edge and agents accept it unchanged. Secrets made by
hand as today:
- hub-control key
- query-proxy certificates
- Azure SP
- vulns

Loki gets its own bucket (two Loki clusters must never share one). Nothing
points at it yet.

**H1 done (2026-11-11):**
- **Release:** `artemis-hub` revision 1 in `artemis-hub` on the Artemis Insight k3s, chart 1.6.8 from `artemis-charts-1.6.8`, values `hub-values-console.json`. These are the live values with node names, PV bindings and the target cluster changed.
- **Pods:** all 32 run.
- **Copied from the old namespace without printing:** secrets `artemis-azure-credentials`, `artemis-hub-control-key`, `unified-hub-tls` (created with `kubectl create`, too large for `apply`), `unified-registry` and `unified-bootstrap-state`, plus the hand-made query proxy (ConfigMap, Deployment without the worker `nodeSelector`, Service).
- **Nodes:** labelled `unified-longhorn=true`, which `artemis-vulns` selects.
- **Alloy volumes:** the `alloy-apm` PVCs were grown to 10Gi as on the old hub, then the pods restarted to finish the resize.
- **Edge:** the drsecops edge completes TLS to `10.252.146.x`/`10.248.146.x` on :8444 and :8445 with the same `platform.example.com` certificate.
- **Status:** nothing sends to the new hub yet.

**H2 method (proposed):** agent data enters the edge at `location ^~ /agent/` (plain HTTP `proxy_pass` to `artemis_hub_https`; enroll, renew and control are exact locations before it). An nginx `mirror` on that location to a second upstream `artemis_hub_new_https` (the six Artemis Insight addresses, short timeouts) sends every data request to both hubs; agents still get the old hub's answer.

**H2. Run both.** The old hub forwards a copy of everything:
- metrics: rw-bridge writes to both VictoriaMetrics clusters
- traces and profiles: Alloy and the gateway export twice
- logs: Loki write to both

Metrics history before that is copied with `vmbackup`/`vmrestore`, and the
13-month store the same way. Run at least 15 days, so traces, logs and profiles
are complete on the new hub. Check by running `TestLiveQueries` against both.

**H3. Cut over** on the drsecops edge:
- the :8444 and :8445 upstreams point at the new ServiceLB addresses
- `max_fails=0`, two tries, as today

**Rollback:** put the old upstream back. The old hub still holds everything,
because H2 kept writing to it.

**H4. Retire the old hub** after 7 quiet days: scale it to 0, keep its volumes
another 14 days, then delete. Update `CLAUDE.md`, memory and runbooks.

### What actually happened (2026-11-11)

**H2, mirror.**
- 15:17 UTC: `mirror /__artemis_mirror` was added on `location ^~ /agent/` (upstream `artemis_hub_new_https`, 2 s connect, 10 s read).
- Agents were unaffected: the same number of sent batches, 0 failed, 0 dropped.
- The new hub saw all 5 clusters within minutes.

**History copy, then dropped.**
- Copying went through a temporary read-only mTLS proxy on the old cluster (8447 VictoriaMetrics export, 8448 S3 GET/HEAD, 8449 tar of Tempo and Pyroscope blocks via busybox `httpd` in the disk-guard sidecars; client CN `unified-storage-proxy` only).
- Run from the Artemis Insight cluster, it moved about 11 MB/s per job (1 hour of metrics = 1.8 GB native).
- The product owner then decided the old data need not move ("ilang juga gapapa"), so the copies were stopped and every temporary object was removed.
- The new Loki bucket was emptied and Loki restarted, because a half-copied index would point at chunks that never arrived.
- History on the new hub therefore starts at the mirror (15:17 UTC). Some partially copied older metrics remain and are harmless.

**H3, cutover.**
- 15:42:50 UTC: `artemis_hub_https` (:8444) and `artemis_query_https` (:8445) point at `10.0.1.13-13` (primary) and `10.248.146.11-13` (backup, or round robin for queries). The mirror and its upstream were removed.
- Backups on drsecops: `/etc/nginx/unified/nginx-{upstreams,locations}.conf.cutover-20261111T154250Z`.
- After the cutover the edge answered only 200/204 on `/agent/` and 200 on `/query/`, with no new errors. The new hub got all 51 agents (0 failed batches), and core-api logged no Artemis read errors.

**H4, old hub.**
- Every Deployment and StatefulSet in `artemis-hub` on lab-k3s was scaled to 0. The replica counts were recorded below; PVCs, Longhorn volumes and the old SeaweedFS bucket `artemis-loki` are kept.
- **Rollback:** restore these replica counts and the `.cutover-…` edge files, then reload nginx.
- Kept until 16:00 UTC; then deleted (see H5).
- Old replica counts:
  - Deployments: alloy-lb 2, azure 1, hub-control 1, hub-gateway 2, loki-gateway 2, loki-read 2, query-proxy 1, rw-bridge 3, vmagent 1, vmalert 1, vminsert 3, vmselect 4, vulns 1.
  - StatefulSets: alloy-apm 2, hub-pyroscope 1, hub-tempo 1, loki-backend 1, loki-write 3, vmstorage 3.

**H5, every Artemis remnant on lab-k3s deleted** (product owner, 2026-11-11 16:00 UTC: "Hapus semua").
- Unused beside the hub: GlitchTip (namespace `artemis-errors`; its only traffic was its own liveness probe on `/_health/`, nothing ever sent an error) and OpenReplay (`artemis-replay`, `openreplay`/`openreplay-db` releases; one test session on 2026-10-22).
- Deleted: Helm releases `artemis-hub`, `openreplay`, `openreplay-db`; namespaces `artemis`, `artemis-hub`, `artemis-errors`, `artemis-replay`; their 12 retained PVs and Longhorn volumes; the Longhorn recurring job `unified-poc-backup`, its 7 backups, backup target `unified-poc` and its secret; SeaweedFS buckets `artemis-loki` and `unified-agent-backup` (about 73 GB; checked gone on both filers); ClusterRole/Binding `artemis-k8s-events-reader`; Grafana ConfigMaps `grafana-dashboards-artemis` and `grafana-dashboards-unified`.
- Edge (drsecops): the GlitchTip and demo includes and the `platform-openreplay` site were removed; copies in `/etc/nginx/unified/removed-20261111T160437Z/`.
- No uptime monitor watched either service (Uptime Kuma on lab-k3s has no such entry), so nothing will alert.
- There is no rollback for H5: the old hub cannot come back. The new hub is the only one.

**Differences on the new hub:**
- vmstorage volumes are 50Gi (grow from the Hub tab).
- The `alloy-apm` volumes were grown to 10Gi by hand; the chart template still says 2Gi.
- Nodes carry `unified-longhorn=true` and the Longhorn tag `artemis-hub`.

## Track S: the application into Artemis Insight

**S0. Contract with Artemis Insight** (decided before code).

| Artemis Insight dependency | In Artemis Insight |
|---|---|
| session, `observability` / `observability:siem` permissions, admin | Artemis Insight's auth + roles; it needs **team membership on the session** (Artemis Insight F1) |
| workspace grants per web team id | `observability_team_scopes` keyed by Artemis Insight team id; mapping table from Artemis Insight web team ids |
| on-call (StandbyHub) | read Artemis Insight `/api/public/standby/*` (already public, read-only) |
| Create incident (prefill) | Artemis Insight's own incident module (a better home than today's) |
| other `azure-cost` | read from Artemis Insight through a machine route, or hidden (Integrations is hidden at first) |
| Dependency Map project in the catalog | read from Artemis Insight `projects-inventory` |
| `audit_events` | Artemis Insight audit |
| OpenBao `Secret()` | Artemis Insight's secret handling; a separate query client certificate `CN=console-query`, added to the query proxy's allowlist |
| n8n notifications | stays off (both locks), moves later |

**S0 as decided (2026-11-13).** Artemis Insight changed since this plan: branch
`development` is a Go port of Artemis Insight V1 (JWT sessions, roles
`admin`/`operator`/`viewer`, `teams` + `team_members`), so the team
membership F1 was waiting for exists there. The contract:

- Session: Artemis Insight's access token; every active user may open the module.
- Roles: admin → admin, operator → staff, viewer → guest; no leader yet.
- Teams: `users.team_id` and `team_members`, Artemis Insight's numeric ids; grants
  stay deny-by-default. S3 maps Artemis Insight web team ids to them.
- `observability:siem`: administrators only for now.
- Tables: schema `observability`, same names; the audit trail is its own
  `observability.audit_events`.
- Secrets: environment from the Kubernetes Secret (no OpenBao reader).
- On-call in the catalog: not wired yet.
- Manage Observability, enrollment and hub-control stay here until S5 (501
  in Artemis Insight); notifications are not wired.

**S1 done (2026-11-13, Artemis Insight `development`).**
- `internal/artemis` copied unchanged as
  `services/api/internal/observability/artemis` (with `schemainit`,
  `integrationheader`, `pgtesting`); the handler as
  `observability/httpapi`, whose one port is `CallerResolver`.
- Off unless `ARTEMIS_OBSERVABILITY_ENABLED=true`; then `AllSchema()` runs
  under an advisory lock and monitors and SIEM each run on one replica
  (session-lock lease).
- Verified: `go vet`, `go test -race` with a disposable Postgres, and a
  local binary smoke (401 without a token, admin registry write audited
  under the Artemis Insight user, viewer refused admin routes, control-plane 501,
  502 while no hub is reachable). Not run: live data, which needs the
  `CN=console-query` certificate in the query proxy's allowlist.

**S2 done (2026-11-13, Artemis Insight `development`).**
- Views, domain rules (with their tests), kit and CSS under
  `apps/web/src/observability`; tokens scoped under `.obs-root`.
- `ARTEMIS_GROUPS` (APM, Infrastructure) is the one visibility list; other
  views are not offered and their addresses fall back to Software Catalog.
- `/observability` (every role), `/configuration/observability` (admin):
  workspaces and projects without install commands, app keys or sites, and a
  team-access grid on the same registry. Incident creation is not wired.
- Verified: typecheck, `npm test`, build, `npm audit`, and a browser smoke
  against a local API (workspace created, team granted, only the two groups
  offered, a hidden view's address falls back).

**S3 and S4 live on console-dev (2026-11-13).**
- What existed here on 2026-11-13: 5 workspaces, 6 projects, 26 monitors
  (6 enabled; the rest starter rows left from removed agents), 2 SIEM
  signals, no workspace grants, no dashboards, notebooks, SLOs or catalog
  entries.
- Artemis Insight answers `GET /api/public/artemis/export` with its own key
  (`OBSERVABILITY_EXPORT_KEY` in the deploy host's `.env`); Artemis Insight pulls it
  on start and every 6 hours and only adds rows, so edits made in Artemis Insight
  survive. Grants need `ARTEMIS_OBSERVABILITY_IMPORT_TEAM_MAP` (none exist yet).
- Query access: client certificate `CN=console-query` (Artemis CA, key in
  `work/runtime-tls/`), allowed by the hub's `artemis-query-proxy` ConfigMap
  beside `CN=console-query` (applied and reloaded 2026-11-13, no
  restart; source copy `live-cm.json` updated). The edge needed no change.
- console-dev: variable group `vg-console-observability` (id 871; the
  certificate and the export key), turned into Secret `console-observability`
  by the dev deploy; `values-dev.yaml` switches the module on.
- Verified (Artemis Insight-V2-Dev build 1623407): module on, all three leases held,
  first import added 5 workspaces, 6 projects, 6 monitors and 2 signals; the
  hub proxy logged no 403 while Artemis Insight's monitors read each minute. Not
  checked in a browser: console-dev is not reachable from outside its
  network, and signing in there is the user's.
- Still with Artemis Insight: the control plane (S5) and everything outside
  APM and Infrastructure, which Artemis Insight builds but hides.

**S1. Backend.**
- `internal/artemis` moves into Artemis Insight as `internal/observability`: the pure
  query and analysis code unchanged, the dependencies above behind ports.
- Routes under `/api/v1/observability/*`.
- Tables as Artemis Insight migrations (22 `observability_*` tables).
- The four runners need a lease, so only one replica runs them: monitors,
  SIEM, notify, and the hub/agent control answers.
- The tests come along, including `TestLiveQueries` and
  `TestNothingIsSentUnlessBothLocksAreOpen`.

**S2. Web.**
- The views, `domain/observability*` and the kit move, restyled to Artemis Insight's
  tokens.
- One visibility list decides which groups show: **APM** (Software Catalog,
  Service Map, Traces, Error Tracking, Profiling, Deployments, SLO) and
  **Infrastructure** (Hosts, Processes, Containers, Kubernetes, Network),
  plus the service, endpoint, trace and pod pages they open.
- Home, Monitors, Events, Logs, Metrics, Digital Experience, Security and
  Integrations are built but hidden. A link into a hidden view says so; it
  never shows an error.
- Manage Observability (agents, clusters, namespaces, hub settings) and
  Agent Install stay on Artemis Insight until S5.

**S3. Data.**
- Copy the user-made rows: grants, catalog, SLO targets, saved views,
  notebooks, dashboards, issue status, monitors, SIEM signals.
- Run the copy once, then again just before cutover. The copy is idempotent.
- Artemis Insight stays the single writer of anything agents read (agent clusters,
  enrollment tokens, hub settings) until S5.

**S4. Parallel run.**
- Both apps answer the same workspaces. Compare page answers
  (`TestLiveQueries` against both).
- Teams try Artemis Insight; Artemis Insight stays the official one.

**S5. Control-plane move.**
- The edge's `/agent/{enroll,renew,control}` and the hub's
  `ARTEMIS_HUB_CONTROL_URL` move to Artemis Insight.
- Enrollment tokens and signing material move with them, in OpenBao.
- **Rollback:** put the upstream back.

**S6. Retire on Artemis Insight.** Done 2026-11-13 (steps 1–3, status at the top).
- The menu entry links to Artemis Insight for a while, then the module is removed.
- Its tables stay (Artemis Insight migrations are additive and never drop).

## Order and dependencies

```
H0 → H1 → H2 (≥15 days) → H3 → H4
S0 → S1 → S2 → S3 → S4 → S5 → S6
          S4 production needs Artemis Insight F1 (auth, roles, teams)
          S5 after H3 (the hub-control URL is set on the new hub)
```

## Risks

- Longhorn with two storage nodes keeps two replicas. A third node with disk
  would let a volume survive two failures. Longhorn's own pods (manager, CSI)
  run on every node unless they are restricted to the storage nodes.
- Artemis Insight k3s is shared with the on-prem LLM and other workloads; the hub
  must have requests/limits so it never starves `dgx02` or the masters.
- Two apps writing monitor states and SIEM signals in parallel produce two
  timelines; notifications are off, so nobody is told twice.
- The isolation boundary moves with the code: Artemis Insight must enforce workspace
  grants before any non-admin user sees the module.
