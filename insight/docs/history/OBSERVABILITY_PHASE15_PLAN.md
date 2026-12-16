# Observability phase 15: APM that says what is wrong

Status: **approved** 2026-11-10 (product owner: "fokus APM dulu", then "lebih
banyak … UI/UX, APM capabilities, linked services"). Each sub-phase ships and is
reported on its own.

## What the real data shows (2026-11-10, all four clusters)

- **The service list is mostly platform.** daicast-prod's 33 traced services
  lead with temporal, loki, loki-gateway, loki caches, solr and the gateway;
  every CronJob run is its own service (`cronjob-solr-full-index-product-29897220`).
- **Latency lies.** temporal's p95 is 10 s because `PollWorkflowTaskQueue` and
  `PollActivityTaskQueue` are long polls that wait on purpose; the slow
  applications (be-demo-app 862 ms, fe-web 689 ms) rank below it.
- **Scanner probes are endpoints.** `GET /.env.staging`, `CONNECT` on the gateway.
- **Linked services are addresses.** Every service-graph edge is a
  `virtual_node`, most peers are bare IPs (temporal → a private address at 37
  calls/s is its PostgreSQL). The page shows them as they are, which also breaks
  the rule that pages never show internal addresses.
- **What is there but unused.** Client spans carry `db.system.name`,
  `db.collection.name`, `server.address`/`server.port`; server spans carry
  `http.response.status_code` and `http.route`. Span metrics have none of these,
  and the error metric's `http.status_code` dimension is never filled (the
  agent writes the new attribute name). Span metrics hold ~2,800 series against
  a 5,000 limit, so new dimensions there are not free.
- Latency buckets are 5 ms … 10 s, so a p95 is only as exact as its bucket.

## 15.0 A service list worth reading

- Each service gets a **kind**: `application`, `platform` (telemetry, ingress,
  operators, workflow engines, search, caches, Kubernetes controllers; by name
  and namespace patterns kept in one Go list) or `job` (CronJob runs, recognised
  by the CronJob suffix). Runs of one CronJob merge into one row named after it.
- The list opens on **Applications**, with Platform, Jobs and All beside it.
  Tiles and the busiest/slowest rankings count only what the filter shows.
- **Long-poll operations** (`Poll*TaskQueue`, watches, long-poll/subscribe
  routes) are left out of a service's latency everywhere and marked "long poll"
  on the endpoint table, still counted in requests.
- **Probes** (dotfiles, `wp-`, `.php`, `cgi-bin`, `CONNECT`, …) fold into one
  "Suspicious probes" row on the endpoint table, and are left out of latency and
  error rates.

## 15.1 The service page leads with what is wrong

- A **What needs attention** card on Summary, built in core-api from what the
  page already reads plus three small reads: an endpoint slower or failing more
  than one range ago, an error rate step, new errors, a slow or failing
  dependency, SLO burn, pods restarting or OOM-killed, a version that changed
  just before. Each finding names its evidence and opens it: the endpoint, a
  sample trace (Tempo search for that endpoint, errors or slowest first), the
  dependency, the pod.
- **Status codes**: requests by HTTP status class and the endpoints answering
  4xx/5xx most, from TraceQL metrics (24 h cap, labelled).
- **Apdex** (T = 500 ms, from the histogram) beside requests, errors and p95.
- **Traces sorted by what matters**: errors first, then slowest, with "newest"
  still one click away.

## 15.2 Linked services

- **Named peers.** core-api names every dependency instead of showing an
  address: a pod address becomes its service (via `kube_pod_info` and
  `artemis_pod_tags`), a database becomes `PostgreSQL · <db or table group>`, a
  broker its system, any other private address "Private endpoint N" and a public
  one "Internet". Kinds come from the client spans (TraceQL metrics by
  `db.system.name`, `messaging.system`, `rpc.system`, `server.port`). No IP or
  hostname leaves core-api.
- **Service map** colours nodes by health (error rate and p95 against the
  SLO), sizes them by traffic, draws databases, queues and the internet as their
  own node kinds, and opens a side panel with RED numbers and links.
