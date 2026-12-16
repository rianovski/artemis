# Trace context: one trace id across services without touching app charts

Status (2026-11-14): agent 0.16.9 runs on demo-shop-dev (rolled out by
auto-update). Requests that carry a `traceparent` now join one trace there,
for example fe-promo → Cloudflare → gateway nginx → be-promo-service +
be-content-apps-service, 10 spans under one id. Temporal polls from workers
with the OTel Java agent join too. The NGF step (2) was tried and rolled back;
see the note there.

## Why requests show up as single spans

The agent's eBPF capture sees each request from outside the process. Each
captured span used to start its own trace with a random id. The hub joins spans
on read (`trace_stitch.go` in console) by connection key and thread. That
works for thread-per-request servers (Spring, Tomcat). It cannot work for
async ones, so nginx, Node.js and Temporal calls stay alone.

## 1. Agent: honour `traceparent` (done, needs a release)

A captured HTTP/1 or HTTP/2 request that carries a valid W3C `traceparent`
now produces a span in that trace. The span's parent is the span the header
names (`http1::traceparent_of`, `spans::ids`). Such spans carry
`artemis.trace.source=traceparent`.

A client span never takes the header's span id as its own. A proxy forwards
the header it received unchanged, so taking that id would make it name two
spans.

From then on, anything that sends the header joins up with no further change:

- The mobile SDKs (Android `ArtemisInterceptor`, iOS `Network.swift`) already
  send it. Backend spans then join the app's request.
- Apps with an OTel SDK.
- nginx, once it is configured as in step 2.

Release: bump the workspace version and add `deploy/chart-<version>`, as
`849682b` did. Then build the image with `scripts/build-image.sh` and run
`helm upgrade` on each cluster (`scripts/install-cluster.py`), starting with
demo-shop-dev.

## 2. nginx gateway: start a trace when none came in (config only)

**DemoShop runs NGINX Gateway Fabric 2.6** (Gateway API, 4 gateways, about 650
HTTPRoutes). There, `scripts/ngf-tracing.sh <namespaces>` prints the whole
change. Its output passes a server-side dry run on demo-shop-dev. It makes
three changes:

- a Service for the agent's intake;
- an ObservabilityPolicy per 16 routes (`ratio: 100`, `context: propagate`);
- a patch to `nginxproxy/ngf-proxy-config` that points NGF's exporter at the
  intake.

NGF reloads nginx and does not restart it. The section below is for a plain
nginx.

**Blocked on demo-shop-dev (2026-11-14).** NGF 2.6 marked all 42 policies
`TargetConflict`. It did so even after the conflicting routes were left out
(`NGF_SKIP`). Two existing routes overlap: `*.shop-b.co.id` and
`apple{sit,uat}-shop.shop-b.co.id` on `/app/download` (nginx-gateway,
nginx-gateway-uat). While any pair like that exists on a gateway, NGF accepts
no ObservabilityPolicy there.

**Applied on demo-shop-dev (2026-11-14, later the same day).** Each pair was
merged: the exact-host route (`demo-shopv2-apple{sit,uat}-app-download`) also
carries `*.shop-b.co.id` now, and the `-shop` duplicate was deleted. Backend
and path are unchanged; `/app/download` still answers 307 on both hosts. Then
the script's output and the NginxProxy patch were applied. All 649 targets
were Accepted, and the gateway pods were reloaded, not restarted. A request
with no `traceparent` now starts its trace at the gateway: a probe to
`/app/download` gave a trace of 6–10 spans rooted at demo-shop-gateway-nginx.

Not in Helm, so it is undone by:

- `helm upgrade demo-shop-gateway-routes` (nginx-gateway, nginx-gateway-uat).
  It brings the `-shop` routes back, NGF rejects every policy again and
  tracing at the gateway stops. Traffic is not affected. Durable fix: put
  both hostnames in one route in that chart's values.
- `helm upgrade ngf`. It drops the NginxProxy `telemetry` block, and the
  policies go `NginxProxyConfigNotSet`. Durable fix: set the exporter in the
  ngf chart's values.

The `artemis-intake` Service and the `artemis-tracing-*` policies are plain
objects and survive both.

**Kept by the controller since 0.16.11.** `artemis-control` now does all of
this itself when the chart sets `gatewayTracing.enabled=true`
(`crates/agent/src/gateway_tracing.rs`), once a minute, so a Helm upgrade of
the routes or of NGF is put right within a minute. It handles NGF as above
(it merges only routes with the same rules and parents) and ingress-nginx
1.10+ (the ConfigMap keys it lacks). For Traefik and older ingress-nginx it
only reports. State: ConfigMap `artemis/artemis-gateway-tracing`. Checked on
demo-shop-dev: a restored `-shop` route, a deleted policy and a removed
exporter were all back within 40 seconds, and 649/649 policies were Accepted.
To check another cluster first, without changing it, dump its objects and run
`artemis-sensor gateway-plan DIR`.

nginx can make a `traceparent` from its own `$request_id`. That id is 32 hex
characters, the same as a trace id. This needs no module and no chart change,
only a change to the gateway's nginx ConfigMap and a reload. An incoming header
is passed on unchanged.

