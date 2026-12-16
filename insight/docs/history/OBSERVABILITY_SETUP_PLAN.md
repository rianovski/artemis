# Observability: one place to add data (Manage Observability › Setup)

Status: **approved 2026-11-17**. Decisions: tab name **Setup**; administrators only;
the old guides (Instrument tab, RUM/Mobile/line-of-code empty-state guides) are
replaced by Setup; DemoShop web RUM is **injected from the chart** for every
frontend (any app first); each phase goes **straight to production**.

## Why

Every way of sending data to Artemis has its own corner today, so a team that
wants "tracing + RUM + DBM for DemoShop" visits five places and nobody can see
what a workspace already has:

| What | Where it lives today |
|---|---|
| Kubernetes / VM agent install | Manage Observability › Workspaces › Add project (Cluster) |
| Cluster settings, updates, namespaces | Manage Observability › Clusters |
| APM auto-instrumentation (webhook, per namespace) | Manage Observability › APM |
| APM by hand (OTel SDK per language, `artemisTracing` chart switch) | Observability › **Instrument** tab (per workspace page) |
| Line of code (commit + repo on spans) | `LineOfCodeGuide` inside Error Inbox / Explorers; `source.*` chart values; `ARTEMIS_SOURCE_TOKEN` in Configurations |
| Web RUM | Workspaces › Add project (Web) for the key; guide only on the empty **RUM** page; `docs/observability/web-rum.md` |
| Mobile RUM (Android / iOS / React Native) | Workspaces › Add project (Mobile); guide only on the empty **Mobile** page |
| Database monitoring (PostgreSQL / MySQL / SQL Server) | Databases tab › Manage databases side panel; DBA steps in `dbm-setup/README.md` |
| Uptime checks, connected Gatus | Uptime tab › New check / Manage checks |
| Azure | Azure tab (administrators) |

## Target

A new first tab **Setup** in Manage Observability. One screen answers
"what can I connect, and what does this workspace already send".

```
Manage Observability
 [Setup] Workspaces  Clusters  APM  Health  Hub
 ┌ Workspace: DemoShop ▾ ──────────────────────────────────────────────┐
 │ Infrastructure   Kubernetes agent ● reporting (2 clusters)  [Open]  │
 │                  VM agent          ○ not set up             [Add]   │
 │ Traces           Auto-instrument   ● 7 namespaces          [Open]   │
 │                  SDK by hand       ○ guide                  [Open]  │
 │                  Line of code      ◐ 41% of spans carry vcs.* [Open]│
 │ Digital exp.     Web RUM           ○ no site yet            [Add]   │
 │                  Android / iOS / React Native ○             [Add]   │
 │ Databases        PostgreSQL / MySQL / SQL Server ○          [Add]   │
 │ Uptime           Gatus checks ● 12 · Connected Gatus ○      [Open]  │
 │ Cloud            Azure ● (all subscriptions, admins)        [Open]  │
 └─────────────────────────────────────────────────────────────────────┘
```

Each card opens one **setup flow** with the same three steps:

1. **Where** — the workspace (and project, created on the spot when needed: a
   web or mobile project mints its key here; a cluster mints its enrollment
   token here).
2. **How** — the existing guide, filled with real values (key, intake, helm
   command, chart switch, snippet per language/platform). The guide components
   already exist (`SetupGuide`, `instrumentSteps`, `AgentInstallView`,
   `ManageApmTab`, `ManageDatabases`, `ManageChecks`); they move, they are not
   rewritten.
3. **Check** — "waiting for first data", polling the same signals the pages
   use (RUM sessions, mobile spans, agent report, traces per namespace,
   DBM samples, probe results), turning green when data arrives, with the
   common failures listed (for web RUM: 401 key, 403 origin, CORS).

Status per card comes from data the API already has (projects, agent
reports, APM policy + "sends traces", databases, probes); one new endpoint
`GET /observability/setup?workspace=` returns them together so the tab is one
request.

### Old places

- Instrument tab and the long empty-state guides (RUM, Mobile, line of code)
  are replaced by a short empty state with **Set up** → deep link
  `/observability/manage?tab=setup&item=web-rum&ws=…`. Old `?tab=instrument`
  links redirect there.
- Clusters, APM, Health, Hub tabs stay as they are (they are operations, not
  setup); the Setup card links into them.
- Manage databases / Manage checks stay reachable from their pages too
  (day-to-day editing), the Setup card opens the same panel.

## As built