- **Linked panel on the service page**: callers, dependencies (with kind),
  databases and their heaviest queries (DBM), workloads and pods, hosts, logs,
  owner and on-call from the catalog, each one click away.

## 15.3 APM capabilities

- **Compare** every service chart with the day or week before (dashed line).
- **Latency heatmap** of the histogram over time.
- **Deployment markers** on service charts where `service_version` changed.
- **Endpoint page**: latency distribution, the same window yesterday, and the
  slowest and failing sample requests.

## Second exploration (2026-11-10 19:41)

- **Every trace is one span.** All spans on all clusters come from the agent
  (no SDK anywhere), and the agent gives each captured request its own random
  trace id (`spans.rs`, `random_bytes(16)`). Tempo has no trace touching two
  services, and none where a request is linked to its own database calls. The
  waterfall, critical path, root cause, "where the time goes" and N+1 checks
  have nothing to work on.
- **No version anywhere.** `service_version` is empty on every span metric, so
  the Deployments tab and deployment markers are empty.
- **Health checks look like traffic.** The gateway's busiest operation is
  `GET /` answering 404: kubelet probes.
- **Unnamed long polls.** be-demo-app's `POST` taking 59 s is its Temporal long
  poll over HTTP/2, where the path is not decoded, so no name rule can catch it.
- **Status codes are thin.** 4xx are `unset` (correct for servers), no 5xx in
  24 h on daicast-prod, and eBPF spans carry no exception or stack.

### 15.4 Noise and naming

- **Health checks**: requests whose client is the node itself (kubelet
  probes) are their own "Health checks" row and leave latency and error rate,
  like probes.
- **Long polls by shape**: an operation whose durations sit at a fixed timeout
  (20 s or more, most requests within a few percent of it) is treated as a long
  poll even without a name.
- **Unnamed operations** (`POST` with no path) are named by where they go:
  "POST → temporal (gRPC)".

### 15.5 Deployments from images

- A service's version comes from its pods' container image tag
  (`artemis_container_image_info`), because no span carries one.
- Deployment markers on every service chart, the Deployments tab filled, and a
  **faulty deployment check**: error rate and p95 30 minutes before and after a
  new image. A worse one shows on What needs attention and on Home.

### 15.6 APM monitors

New templates (still notifications off): endpoint error spike, new 5xx, Apdex
below target, dependency failing, faulty deployment.

### 15.7 Service page polish

- A header with a health pill, the four numbers against the range before, and
  owner and on-call.
- A Software Catalog row opens a side preview (numbers, top endpoints,
  dependencies) before the full page.
- The Traces pages say plainly that each request is captured on its own until
  15.8 ships, instead of showing empty waterfalls.

### 15.8 Connected requests (agent release)

- **Across services**: the agent adds a connection key (the 4-tuple, hashed)
  and the local port to both the calling and the answering span. The trace
  view finds the answering span in the next service by key and time and joins
  them into one request, service by service.
- **Inside a service**: link a request to the calls it makes (database, other
  services) by process, thread and time. Read the capture code first; this
  works for one-thread-per-request runtimes (Java, PHP, Python), not
  necessarily for async ones (Node.js, Go). Promised only after that check.
- Then: the waterfall, critical path, N+1 queries and "where the time goes"
  work on real requests.
- An agent `vX.Y.Z` release restarts every auto-update cluster's agents, so
  it is published only with the product owner's word.

## Order

