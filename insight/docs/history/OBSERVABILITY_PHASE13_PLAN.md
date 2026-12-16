# Observability phase 13: every page explains and links

Status: **approved** 2026-11-09; **all phases shipped** 2026-11-10 (13.0–13.7). The DBM query → service link, first deferred, shipped with 13.7: matched from traces by statement text, or by operation and table.

The product owner reviewed the menu on live data on 2026-11-09. The verdict:
pages show numbers but do not say where they come from, why something failed
or what to do next. Too many names are plain text instead of links. This plan
records what the code does today, what each phase changes, and the data limits
no UI can work around.

Rules, the same as phases 10–11:

- Datadog sets the structure, our tokens set the colours.
- Every query stays workspace-scoped and is built in `internal/artemis`.
- No hostnames, IPs or raw errors on a page.
- Schema changes are additive and mirrored in `init_db.py`.
- Text is in English.
- Each phase is pushed and reported on its own.

## What the code does today (evaluation)

| Area | Today | Why it falls short |
|---|---|---|
| Trace › Map (`ObservabilityTrace.tsx` `TraceMap`) | One box per service in that trace, and peers of kind `http` are dropped. | Native agent spans rarely carry a trace context across services, so most traces hold one service. The map then draws a single box. External HTTP calls, databases called over HTTP, and endpoints are all invisible. |
| Pod panel (`PodPanel`) | Node, phase and restarts; CPU and memory charts; up to 30 "logs mentioning this pod", found by **free-text search for the pod name**. | The logs are not the pod's own stream: they miss most of its lines and include other pods' lines. There is no network, filesystem or CPU throttling data, no restart reasons, events, traces, requests, queries, image or CVEs. |
| Error Tracking issue panel | Exception type, message and stack, **only** when a span carries an OTel `exception` event. Otherwise it shows a log stack from the same pod within 2 s, labelled uncertain. | The stack is a raw `<pre>`: no frames, no file:line, no in-app vs library split. Nothing links to the repository, the failing function's profile, the request that failed or the deployment that introduced the error. Nothing says what to do. |
| SLO (`ObservabilityApm.tsx`) | Budget left per service, from the hub's fixed `unified_slo:*` rules: 99.5 % success and 95 % under 500 ms over 7 days. | Nothing on the page explains the SLI, the formula, the data source, the window or how to change a target. Every service gets the same targets. |
| Security › image CVEs | `id, package, version, fixed, severity` per container. | No description, CVSS vector, exploitability, known-exploited status, references, affected workloads or mitigation. |
| Links between pages | Services, traces and some pods open panels. | Many tables render pods, nodes, namespaces, workloads, endpoints, query ids, CVEs, images and hosts as plain text. No page asks "what else is this connected to?" |

## Data limits (said on the page, not hidden)

- **Line of code** needs a stack trace. Native eBPF spans do not have one. It comes from either:
  - an OTel SDK in the app (exception events); or
  - a stack trace the app writes to its logs.

  The page names the source it used. Where neither exists, the page links to a new guide, `docs/apm-instrumentation.md`, which shows how to add the SDK.
- **Request content.** We show the method, route, status, latency, sizes and redacted query parameters. We never show headers or bodies: they carry tokens and personal data.
- **Cross-service traces** need trace context propagation (an SDK, or headers the agent can read). Without it, the map is built from the service graph metrics around the trace instead, and is labelled as such.
- **Exploits.** We show exploitability: the CVSS attack vector, complexity and privileges, the EPSS probability, CISA KEV status, and links to public advisories. We never show exploit code or steps.

## Phases

### 13.0 Links everywhere, and a check that keeps them

- One `EntityLink` component (`observabilityShared.tsx`) for service, endpoint, pod, container, workload, namespace, node/host, trace, span, query id, database, queue, CVE, image, monitor, deployment/version and event.
  - Each kind opens its panel on the shared panel stack (Escape closes the top panel).
  - The panel and its tab are kept in the address (`panel=kind:id`), so Back works and links can be copied.
- Every panel gets a **"Connected to"** strip, for example: this pod → its workload, node, services, the databases and peers it calls, its image and CVEs, its events.
- `scripts/observability-click-audit.mjs` opens every view on the preview fixtures. It fails when a cell that names an entity is not a link. It runs before each push in this phase series.

### 13.1 Pod and container, complete

Opened from any pod name. The pod panel gets these tabs:

- **Overview.** Status, restarts with their reasons (OOMKilled, exit codes and what they mean), owner, image and digest, node, requests and limits, and age.
- **Metrics**, every container metric the agent sends:
  - CPU against request and limit, plus throttling
  - memory working set, cache and RSS against the limit
  - OOM events
  - network rx/tx, drops and errors
  - filesystem reads and writes
  - PVC usage
- **Logs.** The pod's own stream (a label selector, not a text search), with a level filter, live tail and trace links.
- **Requests.**
  - In: HTTP served (Pixie per pod), by route, with status, p50/p95 and errors.
  - Out: what the pod calls (service graph and flows).
  - Each row opens sample traces and their logs.
