//! SDK intake: OTLP traces from applications on this node, over gRPC
//! (`:34317`) and HTTP (`:34318`) on the node IP, like a host APM agent.
//! Each batch's resources get the pod's Kubernetes metadata and Artemis tags
//! (what today's agent does with k8sattributes and its identity transform),
//! then go to the hub. Spans themselves are passed through untouched.

use crate::export::{gzip, Exporter, Spool};
use crate::kube::Pod;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode};
use prost::Message;
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// Only what enrichment touches is decoded; scope spans stay raw bytes.

#[derive(Clone, PartialEq, Message)]
pub struct TraceRequest {
    #[prost(message, repeated, tag = "1")]
    pub resource_spans: Vec<ResourceSpans>,
}

#[derive(Clone, PartialEq, Message)]
pub struct ResourceSpans {
    #[prost(message, optional, tag = "1")]
    pub resource: Option<RawResource>,
    #[prost(bytes = "vec", repeated, tag = "2")]
    pub scope_spans: Vec<Vec<u8>>,
    #[prost(string, tag = "3")]
    pub schema_url: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct RawResource {
    #[prost(message, repeated, tag = "1")]
    pub attributes: Vec<RawKeyValue>,
    #[prost(uint32, tag = "2")]
    pub dropped_attributes_count: u32,
}

#[derive(Clone, PartialEq, Message)]
pub struct RawKeyValue {
    #[prost(string, tag = "1")]
    pub key: String,
    /// The AnyValue message, kept as it came.
    #[prost(bytes = "vec", tag = "2")]
    pub value: Vec<u8>,
}

fn string_of(raw: &[u8]) -> Option<String> {
    crate::otlp::AnyValue::decode(raw)
        .ok()
        .map(|v| v.string_value)
        .filter(|s| !s.is_empty())
}

pub(crate) fn string_value(s: &str) -> Vec<u8> {
    crate::otlp::AnyValue {
        string_value: s.to_string(),
    }
    .encode_to_vec()
}

struct Attrs<'a>(&'a mut Vec<RawKeyValue>);

impl Attrs<'_> {
    fn get(&self, key: &str) -> Option<String> {
        self.0
            .iter()
            .find(|a| a.key == key)
            .and_then(|a| string_of(&a.value))
    }
    fn has(&self, key: &str) -> bool {
        self.0.iter().any(|a| a.key == key)
    }
    fn set(&mut self, key: &str, value: &str) {
        match self.0.iter_mut().find(|a| a.key == key) {
            Some(a) => a.value = string_value(value),
            None => self.0.push(RawKeyValue {
                key: key.to_string(),
                value: string_value(value),
            }),
        }
    }
    fn set_absent(&mut self, key: &str, value: &str) {
        if !value.is_empty() && !self.has(key) {
            self.set(key, value);
        }
    }
    fn delete(&mut self, key: &str) {
        self.0.retain(|a| a.key != key);
    }
}

pub struct Identity {
    pub cluster: String,
    pub node: String,
    pub project: String,
    pub env: String,
    /// A VM: every span also names the host (`host.name`, `k8s.node.name`),
    /// as today's VM package does.
    pub vm: bool,
}

/// The pods on this node, looked up by UID and by IP (an IP two pods share,
/// as host-network pods do, names neither).
pub struct PodIndex<'a> {
    by_uid: HashMap<&'a str, &'a Pod>,
    by_ip: HashMap<&'a str, Option<&'a Pod>>,
}

impl<'a> PodIndex<'a> {
    pub fn new(pods: &'a [Pod]) -> Self {
        let mut by_ip: HashMap<&str, Option<&Pod>> = HashMap::new();
        for p in pods
            .iter()
            .filter(|p| !p.ip.is_empty() && p.phase == "Running")
        {
            by_ip
                .entry(p.ip.as_str())
                .and_modify(|e| *e = None)
                .or_insert(Some(p));
        }
        PodIndex {
            by_uid: pods.iter().map(|p| (p.uid.as_str(), p)).collect(),
            by_ip,
        }
    }

    fn find(&self, attrs: &Attrs, peer: Option<IpAddr>) -> Option<&'a Pod> {
        if let Some(p) = attrs
            .get("k8s.pod.uid")
            .and_then(|u| self.by_uid.get(u.as_str()).copied())
        {
            return Some(p);
        }
        let ip = attrs
            .get("k8s.pod.ip")
            .or_else(|| peer.map(|ip| ip.to_string()))?;
        self.by_ip.get(ip.as_str()).copied().flatten()
    }
}

fn deployment_of(pod: &Pod) -> String {
    pod.owners
        .iter()
        .find(|(k, _)| k == "ReplicaSet")
        .and_then(|(_, n)| n.rsplit_once('-').map(|(b, _)| b.to_string()))
        .unwrap_or_default()
}

