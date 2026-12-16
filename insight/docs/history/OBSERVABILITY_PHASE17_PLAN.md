# Observability phase 17: database monitoring, Gatus checks, line of code

Status: **approved** 2026-11-16 (product owner: "Di demo-shop aja, ok"). Decided by the product owner on 2026-11-16:
Gatus is the probe engine, a read-only git PAT is allowed, and all three
databases are in scope (PostgreSQL, MySQL, SQL Server), checks are created
from the UI (17.1b), an existing Gatus can be connected (17.1c, the product
owner adds its URL), APM is turned on from Manage Observability with the
language detected per workload (17.0a), its pilot is DemoShop, and the write
access 17.0a needs is accepted. Each
sub-phase ships and is reported on its own. An agent `vX.Y.Z` release and
any change on a database server (extension, grant, setting) still need the
product owner's word, and the second also needs the DBA's.

## Goal

Three Datadog-like abilities, under our own names:

1. **Database Monitoring.** From "this endpoint is slow" to the query, its
   plan, what it waited on and what blocked it.
2. **Uptime Checks on Gatus.** Checks with conditions on the body and the
   response time, DNS, ICMP and SSH checks, run from PDC and DRC.
3. **Line of code.** An error frame or slow span opens the file and line in
   git at the commit that was running, with the lines around it shown inline.

## What the code does today (evaluation, 2026-11-16)

**Database (agent 0.16.13, `crates/agent/src/cluster/postgres.rs`).** The agent
reads PostgreSQL directly with a read-only user. It produces postgres_exporter
metrics (database, locks, replication, bgwriter, stat_database, user tables,
`pg_stat_statements_*`, long-running transactions) and `source="dbo"` logs
(query samples, wait events, schema, EXPLAIN plans). The hub's
`artemis/dbm.go` serves a query page (samples, waits, latest plan), and
`db_query_services.go` joins a query to services by matching statement text
on spans. Gaps:
- PostgreSQL only. No MySQL or SQL Server.
- No time series per query in the UI (calls, latency, rows over time), even
  though `pg_stat_statements_*` is already collected.
- No blocking tree (who blocks whom), connection breakdown or replication
  page. No alert when a query's plan or latency regresses.
- The query↔trace join is by text pattern, so it is approximate.

**Synthetics (agent `cluster/synthetics.rs`).** The agent probes HTTP, TCP and
TLS itself with blackbox_exporter's names (`probe_success`,
`probe_duration_seconds`, `probe_http_status_code`,
`probe_ssl_earliest_cert_expiry`), from a JSON file. The hub reads them in
`integrations.go` (the Uptime Checks page). Gaps: no condition on the body or
JSON field, no DNS, ICMP or SSH checks, one location only, and checks are
defined in a file, not from the UI.

**Line of code.** `domain/observabilityStack.ts` (phase 13.2) parses stacks for
seven languages, marks in-app frames and picks the culprit. R8 mapping exists
for Android (`mobile_r8.go`). Gaps: no span or pod carries the commit or the
repository, so a frame cannot link to git. No web sourcemaps. Spans do not
carry `code.*` attributes.

## Phases

### 17.0a APM auto-instrumentation, turned on per namespace from Manage Observability

App teams change neither code nor image. The tracer is OpenTelemetry's own
zero-code instrumentation (Java, Node.js, Python, .NET; Go is eBPF-based and
beta), maintained upstream, so we keep no per-library code; our work is
version bumps and defaults. This replaces the five manual steps of the APM SDK
pilot.

- **In the cluster (as built, agent chart 0.17.0).** No OpenTelemetry
  Operator: `artemis-control` runs its own mutating webhook in an `apm`
  container (`apm.enabled`, off by default; certificate made by the chart and
  kept across upgrades). It injects the upstream autoinstrumentation images
  (Java 2.33.1, Node.js 0.83.0, Python 0.66b2, .NET 1.19.0, mirrored to the
  public `registry.example.com/artemis` project) with an init container: exporter at
  the node's intake (`:34318`, http/protobuf), traces only, and the
  `artemis.example.com/instrumentation: sdk` label so the agent drops its eBPF
  spans for those pods (no double counting). One webhook instead of two means
  no ordering problem and no CRDs. Contract: artemis-sensor `docs/apm.md`.
