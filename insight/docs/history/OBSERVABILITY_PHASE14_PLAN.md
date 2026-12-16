# Observability phase 14: one place that says what is wrong

Status: **approved** 2026-11-10 (product owner: "Setuju, mulai 14.0"). **14.0, 14.1,
14.2 and 14.3 shipped 2026-11-10** (flow RTT left out); each phase is reported on its own. 14.4 (notifications) waits for the
product owner's word, as agreed on 2026-11-02.

## Goal

Phase 13 made every entity explain itself, but only after someone opened it.
Phase 14 answers the question before the click: *what is wrong in this
workspace right now, how bad is it, and what changed?* It also shows more of
what the agents already send, tidies the menu, and then adds what the agent
does not collect yet.

## What the code does today (evaluation, 2026-11-10)

- A workspace opens on Software Catalog. Findings exist per pod, host,
  workload, error, event, monitor and CVE, each on its own page.
- 21 monitor templates are evaluated each minute; nothing notifies anyone.
- 9 navigation groups, about 35 views; several are pairs of the same thing
  (Host Map / Hosts, Container Map / Containers / Kubernetes, RUM / RUM
  Explorer, Database / Query Metrics, Event Stream / Watchdog).
- Of about 470 metric names in the agent's source, about 340 are not named in
  `internal/artemis` (a rough name match; part of them are exporter internals).
  Unused and useful: HPA status, PodDisruptionBudgets, init containers, memory
  and IO pressure (PSI), conntrack, disk latency, long PostgreSQL transactions,
  certificate expiry from probes, TCP retransmits per connection.

## Phases

### 14.0 Home: what needs attention

A new first view per workspace (`view=home`, the default when the address names
no view; a link that names a service still opens it over Software Catalog).

- Route `health?cluster&project&range`. core-api reads the pages it already
  has, in parallel, and joins them in `artemis.BuildHealth`: monitors, SLO burn,
  service error rate, new errors, Watchdog anomalies, failing containers,
  deployments and controllers short of replicas, nodes, volumes, hosts,
  synthetic checks and security signals.
- **One issue per entity.** Signals about the same service, workload, node,
  volume or check are one row, ranked by severity, then by how many
  independent sources agree, then by how recently it started.
- **What changed.** Releases and Kubernetes events of that entity from the
  hour before the issue started.
- **Honest about gaps.** A source that cannot be read is listed as not read,
  never as healthy. The page says what was checked ("14 services, 212 pods,
  9 hosts, 12 monitors").
- Explanations reuse phase 13's rules (`explainMonitor`, `explainAnomaly`,
  `explainWaiting`, `explainEvent`); every name is an `EntityLink`.
- Security signals appear only for a session with `observability:siem`.
- No new table, no new query language from the page, no schema change.

### 14.1 Use what the agent already sends

New findings and monitor templates from metrics that are collected and not
shown: HPA at its maximum, a PodDisruptionBudget that blocks, failing init
containers, memory and IO pressure, conntrack near its limit, slow disks, long
transactions, certificates about to expire, retransmits on Flows.

Shipped 2026-11-10: init containers, PodDisruptionBudgets, memory and IO
pressure, conntrack, disk busy and Flows retransmits (certificate expiry was
already on Home from 14.0). HPA and long transactions were first thought
missing (an instant query saw no reporting cluster with them); the agent does
send both, so they shipped hub-side as 14.3a.

### 14.2 Menu

Pairs become tabs of one item, Universal Services joins Software Catalog, Add
Tracing stays an action on a service. Issue counts beside group names. Empty
states say which of three it is: no data, not collected, no access. Old view
ids keep opening (`MOVED_VIEWS`).

Shipped 2026-11-10 (`domain/observabilityNav.ts`); Add Tracing is reachable
by address, ⌘K and the service page.

### 14.3 New agent capabilities (repository `artemis-sensor`)

Candidates, each checked in the agent before it is promised and kept inside the
resource budget: RTT and failed connections per flow, DNS errors and latency per
workload, runtime metrics (GC, heap, threads), the process an OOM kill took per
container. 14.3a (shipped 2026-11-10, no agent release): HPA status and long
PostgreSQL transactions, which the agent already sends. 14.3b (agent release):
per-container OOM counts from cgroup `memory.events` and the killed process,
DNS response codes and timeouts, failed connects per flow. Built 2026-11-10:
agent 3875a3e (image v0.15.4-shadow.1, not released) and the Artemis Insight
pages that read it (shipped, empty until a cluster runs 0.15.5). Released
2026-11-10 as agent 0.15.5 (product owner chose a straight release; artemis-sensor
2e71d5c, chart 0.15.5): all four clusters rolled in 15 minutes, HTTP capture on
everywhere (the changed probe loaded on every kernel), node agents no heavier. Flow RTT
is left out: it needs a new kernel probe. A `vX.Y.Z` release restarts every auto-update cluster's agents.

### 14.4 Notifications

Phase 2 of the alerting plan approved on 2026-11-02: Teams through n8n, warn to
the team's group, critical to the group and a DM to whoever is on standby.

Built 2026-11-10 **switched off**, at the product owner's request ("jangan
dikirim dulu, ada tambahan alert switch"): an admin switch and a server lock,
both off. Alerts are held and listed; nothing is sent, and the n8n workflow
exists only as a file. Turning it on is the product owner's call.

## Order

14.0, 14.1, 14.2, 14.3. 14.4 when the product owner says so.