/// Adds pod metadata and Artemis tags to every resource of a batch.
pub fn enrich(req: &mut TraceRequest, pods: &PodIndex, id: &Identity, peer: Option<IpAddr>) {
    for rs in &mut req.resource_spans {
        let resource = rs.resource.get_or_insert_with(Default::default);
        let mut a = Attrs(&mut resource.attributes);
        let pod = pods.find(&a, peer);
        if let Some(pod) = pod {
            a.set_absent("k8s.namespace.name", &pod.namespace);
            a.set_absent("k8s.pod.name", &pod.name);
            a.set_absent("k8s.pod.uid", &pod.uid);
            a.set_absent("k8s.deployment.name", &deployment_of(pod));
            a.set_absent("k8s.node.name", &id.node);
            // A project the SDK set itself wins, then the pod's or its
            // namespace's (`crate::projects`).
            a.set_absent(
                "artemis.project",
                &crate::projects::of_pod(pod, &id.project),
            );
            for (label, tag) in [
                ("artemis.example.com/env", "artemis.env"),
                ("artemis.example.com/service", "artemis.service"),
                ("artemis.example.com/version", "artemis.version"),
                ("app.kubernetes.io/name", "artemis.k8s_app"),
            ] {
                if let Some(v) = pod.labels.get(label) {
                    a.set_absent(tag, v);
                }
            }
            // Line of code (phase 17.0): the commit the deploy pipeline put on
            // the pod. The APM webhook hands it to the tracers it injects, but
            // an application with its own OpenTelemetry SDK is left alone, so
            // its spans get it here. A value the SDK set itself wins.
            if let Some((commit, repo)) = crate::apm::vcs_from(
                pod.annotations
                    .get("artemis.example.com/commit")
                    .map(String::as_str),
                pod.annotations
                    .get("artemis.example.com/repository")
                    .map(String::as_str),
            ) {
                a.set_absent("vcs.ref.head.revision", &commit);
                a.set_absent("vcs.repository.url.full", &repo);
            }
        }
        // Today's "identity" transform, in its order.
        a.set("k8s.cluster.name", &id.cluster);
        if id.vm {
            a.set("host.name", &id.node);
            a.set("k8s.node.name", &id.node);
        }
        a.set("deployment.environment.name", &id.env);
        if let Some(env) = a.get("artemis.env") {
            a.set("deployment.environment.name", &env);
        }
        if !a.has("artemis.project") {
            a.set("artemis.project", &id.project);
        }
        if let Some(pod) = pod {
            // A pod's service is named by the pod, the same rule its eBPF
            // spans follow (`podtags::service_name`), so an application that
            // starts sending its own spans keeps its name and history, and
            // nobody has to set OTEL_SERVICE_NAME. A name the SDK chose
            // differently is kept beside it.
            let container = a
                .get("k8s.container.name")
                .or_else(|| pod.containers.values().next().cloned())
                .unwrap_or_default();
            let service = crate::podtags::service_name(pod, &container);
            if !service.is_empty() {
                if let Some(own) = a.get("service.name") {
                    if own != service && !own.starts_with("unknown_service") {
                        a.set("artemis.sdk.service_name", &own);
                    }
                }
                a.set("service.name", &service);
            }
        } else if a.get("telemetry.sdk.name").as_deref() == Some("beyla") {
            if let Some(app) = a.get("artemis.k8s_app") {
                a.set("service.name", &app);
            }
            // After the label: a shared chart gives all its workloads the same one.
            if let Some(owner) = a.get("k8s.owner.name") {
                a.set("service.name", &owner);
            }
        }
        if let Some(service) = a.get("artemis.service") {
            a.set("service.name", &service);
        }
        if let Some(version) = a.get("artemis.version") {
            a.set("service.version", &version);
        }
        for k in [
            "artemis.env",
            "artemis.service",
            "artemis.version",
            "artemis.k8s_app",
        ] {
            a.delete(k);
        }
        // The agent's own spans are named when they are built.
        if a.get("telemetry.sdk.name").as_deref() != Some("artemis-sensor") {
            let service = a.get("service.name").unwrap_or_default();
            rs.scope_spans.retain_mut(|scope| {
                if drop_tracer_calls(scope) {
                    return false;
                }
                name_server_spans(scope, &service);
                true
            });
        }
    }
    req.resource_spans.retain(|rs| !rs.scope_spans.is_empty());
}

// A second tracer in the same process (dd-trace beside OpenTelemetry: the
// app keeps its Datadog setup and Artemis's APM injects OTel, or the app ships
// both) posts its traces, config polls, telemetry and profiles to its own
// agent, and OpenTelemetry's HTTP instrumentation traces every one of those
// posts. They run on timers, outside any request, so each is a trace of one
// client span: on DemoShop (2026-11-17) 572 of 1 000 traces in an hour, all
// failing where no Datadog agent exists. They are the tracer's work, not the
// application's, so they are dropped here; the hub's `tracer_noise.go`
// already hides the same calls in its pages, by the same rule.

/// Spans dropped because they were a tracer posting to its own agent.
pub static TRACER_SPANS_DROPPED: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

const SPAN_KIND_CLIENT: i32 = 3;
const TRACER_PORTS: [u16; 2] = [8125, 8126];
// Paths only a Datadog agent serves: traces, remote config, telemetry,
// profiles, the EVP proxy, DogStatsD over HTTP, and /info.
const TRACER_PATHS: [&str; 9] = [
    "/v0.3/",
    "/v0.4/",
    "/v0.5/",
    "/v0.7/",
    "/telemetry/",
    "/profiling/",
    "/evp_proxy/",
    "/dogstatsd/",
    "/info",
];

/// A string or integer attribute value (OTel sends `server.port` as an int).
#[derive(Clone, PartialEq, Message)]
struct ScalarValue {
    #[prost(string, tag = "1")]
    string_value: String,
    #[prost(int64, tag = "3")]
    int_value: i64,
}

fn scalar(span: &RawSpan, key: &str) -> Option<String> {
    let raw = span.attributes.iter().find(|a| a.key == key)?;
    let v = ScalarValue::decode(raw.value.as_slice()).ok()?;
    if !v.string_value.is_empty() {
        Some(v.string_value)
    } else if v.int_value != 0 {
        Some(v.int_value.to_string())
    } else {
        None
    }
}

/// Host, port and path of `scheme://host[:port]/path`, IPv6 in brackets.
fn split_url(url: &str) -> Option<(String, Option<u16>, String)> {
    let rest = url.split_once("://")?.1;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, after) = v6.split_once(']')?;
        (h, after.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    Some((
        host.to_ascii_lowercase(),
        port.and_then(|p| p.parse().ok()),
        path.to_string(),
    ))
}

/// `datadog-agent`, `dd-agent` or `datadog`, alone or followed by `.` or `-`
/// (`datadog-agent.datadog.svc.cluster.local`), as the hub's rule reads.
fn tracer_host(host: &str) -> bool {
    ["datadog-agent", "dd-agent", "datadog"].iter().any(|name| {
        host.strip_prefix(name)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '-']))
    })
}

