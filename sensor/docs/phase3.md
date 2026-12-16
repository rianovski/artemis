# Phase 3: network flows (2026-10-26, in progress)

The node shadow runs `v0.1.0-shadow.42`, digest
`sha256:df8f9b6d3abe5a15538b81218ab69ad21f58ce2e308a82c7c26e8d67c7b8c5c6`,
on the same single node as the old agent (shadow.34 and earlier are
described further down as history). Pixie and its exporters remain
running. The cluster shadow stays at zero replicas because duplicating its
state series previously exhausted the hub bridge's memory limiter.

## What the current probes do

- TCP bytes, active connections and retransmits, folded by local pod,
  remote pod/service and role. The address itself is never a metric label.
- A `tcp_sendmsg` entry/return pair counts accepted bytes rather than the
  requested length: failed sends add zero and partial writes add only the
  accepted part. The in-flight map has 8,192 entries; the flow LRU map has
  32,768 entries. Map iteration is bounded.
- Closed socket addresses can be reused before the next collection. BPF
  resets such entries; Rust checks `opened_ns` before subtracting counters.
- A PID's owner is cached only within one collection. The local socket IP
  takes precedence because its process may have exited and its PID may now
  belong to another pod. Pod IPs retain
  matching service names after DNAT, with namespace-scoped selectors.
- Existing sockets infer a client/server role from ports until an observed
  establishment supplies the role. That inference is still a limitation.

The TCP retransmit hook remains a kprobe: the preceding implementation's
tracepoint caused the agent to be killed on the test node. The socket-state
tracepoint and the other probes loaded successfully in this rollout.

## Honest request and latency semantics

The first implementation counted TCP direction changes as
`unified_pixie_conn_requests_30s` and timed the gap between them as request
latency. Those are not Pixie's protocol events. In particular, an idle
server could report its next polling interval as request latency.

They now have diagnostic names `artemis_tcp_exchanges_30s` and
`artemis_tcp_exchange_latency_mean_seconds_30s`. Existing sockets infer their
role before recording an exchange, avoiding the initial client/server
reversal. These diagnostics are not used to satisfy the request contract.
The HTTP/1 collector described below now supplies matched HTTP request and
latency series directly. The old agent remains the complete reference for
all protocols; the TCP diagnostics do not fill missing protocol coverage.

## HTTP/1 capture and framing

`http1.rs` frames requests and responses, including fragmented headers,
keep-alive, pipelining, HEAD, interim 1xx responses, Content-Length, chunked
bodies/trailers, and close-delimited responses. A request starts at the first
captured request bytes; latency ends when its response body has finished,
or the socket closes for a close-delimited response. Idle time before the
next request is not latency. Malformed, ambiguous or unmatched streams do
not produce a completed request. Upgraded connections and HTTP/2 are not
handled, and encrypted TLS payloads are not decoded.

The existing send entry/return pair and a new receive entry/return pair
capture accepted/read bytes. MSG_PEEK, OOB, TRUNC and ERRQUEUE receives are
excluded. CO-RE reads the `msghdr`/`iov_iter` fields; the existing byte
counters remain separate from protocol framing. Actual HTTP method and
response prefixes refine the initial port-based role guess.

Capture is bounded to the first 4 iovecs, at most 4,095 bytes per iovec.
Uncaptured tails can skip a body only when framing already proves exactly
where those bytes belong (Content-Length, known chunk data, or a
close-delimited body). Missing headers, chunk framing or pipeline boundaries
invalidate the connection. Byte-counter gaps, lost perf events and
out-of-order events also invalidate pending requests. This remains a
coverage limit to check, not evidence of parity.

Perf rings have an 8 MiB data budget across online CPUs, with a maximum
256 pages per CPU (1 MiB on the tested node). One reader polls ready rings
and drains queued data without a fixed sleep, ordering each bounded batch
by timestamp. Parser state is limited to 512 connections, 16 KiB
headers/trailers, 128 pending requests per connection, 10,000 completions
per collection and 120 seconds of idle time. URLs, headers and bodies are
not exported or logged. Only local/remote pod/service names, status,
request count and mean latency become metrics:

- `unified_pixie_conn_requests_30s`
- `unified_pixie_conn_latency_mean_seconds_30s`
- `unified_pixie_http_requests_30s` (server side only)
- `unified_pixie_http_latency_mean_seconds_30s` (server side only)

