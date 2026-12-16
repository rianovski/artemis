# Observability phase 16: connected requests that answer questions

Status: **approved** 2026-11-11 (product owner: "Setuju semua"). Each
sub-phase ships and is reported on its own; an agent `vX.Y.Z` release still
needs the product owner's word.

## What the real data shows (2026-11-11, all five clusters on agent 0.16.0)

Every span on every cluster carries `artemis.conn.key`, `artemis.conn.key_alt`
and `thread.id`. Running `Service.ConnectedTrace` on 25 recent requests per
cluster (platform services and health checks left out):

| Cluster | Joined | Why |
|---|---|---|
| pss4w-extension-dev | 16 of 24 | synchronous runtime and nginx: thread and connection links work |
| demo-shop-dev | 10 of 25 | content-apps: 205 of 331 requests make calls inside their window, 5 on the same thread (async runtime) |
| daicast-prod | 0 | calls to `temporal:7233` never joined (bug below); the rest are Go/Node |
| demo-prod | 0–1 | little traffic in the window |
| hut-prod | 0 | the only server traffic in an hour was `GET /_health` |

- **`connection-nat` never joined a call by Service name.** The client's
  `server.address`/`server.port` read `temporal:7233`, and `resolveOne` took
  any `name:port` that is not an IP for the internet, so `peerAgrees`
  refused. Both ends' `key_alt` were equal.
- **Busy pooled connections lose joins.** A key belongs to a connection, not a
  request; a key search read 8 traces, so on a busy keep-alive connection the
  right span was often not among them.
- **"Where the time goes" is always empty.** The endpoint page asks TraceQL
  structural queries (`>>`), which need parent and child in one trace; every
  trace is one span.
- **Versions are digests.** `artemis_container_image_info` still carries only
  `image_id`.

## 16.0 Join fixes (core-api)

- A short Service name with a port resolves to that service; any other
  single-label name with a port is a private endpoint, never the internet.
- Every key search bounds the candidates' `span:duration` by the span they must
  fit and reads 30; a search that comes back full links nothing and marks
  `partial`. A thread whose server search comes back full links nothing.
- `TestLiveConnectedRequests` reports the join rate per workspace.

## 16.1 Where the time goes, from connected samples

The endpoint page joins up to 20 recent requests of the endpoint (the slowest
and a spread of the rest), and adds up each downstream (service, database,
peer by `peers.go` name): calls per request, share of the request's time,
median duration. Labelled "from N connected requests". An endpoint whose
requests join nothing says so (async runtime or no calls) instead of an empty
table.

## 16.2 N+1 and repeated calls

On a connected request, the same database statement (normalized) or the same
downstream endpoint called 5 times or more is flagged in the trace panel, with
the count and the time it took together. Over the samples of 16.1, a repeated
call becomes a finding on the service page's "What needs attention".

## 16.3 Calls per endpoint

The service page's Dependencies tab says which endpoints call each dependency
and how many times per request, from the same samples.

## 16.4 Image tags (agent)

The agent adds `image_tag` (the tag only; no registry host or path) to
`artemis_container_image_info`, and versions read as the tag, falling back to
the short digest.

## 16.5 Async runtimes (agent spike)

Go: link a request to the calls made from the handler's goroutine (the agent
already reads the goroutine from r14 for Go TLS). `database/sql` writes from
the caller's goroutine; `net/http`'s client writes from its transport's
`writeLoop`, so outbound HTTP may not link. Node.js: one event-loop thread, no
eBPF-only answer known. The spike reports first; nothing is promised before it.

## Order

