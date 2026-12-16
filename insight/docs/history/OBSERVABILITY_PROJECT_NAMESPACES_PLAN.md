# Projects by namespace (Cluster → Project → namespaces)

Decided 2026-11-20 with the user. One cluster can hold several projects, and
a project is a set of namespaces:

```
Cluster demo-shop-dev
├── Project A  (ns-1, ns-2, ns-3)
└── Project B  (ns-4, ns-5, ns-6)
```

## What already exists

- The registry allows several agent projects per cluster
  (`observability_projects` is `UNIQUE (cluster, project)`).
- Every page queries by the `cluster` + `project` labels, and infrastructure
  metrics are joined through `artemis_pod_tags{cluster, project}`. So the query
  layer does not change.
- The agent picks a pod's project from the pod label
  `artemis.example.com/project`, else `ARTEMIS_PROJECT` (the cluster name).

What was missing is a way to say "this namespace belongs to project X" without
labelling every pod.

## Rule (agent, every signal)

A pod's project is the first that applies:

1. pod label `artemis.example.com/project`
2. namespace label `artemis.example.com/project`
3. the namespace's project chosen in Manage Observability
4. the cluster's default project (`ARTEMIS_PROJECT`, the cluster name)

Steps 2 and 3 reach the agents as one mapping (namespace → project):

- The cluster agent (it already lists namespaces) reports each namespace's
  label as the `project` label of `artemis_cluster_namespace_pods`.
- Artemis Insight (control plane) merges the labels with the namespaces chosen per
  project, where a namespace label wins, and sends the mapping in the
  controller's check-in answer (`projects`).
- The controller writes it as the annotation `artemis.example.com/projects` on
  its own Deployment, as with the namespace choice; the agents read it from
  the ReplicaSet every 30 s. No chart upgrade, no new RBAC, no restart.

If Artemis Insight cannot read the labels, it sends no mapping, and the agents keep
the one they have. The mapping is used by pod tags, logs, profiles, OTLP
intake (traces, metrics and logs the applications send) and the service
backend join.

## Artemis Insight

- `observability_projects.namespaces JSONB`: the namespaces an agent project
  holds. A namespace is in at most one project per cluster (checked on save).
- The mapping's revision is a hash of its content, so nothing has to be
  counted up; the controller reports the revision it published.
- Manage Observability › Workspaces (revised 2026-11-20 after the user found
  a separate "Project label" field and "Namespaces" button confusing): what a
  cluster project covers is chosen when it is added or edited. Add project ›
  Cluster asks "What does this project cover?": the whole cluster, or only
  some namespaces, ticked from what the cluster reports. A project of some
  namespaces gets its id from its name (DemoShop SIT → demo-shop-sit); there is
  no project label field. The table's "Reports as" says what each covers, and
  a Clusters card shows cluster › project › namespaces. Namespaces another
  project holds, or whose own label decides, are shown locked.
- One dialog per cluster for its namespaces (revised 2026-11-20): each
  namespace has Send (the cluster's namespace policy) and Project. It opens
  from Clusters › Namespaces and from Edit on any cluster project, and New
  project… splits namespaces off from there. Giving a namespace to a project
  ticks Send, since a project of unsent namespaces shows nothing.

## Limits

- Only new data moves. What was sent before keeps the project it was sent with.
- Nodes and hosts have no namespace; they stay with the cluster (its default
  project).
- Teams are still granted per workspace. To let a team see only Project A, put
  Project A in its own workspace.

## Rollout

1. Agent: namespace label in `artemis_cluster_namespace_pods`, the mapping
   annotation, the rule above. Release; clusters update themselves.
2. Artemis Insight: schema, check-in answer, UI. `development` first (dev), check on
   DemoShop, then production (the control plane runs only there).
