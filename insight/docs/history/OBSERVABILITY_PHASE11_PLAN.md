# Observability phase 11 — closing the gaps to Datadog

Status: **done** (written 2026-10-24, finished 2026-10-26). 11.0–11.8 shipped; network flows and Kubernetes events run on lab-k3s only, other clusters need the two exporters applied.

Phases 10.0–10.6 rebuilt the Observability menu after Datadog. An evaluation
of all 31 views on live data (2026-10-24) found the gaps below. Same rules as
phase 10: structure, behaviour and abilities follow Datadog; colours stay
Artemis Insight tokens; every query stays workspace-scoped and built in
`internal/artemis`; no hostnames, IPs or raw errors on a page; schema changes
are additive and mirrored in `init_db.py`; each phase is pushed and reported
on its own.

Out of scope, as before: monitors/alerts, GlitchTip, the process list (needs
the agent), CI Visibility and Network Devices (removed 2026-10-24 at the
product owner's request).

## Phases, in order of how visible the difference is

### 11.0 Remove duplicate views

In Datadog these are tabs inside the explorers, which ours already have.

- Delete the **Trace Analytics** view (Trace Explorer has Timeseries/Top
  List/Table).
- Delete **Logs › Patterns** and **Logs › Analytics** (Log Explorer has the
  Patterns and Timeseries/Top List tabs).
- Old links (`view=trace-analytics`, `patterns`, `log-analytics`) open the
  matching explorer tab instead of Services.
- Check saved views made on those pages still load in the explorer.

### 11.1 Sparklines in tables

Datadog's tables show a small trend per row; ours show a number only.

- Services: requests, error rate, p95 per row.
- Containers and Synthetics: CPU/memory, and an uptime bar per check.
- Error Tracking: the trend column becomes a real bar series per issue (the
  data is already in `points`).
- One shared `Sparkline` component in `observabilityShared.tsx`; series come
  in the existing responses where possible, otherwise one batched range query
  per table (never one query per row).

### 11.2 Software Catalog

- Merge **Services**, **Service Catalog** and **Scorecards** into one
  Software Catalog with tabs (Performance, Ownership, Scorecards), like
  Datadog's.
- Keep the edit rights the catalog has today (admin/leader).

### 11.3 Profiling and Host Map layout

- Profiling: flame graph first and full width, with a profile-type picker
  (CPU, alloc, heap, wall where Pyroscope has them), a top-functions table
  beside it, and **compare** two time ranges (diff flame graph). The CPU line
  chart moves below.
- Host Map: hexagon size scales to fill the area, so a workspace with one or
  two hosts no longer shows a lone small hexagon; same for Container Map
  groups.

### 11.4 RUM summary and naming

- RUM page becomes Datadog's summary: sessions and page views over time, top
  pages, top errors, failed requests, Web Vitals trend (not only tiles),
  browser/OS breakdown.
- Rename **Sessions & Pages** to **RUM Explorer**.

### 11.5 Event Explorer

- Event Stream gets Datadog's explorer layout: facets (source, type,
  namespace, service), search syntax, a timeseries of event counts, and an
  event side panel.
- Sources: Kubernetes events and deployments the workspace already has.
  Kubernetes Event objects arrive through `deploy/artemis/k8s-events-exporter`
  (done 2026-10-26, lab-k3s).

### 11.6 Metrics Summary and dashboard list

- **Metrics Summary**: every metric the workspace sends, with type, tags
  (label names), cardinality and last seen; opens in Metrics Explorer.
- Dashboard list with favourites and search.
- Out-of-the-box dashboards per integration that the workspace actually has
  (PostgreSQL, Redis, RabbitMQ, Kafka, Kubernetes), built from the existing
  widget types and read-only until duplicated.

### 11.7 Network flows