15.0 and 15.2 (built locally, not shipped), 15.1, 15.4, 15.5, 15.3, 15.6,
15.7, then 15.8 (agent release on the product owner's word).

## Shipping log

- 15.0 and 15.2 shipped 2026-11-10 (e8678af1), checked against daicast-prod:
  temporal's p95 5 ms instead of 10 s, CronJob runs one row, gateway probes
  folded (32 operations), no address on the map or Linked tab.
- 15.1 shipped 2026-11-10. Found on the way: Tempo answers TraceQL metrics
  for about the last hour only (`local_blocks` without `flush_to_storage`),
  which also shortens Error Tracking. Fix on the hub, with 15.3.
- 15.4 and 15.5 shipped 2026-11-10. On daicast-prod the gateway's `GET /`
  (722 requests an hour) is a health check: the AWS load balancer probes it
  from its own addresses, not the nodes. be-demo-app's bare `POST` is
  "POST → temporal (gRPC)", a long poll by shape (median 48 s). The image
  metric has no tag, so versions are short digests until the agent sends one.
- Hub chart 1.6.6 (2026-11-10, `hub.traceMetricsHistory`): Tempo flushes the
  generator's local blocks, so TraceQL metrics gain history from then on
  (24 h by the next day). Only the trace store restarted.
- 15.6 and 15.3 shipped 2026-11-10.
- 15.7 shipped 2026-11-10: service header with health pill, the four numbers
  and owner/on-call; a Software Catalog row opens a preview panel; single-span
  agent traces say so instead of drawing empty waterfalls.
- 15.8 core-api joining (`trace?connected=1`) shipped 2026-11-10, inert: no
  span carries `artemis.conn.key`/`thread.id` until the agent release. Agent
  side on artemis-sensor branch `phase15.8-connected-requests`, shadow image
  `v0.15.5-shadow.1` built (offered to no cluster). The trace panel asks for
  the join only when a span carries a key, shows "Joined N spans from M
  services" with a toggle, and tags each joined span by confidence.
- 15.8 canary 2026-11-10: `v0.15.5-shadow.1` on all three demo-prod nodes
  (kernel 6.6, `updateStrategy: OnDelete`, set by hand outside Helm). No
  restarts or eBPF errors; within minutes the gateway's calls to
  sam-cmsbackgrounder joined by connection key into one request. Not yet
  checked on 4.18/5.x kernels.
- Agent 0.15.6 released 2026-11-10 (product owner: "Gasss publish"): image
  `v0.15.6`, chart 0.15.6; auto-update clusters roll it by themselves.
- **Incident 2026-11-10 21:21–~01:00 WIB:** on daicast-prod (kernel 6.12,
  Amazon Linux 2023) 0.15.6's `on_sendmsg_return` exceeded the verifier's
  1,000,000-instruction limit, so HTTP capture stayed off and the cluster
  sent no spans (flows kept running). The thread id was read by a helper call
  and stored as four bytes inside the per-segment loop. 0.15.7 takes it once
  at entry (`send_call.thread`) and stores one aligned `u32`: verified
  instructions on 5.14 went 111,170 (0.15.5) → 157,863 (0.15.6) → 109,856
  (0.15.7). Before a release that touches `flows.bpf.c`, compare
  `verified_instruction_count` of every program against the last release.
- 2026-11-11, ranges: hub chart 1.6.7 (`hub.traceMetricsMaxDuration=168h`)
  lets Tempo answer TraceQL metrics over 7 days; core-api's cap went from 24 h
  to 7 days everywhere, every timeline or total says "Data since …" where the
  store's history begins (10 Nov, about 13:38 UTC) and drops the empty points
  before it, and "New issues" follows the selected range.
- 2026-11-11, "This could not be loaded": the trace-store restart for 1.6.7
  exhausted the query proxy's 512 connections and the edge then marked every
  address down for 15 s. Proxy limits raised, the edge never marks the single
  proxy down, core-api retries a read once, and a page keeps its last answer
  when a refresh fails.
- 2026-11-11, trace panel "Monitoring data cannot be read": every trace
  lookup failed because Tempo's block poll aborted on blocks its own retention
  was deleting at the same moment, leaving a block list naming deleted blocks.
  Hub chart 1.6.8 retries the poll (`hub.tracePollTolerateErrors=50`).

## Not in this phase

- Hub span-metric dimensions (status code, peer kind): the series budget is
  tight; TraceQL metrics answer the same for 24 h. Revisit with the hub owner.
- Finer histogram buckets.