16.0, 16.1, 16.2, 16.3, then 16.4 and 16.5 (agent release on the product
owner's word).

## Shipping log

- 16.0 built 2026-11-11. Re-measured live: daicast-prod's calls to temporal
  join by `connection-nat` (0 → 4 of 25), pss4w-extension-dev 20 of 25 server
  and 12 of 21 client roots (was 16 of 24 and 7 of 14), demo-shop-dev 20 added
  spans from 10 requests (was 13).
- 16.0 deployed 2026-11-11 (build 1620960).
- 16.1 built 2026-11-11, with the repeated-call list of 16.2 on the same page.
  Live on demo-shop-dev: customer-care's `pdp-consent` joins 3 of 4 requests
  (shop-proxy and inbound's introspect named), `refresh-token` 9 of 12;
  content-apps' Node endpoints join none and stop after 6 requests (~2 s).
  12 samples take 4–14 s against the hub's Tempo, hence its own route.
- 16.2 built 2026-11-11: trace panel callout for repeated calls in a request,
  and `n_plus_one`/`repeated_call` findings on the service page from the
  busiest endpoints' breakdowns, joined in the background so the page never
  waits.
- 16.3 built 2026-11-11: route `service-calls`, the Dependencies tab's
  "Which endpoints call what" from the 5 busiest endpoints' joined requests.
- 16.4 built 2026-11-11: agent branch `phase16.4-image-tag` adds `image_tag`
  (tag only) to `artemis_container_image_info`; core-api prefers it over the
  digest. Waits for the agent release.
- 16.5 spike 2026-11-11 (report, nothing built). The unjoined applications
  are mostly **Java**, not Node or Go: on demo-shop-dev content-apps' 266
  Redis GETs in 30 minutes all left on one thread (Lettuce, Spring Boot's
  default Redis client, sends from a netty I/O thread), while its blocking
  HTTP calls (introspect) join by thread. gRPC (Temporal SDK) and WebClient
  behave the same. Go runs only platform services here (temporal, gateway),
  so a goroutine link would join nothing an application team reads. Next.js
  calls leave on the event-loop thread and already join when one request is
  in flight; concurrent ones cannot be told apart from the kernel.
  Proposed next step (needs the product owner's word, agent release): a
  **wakeup link**. After the I/O thread reads a captured client response, the
  first thread it wakes (`sched_wakeup`, waker = that thread) is the caller
  blocked on it; the client span carries that thread id and core-api links
  it like a thread link. A separate BPF program, so `flows.bpf.c`'s verifier
  budget is untouched.
- 16.5 wakeup link built 2026-11-11 (product owner: "gas rilis 0.16.1 sama
  bangun wakeup link"). Agent branch `phase16.5-wakeup` (b56bc1e): new
  `bpf/wakeup.bpf.c` (kprobe `tcp_cleanup_rbuf` marks a read; raw tracepoint
  `sched_waking` reports a wake of another thread of the same process within
  2 ms, at most 4 per read), `wakeup.rs` joins it to the client span read at
  the same time (within 50 µs) and sets `artemis.caller.thread.id` only when
  the read woke exactly one thread. Shadow image `v0.16.1-shadow.1`
  (sha256:4fdd1fc3…). core-api: `linkThread` matches `thread.id` or the
  caller attribute in one search, confidence `wakeup`. Canary on demo-shop-dev
  waits for the product owner's word.
- 16.5 canary 2026-11-11 on demo-shop-dev node vmss000003 (shadow.1, about
  25 minutes, then restored to 0.16.1): the program loaded (no warning),
  3,873 wakes in the first window with none lost, and 865 client spans given a
  caller against 209 ambiguous (80 % unambiguous). content-apps' Redis
  `GET`/`SET` spans carry the Tomcat thread that serves the request, and
  `ConnectedTrace` joined two of its requests (`/province`,
  `/province/dki_jakarta`) to their Redis calls by `wakeup`, which joined
  nothing before. Most other spans with a caller are Temporal pollers, whose
  threads serve no request and join nothing. Agent CPU on that node went from
  0.065 to 0.068 cores. A release (0.16.2) waits for the product owner.
- 16.5 released 2026-11-11 (product owner: "gas"): agent 0.16.2
  (937ee5d, image sha256:5d925e7c…, chart 0.16.2), rolled by auto-update.