- **Language per workload, detected.** A namespace has one switch, APM on
  or off; most namespaces mix languages, so the language is not chosen per
  namespace. The node agent already reads `/proc` for its process list; it
  adds each container's runtime (`java`, `node`, `python`, `dotnet`, a Go
  binary) from the process name and executable, reported per owner
  (Deployment, StatefulSet, DaemonSet, CronJob). Pods with no known runtime
  (redis, nginx, sidecars) are left alone.
- **From the UI.** Manage Observability › Clusters › **APM**: one row per
  namespace (on/off) and, under it, one row per workload with the detected
  language and an override (another language, or off). Saving raises the
  policy's revision, like the Namespaces dialog.
- **Applied by `artemis-control` at pod creation.** The webhook only sees pods
  of namespaces that are on (it keeps its `namespaceSelector` to that list;
  AKS adds two expressions of its own, which are kept). For each pod it
  injects the workload's language (override first, else detected). Nothing is
  written into a Deployment's template, so no restart is triggered by saving,
  and a team's Helm or GitOps tool has nothing to undo or fight over. It fails
  open (`failurePolicy: Ignore`, 3 s), so an outage never blocks a pod.
- **A new workload** has no detected language on its first pod: it runs
  uninstrumented, the agent detects it, and its next pod is instrumented. The
  row says "detected Java, waits for a restart". An override set before the
  first deploy instruments it from the start.
- **Restart.** Injection happens when a pod is created. The row shows how many
  pods run instrumented and how many wait for a restart; **Restart now**
  (admin, with confirmation) does a rollout restart of that namespace's
  Deployments and StatefulSets. Otherwise the next deploy picks it up.
- **Reported back.** Per workload: instrumented pods, pods waiting for a
  restart, a language that sends no spans after an hour (a wrong override),
  and the intake volume.
- **The commit for 17.0.** The same `Instrumentation` resource reads the
  pod's `artemis.example.com/commit` and `artemis.example.com/repository` annotations into
  `vcs.*` resource attributes.
- **A pod that already has a tracer is not injected.** The webhook skips a
  pod that carries `artemis.example.com/instrumentation: sdk`, any `OTEL_*`
  exporter env, a `-javaagent` in `JAVA_TOOL_OPTIONS`/`JAVA_OPTS`, or
  `DD_*` tracer env, and the page says which tracer it found. Two tracers in
  one process double the spans at best and break the start at worst.
  A Datadog tracer is not replaced by OTel; it is kept and pointed at the
  agent (17.0b). The product owner first ruled Datadog pods out, then
  withdrew that rule the same day (2026-11-16).
- **Pilot: DemoShop** (cluster `tso-demo-shopv2-aks-dev`, product owner
  2026-11-16). What it runs today (read on 2026-11-16):
  - `demo-shopv2-microsvc-sit` and `demo-shopv2-microfe-sit`: most workloads
    already send OTel spans to the agent (manual SDK, label `sdk`): 9 backend
    and 15 frontend. Not instrumented: `be-shop-proxy`, `fe-user-management`,
    nginx `hybris-legacy-proxy`, Solr and ZooKeeper.
  - `demo-shop-microsvc-sit` (11 Java services) and `fe-shopm`,
    `fe-cms-shopm` (.NET / Node.js): **dd-trace baked into the image**
    (`JAVA_OPTS=-javaagent:/app/dd-java-agent.jar`, `DD_DOTNET_TRACER_HOME`),
    sending to `datadog-agent.datadog.svc`, which no longer exists (the
    `datadog` namespace is stuck terminating). Their traces are lost today.
  - Solr and ZooKeeper are Java but not the team's code. Auto mode instruments
    only images from the cluster's own registries
    (`exampleacr.azurecr.io`); others need an explicit override.
  - Gatekeeper constraints are all `dryrun`, so they do not block injection.
    The leftover `datadog-webhook` matches only pods labelled
    `admission.datadoghq.com/enabled=true` and fails open.

