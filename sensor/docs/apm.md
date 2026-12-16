# APM per namespace (phase 17.0a / 17.0b)

Plan: Artemis Insight `docs/observability/OBSERVABILITY_PHASE17_PLAN.md`,
approved 2026-11-16. An administrator turns APM on per namespace in Manage
Observability › Clusters › APM. Nothing in an application's image or
manifest changes. For each new pod of a namespace that is on, the
controller's admission webhook does one of:

| The pod has | Action | Pod annotation `artemis.example.com/apm` |
|---|---|---|
| an OpenTelemetry SDK of its own | nothing | `skip-otel` |
| a Datadog tracer (dd-trace) | `DD_AGENT_HOST` → the node IP, so it sends to the agent's Datadog intake (`:8126`) | `datadog` |
| no tracer, and a language for its workload | OpenTelemetry's zero-code instrumentation for that language is added | `inject-<language>` |
| no tracer and no language, or the workload is off | nothing | `skip` |

With chart value `apm.datadog: off` (0.18.5; DemoShop, where no Datadog
agent is left) dd-trace is turned off instead: every pod of a namespace that
is on gets `DD_TRACE_ENABLED`, `DD_TRACING_ENABLED`, `DD_PROFILING_ENABLED`,
`DD_RUNTIME_METRICS_ENABLED`, `DD_INSTRUMENTATION_TELEMETRY_ENABLED`,
`DD_REMOTE_CONFIGURATION_ENABLED`, `DD_DATA_STREAMS_ENABLED` and
`DD_APPSEC_ENABLED` set to `false` (the team's values replaced), and the
annotation `artemis.example.com/datadog: off`. A pod whose only tracer was
Datadog's is then traced like a pod with none (`inject-<language>`); a pod
with its own OpenTelemetry SDK beside dd-trace (DemoShop's Next.js apps:
`ddtrace.init().use('next')` in code, OpenTelemetry's auto-instrumentation in
the image) keeps its SDK. The report counts such a pod current only once it
carries the annotation, so Restart all shows progress.

A pod the webhook changed also gets the label
`artemis.example.com/instrumentation: sdk`, so the node agent does not send
eBPF spans for it as well. Only pods owned by a Deployment, StatefulSet or
DaemonSet are considered; Jobs and bare pods are left alone. A pod labelled
`artemis.example.com/apm: "off"` is never sent to the webhook.

## Who decides what

- **Node agents** detect each container's runtime from `/proc` and send
  `artemis_container_runtime{namespace,pod,container,runtime}` (1), with
  `runtime` one of `java`, `dotnet`, `nodejs`, `python` (zero-code
  instrumentation) or `ruby`, `php`, `erlang`, `go`, `rust`, `deno`, `perl`,
  `nginx`, `httpd`, `native` (C/C++) — shown on the page, never injected. A
  process is named by its name, first argument, executable, mapped runtime
  libraries, then its ELF sections (`.go.buildinfo`, rustc in `.comment`).
  A container running only shells or init helpers sends nothing.
- **Artemis Insight** keeps the policy (namespaces that are on, per-workload
  overrides), joins the detected runtimes with `artemis_pod_owner` and the
  images, and answers the controller with the language of every workload of
  an on-namespace that should be instrumented. A workload whose images are all
  from public registries (docker.io, ghcr.io, quay.io, registry.k8s.io,
  mcr.microsoft.com, gcr.io, public.ecr.aws, or no registry) is left out
  unless an override names its language: that is someone else's software
  (nginx, Solr, Redis), not the team's. The controller applies this rule,
  since only it sees the pod's images.
- **The controller** applies it: its webhook decides per pod with the rules
  above, and it reports per workload what it found.

## Answer (Artemis Insight → controller)

`apm` is optional; a controller that does not know it ignores it, and a
missing `apm` means "no namespace is on".

```json
"apm": {
  "revision": 7,
  "namespaces": ["demo-shopv2-microsvc-sit"],
  "workloads": [
    {"namespace": "demo-shopv2-microsvc-sit", "kind": "Deployment",
     "name": "demo-shopv2-be-shop-proxy", "language": "java", "source": "detected"}
  ]
}
```

`language` is one of `java`, `nodejs`, `python`, `dotnet`. A workload not
listed gets no injection (its Datadog tracer is still pointed at the agent).
`source` is `detected` or `override`: a detected workload whose containers
all run images from public registries is left alone by the controller (the
hub does not see registries); an override is applied as named.
`workloads` missing means the hub could not read the languages this time:
the controller keeps the list it has.

## Report (controller → Artemis Insight)

```json
"apm_revision": 7,
"apm_webhook": "",
"apm": [
  {"namespace": "demo-shopv2-microsvc-sit", "kind": "Deployment",
   "name": "demo-shopv2-be-cms", "pods": 1, "tracer": "otel",
   "action": "skip-otel", "current": 1}
]
```

- `apm_webhook`: empty when the webhook serves; otherwise why it does not
  (shown on the page).
- One row per workload of an on-namespace. `tracer`: `otel`, `datadog` or
  `none`, read from the pod template. `action`: what the webhook does for its
  next pod. `current`: running pods that already carry that action's
  annotation; `pods - current` wait for a restart.

## Restart

`POST` from the page sets `restart` in the answer:

```json
"apm": {"revision": 7, "restart": {"id": 3, "namespace": "…", "kind": "Deployment", "name": "…"}}
```

The controller patches `spec.template.metadata.annotations
["artemis.example.com/restartedAt"]` once per `id` and reports
`apm_restart_done: 3`.

## Chart (0.17.0)

`apm.enabled: true` adds, in the release namespace: the `apm` container in
the `artemis-control` pod (`args: [apm]`, port 8443) and `ARTEMIS_APM=on` on
its `control` container; Service `artemis-apm` (443 → 8443); Secret
`artemis-apm-tls` (a CA and serving certificate made by Helm on the first
install and kept by later upgrades); ConfigMap `artemis-apm`; and the
cluster's MutatingWebhookConfiguration `artemis-apm-<namespace>`
(`failurePolicy: Ignore`, `timeoutSeconds: 3`, pods `CREATE` only). The
controller's ClusterRole gains `list` on pods, `list/get/patch` on
Deployments, StatefulSets and DaemonSets (the report and restarts), and
`get/patch` on that one webhook configuration. `apm.images` are the OpenTelemetry
Operator's autoinstrumentation images, mirrored to the public project
registry.example.com/artemis (application pods pull them with no pull secret).

The node agent always listens for Datadog tracers on `:8126` of the node
(`ARTEMIS_DATADOG_INTAKE_PORT`, 0 turns it off; a node where the port is
taken logs a warning and keeps going). `/v0.4` and `/v0.5` traces become
OTLP spans with `telemetry.sdk.name=datadog`; other paths are answered and
dropped.

## Commit (line of code, phase 17.0)

A pod annotated by its deploy pipeline with `artemis.example.com/commit` (a hex SHA,
7–40 characters) and `artemis.example.com/repository` (an `https://` Git URL) has
them passed to the tracer the webhook handles:

- injected OpenTelemetry: `OTEL_RESOURCE_ATTRIBUTES` gains
  `vcs.ref.head.revision=<sha>,vcs.repository.url.full=<url>` (appended to
  the pod's own value);
- Datadog: `DD_GIT_COMMIT_SHA` and `DD_GIT_REPOSITORY_URL`, unless the pod
  sets them. The Datadog intake turns dd-trace's `_dd.git.*` into the same
  `vcs.*` resource attributes.

Artemis Insight links a stack frame to that commit only when the repository
is on an allowed host.