fn local_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// A client span to another tracer's agent: a Datadog agent host, a local
/// address on an agent port, or any address on an agent port with a path
/// only that agent serves (DD_AGENT_HOST may name the node's IP).
fn is_tracer_call(span: &RawSpan) -> bool {
    if span.kind != SPAN_KIND_CLIENT {
        return false;
    }
    let url = scalar(span, "url.full").or_else(|| scalar(span, "http.url"));
    let parsed = url.as_deref().and_then(split_url);
    let host = scalar(span, "server.address")
        .or_else(|| scalar(span, "net.peer.name"))
        .map(|h| h.to_ascii_lowercase())
        .or_else(|| parsed.as_ref().map(|p| p.0.clone()));
    let port = scalar(span, "server.port")
        .or_else(|| scalar(span, "net.peer.port"))
        .and_then(|p| p.parse::<u16>().ok())
        .or_else(|| parsed.as_ref().and_then(|p| p.1));
    let Some(host) = host else { return false };
    if tracer_host(&host) {
        return true;
    }
    if !port.is_some_and(|p| TRACER_PORTS.contains(&p)) {
        return false;
    }
    if local_host(&host) {
        return true;
    }
    let path = parsed
        .map(|p| p.2)
        .or_else(|| scalar(span, "url.path"))
        .or_else(|| scalar(span, "http.target"))
        .unwrap_or_default();
    TRACER_PATHS.iter().any(|p| path.starts_with(p))
}

/// Removes one scope's tracer calls; the bytes change only when one was
/// there. True when nothing is left of the scope, so it is dropped too.
fn drop_tracer_calls(scope: &mut Vec<u8>) -> bool {
    let Ok(mut decoded) = RawScopeSpans::decode(scope.as_slice()) else {
        return false;
    };
    let before = decoded.spans.len();
    decoded.spans.retain(|span| !is_tracer_call(span));
    let dropped = before - decoded.spans.len();
    if dropped == 0 {
        return false;
    }
    TRACER_SPANS_DROPPED.fetch_add(dropped as u64, std::sync::atomic::Ordering::Relaxed);
    if decoded.spans.is_empty() {
        return true;
    }
    *scope = decoded.encode_to_vec();
    false
}

// An SDK's server span is sometimes named by its method alone ("GET"): Node's
// HTTP instrumentation does that when no framework sets a route, Next.js
// among them. Every request of the service would then be one endpoint. Such a
// span is named as the agent names its own, "GET /orders/*", from the path the
// span carries (`url.path`, else the old `http.target`), and gets that shape
// as `http.route`, with the same per-service limit on routes. A span that has
// a route, or a name of its own, is left as it came.

#[derive(Clone, PartialEq, Message)]
pub(crate) struct RawScopeSpans {
    #[prost(bytes = "vec", optional, tag = "1")]
    pub(crate) scope: Option<Vec<u8>>,
    #[prost(message, repeated, tag = "2")]
    pub(crate) spans: Vec<RawSpan>,
    #[prost(string, tag = "3")]
    pub(crate) schema_url: String,
}

/// Every field of an OTLP span, so re-encoding loses nothing; what is not
/// read stays raw bytes.
#[derive(Clone, PartialEq, Message)]
pub(crate) struct RawSpan {
    #[prost(bytes = "vec", tag = "1")]
    pub(crate) trace_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    pub(crate) span_id: Vec<u8>,
    #[prost(string, tag = "3")]
    pub(crate) trace_state: String,
    #[prost(bytes = "vec", tag = "4")]
    pub(crate) parent_span_id: Vec<u8>,
    #[prost(string, tag = "5")]
    pub(crate) name: String,
    #[prost(int32, tag = "6")]
    pub(crate) kind: i32,
    #[prost(fixed64, tag = "7")]
    pub(crate) start_time_unix_nano: u64,
    #[prost(fixed64, tag = "8")]
    pub(crate) end_time_unix_nano: u64,
    #[prost(message, repeated, tag = "9")]
    pub(crate) attributes: Vec<RawKeyValue>,
    #[prost(uint32, tag = "10")]
    pub(crate) dropped_attributes_count: u32,
    #[prost(bytes = "vec", repeated, tag = "11")]
    pub(crate) events: Vec<Vec<u8>>,
    #[prost(uint32, tag = "12")]
    pub(crate) dropped_events_count: u32,
    #[prost(bytes = "vec", repeated, tag = "13")]
    pub(crate) links: Vec<Vec<u8>>,
    #[prost(uint32, tag = "14")]
    pub(crate) dropped_links_count: u32,
    #[prost(bytes = "vec", optional, tag = "15")]
    pub(crate) status: Option<Vec<u8>>,
    #[prost(fixed32, tag = "16")]
    pub(crate) flags: u32,
}

pub(crate) const SPAN_KIND_SERVER: i32 = 2;

const BARE_METHODS: [&str; 9] = [
    "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "CONNECT", "TRACE",
];

fn sdk_routes() -> &'static Mutex<crate::spans::Routes> {
    static ROUTES: std::sync::OnceLock<Mutex<crate::spans::Routes>> = std::sync::OnceLock::new();
    ROUTES.get_or_init(Default::default)
}

/// Names one scope's bare-method server spans; the bytes change only when a
/// span was renamed.
fn name_server_spans(scope: &mut Vec<u8>, service: &str) {
    let Ok(mut decoded) = RawScopeSpans::decode(scope.as_slice()) else {
        return;
    };
    let mut changed = false;
    for span in &mut decoded.spans {
        if span.kind != SPAN_KIND_SERVER || !BARE_METHODS.contains(&span.name.as_str()) {
            continue;
        }
        let mut a = Attrs(&mut span.attributes);
        if a.has("http.route") {
            continue;
        }
        let Some(target) = a.get("url.path").or_else(|| a.get("http.target")) else {
            continue;
        };
        let route = crate::spans::route(&target);
        if route.is_empty() {
            continue;
        }
        let route = match sdk_routes().lock() {
            Ok(mut routes) => routes.limit(service, route),
            Err(_) => continue,
        };
        a.set("http.route", &route);
        span.name = format!("{} {}", span.name, route);
        changed = true;
    }
    if changed {
        *scope = decoded.encode_to_vec();
    }
}