Phase 1 (2026-11-17): Setup tab (first tab, default for `/configuration/observability`),
catalog per workspace (`domain/observabilitySetupCatalog.ts`), flows for
Kubernetes cluster, Web RUM and Mobile app (project + key made in place, guide
with the key filled in, "waiting for first data"), Tracing by hand and Line of
code guides moved in. Status is computed in the page from the registry and the
workspace list (no new endpoint yet: the two answers already carry it).
Replaced: the Instrument tab (old links show a pointer), the service page's Add
tracing (administrators, links to Setup), the RUM/Mobile empty-state guides,
the mobile toolbar's install steps, the line-of-code guides in Error Inbox and
the stack view. Auto-instrumentation, databases, uptime and Azure open their
existing place from Setup.

Phase 2 (2026-11-17): the Auto-instrumentation card reads each workspace
cluster's APM report (`agent-apm`): "N namespaces · M workloads traced", "no
workload restarted yet" or "Not turned on". Its panel holds the APM tab itself,
limited to the workspace's clusters (namespaces, language overrides, restarts),
so it is set up without leaving Setup. On a Artemis Insight that is not the control
plane the card says "Per namespace". Tracing by hand and Line of code stay the
guides moved in phase 1; the share of spans carrying `vcs.*` needs a trace
query and is left for later.

Web RUM, same day: browsers send to the public edge
`intake.example.com/artemis/rum/v1/collect` (platform is internal
only); the guide has a **Helm chart** way (`generic-service` `rum.*`), which
all 36 DemoShop v2 frontends use; the RUM explorer splits frontends that share
one key by `app_component` (artemis-sensor 0.18.8).

Phase 3 (2026-11-17): the Database monitoring and Uptime checks cards count
what the workspace's clusters have (databases; checks and connected Gatus).
Their panels hold the managers the pages use (`ManageDatabases` and
`ManageChecks` in inline mode): pick the cluster, add, edit or remove (the
DBA's setup SQL is in Add database), then open the page. Azure stays a link
(its resources are read across all subscriptions, not per workspace).

Phase 4 (2026-11-17): texts that sent people to Workspaces › Add project for a
cluster point at Setup; `docs/OBSERVABILITY.md` lists this plan. Left for
later: the share of spans carrying `vcs.*` on the Line of code card (needs a
trace query), and one status endpoint if the tab's requests grow.

## Phases (each released and reported on its own)

1. **Setup tab + status endpoint** — catalog, status per workspace, Web RUM
   and Mobile flows (key minting + guide + first-data check), Kubernetes/VM
   agent flow (moved from Add project). Empty RUM/Mobile pages link here.
2. **Traces** — auto-instrument card (namespaces from the APM tab), SDK by
   hand (Instrument tab moves, old tab redirects), line of code (chart values
   `source.*`, Fullcycle snippet, share of spans carrying `vcs.*`).
3. **Databases, Uptime, Cloud** — DBM flow with the DBA script per engine
   (from `dbm-setup/README.md`) + connection test, Gatus checks / connect an
   existing Gatus, Azure link.
4. **Clean-up** — remove the duplicated guides, update `web-rum.md` and the
   docs to point at Setup, UI validation in DemoShop on dev, then prod.

## Pilot in parallel: DemoShop web RUM

Does not wait for the tab; it is the first real user of the web flow.

1. Pick the DemoShop frontend(s) and their SIT addresses (scheme + host).
2. Production Artemis Insight: Workspaces › DemoShop › Add project › Web, sites =
   those addresses → key `aem_…` (shown once).
3. Add Faro (`@grafana/faro-web-sdk@2.12.1` + tracing) to the app's entry,
   key from a build env; `propagateTraceHeaderCorsUrls` only for DemoShop
   APIs whose CORS allows `traceparent`. Source maps published next to the
   bundles, `release` = git build id.
4. Check: `/rum/v1/collect` answers 202, sessions on the RUM page, a page
   request opens its backend trace (DemoShop backends already send traces).

Option (decision 4): inject Faro from the shared chart instead of each app's
code. DemoShop's 90 frontends deploy with `generic-service` via the Fullcycle
template, so a chart value (`rum.enabled`, key from a Secret, origins) could
add the snippet to the served `index.html` (nginx `sub_filter` or an init
step), as line of code was done with `source.*`. Every frontend gets RUM
without code changes; per-app custom calls (`setUser`, events) still need code.

## Decisions for the product owner

1. **Name**: "Setup" (proposed), or another.
2. **Who sees Setup**: administrators only like the rest of Manage
   Observability (proposed: keys and tokens are minted there), or also
   workspace members read-only, so app developers can open the guide for their
   own workspace without an admin.
3. **Old guides**: replace by a link (proposed) or keep both.
4. **DemoShop RUM**: which frontend first; code change by the DemoShop team,
   or chart-level injection for all frontends (adds a chart change in
   Oddyseus-TSO `lab.helm`).
5. **Release**: each phase to production when done (proposed), or all at once.