All carry `artemis_collector="ebpf-flows"`. Idle groups receive a zero sample
so an old count is not repeatedly presented as fresh. Diagnostics are
`artemis_sensor_http_events_total{result=received|matched|lost|invalid|truncated|limited}`,
`artemis_sensor_http_connections`, `artemis_sensor_http_body_skipped_bytes_total`
and `artemis_sensor_http_capture_enabled`.

If HTTP program loading or perf buffer setup fails, the agent reloads the
TCP-only object (`flows_base.bpf.o`) and reports HTTP capture disabled.
`ARTEMIS_HTTP=off` explicitly selects that fallback. A failed HTTP experiment
must not turn existing TCP metrics off.

The shadow manifest adds IPC_LOCK for bounded perf-buffer mappings: the
old agent and the shadow share the node's perf memory accounting. The
kernel's [perf mmap accounting](https://github.com/torvalds/linux/blob/v5.15/kernel/events/core.c#L5920)
checks that capability when locked-memory limits are exceeded. No node
sysctl or hub setting was changed.

## Comparing the replacement, without borrowing Pixie's output

The Rust agent also scrapes annotated pods, including pixie-flows-exporter.
Summing all its shadow flow series therefore mixes the old exporter with
the new probes. Every direct probe metric now carries
`artemis_collector="ebpf-flows"`.

```bash
sh scripts/compare-flows.sh --json
```

This filters the candidate by that label and checks contract metrics plus
metric-name coverage. The blanket `unified_pixie_conn_.*` known-difference
exception has been removed: it used to suppress missing groups, labels and
arbitrary value differences as sampling noise. A regression test ensures
these failures stay failures.

## Initial validation and observations (shadow.22–23)

- 59 Rust tests passed, `cargo fmt --check` and `cargo clippy --all-targets
  -- -D warnings` passed.
- `sh bpf/test.sh` exercises the actual C probe logic with mocked kernel
  helpers: failed/partial sends, socket reuse and existing server roles.
  This does not replace the Linux verifier check.
- BPF compilation and the static Linux/musl build passed. The shadow
  DaemonSet rolled out and the probes loaded, without warning logs.
- Initial samples on shadow.22: 40 direct byte-flow pairs, 9 with both
  remote pod and service names. Agent RSS was about 80–84 MiB, CPU about 1m
  in `kubectl top`. These are short observations, not a soak or a budget
  acceptance. The target for core plus flows is 80 MiB.
- The strict shadow.22 comparison failed 12 of 18 checks (8 contract checks
  plus 10 name-coverage checks). Four protocol series were missing; byte
  and active-connection names existed but still had label/group/value
  differences. No memory-limiter refusals were logged by the bridge in the
  checked five-minute window. Existing duplicate-label conversion errors
  are a separate unresolved issue; the hub was not changed.
- At 14:03 WIB, shadow.23 was Ready with zero restarts. The query snapshot
  showed 53 direct byte-flow pairs, 13 with pod and service names, and
  80.125 MiB RSS. The five-minute bridge window had zero memory-limiter
  refusals and 240 duplicate-label errors. Samples can span the two latest
  shadow images. The recorded snapshot and comparison summary are in
  [phase3-shadow-check-20261026.json](phase3-shadow-check-20261026.json).

## HTTP/1 validation (shadow.34)

- 72 Rust tests passed, including fragmented/pipelined/chunked HTTP, large
  known bodies with uncaptured tails, ambiguous headers, protocol upgrades,
  perf record padding, local HTTP requests, idle sample clearing and loss
  invalidation. Formatting and macOS clippy passed.
- Native C tests passed with HTTP enabled and with the TCP-only fallback.
  They check accepted/partial sends, socket reuse, receive PEEK exclusion,
  multiple iovecs, and HTTP/2/binary prefix exclusion.
- Both BPF objects and the Linux/musl binary built successfully. The full
  HTTP program passed the Linux 5.15 verifier; fallback was also exercised
  live when perf mapping was denied before IPC_LOCK was added.
- Five read-only GET requests to the demo's existing `/healthz` returned
  successfully during the shadow check. Background demo traffic supplies
  actual 200/402/500 responses. No synthetic production data was inserted.