/// Where a mobile app's spans belong. The app key decides all of it: a device
/// can claim any `service.name` or cluster, so those are overwritten, and
/// Kubernetes names a phone cannot have are removed.
pub struct MobileIdentity<'a> {
    pub service: &'a str,
    pub cluster: &'a str,
    pub project: &'a str,
    pub env: &'a str,
}

pub fn set_mobile_identity(req: &mut TraceRequest, id: &MobileIdentity) {
    for rs in &mut req.resource_spans {
        let resource = rs.resource.get_or_insert_with(Default::default);
        let mut a = Attrs(&mut resource.attributes);
        a.0.retain(|kv| !kv.key.starts_with("k8s.") && !kv.key.starts_with("artemis."));
        for k in ["host.name", "host.id", "deployment.environment"] {
            a.delete(k);
        }
        a.set("service.name", id.service);
        a.set("k8s.cluster.name", id.cluster);
        a.set("artemis.project", id.project);
        a.set("artemis.telemetry", "mobile");
        if !id.env.is_empty() {
            a.set("deployment.environment.name", id.env);
        }
    }
}

// --- Servers ---

pub struct Shared {
    pub pods: Arc<Mutex<Vec<Pod>>>,
    pub id: Identity,
    pub out: Batches,
    pub received: Mutex<(u64, u64)>, // (accepted batches, rejected batches)
}

/// A batch unpacked is at most this: the agent runs in half a gigabyte.
const MAX_UNPACKED: usize = 64 << 20;

pub(crate) fn gunzip(b: &[u8]) -> Option<Vec<u8>> {
    crate::httpd::gunzip(b, MAX_UNPACKED)
}

/// Decodes, enriches and queues one batch; false when it is not OTLP traces.
fn accept(shared: &Shared, body: &[u8], peer: Option<IpAddr>) -> bool {
    let Ok(req) = TraceRequest::decode(body) else {
        if let Ok(mut r) = shared.received.lock() {
            r.1 += 1;
        }
        return false;
    };
    accept_request(shared, req, peer);
    true
}

/// Enriches and queues one decoded batch (OTLP, or converted from Datadog).
pub(crate) fn accept_request(shared: &Shared, mut req: TraceRequest, peer: Option<IpAddr>) {
    let pods = shared.pods.lock().map(|p| p.clone()).unwrap_or_default();
    enrich(&mut req, &PodIndex::new(&pods), &shared.id, peer);
    // A full queue means the hub is behind: drop rather than grow.
    let queued = shared.out.try_send(req.encode_to_vec());
    if let Ok(mut r) = shared.received.lock() {
        if queued {
            r.0 += 1
        } else {
            r.1 += 1
        }
    }
}

pub(crate) type Body = http_body_util::combinators::BoxBody<Bytes, Infallible>;

pub(crate) fn reply(status: StatusCode, content_type: &str, body: Vec<u8>) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("Content-Type", content_type)
        .body(Full::new(Bytes::from(body)).boxed())
        .expect("valid response")
}

fn grpc_reply(status: u32, message: &str) -> Response<Body> {
    let mut trailers = hyper::HeaderMap::new();
    trailers.insert("grpc-status", status.to_string().parse().expect("number"));
    if !message.is_empty() {
        trailers.insert(
            "grpc-message",
            message
                .parse()
                .unwrap_or_else(|_| "error".parse().expect("ascii")),
        );
    }
    // An empty ExportTraceServiceResponse in one uncompressed frame.
    let body = Full::new(Bytes::from_static(&[0, 0, 0, 0, 0]))
        .with_trailers(async move { Some(Ok(trailers)) })
        .boxed();
    Response::builder()
        .status(200)
        .header("Content-Type", "application/grpc")
        .body(body)
        .expect("valid response")
}

pub(crate) const MAX_BODY: usize = 16 << 20;

/// The answer to a body that did not arrive whole.
pub(crate) fn refuse_body(status: StatusCode) -> Response<Body> {
    let why: &[u8] = if status == StatusCode::REQUEST_TIMEOUT {
        b"the body took too long"
    } else {
        b"too large"
    };
    reply(status, "text/plain", why.to_vec())
}

async fn handle(
    shared: Arc<Shared>,
    peer: SocketAddr,
    req: Request<Incoming>,
) -> Result<Response<Body>, Infallible> {
    let path = req.uri().path().to_string();
    let content_type = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let gzipped = req
        .headers()
        .get("content-encoding")
        .and_then(|v| v.to_str().ok())
        == Some("gzip");
    let grpc_gzip = req
        .headers()
        .get("grpc-encoding")
        .and_then(|v| v.to_str().ok())
        == Some("gzip");
    let body = match crate::httpd::body(req.into_body(), MAX_BODY, crate::httpd::BODY).await {
        Ok(body) => body,
        Err(status) => return Ok(refuse_body(status)),
    };
    if content_type.starts_with("application/grpc") {
        if path != "/opentelemetry.proto.collector.trace.v1.TraceService/Export" {
            return Ok(grpc_reply(12, "only traces are accepted"));
        }
        if body.len() < 5 {
            return Ok(grpc_reply(3, "empty message"));
        }
        let msg = &body[5..];
        let msg = if body[0] == 1 && grpc_gzip {
            gunzip(msg)
        } else {
            Some(msg.to_vec())
        };
        let ok = msg.is_some_and(|m| accept(&shared, &m, Some(peer.ip())));
        return Ok(if ok {
            grpc_reply(0, "")
        } else {
            grpc_reply(3, "not OTLP traces")
        });
    }
    if path != "/v1/traces" {
        return Ok(reply(
            StatusCode::NOT_FOUND,
            "text/plain",
            b"only /v1/traces".to_vec(),
        ));
    }
    if !content_type.starts_with("application/x-protobuf") {
        return Ok(reply(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "text/plain",
            b"protobuf only".to_vec(),
        ));
    }
    let raw = if gzipped {
        gunzip(&body)
    } else {
        Some(body.to_vec())
    };
    match raw.is_some_and(|b| accept(&shared, &b, Some(peer.ip()))) {
        true => Ok(reply(StatusCode::OK, "application/x-protobuf", Vec::new())),
        false => Ok(reply(
            StatusCode::BAD_REQUEST,
            "text/plain",
            b"not OTLP traces".to_vec(),
        )),
    }
}

