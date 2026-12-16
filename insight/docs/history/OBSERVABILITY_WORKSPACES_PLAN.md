# Observability: workspaces you create, projects inside them

Status: approved 2026-11-12 with the defaults below (one pair per project,
one workspace per existing pair, administrators only). **Phases 1–4 shipped
2026-11-12**; moving STAR Workshop onto a Artemis Insight key is left (its
config key keeps working meanwhile).

Phase 4 notes: agent 682928f, hub-only image `v0.16.6-shadow.3`, hub chart
1.6.13 (release rev 7 on the Artemis Insight hub). hub-control writes
`apps.json` (`{revision, apps}`) to ConfigMap `artemis-mobile-apps`, checked
again before writing; the intake mounts it at `/etc/artemis-apps` (optional)
and re-reads it every 30 s, so a new key reaches it in about two minutes
(hub-control poll + kubelet sync + reload) with no restart. An app listed in
the chart's `hub.mobile.apps` under the same name keeps that workspace and
its Secret key and gains the listed keys, which is how STAR moves.

Phase 3 notes: keys are `aem_` + 32 random bytes, stored as SHA-256
(`observability_app_keys`) with an 8-character hint; the key is in exactly
one answer (`registry-app-key` POST, `Cache-Control: no-store`). "New key"
lets the current keys keep working 0, 1, 7 or 30 days. A web project's sites
are `origins` on the project (https, or http on localhost; plain host names,
no wildcard). hub-control's answer carries `mobile_apps` (projects with a
live key) and `mobile_apps_revision`; it reports `applied_apps_revision`
back, and the Workspaces tab compares the two.

Phase 1 notes: an agent project (kind `agent`) covers Kubernetes and VM
alike; the install form in phase 2 asks which, the project does not need to
remember it. Seeding copies only *granted* pairs; pairs nobody is granted
stay unassigned, which is the same as today (administrators only).

## Why

Today a workspace is whatever cluster/project pair the stores report
(`artemis.Service.Workspaces`: pods, span metrics of the last 24 hours, hosts).
Nothing can be prepared before data arrives, so:

- a mobile or web app has no workspace until it sends spans, and loses it
  again after 24 quiet hours;
- an administrator cannot grant a team access before the app goes live;
- registering a mobile app is manual on the hub (Secret `artemis-mobile-keys`,
  `hub.mobile.apps`, `helm upgrade`).

## The new model

```
Workspace "DemoShop"            ← created by an administrator; teams are granted here
 ├─ Project demo-shop-dev        (Kubernetes: cluster demo-shop-dev / project demo-shop-dev)
 ├─ Project demo-shop-prod       (Kubernetes)
 ├─ Project demo-shop-android    (Mobile app: key, intake)
 └─ Project demo-shop-web        (Web RUM: key, allowed origins)
```

- **Workspace**: a name, a slug, the teams granted it. The unit of access.
- **Project**: one data source inside a workspace, with a type:
  `kubernetes`, `vm`, `mobile`, `web`. Every project is exactly one
  cluster/project label pair, the scope every page already queries. So the
  query layer (`queries.go`, every page) does not change: a page still runs
  against one pair. Only where that pair comes from and who may open it
  change.
- The page header becomes **Workspace › Project** (two pickers); the address
  keeps `ws=<cluster>/<project>` so every link already shared still opens.

### Projects by type

| Type | Created how | Pair |
|---|---|---|
| `kubernetes` | New cluster: the form mints the enrollment token and shows the helm command (Agent Install moves here). Existing cluster: pick it. A second project in one cluster is a pod label (`artemis.example.com/project`), shown in the form. | `cluster` / `project` |
| `vm` | Same as Kubernetes, VM install command. | `cluster` / `project` |
| `mobile` | Name + environment. core-api mints the app key (shown once, only its hash kept) and the page shows the install guide filled in with it. | `mobile` / `<slug>` |
| `web` | Name + site addresses. Key and origins as above. | `web` / `<slug>` |

A project exists from the moment it is created: it is listed, grantable and
opens on its page's empty state with the install guide ("waiting for first
data") instead of disappearing.

### Discovery stays

Pairs that report data but belong to no project (an agent installed the old
way, a new pod label) are listed to administrators under **Unassigned**, with
"Add to workspace". Nothing is hidden from admins.

## Access

- Grants move from `observability_team_scopes` (team × pair) to
  `observability_workspace_teams` (team × workspace).
- **Migration keeps every team's access exactly as it is**: every pair that is
  granted or discovered today becomes its own workspace with one project, and
  its grants are copied onto that workspace. Administrators then merge
  workspaces by moving projects; the move dialog says which teams gain access.
- The old table stays (additive migrations) and is no longer read.
- Admins still see everything; `observability:siem` is unchanged.

## Mobile and web keys without hand edits on the hub

core-api cannot reach the hub, but `artemis-hub-control` already polls
`/api/public/artemis/hub-control` every minute. It will also receive the app
list: `{name, cluster, project, env, origins, key_sha256}`. The intake
(`artemis-sensor mobile`) compares the SHA-256 of `X-Artemis-App-Key` /
`x-api-key` with those hashes and reloads the list without a restart. The key
itself is never stored, logged or sent to the hub: rotating it is "New key"
on the project (the old one keeps working for a grace period you choose).
Apps registered by hand today (STAR Workshop) keep working: the intake reads
both until they are moved.

## Phases (reported one by one)

1. **Schema + API** — `observability_workspaces`, `observability_projects`,
   `observability_workspace_teams` (`Schema` = `init_db.py` block), the
   seeding above, `Workspaces()` returns projects ∪ discovered, scope checks
   read the new grants. Tests: access before = access after for every
   existing session.
2. **UI** — Manage Observability › Workspaces (create/rename/delete workspace,
   add/move/remove project, grants), the Workspace › Project picker, empty
   project state, Agent Install folded into "New Kubernetes/VM project",
   Menu Permissions' "Observability workspaces" rows read workspaces.
3. **Mobile/web projects** — key minting, the guide filled with the real key,
   `hub-control` carrying the app list (Artemis Insight side).
4. **Hub** — intake reads the app list from hub-control and hashed keys
   (agent, hub-only `-shadow.N` image, hub chart bump), then STAR Workshop
   moved onto it and `artemis-mobile-keys` emptied.

## Decisions for the product owner

1. Is a project one cluster/project pair (this plan), or should one project be
   able to hold several clusters (e.g. dev + prod together)? The plan keeps
   one pair, so dev and prod are two projects in one workspace.
2. Seed one workspace per existing pair (no access change, admins merge
   later), or group by cluster now (some teams would see more)?
3. Who may create workspaces and projects: administrators only (plan), or
   leaders for workspaces their team is granted?