- **Pilot result (2026-11-16, DemoShop, agent `v0.17.0-shadow.3`).** In a
  scratch namespace: a JDK workload was injected (`inject-java`, spans in
  Tempo as `javaapp`, `GET /`); a pod with `DD_AGENT_HOST` was pointed at the
  node (`datadog`, its v0.4 trace in Tempo with cluster, namespace,
  Deployment and pod); the report and **Restart now** worked; namespace
  removed afterwards. Two fixes came out of it: the images moved to a public
  project (app pods have no pull secret), and the selector keeps AKS's
  expressions. DemoShop's controller checks in to the production core-api,
  so the page drives it only after the hub change reaches production.

### 17.0b Datadog tracers keep working, into Artemis (agent release)

Workloads with dd-trace baked into the image (DemoShop v1: 11 Java services,
`fe-shopm`, `fe-cms-shopm`) send to a `datadog-agent` that no longer exists.
Instead of a second tracer in the same process:

- **Datadog trace intake on the node agent**, port 8126 on the node IP:
  dd-trace's `/v0.4/traces` and `/v0.5/traces` (msgpack), converted to the
  same spans as the OTLP intake (service, resource, error, `_dd.*` meta,
  span links), with the pod's Kubernetes metadata. `/info` answers so the
  tracer enables its features. Stats (`/v0.6/stats`) and profiles are
  accepted and dropped at first.
- **Pointing the tracer at it.** The `artemis-control` webhook, for a pod in
  an APM-on namespace that has a Datadog tracer, sets `DD_AGENT_HOST` to the
  node IP (from `status.hostIP`) and labels the pod
  `artemis.example.com/instrumentation: sdk`. Nothing else in the pod changes;
  the tracer, its sampling and `DD_DBM_PROPAGATION_MODE` stay as the team set
  them.
- **DBM bonus.** `DD_DBM_PROPAGATION_MODE=full` already puts the trace
  context into each SQL statement's comment, which gives 17.3 its exact
  query↔trace join for these services.
- The page lists such workloads as "Datadog tracer → Artemis".

### 17.0 Line of code (hub, chart and pipeline; no agent release)

Same model as Datadog: the tracer runs inside the code (dd-trace there, the
OpenTelemetry SDK of the APM SDK pilot here), and the commit and repository
are injected at build or deploy time (`DD_GIT_COMMIT_SHA` and
`DD_GIT_REPOSITORY_URL` there, `vcs.*` resource attributes here); the
application's own code does not change. A frame needs a stack trace, which
comes from an SDK span's exception event or from an error log. eBPF spans
alone carry no stack, so a service without the SDK and without stack traces
in its logs gets the commit on its deployments but no line.

- **Commit and repository on every pod.** The `lab.helm` chart adds the
  pod annotations `artemis.example.com/commit` and `artemis.example.com/repository`, and the
  env `OTEL_RESOURCE_ATTRIBUTES=vcs.ref.head.revision=…,vcs.repository.url.full=…`.
  Pipelines 5063/5064 pass `$(Build.SourceVersion)` and
  `$(Build.Repository.Uri)`. Services with an SDK get it on spans. Services
  without one get it from the pod annotation, which the agent already reads
  with the pod's tags. *If it does not, this becomes one small agent change in
  17.0b.*
  *Built 2026-11-16 (lab.pipeline `9119070`):* the chart already takes
  `podAnnotations` per workload, so the shared chart is unchanged. The dev and
  production deploy templates check out console at the run's version
  (depth 1) and pass both annotations with `--set-string`; a commit that is not
  40 hex or a URL that is not https is skipped with a warning, and credentials
  in the remote URL are stripped. Agent `ea5002c` reads them (17.0b). The env
  for SDK services is left to each team's values, since the shared chart's
  `env` list cannot be appended to from `--set`.