- The latest comparison has **8 failures out of 18 checks**, down from 12.
  All 10 name-coverage checks pass, including the four request/latency
  series that were previously absent. All 8 strict contract checks still
  fail on labels, missing groups or values. Its ten-minute window spans
  recent shadow builds, so this is not a stable-version acceptance run.

Early HTTP experiments lost events during bursty responses; shadow.34 has
larger bounded rings and a polling reader. Loss, malformed/framing gaps,
resource limits and any remaining value mismatch must still be measured;
metric-name coverage alone does not permit removing Pixie.

At 14:54 WIB, shadow.34 was Ready with zero restarts. The sample reported
3,557 matched request/response observations (both connection ends), 8,521
lost events, 14,115 invalid/framing events and about 90.17 MiB RSS. The
latest server window included 42 status-200 and one status-402 response.
Event loss is still substantial, and memory is above the 80 MiB core-plus-
flows target. The checked bridge window had zero memory-limiter refusals;
existing duplicate-label errors remained. Exact samples, image identity,
validation and the comparison findings are recorded in
[phase3-http-shadow-check-20261026.json](phase3-http-shadow-check-20261026.json).

## shadow.35–42: memory, capture integrity, parity (afternoon)

**Memory.** shadow.35 was OOM-killed at its 128 MiB limit five times in
99 minutes. The node agent listed every pod and service of the cluster each
minute for the IP map, held the raw JSON and then a full `serde_json::Value`
tree of it: one 58 MiB allocation, growing with fragmentation. The lists are
now decoded straight into the few fields the map uses (`PodRef`,
`ServiceRef`). RSS fell from 85–118 MiB to **18–34 MiB** with flows and HTTP
capture on.

**Capture integrity.** Four defects were found from the agent's own
diagnostics, each fixed and rolled out separately:

| Build | Defect | Effect |
|---|---|---|
| .37 | Any gap (capture limit, lost event) dropped the whole connection | 5 → 2,748 matched requests per 2 min |
| .38 | Every byte of a large body was copied to the perf ring | known bodies now cost a 144-byte record (`http_skip` map, agent → probe) |
| .39 | Event offsets came from the TCP byte counters, which peeks, splices and kernel readers also move | receive gaps 6,871 → 7 per 3 min (`http_seqs`, the capture path's own offsets) |
| .41 | `tcp_sendmsg`/`tcp_recvmsg` return `int`; the probes read the 64-bit register, so `-EAGAIN` looked like a 4 GiB transfer | unframeable messages ~1,060 → 0, "upgrades" 300 → 12; failed sends no longer add bytes |

A gap now resynchronises the stream at the next event that starts a message,
as Pixie does, and the interrupted response ends at its last observed bytes.
Messages are timed at their last byte, as Pixie's event parser does
(`GetTimestamp(position + f.end)`), so latency is request end to response end.
Per-CPU reordering is counted (`time_order`) but no longer drops anything;
the stream offsets are the integrity check. Every dropped message is counted
by reason in `artemis_sensor_http_failures_total`.

**Parity on the node** (`scripts/flows-parity.py`, Pixie's series against
ours, only pods on the shadow node, grouped by src/remote pod, service and
role; snapshot in [phase3-parity-20261026.json](phase3-parity-20261026.json)):

- **HTTP** per pod and status matches: demo-orders 13.0 vs 11.6 requests
  per 30 s, inventory 11.4 vs 10.3, payments 10.9 vs 9.9, node-exporter
  6.0 vs 5.8. Mean latency per status 0.248 vs 0.272 s (200), 0.053 vs
  0.061 s (402), 0.012 vs 0.011 s (500).
- **Bytes** are 3–4× Pixie's on the same pairs. The kernel's interface
  counters for the same pods settle which is right: demo-postgres sends
  ≈148 KB per 30 s on the wire, we count 126 KB of TCP payload and Pixie
  8.5 KB (orders 80/47/14 KB, inventory 69/48/19 KB). Pixie undercounts; ours
  stays under the wire total, as payload must.
- **Active connections**: same pairs within 0.81× on a 10-minute average.
- **Requests from other protocols** are 59% of Pixie's request volume on
  this node: PostgreSQL (demo-postgres as server), Redis, DNS to kube-dns,
  and the demo services' clients. The agent decodes HTTP/1 only so far.

## shadow.43–48: memory fixed, every protocol Pixie counts (evening)

**Memory.** shadow.42 was OOM-killed after an hour: RSS rose 25 → 117 MiB
while connections, series and descriptors stayed flat. A heap dump showed
only about one cycle's worth of live data in 160 anonymous mappings: musl's
allocator kept the freed pages of every cycle's batch. With mimalloc as the
global allocator (Linux only, +140 KB binary) RSS holds at **~23 MiB** with
all protocols captured.

**What Pixie counts.** The `pixie-flows-exporter` image's PxL builds
`unified_pixie_conn_requests` from `http_events`, `pgsql_events`,
`mysql_events`, `redis_events`, `dns_events` and `amqp_events`, and bytes
and active connections from `conn_stats`. Kafka and NATS are not in it. The
framers follow Pixie's stitchers
(`src/stirling/source_connectors/socket_tracer/protocols/*/stitcher.*`):

| Protocol | One request is | Not counted (as in Pixie) |
|---|---|---|
| PostgreSQL | each Query, Parse, Bind, Describe, Execute; a Query ends at CommandComplete | a portal Describe; a Bind to a named statement whose Parse was not seen |
| MySQL | each command packet; QUIT, STMT_CLOSE, STMT_SEND_LONG_DATA count with no wait | FIELD_LIST, STMT_FETCH, STATISTICS, PROCESS_INFO, CHANGE_USER, dumps |
| Redis | each command; a published message counts alone | MONITOR connections |
| AMQP | every frame; a client's synchronous method waits for the server's next synchronous method on its channel | a server synchronous method nobody waits for |
| DNS (UDP) | each query, matched to its response by id | — |
| Kafka | each request, by correlation id (acks=0 Produce has none) | all: own series `artemis_kafka_requests_30s` |

The probe recognises each protocol from the first bytes of a connection
(Pixie's inference rules: whole well-formed headers only, 32 tries per
socket). DNS comes from new `udp[v6]_sendmsg/recvmsg` probes on port 53: one
flow per socket and peer, so a resolver's unconnected socket and CoreDNS's
listener split by peer; a DNS flow that stops moving is dropped after one
read. Known bodies of every length-framed protocol go to the probe's skip
map, as HTTP bodies already did, which ended the kernel ring overflows the
new volume caused.

**Volume.** HTTP is 93% of captured bytes on this node (≈470 KB/s, mostly
chunked scrape bodies, whose small chunks cannot be skipped). Bursts every
~5 minutes overflowed the 1 MiB-per-CPU rings (~170 events each); the rings
are now 2 MiB per CPU (16 MiB host budget): **0 lost in 15 minutes**, RSS
29–30 MiB. `artemis_sensor_capture_events_total` / `_bytes_total` and
`artemis_sensor_capture_requests_30s` break capture down by protocol.

**The agent's own connections** were missing: in its private cgroup
namespace its own `/proc/<pid>/cgroup` reads `0::/`, without the pod uid. The
DaemonSet now passes `POD_UID` (downward API); the hub export pair matches
Pixie's (141.7 vs 144 KB per 30 s).

**Parity on the node** (10-minute window, shadow.48): bytes and active
connections as before (active 0.91×). Requests per pair where both sides
name the same peer agree for HTTP and server-side DNS/Redis (e.g. orders →
inventory 5.5 vs 4.8, redis ← integrations 4.8 vs 6.0, kube-dns clients
2.3–2.9 vs 1.7–3.0). The rest is Pixie's own behaviour, visible in its
numbers:

- client calls to ClusterIPs come out as `unresolved` in Pixie (orders,
  inventory, payments ≈11 per 30 s each); the agent names the service;
- Pixie has no client-side PostgreSQL, Redis or AMQP records for the demo
  services (inventory → postgres 11.2, → rabbitmq 21.8, → redis 6.3 per
  30 s here), and on the server side reports a **25.8 s** mean PostgreSQL
  latency for artemis-integrations' queries (ours 2.8 ms… 17 ms);
- its stitchers drop a response that lands in a later poll than its
  request (`resps->clear()`), so it undercounts busy connections.

## shadow.52–61: HTTP/2, every kernel, more than one node

**HTTP/2.** The probe recognises the client preface and, mid-stream, whole
SETTINGS, PING, WINDOW_UPDATE and HEADERS frames (Pixie's rules). The agent
frames HTTP/2 and keeps a partial HPACK table, enough for `:status` and
header sizes (Huffman included; RFC 7541 examples in the tests). About 230
HTTP/2 requests per 30 s on drsmoke01. TLS (Go and OpenSSL uprobes) is not
built and will not be: it stays with Pixie.

**Kernels.** The shadow DaemonSet now runs on four nodes: drsmoke01 (5.15),
drdtwrhs1 (4.18, RHEL 8.10), ddvsntr01 (5.4, Ubuntu 20.04) and dr-jump2
(5.14, RHEL 9.4). The full capture object loads on all four. What each one
needed:

| Kernel | Failure | Fix |
|---|---|---|
| all | verifier passed 1M instructions (shadow.52–53) | inference runs once from one call site; HTTP/2 checks short-circuit |
| 5.14 (RHEL 9) | CO-RE poisoned `iov_iter.iov`; the backport has 6.x's `__iov`/`ubuf` | `iov_iter___v6` flavor with field-exists and `ITER_UBUF` enum relocations |
| 5.14 (RHEL 9) | no socket ever closed: the tracepoint header has an extra field, `skaddr` sits at 16 | the tracepoint struct is read through CO-RE (`trace_event_raw_inet_sock_set_state`) |
| 5.4 | map creation EPERM | `RLIMIT_MEMLOCK` raised before load |
| 5.4 | "BPF_STX uses reserved fields" (fetch atomics) | built with `-mcpu=v2` |
| 5.4 | "R5 min value is negative" before perf output | length re-clamped in asm |
| RHEL | `/proc/pressure` absent | collector skips, as node_exporter |

**Short connections.** A socket that closed was read after its address was
reused by the next connection, so short HTTP clients counted almost nothing
(client 0.54, server 0.016 of the bytes cAdvisor saw). Closed sockets now
move to their own map at `TCP_CLOSE` and are read before live ones
(`artemis_sensor_flow_sockets{state}`). A busy window folds completions per
pair and status instead of dropping them past the cap (ddvsntr01: matched
200k → 468k per 10 min), and the connection cap is 8192.

**Controlled transfers** (1 MB per connection to drsmoke01, shadow.61;
agent bytes over cAdvisor's interface bytes):

| Client kernel | client sent | server received |
|---|---|---|
| 4.18 | 0.994 | 0.996 |
| 5.4 | 0.989 | 1.004 |
| 5.14 | 0.981 | 1.005 |

**Across nodes** (`scripts/flows-crossnode.py`, 10 minutes of live traffic,
[phase3-crossnode-20261026.json](phase3-crossnode-20261026.json)): a
connection seen by the agent on both ends agrees with itself.

| Pair | client sent = server received | client received = server sent | requests |
|---|---|---|---|
| 5.4 → 5.15 | 1.006 | 0.960 | 0.947 |
| 5.14 → 4.18 | 1.001 | 1.000 | — |
| 4.18 → 5.14 | 0.999 | 1.002 | — |

**Pixie on drsmoke01** (shadow.61,
[phase3-parity-multinode-20261026.json](phase3-parity-multinode-20261026.json)):
61 of 67 pairs in common. The pairs we miss carry 1% of Pixie's sent bytes
and 7% of its received bytes. Bytes are 2.4× Pixie's (its known undercount,
above). Active connections are 0.79×. Requests are 1.27×, with 31% of
Pixie's request volume on pairs where we name a peer differently (ClusterIP
`unresolved` in Pixie).

**Health** over the same window: 0 events lost and 0 limited on every node.
ddvsntr01 (the busiest node) shows about 2k byte gaps each way per 10 min
against 1.48M events. RSS peaks at 31–53 MiB and CPU sits at 0.008–0.039
cores per node. On drsmoke01 the agent's 0.013 cores compare with 0.13 cores
for today's agent plus Pixie.

## Remaining before phase 3 can pass

- TLS plaintext (Go and OpenSSL uprobes) is not built. Pixie keeps that
  coverage until it is retired with the hub plan.
- HTTP/2, the kernels (4.18, 5.4, 5.14, 5.15) and multi-node parity are done.

The hub is unchanged.