async fn serve(listener: tokio::net::TcpListener, shared: Arc<Shared>, http2_only: bool) {
    let room = Arc::new(tokio::sync::Semaphore::new(crate::httpd::MAX_CONNECTIONS));
    loop {
        let (stream, peer, permit) = crate::httpd::accept(&listener, &room).await;
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let _permit = permit;
            let io = hyper_util::rt::TokioIo::new(stream);
            let svc = hyper::service::service_fn(move |req| handle(Arc::clone(&shared), peer, req));
            if http2_only {
                let _ = crate::httpd::http2().serve_connection(io, svc).await;
            } else {
                let _ = crate::httpd::http1(crate::httpd::IDLE)
                    .serve_connection(io, svc)
                    .await;
            }
        });
    }
}

/// On a VM, the intake on the Docker bridge too (agent 0.20.0), for traced
/// containers: once the bridge exists, as Docker may start after the agent.
/// The loopback listeners stay the ones systemd services send to.
#[cfg(unix)]
pub fn start_bridge(grpc_port: u16, http_port: u16, shared: Arc<Shared>) {
    let _ = std::thread::Builder::new()
        .name("intake-bridge".into())
        .spawn(move || {
            let mut warned = false;
            loop {
                if let Some(ip) = crate::docker_apm::bridge_ip() {
                    let Ok(rt) = crate::httpd::runtime() else {
                        return;
                    };
                    let bind = |port| SocketAddr::new(std::net::IpAddr::V4(ip), port);
                    let (g, h) = rt.block_on(async {
                        (
                            tokio::net::TcpListener::bind(bind(grpc_port)).await,
                            tokio::net::TcpListener::bind(bind(http_port)).await,
                        )
                    });
                    match (g, h) {
                        (Ok(g), Ok(h)) => {
                            crate::log::info(
                                "intake on the Docker bridge",
                                &[("addr", &ip.to_string())],
                            );
                            rt.block_on(async move {
                                tokio::spawn(serve(g, Arc::clone(&shared), true));
                                serve(h, shared, false).await;
                            });
                            return;
                        }
                        (g, h) => {
                            if !warned {
                                let err = g
                                    .err()
                                    .or(h.err())
                                    .map(|e| e.to_string())
                                    .unwrap_or_default();
                                crate::log::warn(
                                    "the intake on the Docker bridge is off",
                                    &[("addr", &ip.to_string()), ("err", &err)],
                                );
                                warned = true;
                            }
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_secs(30));
            }
        });
}

/// Starts both listeners on a small single-threaded runtime of its own, and
/// the Datadog trace intake when `datadog` names an address (phase 17.0b).
pub fn start(
    grpc: SocketAddr,
    http: SocketAddr,
    datadog: Option<SocketAddr>,
    shared: Arc<Shared>,
) -> Result<(), String> {
    let rt = crate::httpd::runtime().map_err(|e| e.to_string())?;
    let (g, h) = rt.block_on(async {
        (
            tokio::net::TcpListener::bind(grpc).await,
            tokio::net::TcpListener::bind(http).await,
        )
    });
    let (g, h) = (
        g.map_err(|e| format!("{grpc}: {e}"))?,
        h.map_err(|e| format!("{http}: {e}"))?,
    );
    // The Datadog port is optional: a node that still runs a Datadog agent
    // holds it, and the OTLP intake runs without it.
    let dd = datadog.and_then(
        |addr| match rt.block_on(tokio::net::TcpListener::bind(addr)) {
            Ok(l) => Some(l),
            Err(e) => {
                crate::log::warn(
                    "the Datadog trace intake is off",
                    &[("addr", &addr.to_string()), ("err", &e.to_string())],
                );
                None
            }
        },
    );
    std::thread::Builder::new()
        .name("intake".into())
        .spawn(move || {
            rt.block_on(async move {
                tokio::spawn(serve(g, Arc::clone(&shared), true));
                if let Some(dd) = dd {
                    tokio::spawn(crate::datadog::serve(dd, Arc::clone(&shared)));
                }
                serve(h, shared, false).await;
            })
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Sends queued batches to the hub every two seconds, concatenated (OTLP
/// protobuf messages merge when concatenated); what fails is spooled.
pub fn forward(rx: Queued, mut exporter: Exporter, mut spool: Spool) {
    loop {
        let started = Instant::now();
        let mut batch: Vec<u8> = Vec::new();
        while let Some(b) = rx.recv_timeout(Duration::from_millis(200)) {
            batch.extend_from_slice(&b);
            if batch.len() > (4 << 20) || started.elapsed() > Duration::from_secs(2) {
                break;
            }
        }
        if batch.is_empty() {
            continue;
        }
        let body = gzip(&batch);
        match exporter.post(&body) {
            Ok(()) => spool.drain(&mut exporter, 20),
            Err(e) => {
                spool.push(&body);
                crate::log::warn("sending traces failed; spooled", &[("err", &e)]);
            }
        }
    }
}

/// Batches wait here for the hub, bounded by number and by size: a few large
/// ones hold as much memory as a thousand usual ones.
const MAX_QUEUED: usize = 1000;
const MAX_QUEUED_BYTES: usize = 128 << 20;

#[derive(Clone)]
pub struct Batches {
    tx: SyncSender<Vec<u8>>,
    bytes: Arc<AtomicUsize>,
}

pub struct Queued {
    rx: Receiver<Vec<u8>>,
    bytes: Arc<AtomicUsize>,
}

impl Batches {
    /// False when the queue is full: the batch is dropped.
    pub fn try_send(&self, batch: Vec<u8>) -> bool {
        let n = batch.len();
        if self.bytes.fetch_add(n, Ordering::Relaxed) + n > MAX_QUEUED_BYTES
            || self.tx.try_send(batch).is_err()
        {
            self.bytes.fetch_sub(n, Ordering::Relaxed);
            return false;
        }
        true
    }
}

impl Queued {
    fn recv_timeout(&self, wait: Duration) -> Option<Vec<u8>> {
        let batch = self.rx.recv_timeout(wait).ok()?;
        self.bytes.fetch_sub(batch.len(), Ordering::Relaxed);
        Some(batch)
    }
}

pub fn queue() -> (Batches, Queued) {
    let (tx, rx) = sync_channel(MAX_QUEUED);
    let bytes = Arc::new(AtomicUsize::new(0));
    let sender = Batches {
        tx,
        bytes: Arc::clone(&bytes),
    };
    (sender, Queued { rx, bytes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::otlp::{kv, Resource};

    fn span(name: &str, kind: i32, attrs: &[(&str, &str)]) -> RawSpan {
        RawSpan {
            trace_id: vec![7; 16],
            span_id: vec![9; 8],
            name: name.into(),
            kind,
            start_time_unix_nano: 1,
            end_time_unix_nano: 2,
            attributes: attrs
                .iter()
                .map(|(k, v)| RawKeyValue {
                    key: k.to_string(),
                    value: string_value(v),
                })
                .collect(),
            events: vec![vec![1, 2, 3]],
            status: Some(vec![16, 2]),
            ..Default::default()
        }
    }

    fn named(spans: Vec<RawSpan>) -> Vec<RawSpan> {
        let mut bytes = RawScopeSpans {
            scope: None,
            spans,
            schema_url: String::new(),
        }
        .encode_to_vec();
        name_server_spans(&mut bytes, "svc-route-test");
        RawScopeSpans::decode(bytes.as_slice()).unwrap().spans
    }

    #[test]
    fn a_bare_method_server_span_is_named_by_its_route() {
        let out = named(vec![
            span(
                "GET",
                SPAN_KIND_SERVER,
                &[("url.path", "/news/12345/detail")],
            ),
            span(
                "POST",
                SPAN_KIND_SERVER,
                &[("http.target", "/api/orders?id=1")],
            ),
            span(
                "GET",
                SPAN_KIND_SERVER,
                &[("url.path", "/a"), ("http.route", "/a")],
            ),
            span("GET", 3, &[("url.path", "/client")]),
            span("GET /home", SPAN_KIND_SERVER, &[("url.path", "/home")]),
            span("GET", SPAN_KIND_SERVER, &[]),
        ]);
        let names: Vec<&str> = out.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "GET /news/*/detail",
                "POST /api/orders",
                "GET",
                "GET",
                "GET /home",
                "GET"
            ]
        );
        let mut first = out[0].clone();
        assert_eq!(
            Attrs(&mut first.attributes).get("http.route").as_deref(),
            Some("/news/*/detail")
        );
        // Everything else in the span is as it came.
        assert_eq!((first.trace_id, first.span_id), (vec![7; 16], vec![9; 8]));
        assert_eq!(
            (first.events, first.status),
            (vec![vec![1, 2, 3]], Some(vec![16, 2]))
        );
        assert_eq!(
            (first.start_time_unix_nano, first.end_time_unix_nano),
            (1, 2)
        );
    }

    const CLIENT: i32 = SPAN_KIND_CLIENT;

    fn ids(spans: &[RawSpan]) -> Vec<String> {
        spans.iter().map(|s| s.name.clone()).collect()
    }

    #[test]
    fn a_tracer_posting_to_its_agent_is_not_the_apps_call() {
        let int_port = |mut s: RawSpan, port: i64| {
            s.attributes.push(RawKeyValue {
                key: "server.port".into(),
                value: ScalarValue {
                    string_value: String::new(),
                    int_value: port,
                }
                .encode_to_vec(),
            });
            s
        };
        let calls = [
            // DemoShop's: dd-trace polling a Datadog agent that is not there.
            span(
                "dd config",
                CLIENT,
                &[(
                    "url.full",
                    "http://datadog-agent.datadog.svc.cluster.local:8126/v0.7/config",
                )],
            ),
            int_port(
                span(
                    "dd telemetry",
                    CLIENT,
                    &[("server.address", "datadog-agent.datadog.svc.cluster.local")],
                ),
                8126,
            ),
            span(
                "dd local",
                CLIENT,
                &[("url.full", "http://127.0.0.1:8126/v0.4/traces")],
            ),
            span(
                "dd node ip",
                CLIENT,
                &[(
                    "url.full",
                    "http://10.0.4.7:8126/telemetry/proxy/api/v2/apmtelemetry",
                )],
            ),
            span(
                "dd old attrs",
                CLIENT,
                &[("http.url", "http://dd-agent:8126/info")],
            ),
            span(
                "statsd",
                CLIENT,
                &[("net.peer.name", "localhost"), ("net.peer.port", "8125")],
            ),
        ];
        for call in calls {
            assert!(
                is_tracer_call(&call),
                "{} should be a tracer call",
                call.name
            );
        }
        let kept = [
            span(
                "api",
                CLIENT,
                &[("url.full", "https://api.example.com/v0.4/orders")],
            ),
            // An app's own service on 8126 with its own paths.
            span(
                "own 8126",
                CLIENT,
                &[("url.full", "http://billing:8126/api/invoices")],
            ),
            span(
                "datadoghq",
                CLIENT,
                &[("url.full", "https://datadoghq-mirror.example.com/x")],
            ),
            // A server span is a request the app received, whatever its port.
            span(
                "server",
                SPAN_KIND_SERVER,
                &[("url.full", "http://datadog-agent:8126/v0.4/traces")],
            ),
            span("no address", CLIENT, &[]),
        ];
        for call in kept {
            assert!(!is_tracer_call(&call), "{} should be kept", call.name);
        }
    }

    #[test]
    fn a_scope_and_a_resource_left_empty_are_dropped() {
        let scope = |spans: Vec<RawSpan>| {
            RawScopeSpans {
                scope: None,
                spans,
                schema_url: String::new(),
            }
            .encode_to_vec()
        };
        let dd = || {
            span(
                "dd",
                CLIENT,
                &[("url.full", "http://datadog-agent.datadog:8126/v0.7/config")],
            )
        };
        let mut req = request(&[("service.name", "fe-branch-sales")]);
        req.resource_spans[0].scope_spans = vec![
            scope(vec![
                dd(),
                span("GET /orders", CLIENT, &[("url.full", "http://orders/x")]),
            ]),
            scope(vec![dd(), dd()]),
        ];
        let mut only_tracer = request(&[("service.name", "fe-promo")]);
        only_tracer.resource_spans[0].scope_spans = vec![scope(vec![dd()])];
        req.resource_spans.extend(only_tracer.resource_spans);
        let before = TRACER_SPANS_DROPPED.load(std::sync::atomic::Ordering::Relaxed);
        enrich(
            &mut req,
            &PodIndex::new(&[]),
            &Identity {
                cluster: "c".into(),
                node: "n".into(),
                project: "p".into(),
                env: "e".into(),
                vm: false,
            },
            None,
        );
        assert_eq!(req.resource_spans.len(), 1);
        let scopes = &req.resource_spans[0].scope_spans;
        assert_eq!(scopes.len(), 1);
        assert_eq!(
            ids(&RawScopeSpans::decode(scopes[0].as_slice()).unwrap().spans),
            ["GET /orders"]
        );
        assert!(TRACER_SPANS_DROPPED.load(std::sync::atomic::Ordering::Relaxed) >= before + 4);
    }

    #[test]
    fn an_url_splits_into_host_port_and_path() {
        assert_eq!(
            split_url("http://u:p@Datadog-Agent:8126/v0.4/traces"),
            Some(("datadog-agent".into(), Some(8126), "/v0.4/traces".into()))
        );
        assert_eq!(
            split_url("http://[::1]:8126"),
            Some(("::1".into(), Some(8126), "/".into()))
        );
        assert_eq!(
            split_url("https://example.com/a"),
            Some(("example.com".into(), None, "/a".into()))
        );
        assert_eq!(split_url("not a url"), None);
    }

    #[test]
    fn a_scope_without_bare_spans_keeps_its_bytes() {
        let mut bytes = RawScopeSpans {
            scope: Some(vec![10, 1, 120]),
            spans: vec![span("GET /x", SPAN_KIND_SERVER, &[("url.path", "/x")])],
            schema_url: "s".into(),
        }
        .encode_to_vec();
        let before = bytes.clone();
        name_server_spans(&mut bytes, "svc");
        assert_eq!(bytes, before);
    }

    fn request(attrs: &[(&str, &str)]) -> TraceRequest {
        let resource = Resource {
            attributes: attrs.iter().map(|(k, v)| kv(k, v)).collect(),
        };
        // Encode with the full Resource type, decode as the raw one.
        let raw = RawResource::decode(resource.encode_to_vec().as_slice()).unwrap();
        TraceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(raw),
                scope_spans: vec![vec![10, 0]],
                schema_url: String::new(),
            }],
        }
    }

    fn get(req: &TraceRequest, key: &str) -> Option<String> {
        let mut attrs = req.resource_spans[0].resource.clone().unwrap().attributes;
        Attrs(&mut attrs).get(key)
    }

    #[test]
    fn a_mobile_app_is_what_its_key_says() {
        let mut req = request(&[
            ("service.name", "someone-else"),
            ("k8s.cluster.name", "prod"),
            ("k8s.pod.name", "x"),
            ("artemis.project", "other"),
            ("host.name", "pixel"),
            ("os.name", "Android"),
        ]);
        set_mobile_identity(
            &mut req,
            &MobileIdentity {
                service: "demo-workshop",
                cluster: "mobile",
                project: "demo-workshop",
                env: "poc",
            },
        );
        assert_eq!(get(&req, "service.name").as_deref(), Some("demo-workshop"));
        assert_eq!(get(&req, "k8s.cluster.name").as_deref(), Some("mobile"));
        assert_eq!(
            get(&req, "artemis.project").as_deref(),
            Some("demo-workshop")
        );
        assert_eq!(get(&req, "artemis.telemetry").as_deref(), Some("mobile"));
        assert_eq!(
            get(&req, "deployment.environment.name").as_deref(),
            Some("poc")
        );
        assert_eq!(get(&req, "k8s.pod.name"), None);
        assert_eq!(get(&req, "host.name"), None);
        assert_eq!(get(&req, "os.name").as_deref(), Some("Android"));
        // Spans themselves pass untouched.
        assert_eq!(req.resource_spans[0].scope_spans, vec![vec![10, 0]]);
    }

    #[test]
    fn a_span_from_a_pod_gets_its_metadata_and_tags() {
        let mut pod = Pod {
            namespace: "artemis-demo".into(),
            name: "orders-1".into(),
            uid: "u1".into(),
            ip: "10.42.0.7".into(),
            phase: "Running".into(),
            ..Default::default()
        };
        pod.owners
            .push(("ReplicaSet".into(), "orders-66676bcc6b".into()));
        pod.labels
            .insert("artemis.example.com/env".into(), "demo".into());
        pod.labels
            .insert("artemis.example.com/version".into(), "1.0.0".into());
        let pods = vec![pod];
        let id = Identity {
            cluster: "c".into(),
            node: "n".into(),
            project: "p".into(),
            env: "lab".into(),
            vm: false,
        };
        let mut req = request(&[("service.name", "orders")]);
        enrich(
            &mut req,
            &PodIndex::new(&pods),
            &id,
            Some("10.42.0.7".parse().unwrap()),
        );
        assert_eq!(get(&req, "k8s.pod.name").as_deref(), Some("orders-1"));
        assert_eq!(get(&req, "k8s.deployment.name").as_deref(), Some("orders"));
        assert_eq!(
            get(&req, "deployment.environment.name").as_deref(),
            Some("demo")
        );
        assert_eq!(get(&req, "artemis.project").as_deref(), Some("p"));
        assert_eq!(get(&req, "service.version").as_deref(), Some("1.0.0"));
        assert_eq!(get(&req, "artemis.env"), None);
        assert_eq!(
            req.resource_spans[0].scope_spans,
            vec![vec![10, 0]],
            "spans pass through untouched"
        );
    }

    #[test]
    fn a_pods_spans_are_named_by_the_pod_not_the_sdk() {
        let mut pod = Pod {
            namespace: "shop".into(),
            name: "news-7d9f8c6b5-x2x".into(),
            ip: "10.42.0.9".into(),
            phase: "Running".into(),
            ..Default::default()
        };
        pod.owners
            .push(("ReplicaSet".into(), "demo-shopv2-fe-news-7d9f8c6b5".into()));
        let pods = vec![pod];
        let id = Identity {
            cluster: "c".into(),
            node: "n".into(),
            project: "p".into(),
            env: "e".into(),
            vm: false,
        };
        let peer = Some("10.42.0.9".parse().unwrap());
        for (sent, kept) in [
            (Some("unknown_service:node"), None),
            (Some("node"), Some("node")),
            (Some("demo-shopv2-fe-news"), None),
            (None, None),
        ] {
            let attrs: Vec<(&str, &str)> = sent.map(|s| ("service.name", s)).into_iter().collect();
            let mut req = request(&attrs);
            enrich(&mut req, &PodIndex::new(&pods), &id, peer);
            assert_eq!(
                get(&req, "service.name").as_deref(),
                Some("demo-shopv2-fe-news"),
                "{sent:?}"
            );
            assert_eq!(
                get(&req, "artemis.sdk.service_name").as_deref(),
                kept,
                "{sent:?}"
            );
        }
        // The Artemis service label still wins over the workload.
        let mut labelled = pods.clone();
        labelled[0]
            .labels
            .insert("artemis.example.com/service".into(), "news".into());
        let mut req = request(&[("service.name", "x")]);
        enrich(&mut req, &PodIndex::new(&labelled), &id, peer);
        assert_eq!(get(&req, "service.name").as_deref(), Some("news"));
    }

    #[test]
    fn a_shared_ip_names_no_pod() {
        let pods = vec![
            Pod {
                name: "a".into(),
                ip: "10.0.0.1".into(),
                phase: "Running".into(),
                ..Default::default()
            },
            Pod {
                name: "b".into(),
                ip: "10.0.0.1".into(),
                phase: "Running".into(),
                ..Default::default()
            },
        ];
        let id = Identity {
            cluster: "c".into(),
            node: "n".into(),
            project: "p".into(),
            env: "e".into(),
            vm: false,
        };
        let mut req = request(&[]);
        enrich(
            &mut req,
            &PodIndex::new(&pods),
            &id,
            Some("10.0.0.1".parse().unwrap()),
        );
        assert_eq!(get(&req, "k8s.pod.name"), None);
        assert_eq!(get(&req, "k8s.cluster.name").as_deref(), Some("c"));
    }

    #[test]
    fn a_vm_names_its_host_on_every_span() {
        let id = Identity {
            cluster: "lab-vm".into(),
            node: "node-HOST".into(),
            project: "p".into(),
            env: "e".into(),
            vm: true,
        };
        let mut req = request(&[("service.name", "billing")]);
        enrich(&mut req, &PodIndex::new(&[]), &id, None);
        for (k, v) in [
            ("host.name", "node-HOST"),
            ("k8s.node.name", "node-HOST"),
            ("k8s.cluster.name", "lab-vm"),
            ("deployment.environment.name", "e"),
            ("artemis.project", "p"),
            ("service.name", "billing"),
        ] {
            assert_eq!(get(&req, k).as_deref(), Some(v), "{k}");
        }
    }

    #[test]
    fn pod_commit_reaches_sdk_spans() {
        let mut pod = Pod {
            namespace: "ns".into(),
            name: "cms-1".into(),
            uid: "u9".into(),
            ip: "10.42.0.9".into(),
            phase: "Running".into(),
            ..Default::default()
        };
        pod.annotations.insert(
            "artemis.example.com/commit".into(),
            "ABCDEF1234ABCDEF1234ABCDEF1234ABCDEF1234".into(),
        );
        pod.annotations.insert(
            "artemis.example.com/repository".into(),
            "https://git.example.com/X/_git/cms.git".into(),
        );
        let mut bad = pod.clone();
        bad.uid = "u10".into();
        bad.ip = "10.42.0.10".into();
        bad.annotations
            .insert("artemis.example.com/commit".into(), "main".into());
        let pods = vec![pod, bad];
        let id = Identity {
            cluster: "c".into(),
            node: "n".into(),
            project: "p".into(),
            env: "e".into(),
            vm: false,
        };
        let mut req = request(&[("service.name", "cms")]);
        enrich(
            &mut req,
            &PodIndex::new(&pods),
            &id,
            Some("10.42.0.9".parse().unwrap()),
        );
        assert_eq!(
            get(&req, "vcs.ref.head.revision").as_deref(),
            Some("abcdef1234abcdef1234abcdef1234abcdef1234")
        );
        assert_eq!(
            get(&req, "vcs.repository.url.full").as_deref(),
            Some("https://git.example.com/X/_git/cms")
        );
        // The SDK's own value is kept.
        let mut own = request(&[
            ("service.name", "cms"),
            ("vcs.ref.head.revision", "1111111"),
        ]);
        enrich(
            &mut own,
            &PodIndex::new(&pods),
            &id,
            Some("10.42.0.9".parse().unwrap()),
        );
        assert_eq!(
            get(&own, "vcs.ref.head.revision").as_deref(),
            Some("1111111")
        );
        // A branch name is not a commit.
        let mut branch = request(&[("service.name", "cms")]);
        enrich(
            &mut branch,
            &PodIndex::new(&pods),
            &id,
            Some("10.42.0.10".parse().unwrap()),
        );
        assert_eq!(get(&branch, "vcs.ref.head.revision"), None);
    }
}
