# Phase 8: spans from the agent's own capture, no Alloy

Approved 2026-11-02. Goal: one pod and one small binary. Beyla's spans and
`pyroscope.ebpf`'s interpreter profiles move into the Rust agent, and the
222 MB Alloy image goes.

## Phase 0: what Beyla sends (demo-shop-dev, 2026-11-02)

About 185 spans/s: client 110, server 34, internal 32, consumer 10, producer 1.

| Beyla sends | Native |
|---|---|
| HTTP/1, HTTP/2, gRPC server and client | yes |
| SQL verb and table; Redis command (client side) | yes (`EXECUTE` when the statement was prepared before capture began) |
| `CONNECT` client spans (46/s), `in queue`/`processing` internal spans (30/s) | dropped on purpose |
| Kafka produce/consume with topic | not yet (the parser has no topic); phase 2 |
| Query strings (`url.query`, `url.full`) | never: a span carries the path only, with identifiers folded |
| TLS plaintext from Go through uprobes | no: kprobes see ciphertext. Measure the loss in phase 2 |
| Parent and child inside one service | no: each span is its own trace, as with propagation off today |

Profiles have only `process_cpu` and `offcpu`; which languages depend on the
Alloy profiler is measured in phase 3.

## Phase 1: `ARTEMIS_SPANS=on` (chart `agent.nativeSpans`, off by default)

`spans.rs` turns each completed request into an OTLP span and hands it to the
intake's queue, so it is enriched and sent like any other. Not sent: probes and
scrapes, connection upkeep, blocking reads, a database's own side, pods labelled
`artemis.example.com/instrumentation=sdk`, processes seen talking to an OTLP port.
Routes are capped at 200 per service. VMs have no flows, so no spans yet.

Canary, lab-k3s node node-a2 with no Beyla on it, shadow.92/93:
Tempo received spans named by workload, span metrics and their services filled,
the agent used 10m CPU and 110 MiB. The first build sent 126 spans/s, mostly
noise; filtered it sent 14/s. The k3s DaemonSet was then restored.
shadow.94 adds the workload name in `k8s.owner.name` and a few more filters; it
has unit tests but has not run on a cluster.

Not compared yet: native against Beyla on the same traffic. That is phase 2.

## Still to do

2. Side by side on one demo-shop-dev node, including a node where Beyla is killed.
3. Interpreter profiling, Python first.
4. Chart without `artemis-beyla` and `agent-profiler`, traces on by default.

## Phase 2, first reading (demo-shop-dev, 2026-11-02, shadow.94, 120 s)

Beyla stable on the node aside, Beyla and native were close where both ran:
temporaltest-matching server 331/318, client 326/286; rocketchat-nats client
80/72. On a node where Beyla stayed up it saw 31 server traces against native's
417, and where Beyla was in CrashLoopBackOff native carried on alone. Native
sends nothing for health routes, its own pod, or cortex-agent's traffic. gRPC
routes were folded by a digit in the package name; fixed in shadow.95.
Agent 31-51m CPU, 135-142 MiB; Beyla about 600 MiB.

## Phase 2, second reading (demo-shop-dev, 2026-11-03, shadow.95, 120 s, limit 800)

The hub refused every trace until about 00:45 UTC (limiter at 384 MiB), so this
window starts after that. Canaries ran 8 h with no restart; the agent used
31-53m CPU and 184-253 MiB, against a cluster median of 138 MiB. Whether that
memory settles is not known. gRPC methods now keep their full name.

| Node | Kind | Beyla | Native |
|---|---|---|---|
| dev vmss000002 | server | 127 | 94 |
| dev vmss000002 | client | 107 | 46 |
| stg vmss000002 (Beyla 2 restarts) | server | 25 | 597 |
| stg vmss000002 | client | 29 | 785 |
| dev vmss000001 (Beyla crash loop, 89 restarts) | server | 0 | 1 |
| dev vmss000001 | client | 0 | 177 |

temporaltest-matching: server 104/94, client 76/43, so native client spans are
lower by more than the first reading showed; cause unknown. Seen only by Beyla:
rocketchat-nats client (21), opencost and cortex-agent. The native first read on
dev vmss000002, minutes earlier, was 0 server spans while the hub had just
restarted, so short windows after a hub restart mean nothing.
Phase 4 should not drop Beyla until the client gap has a cause.

## Phase 2, the client gap (2026-11-03, same node, 120 s windows)