- **Queries.** The statements this pod runs (`db.statement` from its spans and the database agent's samples), with calls, time and errors. Each opens the DBM query page.
- **Network.** Flows from and to the pod: which peer, bytes, requests/s and latency.
- **Events.** Kubernetes events for the pod.
- **Security.** CVEs in its image, and runtime events.
- **Processes**, where the agent sends them.

### 13.2 Error Tracking you can act on

- Parse stack traces (Java, Python, Go, Node, .NET, PHP) into frames: function, file, line, in-app or library. Show the top in-app frame as **"Failed at `File.java:123` in `method`"**.
- Link each file:line to the service's repository at the running version, using the catalog's repository and `service.version`.
- **The request that failed:** method, route, status, duration, redacted parameters, the span chain up to the frame, and a link to the full trace.
- **Logs of that request:** the same trace id first, then the same pod within ±2 s (labelled).
- **Profile at that moment:** the failing function in the service's flame graph for the error window, plus the span's own profile (`trace_id` label) when sampled.
- **Since when:** first seen, the version that introduced it, matching deployments, and affected endpoints, pods and users (RUM).
- **What to do:** see 13.6.

### 13.3 Trace view: flame graph, waterfall, span list and map

- **Map:**
  - nodes for every service, endpoint and peer (HTTP host, database, cache, queue, external), with HTTP peers included;
  - edges show calls, duration and errors;
  - when the trace holds one service, the map adds the service-graph neighbours for that minute, labelled.
- Critical path highlighted in the flame graph and waterfall, with "Jump to error" and "Slowest span".
- Span detail: request and response (as in 13.2), formatted SQL with the matching DBM query and its explain plan, logs of the span, the span's profile, and the pod with its metrics at that time.

### 13.4 SLOs explained and set per service

- An **"How this SLO works"** panel. It covers the SLI definitions (success = non-5xx server spans; latency = share under the threshold), the formula, the data source (span metrics from the agent), the 7-day window, the error budget and burn rate.
- Burn rate over 1 h and 6 h (multi-window), budget left, and a projection of when the budget runs out.
- Targets per service: success %, latency threshold and %, and window. They live in `lab_pm.observability_slos` (new, additive). Leaders and admins can edit them. The defaults stay 99.5 % and 95 % under 500 ms. Core-api computes them, so the hub's fixed rules become the fallback only.
- Every SLO row links to the service, its failing endpoints and its error issues.

### 13.5 Security: each CVE fully explained

- A CVE panel with:
  - the description
  - CVSS score and the vector decoded (attack vector, complexity, privileges, user interaction, impact)
  - EPSS probability
  - CISA KEV status
  - references
  - the affected package, version and fixed version
  - every image, workload and pod in the workspace that carries it
  - first seen
- **Mitigation:**
  - the exact upgrade (package → fixed version, or a base image bump);
  - when there is no fix, compensating controls derived from the vector (e.g. network-exposed → NetworkPolicy; local-only → lower priority).
- Configuration findings get the same treatment: what was checked, why it matters, its impact, and the fix as a manifest snippet.
- **Source.**
  - Public advisory data (OSV, NVD CVSS, the CISA KEV feed, FIRST EPSS) is fetched by core-api through the proxy.
  - It is cached in `lab_pm.observability_cve_details` (new, additive) and refreshed daily.
  - No workload data leaves the network: only CVE ids are looked up.

### 13.6 "Why it failed" and "What to do"

- A deterministic rule library in `internal/artemis`, with no model, covering:
  - HTTP 5xx/4xx patterns, timeouts, connection refused, DNS and TLS errors
  - OOMKilled and exit codes
  - CrashLoopBackOff, ImagePullBackOff and probe failures
  - throttling, PVC full
  - SQLSTATE classes
  - common exception types per language
- Each finding shows the evidence that triggered it, the likely causes in order, and the steps to check, each as a link into the page that shows it.
- It appears on Error Tracking issues, the pod panel, monitors, the event stream and Watchdog.
- Later and optional: "Ask AIRA" with the same evidence bundle, on the on-premises model and under the AIRA guardrails.

### 13.7 The rest of the menu

The same evaluation, applied view by view:

- **Hosts:** processes, disks and network per host.
- **Kubernetes:** resource panels with YAML-free summaries and events.
- **Network:** flow rows open both ends.
- **DBM:** each query links to the services and pods that run it.
- **Logs:** pattern rows open sample lines and their traces.
- **RUM:** a session links to its backend traces.
- **Dashboards:** widgets drill down into explorers.

Each view is checked against "what is it, where does it come from, what is it connected to, what do I do", and the gaps found become the work of this phase.

## Order

13.0 comes first, because every later phase uses its links and panel stack. Then 13.1 and 13.2, the two the product owner named first. Then 13.3, 13.4, 13.5, 13.6, and 13.7.

Each phase ships with:

- Go tests for every new query and parser;
- the click audit;
- a browser check on the preview fixtures;
- a live check on lab-k3s.