**Done (2026-10-26), on lab-k3s:** the plan below was approved with a
separate exporter, which landed as its own Deployment rather than a container
in `artemis-pixie`. The agent's Alloy already scrapes annotated pods, so
neither the Helm release nor `artemis-pixie` had to change.
See `deploy/artemis/pixie-flows-exporter/README.md`. The original plan
follows for the record.

#### What is there now (read-only inspection, 2026-10-26)

- The Pixie metrics do **not** come from the hub. They come from the
  `http-metrics` container (image `platform/scheduler:v0.1.7`, PxL
  query built into the image) in Deployment `artemis-pixie`, namespace
  `unified-agent`, Helm release `unified-agent` (chart 0.9.6, revision 25,
  strategy Recreate, 1 replica), next to Pixie's own query-broker.
- The agent's Alloy scrapes it at
  `artemis-pixie-exporter.unified-agent.svc:18600/pixie-metrics` every 30 s
  and forwards to the hub; the hub stores whatever arrives. No hub change is
  needed.
- It exports only `unified_pixie_http_requests_30s` and
  `unified_pixie_http_latency_mean_seconds_30s` per pod.
- The `scheduler` source is not in `unified-agent-poc`, on this Mac or on
  jump2; only the image is.

#### Change, step by step

1. **Exporter (agent side).** Add a second PxL query to the `scheduler`
   exporter over Pixie's `conn_stats`, every 30 s, grouped by local pod and
   remote end, exported as
   `unified_pixie_conn_bytes_sent_30s` / `…_bytes_recv_30s` /
   `…_conns_open` with labels `pod`, `namespace`, `remote_pod`,
   `remote_namespace`, `remote_service`, `direction`.
   Remote addresses outside the cluster are folded into
   `remote_service="external"`: no IP leaves the exporter. Cap at the top 500
   pairs per scrape so cardinality stays bounded.
   - Needs the `scheduler` source. If it can't be found, the alternative is a
     small exporter of our own as a third container in the same pod
     (port 18601, same certificates) plus one extra Alloy scrape block. That
     means more parts but leaves the existing exporter untouched.
2. **Agent chart.** New image tag in the chart (0.9.7). Roll out on
   `lab-k3s` only, with `helm upgrade` of `unified-agent`. `artemis-pixie`
   restarts (Recreate): the Pixie HTTP metrics pause for about a minute;
   nothing else in the agent or the hub restarts.
3. **Check.** Series count in Prometheus, no IP-looking label values,
   exporter memory under its 128Mi limit, existing
   `unified_pixie_http_*` unchanged.
4. **Artemis Insight.** `artemis.NetworkFlowsOf`: pairs where either end is in
   the workspace (scoped like `pixieInPods`). The Network page gets a
   Flows tab (source → destination, bytes in/out, connections, facets by
   namespace/service, "external" as one node) and a flow map. Per-pod
   traffic stays as a tab.
5. **Rollback.** `helm rollback unified-agent 25` brings back the current
   image. The new metrics stop and the Flows tab says there is no data. Hub
   and stored data are untouched.

#### Open questions

- Where the `scheduler` source lives, or whether a separate exporter
  (option in step 1) is preferred.
- Whether retransmits are wanted too. They come from Pixie's `tcp_stats`,
  a second query.

### 11.8 Database query metrics

- Datadog DBM's Query Metrics list: every normalized query sortable by total
  time, average latency, calls and rows, with a sparkline; each row opens the
  existing query panel (samples, waits, explain plan).
- Databases list with a per-host summary.

## How each phase is checked

- Live data: `TestLiveQueries` against the port-forwarded Prometheus, Loki
  and Tempo.
- Unit and handler tests; Postgres integration tests if the schema changes.
- The three Playwright scripts (`observability-ui-browser-check`,
  `observability-browser-check`, `observability-phase8-browser-check`)
  updated for the changed views, plus the 320px overflow probe.
- `gofmt -l .` empty, `go vet`, `npm test`, `typecheck`, `build`, `audit`,
  `pytest`.
- Push to `main` and watch definition 4637; never queue a build by hand.