temporaltest-matching client, Beyla/native, by window age: 120 s 457/491, 300 s
257/526, 480 s 427/419, 660 s 493/307. Neither is steadily lower, so the 43/76
of the second reading is not a steady loss; both sides move and the cause of the
swings is unmeasured. Capture counters show no loss (`lost` 0, spans `dropped` 0).
AddActivityTask is the one route Beyla keeps seeing and native mostly does not
(5-16 against 0-1). Unproven guess: the pods are 96 days old, so an HPACK entry
learned before the agent started is unknown and that request has no name, hence
no span.

## Phase 3, first measurement (demo-shop-dev, 2026-11-03, 15 min, 184 services)

Alloy's profiler reads more than Python, so "interpreter profiling, Python first"
was the wrong size. From the frame names in Pyroscope:

- Python: 2 services with `<module>` frames, 5 CPU-seconds of the 15 minutes.
- Java: real methods (`java.lang.reflect.Method.invoke`) on `elasticsearch`, 296 of
  884 names. Not on `elastic-elasticsearch-data` in the same window.
- Node: `V8::*` frame kinds on `user-management` and `n8n`; JavaScript function
  names were not checked.

Writing Python alone would drop almost nothing from what Alloy is needed for.
Java and V8 unwinders in Rust are the real cost of removing the profiler. No code
written for this phase yet; the decision is the product owner's.

## Beyla removed: chart 0.12.0 (2026-11-03)

Product owner's call, ahead of phase 3: `templates/artemis-beyla.yaml` is gone and
`agent.nativeSpans` defaults to true. The Alloy profiler stays, with its Java, V8
and Python frames. `--reuse-values` keeps stored values, so an upgrade must set
`agent.nativeSpans=true`, and `agent.updateStrategy=RollingUpdate` where a canary
left OnDelete. Rendered against demo-shop-dev's values, the only change from 0.11.7
is the removed DaemonSet and ConfigMap. Not yet installed on any cluster.
Known cost: spans inside TLS, Kafka topics and AddActivityTask on old connections.

Installed on demo-shop-dev 2026-11-03 09:02 WIB: 30/30 agents updated, 0 restarts, native spans from all 30 nodes, hub traces all 200.

## Parity fixes after Beyla's removal (2026-11-03, shadow.98, chart 0.12.1)

What Beyla showed and native did not, and what closes it:

- Kafka: spans name their topic (`publish <topic>`, `process <topic>`), kind
  producer/consumer, `messaging.*` attributes; Produce and Fetch below v13.
- HTTP/2 on a connection older than the agent: a request whose path sits in
  HPACK's dynamic table from before the capture is still a span, named by
  its method (temporal's `AddActivityTask` case).
- TLS, OpenSSL: uprobes on SSL_write/SSL_read and their _ex forms, attached
  once per libssl file (or Node.js binary) found in `/proc/<pid>/maps`. The
  socket is the one a tcp_* call inside the SSL call used, else the one the
  SSL object used before; such a socket's ciphertext is no longer captured.
  Cortex XDR's and Tanium's own copies are skipped.
- TLS, Go crypto/tls: `(*Conn).Write`/`Read` found by name in the symbol
  table or Go's pclntab (stripped binaries), Go 1.18+ (register ABI). Entry
  probes plus a probe on each RET (decoded with iced-x86), keyed by
  goroutine, since uretprobes break when Go moves the stack.
- New processes are looked at every 10 s, all again every 5 min.
- opencost (`GET /healthz`) and cortex-agent stay out on purpose: health
  routes and the security agent's own traffic are filtered.

k3s canary on node-a2: all 12 programs passed the verifier; 54 TLS
files probed (libssl, node, k3s, loki, prometheus, alloy); 20/20 HTTPS
requests from Python (OpenSSL 3.5) and 20/20 from a stripped Go binary
became spans with path, status and port 443; Kubernetes API calls from pods
(longhorn, prometheus, awx) now appear by route. Agent 30-33m CPU,
143-166 MiB. The k3s DaemonSet was restored afterwards.

### shadow.100, chart 0.12.2

On demo-shop-dev with 0.12.1 the Node.js Kafka consumers still had no TLS
spans, for two reasons. A process whose own executable is `node` was marked
looked-at by the Go check, so its OpenSSL probes were skipped; Go programs
now have their own set. And Node runs OpenSSL on memory buffers, so its SSL
calls make no tcp_* call: an SSL object that ends a call (or SSL_do_handshake)
knowing no socket now takes its thread's next send within 5 ms, which is
libuv flushing it. Cortex XDR's own Go binary is no longer probed. k3s
canary: HTTPS from a Node 25 pod (OpenSSL 3.5.5, static) became client spans
with port 443 and status 200. The k3s DaemonSet was restored afterwards.
Note: chart upgrades need `--reset-then-reuse-values`; `--reuse-values`
keeps the old chart's image default.