- **Link builder.** `artemis.SourceLink(repo, commit, path, line)` →
  `https://tfs.example.com/<collection>/<project>/_git/<repo>?path=/<file>&version=GC<sha>&line=<n>&lineEnd=<n>&lineStartColumn=1&lineEndColumn=1&_a=contents`.
  The link is only shown for in-app frames and only when the commit is known.
  It is never guessed from `main`.
- **Path mapping per service.** Strip the container prefix (`/app/`, `/src/`,
  `/usr/src/app/`) or turn a Java package into `src/main/java/...`. The
  default rules work for most services; a service can override them in its
  catalog entry.
- **Code shown inline (opt-in).** core-api reads the file at that commit via
  the git REST API (`_apis/git/repositories/{repo}/items?path=&versionDescriptor.versionType=commit&versionDescriptor.version=<sha>`)
  with a read-only PAT kept in a Secret. It returns ±5 lines and caches by
  (repo, sha, path) because a commit never changes. Without the PAT, the page
  shows the link only.
- **Where it shows.** Error Inbox frames, the error's culprit line, and span
  details when the span has `code.filepath`/`code.lineno`.
- **Web sourcemaps** (17.0c, separate): a pipeline step uploads `*.map` per
  release, and the RUM error page maps minified frames back the same way
  R8 does for Android.