```nginx
# http {} block
map $request_id $artemis_span_id { "~^(?<s>[0-9a-f]{16})" $s; }
map $http_traceparent $artemis_traceparent {
    ""      "00-${request_id}-${artemis_span_id}-01";
    default $http_traceparent;
}

# every location that proxies
proxy_set_header traceparent $artemis_traceparent;
```

For ingress-nginx, put the two `map`s in the controller ConfigMap's
`http-snippet` and the `proxy_set_header` in `location-snippet`.

With the release from step 1, every upstream service's server span then lands
in the request's trace. The span nginx names as parent is not exported, so the
trace page shows those spans as roots side by side under one trace id. The hub
handles a missing parent that way already. nginx's own server span is still
joined on read.

## 3. Temporal and services without an SDK: inject one (not planned)

Decision (2026-11-14): no injection into app pods. An injected language agent
runs inside the app process. It adds memory (tens to 100+ MiB for the JVM),
startup time and a few percent CPU to every pod, and that cost is not
accepted. Steps 1 and 2 add nothing to app pods. Services without an SDK keep
being joined on read by the hub. What follows is kept only as a reference.

Temporal calls are gRPC. The trace context of workflows and activities travels
in Temporal's own headers, not in the gRPC metadata the agent reads. A trace id
from the request into the worker needs a tracing interceptor inside the
worker. That is code, or an injected agent:

- **No chart change:** the OpenTelemetry Operator's admission webhook adds the
  language agent (Java, Node.js, Python, .NET, Go) to pods when their
  namespace is annotated. Install the operator once. Then create an
  `Instrumentation` in the namespace with
  `OTEL_EXPORTER_OTLP_ENDPOINT=http://$(HOST_IP):34318`, the agent's SDK
  intake. Annotate the namespace, for example
  `instrumentation.opentelemetry.io/inject-java: "true"`, and restart the pods.
- **Double counting:** the agent leaves out its own spans only for pods
  labelled `artemis.example.com/instrumentation: sdk`. An injected pod without
  that label sends both. Before injecting, either add the label through the
  webhook (a mutating policy, Kyverno for example) or teach the agent the
  operator's marker on the pod.
- **Temporal workers:** the injected Java/Node agent instruments the Temporal
  SDK's gRPC client. The workflow-to-activity link still needs the SDK's
  `OpenTelemetry` interceptor registered in the worker (one line of code per
  worker).

## Order

1. Release the agent to demo-shop-dev and check that a mobile request's trace
   now holds the backend spans.
2. Apply the nginx gateway snippet.
3. No injection into app pods (see step 3).

## Safeguards and turning it off (0.16.12)

- The reconciler runs in its own container (`gateway-tracing`) beside the
  controller, with its own memory limit (192Mi; about 86Mi at 649 routes). A
  crash there never stops agent updates (`panic = "abort"` would take the
  whole process).
- It merges only routes with the same rules and parents. It records the
  hostnames it added (`artemis.example.com/merged-hostnames`). When the
  dropped route comes back with rules of its own, those hostnames come off the
  kept route so the team's route answers them. Tested live on demo-shop-dev
  (2026-11-14).
- Spans nginx cannot send (for example while the node's agent pod restarts in
  a rollout) are dropped by nginx and logged as `OTel export failure`;
  requests are not affected. Seen for about a minute per agent rollout.

To turn it off on a cluster: `helm upgrade` the Artemis release with
`gatewayTracing.enabled=false` (the reconciler stops), then remove what it
made:

```sh
kubectl get observabilitypolicy -A -l app.kubernetes.io/managed-by=artemis -o name | xargs -r -n1 kubectl delete   # per namespace with -n
kubectl -n nginx-gateway patch nginxproxy ngf-proxy-config --type json -p '[{"op":"remove","path":"/spec/telemetry"}]'
```

Merged routes stay merged (routing is the same); the team's next Helm upgrade
brings their separate route back.

## Other edge proxies (0.16.13)

- **ingress-nginx before 1.10** (no built-in OpenTelemetry): the reconciler
  sets `http-snippet` and `location-snippet` in the controller's ConfigMap to
  the `$request_id` lines above. The controller tests the config and reloads
  nginx; it does not restart. nginx sends no span of its own here, only the
  `traceparent`, so the backends' spans share one trace id. A snippet key the
  team already set is left and reported.
- **Plain nginx and HAProxy** (their config is a file from a ConfigMap, read
  once at start): reported only, in `artemis/artemis-gateway-tracing`, with the
  lines to add as `nginx-snippet` and `haproxy-snippet`. Taking them needs a
  rollout at a time the team picks. An nginx with no `proxy_pass` (static
  files) is skipped. The HAProxy lines were checked on 2.3.4:

  ```haproxy
  # each frontend
  http-request set-var(txn.artemis_tid) uuid(4),regsub(-,,g) unless { req.hdr(traceparent) -m found }
  http-request set-header traceparent 00-%[var(txn.artemis_tid)]-%[var(txn.artemis_tid),bytes(16,16)]-01 unless { req.hdr(traceparent) -m found }
  ```
- **Istio, Envoy Gateway, Kong**: none run in our clusters yet, so nothing is
  built for them. Each can be set without a restart (Istio `Telemetry`, the
  `EnvoyProxy` CR, Kong's opentelemetry plugin) when one appears.

On demo-shop-dev the plan was: the ConfigMap of the one 1.8.1 controller
(rocketchat's Ingress), and 19 plain nginx proxies reported.