- **Built (2026-11-16).** core-api: `artemis.SourceOf` reads `vcs.*` (and a
  Datadog tracer's `git.*`) from the failing span into the issue's `source`;
  `GET /observability/source` places a frame in its repository at that
  commit. Hosts: `ARTEMIS_SOURCE_HOSTS` (default `tfs.example.com`); any
  other host, `http`, credentials in the URL or a non-`_git` path is refused,
  because span attributes are the application's to write. With
  `ARTEMIS_SOURCE_TOKEN` (or `_FILE`; a PAT with Code: Read only) the
  repository's tree at the commit is searched for the frame's path (container
  prefixes and Java packages handled; a monorepo's prefix is found by suffix)
  and ±5 lines are returned; trees and files are cached by commit. Verified
  against git on console itself. Without the token the page links a
  guessed path and says so. Web: the culprit frame shows its code, each
  application frame has **Code**, in Error Inbox and the trace's Errors tab.
  Agent (`ea5002c`, next release): the APM webhook passes the pod annotations
  `artemis.example.com/commit|repository` to the tracer (`OTEL_RESOURCE_ATTRIBUTES` or
  `DD_GIT_*`); the Datadog intake turns `_dd.git.*` into `vcs.*`.
  **Still open:** the deploy chart and pipelines setting those annotations
  (and the env for SDK services), and the token Secret on the deployment.

### 17.1 Uptime Checks on Gatus

**Decided: Gatus runs the checks.** The agent already probes, so to avoid two
sources of truth the agent scrapes Gatus and keeps the names the UI reads.
Pages, monitors and Home do not change.

- **Deploy.** Gatus via its Helm chart in namespace `console-synthetics`, one
  instance at PDC and one at DRC (`location` label), with storage in the
  existing PostgreSQL so history survives restarts. Gatus's own alerting is
  off; Artemis Insight monitors alert.
- **Config per workspace.** Gatus `group` = `<cluster>/<project>`, so the
  workspace labels match the rest of Artemis Insight. The config is a ConfigMap
  rendered from a check list.
- **Metrics in.** The agent's scrape (or a recording rule) maps Gatus metrics
  to the existing names: success → `probe_success`, duration →
  `probe_duration_seconds`, certificate expiry →
  `probe_ssl_earliest_cert_expiry`, plus `location` and `check_type`. The exact
  Gatus metric names and labels are read from the deployed version's
  `/metrics` before the mapping is written, not assumed.
- **UI.** Uptime Checks gets a location column ("down from PDC only" vs
  "down everywhere"), the check type, and the failing condition text (for
  example `[BODY].status == UP` failed).
- **17.1b Checks from the UI.** "New check" on Uptime Checks writes
  the check list, core-api renders the Gatus ConfigMap, and Gatus reloads it.
  Only a session with `observability:admin` can add checks. Targets are
  checked against an allow-list so a check cannot be used to scan the
  internal network.
- **17.1c Connect an existing Gatus.** A Gatus that a team already runs (one
  already sends alerts to Artemis Insight through the `gatus` webhook,
  `console/normalize.go`) is added under Integrations with its URL, an
  optional token and the workspace it belongs to. core-api reads it
  read-only: its endpoint statuses API for the check list, results and
  conditions, and its `/metrics` when exposed, mapped to the same names as
  above with `source="external"`. These checks show on Uptime Checks with an
  "External Gatus" badge and cannot be edited from Artemis Insight, because that
  Gatus's config is owned by its team. An **Import** action copies a check
  into the managed Gatus, after which it can be edited and the team can
  remove it from theirs. A webhook alert from that Gatus ("<name> is down")
  links to its check. The API paths and fields are read from the connected
  version, not assumed. Its URL goes through the same allow-list as 17.1b.
- **Not in Gatus:** browser and multi-step tests. If needed later, Playwright
  as a CronJob that pushes the same metric names (17.1d, not planned now).
- **Rollback:** the agent's own probes stay available behind a flag until
  Gatus has run for a week on dev.
- **Built (2026-11-16).**
  - *Deploy.* Chart `console-gatus` 0.1.0 (artemis-sensor
    `deploy/console-gatus-0.1.0`), Gatus v5.38.0 pinned by digest, release
    `console-gatus` in `console-synthetics` on the hub cluster:
    `gatus-pdc` / `gatus-drc`, pinned by `topology.kubernetes.io/zone`. Each
    writes to its own database on the shared `console-postgres` (`gatus_pdc`,
    `gatus_drc`, role `gatus`; DSNs in Secret `gatus-postgres`, made out of
    band), because Gatus keys results by endpoint and two sites in one
    database would overwrite each other. Config is a directory: `config.yaml`
    (chart: storage, the managed checks) and `user.yaml` (ConfigMap
    `gatus-user-checks`, written by hub-control); Gatus reloads both itself.
    Checks with `external: true` (public internet, e.g. shop.example.com) go
    through `proxy.example.com:8080`.
  - *Metrics in.* Hub chart 1.6.20 adds `prometheus.extraScrapeConfigs`;
    `hub-scrape-values.yaml` makes the hub vmagent scrape both sites and
    relabel, as read from Gatus v5.38.0's `/metrics`:
    `gatus_results_endpoint_success` → `probe_success`,
    `_duration_seconds` → `probe_duration_seconds`,
    `_certificate_expiration_seconds` → `probe_ssl_cert_expires_in_seconds`
    (seconds left, not a timestamp: the page reads both),
    `_code_total` → `probe_http_responses_total`; `group` → `cluster`
    (+ `project` after `/`), `name` "<check> | <target>" → `probe`,
    `probe_target`; `type` → `probe_module` (lowercase); the scrape target →
    `location`; `source="gatus"`.
  - *UI.* Uptime Checks: a Sites column (PDC/DRC) and "down from PDC only" /
    "down everywhere", the failed condition and error per site (core-api
    reads each site's `/api/v1/endpoints/statuses?pageSize=1`, cached a
    minute, `ARTEMIS_GATUS_URLS`), the HTTP code from the code counter, and a
    Managed / External Gatus badge.
  - *17.1b.* `POST/DELETE /api/v1/observability/synthetic-checks`
    (administrators): fields, not YAML (name, URL, interval, response time,
    status class, certificate days). Targets pass
    `ARTEMIS_SYNTHETICS_ALLOWED_HOSTS` (default `.example.com,.shop.example.com`):
    host names only, no address, ports 80/443/8080/8443; hosts outside
    `ARTEMIS_SYNTHETICS_DIRECT_HOSTS` (default `.example.com`) use the proxy.
    The list rides the hub-control answer (`synthetic_checks` + revision);
    hub-control (agent 0.17.7, `ARTEMIS_SYNTHETICS_CONFIGMAP`) checks every
    field again and renders `user.yaml`, so core-api needs no write access
    to the cluster. Manage checks shows whether the hub applied the list.
  - *17.1c.* `POST/DELETE …/synthetic-checks/gatus`: a team's Gatus with its
    URL (same allow-list), optional token (sealed with `ENCRYPTION_KEY`,
    never returned) and optional groups, under the open workspace. Its
    statuses (20 results per check, for the uptime figure) show read only
    with an External Gatus badge; Import opens New check filled from the
    check's conditions. `lab-gatus.example.com` (v5, 294 checks, no
    token) answers this API. Metrics of an external Gatus are not scraped:
    its own Gatus keeps the history.

### 17.2 Database Monitoring, from data we already collect (hub only)

- **Query Metrics over time.** Per `queryid`: calls/s, mean and p-latency
  (from `pg_stat_statements_seconds_total`/`calls_total`), rows, block read and
  write time, as charts on the query page and as a sortable list ("top by
  total time", "top by calls", "top by mean").
- **Blocking and connections.** From the `pg_locks_count` and activity series
  plus the dbo samples: connections by state (active, idle in transaction,
  waiting), the longest transactions and the blocking wait events.
- **Replication and size.** Lag, the last replay, table and index size,
  dead tuples and the last vacuum.
- **Monitors.** New templates: query p-latency up N× against last week, a
  new plan for a top query, idle in transaction > 5 min, replication lag,
  connections near `max_connections`.
- **Home.** These findings join Home's "what needs attention" as one row per
  database.

**Built (2026-11-16), checked on the demo-shop-dev DBM lab** (`artemis-dbm-lab`,
PostgreSQL 16 with pgbench, slow joins, a lock holder and an idle
transaction):

- `GET /observability/db-instance?instance=` (hub `artemis/dbm_instance.go`):
  client sessions by state, user, application and database with the longest
  transaction; active sessions by wait over time and top waits as average
  active sessions (no wait event = CPU); tables by size with index size,
  dead rows, last vacuum and seq/index scans/s; replication; TPS. Shown in
  the PostgreSQL panel (web `ObservabilityDbmInstance.tsx`).
- The query page has Datadog's per-query charts: calls/s, average latency,
  busy ms/s, rows per call, disk read ms/s (`QueryDetail.metrics`).
- Plan history: a week of the agent's plans grouped by shape (estimates left
  out), each with first and last seen and its estimated total (the sum of
  the nodes' own costs). The current plan opens beside an older one with the
  cost change. On the lab, turning off parallel scans on `orders` at 08:33
  showed as a new plan 1.2× as costly from that minute.
- Setup check (agent 0.17.2): the agent's hourly checks with the SQL that
  fixes each failing one.
- Monitors: idle in transaction, sessions waiting on a lock, connections
  against `max_connections`, replica lag, deadlocks and dead rows, next to
  the existing longest-transaction template; each checked against the lab.
- APM to DBM: a database span's SQL tab names the normalized query it ran
  and opens the query page (`/observability/db-query-match`; the browser
  sends only the trace and span ids). The other way, "Run by" on the query
  page, was there already.
- Home: one row per database for down, long transactions, blocked sessions, connections near the limit and deadlocks (`healthBuilder.databases`), in production.


- **Blocking tree (built, agent 0.17.1).** While a client session is
  blocked the agent writes a snapshot (`op="activity"`, at most every 10 s,
  all lines of a snapshot at one time) of the blocked sessions and their
  holders, idle-in-transaction holders included. The instance page draws the
  latest five as trees, holder on top. `wait_event` lines could not do this:
  they are written when a query ends, stamped with its start. `op` and
  `server_id` are Loki structured metadata, so they filter in the pipeline,
  not in the stream selector. On the lab the tree shows the `pg_sleep`
  transaction holding `pgbench_branches` with pgbench's UPDATEs under it on
  `Lock:transactionid` and `Lock:tuple`.
- **Exact query↔trace join.** Services add sqlcommenter (the OTel SQL
  commenter puts the `traceparent` in a SQL comment). The agent keeps the
  trace id from the sample, and the query page lists the actual traces
  instead of a text match.
  *Built 2026-11-16 (agent 0.18.1, hub):* the agent reads
  `traceparent='00-<trace>-<span>-<flags>'` from the statement before
  literals are redacted (PostgreSQL `pg_stat_activity.query`, MySQL
  `events_statements_history_long.SQL_TEXT`) and adds `trace_id`/`span_id`
  to the `query_sample` line. The query page has a Trace column; a database
  span's SQL tab first looks for a sample of that very span ("seen by the
  database") and only then matches by text. Nothing is turned on in the
  services by us: a team enables it — dd-trace `DD_DBM_PROPAGATION_MODE=full`
  (Datadog's own switch), or the OTel/sqlcommenter option of its driver.
  SQL Server is left out: its samples come from per-plan statistics, which
  hold no per-execution comment (Datadog uses `context_info` there).
- **Settings the DBA turns on, per database:**
  `shared_preload_libraries=pg_stat_statements`, `compute_query_id=on`,
  `track_io_timing=on`, the `pg_monitor` role for the agent's user, and the
  explain function in each schema that should have plans.
- **MySQL (17.3b).** A new agent collector with `performance_schema`
  (`events_statements_summary_by_digest`, current and history statements,
  waits, `EXPLAIN FORMAT=JSON`) plus mysqld_exporter-named metrics. It emits
  the same `dbo` ops so the hub pages work unchanged. DBA: `performance_schema=ON`
  with the statement consumers on, and a user with `PROCESS` and `SELECT` on
  `performance_schema`.
  *Built 2026-11-16:* agent 0.17.4/0.17.5 (`crates/agent/src/cluster/mysql.rs`,
  setup `docs/dbm/mysql-setup.sql`, chart `agent.integrations.mysql`). As in
  Datadog, plans come from `<schema>.explain_statement` created in each
  schema (the monitoring user cannot `USE` an application schema), and table
  sizes from the definer procedure `artemis.table_sizes()`. The agent connects
  without a default schema so its own statements stay out. A digest (64 hex)
  is the query id. Hub: statement counters are unioned with the digest
  counters (labels renamed digest→queryid, schema→datname), so Databases,
  Query Metrics and the query page read both engines; the instance page fills
  from whichever engine reports the instance (`system`), with MySQL setup
  checks; Home rows say `mysql_down` etc. Verified on the lab (`lab-mysql`,
  MySQL 8.4): blocking tree with the `DO sleep` holder, plans, setup checks
  (DigestLength correctly missing at 1024).
- **SQL Server (17.3c).** A new agent collector reading the DMVs
  (`sys.dm_exec_query_stats`, `sys.dm_exec_requests` with `blocking_session_id`,
  `sys.dm_os_wait_stats`, Query Store when it is on) and showplan XML,
  converted to the same plan tree. It emits the same `dbo` ops. DBA: a login
  with `VIEW SERVER STATE` (`VIEW SERVER PERFORMANCE STATE` on 2022+) and
  `VIEW DATABASE STATE`, and Query Store on for the databases in scope.
- The hub's database pages gain an engine field. Wait events and plan
  operators are shown with each engine's own names, not forced into
  PostgreSQL's.
  *Built 2026-11-16:* agent 0.17.6 (`crates/agent/src/cluster/mssql.rs`,
  setup `docs/dbm/sqlserver-setup.sql`: one login with VIEW SERVER STATE,
  VIEW ANY DEFINITION, CONNECT ANY DATABASE; nothing else on the server).
  Plans are the cached showplans (no execution); samples are each query's
  last run from `dm_exec_query_stats`; blocking from `blocking_session_id`
  with sleeping holders included; the query hash (16 hex) is the query id.
  The agent's own statements carry `/* artemis-sensor */` and stay out. Hub:
  a third statement engine in the union, the instance page and Databases
  list read `mssql_*`, SQL Server setup checks, Home rows and four monitor
  templates. Verified on the lab (`lab-mssql`, SQL Server 2022): blocking
  tree with the `WAITFOR` holder, Lock:LCK_M_X waits, plans, setup checks.

### 17.3d Databases added from a form (built 2026-11-16)

Asked by the user: "kasih url db, user dan password, itu auto ke monitor".
Databases › Add database takes engine, host, port, database (MySQL: the
schema), TLS, and either a **monitoring user** the DBA made or an
**administrator** (the agent then creates `artemis_monitor` once from
`docs/dbm/*-setup.sql` with a random password core-api made, and the
administrator's password is deleted when the agent reports the setup done).

- Passwords are sealed to the workspace cluster's agent certificate key
  (ECIES P-256 / HKDF-SHA256 / AES-256-GCM, associated data
  `<cluster>/<id>/<field>`; `artemis/dbseal.go`, agent `src/dbseal.rs`, with a
  cross-language vector). core-api stores only the box and cannot open it,
  so the all-zero `ENCRYPTION_KEY` does not matter here.
- `observability_agent_keys` (public point per cluster, from each control
  check-in) and `observability_managed_databases`; `managed-databases`
  route, admin only; the control answer carries `databases`, the report
  carries per-database `ok` / `error` and a message.
- Agent 0.18.1: the cluster component asks for its list itself on the
  control endpoint (signed, component `databases`), opens the boxes with
  `collector.key`, keeps DSNs in memory only, runs metrics and DBM, sends
  per-database status with its next request, and stops a database's DBM
  thread when it is removed. No Kubernetes object is involved, so clusters
  that update themselves get it with no `helm upgrade` (0.18.0 used a
  ConfigMap and needed one; superseded). core-api must serve the component
  path before the 0.18.1 image is published.
- SQL Server without the TLS switch encrypts but trusts the server's
  certificate (internal servers are usually self-signed).
- A reinstall changes the key: the list says "re-enter password".
- MySQL over TLS is refused until the agent's MySQL client supports it.

## Order and size

| Sub-phase | Where | Needs | Rough size |
|---|---|---|---|
| 17.0a APM auto-instrumentation | agent (runtime detection), agent chart, `artemis-control` webhook, hub, web | agent release, write RBAC | 1.5 weeks |
| 17.0b Datadog trace intake | agent, `artemis-control` webhook | agent release | 1 week |
| 17.0 Line of code | hub, web, `lab.helm`, pipelines | git read-only PAT (only for inline code) | 2–3 days |
| 17.2 DBM from existing data | hub, web | nothing new | 3–4 days |
| 17.1 Gatus | chart, agent scrape mapping, web | namespace, PostgreSQL DB for Gatus | 3–4 days |
| 17.1b checks from UI / 17.1c existing Gatus | hub, web | URL and token of the existing Gatus | 2–3 days each |
| 17.3 DBM new collection (PostgreSQL) | agent, DBA, services | agent release, DBA settings | 1 week |
| 17.3b MySQL / 17.3c SQL Server | agent, hub | agent release, DBA settings per engine | 1–1.5 weeks each |

17.0 and 17.2 need no new infrastructure, so they go first. 17.1 needs
something deployed in the cluster. 17.3 waits on people outside the team.

## Privacy and safety

- Query text stays normalized (no literals). Client addresses are not read.
- Source code shown inline is limited to ±5 lines of in-app frames and only
  to sessions that can see that workspace. The PAT is read-only and scoped to
  the repositories in the catalog.
- Gatus targets from the UI go through an allow-list.

## Validation (each sub-phase)

- Dev first (`development` → pipeline 5063), checked on the DemoShop
  workspace (more data), then DemoApp.
- 17.0: an error from a service deployed after the change links to the right
  line. One deployed before shows no link (no guess).
- 17.1: a check failing on purpose shows down from one location, the condition
  text and a monitor alert. Uptime history survives a Gatus restart.
- 17.2: the top query by total time matches `pg_stat_statements` read by hand.

## Decisions (2026-11-16)

1. Probe engine: **Gatus**.
2. Checks from the UI (17.1b): **yes**. Connecting an existing Gatus
   (17.1c): **yes**.
3. Read-only git PAT for inline code: **allowed**.
4. Databases: **PostgreSQL, MySQL and SQL Server**.
