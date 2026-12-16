//! Spans from the agent's own protocol capture, in place of Beyla's: one span
//! per completed request, sent through the intake's path to the hub.
//!
//! What a span may carry is deliberately less than the capture sees: an HTTP
//! path with its query dropped and its identifiers folded, an SQL statement's
//! verb and table, a Redis command's name. Never a query string, a parameter,
//! a literal, a header or a body.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::flows::{IpMap, RawFlow};
use crate::http1::What;
use crate::intake::{self, PodIndex, RawKeyValue, RawResource, ResourceSpans, TraceRequest};
use crate::kube::Pod;
use prost::Message;
use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::net::IpAddr;
use std::path::Path;

/// Spans a window may hold; the rest are counted and dropped.
pub const WINDOW_LIMIT: usize = 20_000;
/// Ordinary spans one process may keep in a window. Past it, the process's
/// ordinary spans are a uniform sample of the window (see `HttpCapture`).
/// Half the window, so only a real burst is sampled and a second busy process
/// on the node still has room.
pub const PROCESS_LIMIT: usize = WINDOW_LIMIT / 2;
/// Room beyond `WINDOW_LIMIT` for notable spans, which are never sampled.
pub const NOTABLE_RESERVE: usize = 2_000;
/// A request at least this slow is notable.
pub const SLOW_NS: u64 = 1_000_000_000;

/// Whether a request failed, as its span's status says.
pub fn failed(server: bool, status: u16) -> bool {
    status >= 500 || (!server && status >= 400)
}

/// A span sampling must keep: a failure or a slow request.
pub fn notable(server: bool, status: u16, latency_ns: u64) -> bool {
    failed(server, status) || latency_ns >= SLOW_NS
}
/// Spans in one message to the hub.
const MESSAGE_SPANS: usize = 1000;
/// A pod with this label exports through an SDK: its spans are the SDK's.
const SDK_LABEL: &str = "artemis.example.com/instrumentation";
/// Talking to one of these makes a process an OTLP exporter, as Beyla judges.
pub const OTLP_PORTS: [u16; 4] = [4317, 4318, 34317, 34318];
/// Longest path or statement prefix a parser keeps.
pub const TARGET_LIMIT: usize = 256;
const ROUTE_SEGMENTS: usize = 12;

pub struct Event {
    pub flow: RawFlow,
    /// Monotonic time the request completed, and how long it took.
    pub at: u64,
    pub latency_ns: u64,
    pub status: u16,
    pub what: What,
    /// Kernel thread id that made the call completing the request (0 when
    /// the probe did not record one).
    pub tid: u32,
    /// For a client call: the thread the response's read woke, which waits
    /// for the answer (0 when unknown; see wakeup.rs).
    pub caller: u32,
}

#[derive(Clone, PartialEq, Message)]
struct ScopeSpans {
    #[prost(message, optional, tag = "1")]
    scope: Option<Scope>,
    #[prost(message, repeated, tag = "2")]
    spans: Vec<Span>,
}

#[derive(Clone, PartialEq, Message)]
struct Scope {
    #[prost(string, tag = "1")]
    name: String,
}

#[derive(Clone, PartialEq, Message)]
struct Span {
    #[prost(bytes = "vec", tag = "1")]
    trace_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "2")]
    span_id: Vec<u8>,
    #[prost(bytes = "vec", tag = "4")]
    parent_span_id: Vec<u8>,
    #[prost(string, tag = "5")]
    name: String,
    #[prost(int32, tag = "6")]
    kind: i32,
    #[prost(fixed64, tag = "7")]
    start: u64,
    #[prost(fixed64, tag = "8")]
    end: u64,
    #[prost(message, repeated, tag = "9")]
    attributes: Vec<Attribute>,
    #[prost(message, optional, tag = "15")]
    status: Option<SpanStatus>,
}

#[derive(Clone, PartialEq, Message)]
struct SpanStatus {
    #[prost(int32, tag = "3")]
    code: i32,
}

#[derive(Clone, PartialEq, Message)]
struct Attribute {
    #[prost(string, tag = "1")]
    key: String,
    #[prost(message, optional, tag = "2")]
    value: Option<Value>,
}

#[derive(Clone, PartialEq, Message)]
struct Value {
    #[prost(string, optional, tag = "1")]
    string: Option<String>,
    #[prost(int64, optional, tag = "3")]
    int: Option<i64>,
}

const KIND_SERVER: i32 = 2;
const KIND_CLIENT: i32 = 3;
const KIND_PRODUCER: i32 = 4;
const KIND_CONSUMER: i32 = 5;
const STATUS_ERROR: i32 = 2;

fn text(key: &str, value: impl Into<String>) -> Attribute {
    Attribute {
        key: key.to_string(),
        value: Some(Value {
            string: Some(value.into()),
            int: None,
        }),
    }
}

fn int(key: &str, value: i64) -> Attribute {
    Attribute {
        key: key.to_string(),
        value: Some(Value {
            string: None,
            int: Some(value),
        }),
    }
}

/// A path segment that names one thing rather than a route: ids, UUIDs,
/// hashes and dates. A short word with a digit (`v2`, `oauth2`) is a route.
fn identifier(segment: &str) -> bool {
    let digits = segment.bytes().filter(u8::is_ascii_digit).count();
    let word = segment
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphabetic)
        && segment.len() <= 6
        && digits <= 2;
    segment.len() > 32 || (digits > 0 && !word)
}

/// Requests that would only bury the ones people read traces for: probes and
/// scrapes, connection upkeep, and blocking reads whose duration is idle time.
/// A database's own side adds nothing to its clients', so only clients count.
pub fn worth_a_span(flow: &RawFlow, what: &What) -> bool {
    use crate::http_capture::{PROTO_KAFKA, PROTO_MYSQL, PROTO_PGSQL, PROTO_REDIS};
    match flow.protocol {
        // A broker's own side, like a database's.
        PROTO_KAFKA => flow.role != 2,
        PROTO_PGSQL | PROTO_MYSQL => {
            flow.role != 2
                && !matches!(
                    what.op.as_str(),
                    "BEGIN"
                        | "START"
                        | "COMMIT"
                        | "ROLLBACK"
                        | "SET"
                        | "SHOW"
                        | "SAVEPOINT"
                        | "RELEASE"
                        | "DEALLOCATE"
                        | "DISCARD"
                )
        }
        PROTO_REDIS => {
            flow.role != 2
                && !matches!(
                    what.op.to_ascii_uppercase().as_str(),
                    "PING"
                        | "AUTH"
                        | "HELLO"
                        | "CLIENT"
                        | "SELECT"
                        | "INFO"
                        | "XREADGROUP"
                        | "XREAD"
                        | "BLPOP"
                        | "BRPOP"
                        | "BLMOVE"
                        | "BRPOPLPUSH"
                        | "BZPOPMIN"
                        | "BZPOPMAX"
                        | "SUBSCRIBE"
                        | "PSUBSCRIBE"
                        | "SSUBSCRIBE"
                )
        }
        _ => {
            let path = what.target.trim_end_matches('/');
            let last = path.rsplit('/').next().unwrap_or("");
            !matches!(
                last,
                "health"
                    | "healthz"
                    | "healthcheck"
                    | "ready"
                    | "readyz"
                    | "readiness"
                    | "live"
                    | "livez"
                    | "liveness"
                    | "ping"
                    | "metrics"
                    | "nginx-ready"
                    | "nginx_status"
                    | "stub_status"
            )
        }
    }
}

/// The routes each service has shown, so one that puts slugs or names in its
/// paths folds into one route instead of a series per slug on the hub.
#[derive(Default)]
pub struct Routes(HashMap<String, HashSet<String>>);

impl Routes {
    const PER_SERVICE: usize = 200;

    pub(crate) fn limit(&mut self, service: &str, route: String) -> String {
        let known = self.0.entry(service.to_string()).or_default();
        if known.contains(&route) {
            route
        } else if known.len() < Self::PER_SERVICE {
            known.insert(route.clone());
            route
        } else {
            "/*".to_string()
        }
    }
}

/// A request target as a low-cardinality route: no query, identifiers as `*`.
pub fn route(target: &str) -> String {
    let path = target.split(['?', '#']).next().unwrap_or("");
    // Absolute form, as proxies receive it.
    let path = path
        .split_once("://")
        .map(|(_, rest)| rest.find('/').map_or("/", |i| &rest[i..]))
        .unwrap_or(path);
    if !path.starts_with('/') {
        return String::new();
    }
    // A gRPC method names a route, digits in its package or not.
    if grpc_method(path).is_some() {
        return path.to_string();
    }
    let mut out = String::with_capacity(path.len());
    let last = path.split('/').filter(|s| !s.is_empty()).count();
    for (i, segment) in path.split('/').filter(|s| !s.is_empty()).enumerate() {
        if i == ROUTE_SEGMENTS {
            out.push_str("/*");
            break;
        }
        out.push('/');
        out.push_str(if identifier(segment) { "*" } else { segment });
    }
    // The root, and a trailing slash, which is the same route.
    if last == 0 {
        out.push('/');
    }
    out
}

/// `/package.Service/Method`, as gRPC paths are.
fn grpc_method(path: &str) -> Option<(&str, &str)> {
    let (service, method) = path.strip_prefix('/')?.split_once('/')?;
    (service.contains('.') && !method.is_empty() && !method.contains('/'))
        .then_some((service, method))
}

/// A statement's verb and first table, or nothing when it does not open with
/// a known verb. Only those two tokens survive, so no literal can.
pub fn summarize(statement: &[u8]) -> Option<What> {
    let cut = &statement[..statement.len().min(TARGET_LIMIT)];
    let end = cut.iter().position(|b| *b == 0).unwrap_or(cut.len());
    let text = String::from_utf8_lossy(&cut[..end]);
    let mut rest = text.trim_start();
    while let Some(after) = rest.strip_prefix("/*") {
        rest = after.split_once("*/")?.1.trim_start();
    }
    while let Some(after) = rest.strip_prefix("--") {
        rest = after.split_once('\n')?.1.trim_start();
    }
    let mut tokens = rest
        .split(|c: char| c.is_whitespace() || c == ';' || c == ',')
        .filter(|t| !t.is_empty());
    let op = tokens.next()?.to_ascii_uppercase();
    let before_table = match op.as_str() {
        "SELECT" | "DELETE" => Some("FROM"),
        "INSERT" | "REPLACE" => Some("INTO"),
        "UPDATE" => None,
        "WITH" | "BEGIN" | "START" | "COMMIT" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "SET"
        | "SHOW" | "CALL" | "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "MERGE" | "EXPLAIN"
        | "COPY" | "LOCK" | "DO" | "USE" | "DESCRIBE" | "VACUUM" | "ANALYZE" | "LISTEN"
        | "NOTIFY" | "PREPARE" | "EXECUTE" | "DEALLOCATE" | "FETCH" | "CLOSE" | "DECLARE" => {
            return Some(What {
                op,
                target: String::new(),
                ..What::default()
            })
        }
        _ => return None,
    };
    let table = match before_table {
        Some(word) => tokens
            .by_ref()
            .find(|t| t.eq_ignore_ascii_case(word))
            .and_then(|_| tokens.next()),
        None => tokens.next(),
    };
    Some(What {
        op,
        target: table.map(table_name).unwrap_or_default(),
        ..What::default()
    })
}

fn table_name(token: &str) -> String {
    let name: String = token.chars().filter(|c| !matches!(c, '"' | '`')).collect();
    if name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '$'))
    {
        name
    } else {
        String::new()
    }
}

/// Adds `monotonic` to this to get wall-clock nanoseconds.
/// CLOCK_MONOTONIC now, the clock bpf_ktime_get_ns reads.
#[cfg(unix)]
pub fn monotonic_now() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid timespec for the call to fill.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

/// No BPF clock to match off Linux: time since the agent started.
#[cfg(not(unix))]
pub fn monotonic_now() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_nanos() as u64
}

pub fn monotonic_to_wall() -> u64 {
    let wall = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    wall.saturating_sub(monotonic_now())
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(n + 8);
    while out.len() < n {
        // Every RandomState has fresh keys, without a dependency for them.
        let mut h = RandomState::new().build_hasher();
        h.write_usize(out.len());
        out.extend_from_slice(&h.finish().to_le_bytes());
    }
    out.truncate(n);
    out
}

/// The connection key both ends of one TCP connection compute: the first 16
/// hex characters of SHA-256 over the 4-tuple ordered (client, server), so the
/// calling and the answering span agree. Hashed, so no address leaves the agent.
pub fn conn_key(client: IpAddr, client_port: u16, server: IpAddr, server_port: u16) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(b"artemis.conn.v1\0");
    add_endpoint(&mut ctx, client, client_port);
    add_endpoint(&mut ctx, server, server_port);
    hex16(ctx.finish())
}

/// The client's half of the key alone. A Service's cluster IP is rewritten to a
/// pod's by the node's NAT after the client socket is made, so the calling side
/// sees the Service address and the answering side sees the pod's, while both
/// see the same client address and ephemeral port (unless the client is
/// masqueraded). Matching on this needs the services and the time window to
/// disambiguate, because a client port can be reused toward another server.
pub fn conn_key_client(client: IpAddr, client_port: u16) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(b"artemis.conn.client.v1\0");
    add_endpoint(&mut ctx, client, client_port);
    hex16(ctx.finish())
}

fn add_endpoint(ctx: &mut ring::digest::Context, ip: IpAddr, port: u16) {
    match ip {
        IpAddr::V4(a) => {
            ctx.update(&[4]);
            ctx.update(&a.octets());
        }
        IpAddr::V6(a) => {
            ctx.update(&[6]);
            ctx.update(&a.octets());
        }
    }
    ctx.update(&port.to_be_bytes());
}

fn hex16(d: ring::digest::Digest) -> String {
    d.as_ref()[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Keys for a flow, from its role: the client is the local end of a client
/// socket and the remote end of a server socket. None for an unknown role or an
/// unspecified local address.
fn keys(f: &RawFlow) -> Option<(String, String)> {
    let local = f.local_ip().filter(|ip| !ip.is_unspecified())?;
    let remote = f.remote_ip()?;
    match f.role {
        1 => Some((
            conn_key(local, f.lport, remote, f.rport),
            conn_key_client(local, f.lport),
        )),
        2 => Some((
            conn_key(remote, f.rport, local, f.lport),
            conn_key_client(remote, f.rport),
        )),
        _ => None,
    }
}

fn peer_name(ips: &IpMap, remote: std::net::IpAddr) -> String {
    let named = ips
        .services
        .get(&remote)
        .or_else(|| ips.pods.get(&remote))
        .map(|n| n.rsplit('/').next().unwrap_or(n).to_string());
    named.unwrap_or_else(|| remote.to_string())
}

fn build(e: &Event, ips: &IpMap, offset: u64, service: &str, routes: &mut Routes) -> Option<Span> {
    let f = &e.flow;
    let (mut name, mut attributes) = match f.protocol {
        crate::http_capture::PROTO_PGSQL
        | crate::http_capture::PROTO_MYSQL
        | crate::http_capture::PROTO_REDIS => {
            let system = match f.protocol {
                crate::http_capture::PROTO_PGSQL => "postgresql",
                crate::http_capture::PROTO_MYSQL => "mysql",
                _ => "redis",
            };
            let mut a = vec![
                text("db.system.name", system),
                text("db.operation.name", e.what.op.clone()),
            ];
            let mut name = e.what.op.clone();
            if !e.what.target.is_empty() {
                a.push(text("db.collection.name", e.what.target.clone()));
                name = format!("{name} {}", e.what.target);
            }
            (name, a)
        }
        crate::http_capture::PROTO_KAFKA => {
            let a = vec![
                text("messaging.system", "kafka"),
                text(
                    "messaging.operation.type",
                    if e.what.op == "publish" {
                        "send"
                    } else {
                        "receive"
                    },
                ),
                text("messaging.operation.name", e.what.op.clone()),
                text("messaging.destination.name", e.what.target.clone()),
            ];
            (format!("{} {}", e.what.op, e.what.target), a)
        }
        _ => {
            let path = routes.limit(service, route(&e.what.target));
            let grpc = grpc_method(&path);
            let mut a = vec![text("http.request.method", e.what.op.clone())];
            if e.status > 0 {
                a.push(int("http.response.status_code", e.status as i64));
            }
            if let Some((service, method)) = grpc {
                a.push(text("rpc.system", "grpc"));
                a.push(text("rpc.service", service));
                a.push(text("rpc.method", method));
            }
            if !path.is_empty() {
                // url.path is the path as requested, http.route its shape.
                let raw = e.what.target.split(['?', '#']).next().unwrap_or("");
                a.push(text(
                    "url.path",
                    if raw.starts_with('/') {
                        raw.to_string()
                    } else {
                        path.clone()
                    },
                ));
                if f.role == 2 {
                    a.push(text("http.route", path.clone()));
                }
            }
            if !e.what.query.is_empty() {
                a.push(text("url.query", e.what.query.clone()));
            }
            if !e.what.user_agent.is_empty() {
                a.push(text("user_agent.original", e.what.user_agent.clone()));
            }
            let name = if grpc.is_some() {
                path
            } else if path.is_empty() {
                e.what.op.clone()
            } else {
                format!("{} {path}", e.what.op)
            };
            (name, a)
        }
    };
    if name.trim().is_empty() {
        name = "request".into();
    }
    let remote = f.remote_ip()?;
    let peer = peer_name(ips, remote);
    attributes.push(text("network.peer.address", remote.to_string()));
    attributes.push(int("network.peer.port", f.rport as i64));
    let server = f.role == 2;
    if server {
        attributes.push(text("client.address", peer));
        attributes.push(int("server.port", f.lport as i64));
    } else {
        attributes.push(text("server.address", peer.clone()));
        attributes.push(text("service.peer.name", peer));
        attributes.push(int("server.port", f.rport as i64));
    }
    attributes.push(int("network.local.port", f.lport as i64));
    if let Some((key, alt)) = keys(f) {
        attributes.push(text("artemis.conn.key", key));
        attributes.push(text("artemis.conn.key_alt", alt));
    }
    if !e.what.host.is_empty() {
        // The hostname the request named, for joining a call that leaves
        // through a public address to the gateway that answers it.
        attributes.push(text("artemis.http.host", e.what.host.clone()));
    }
    if e.tid != 0 {
        attributes.push(int("thread.id", e.tid as i64));
    }
    if e.caller != 0 && e.caller != e.tid && !server {
        attributes.push(int("artemis.caller.thread.id", e.caller as i64));
    }
    let failed = failed(server, e.status);
    let end = e.at.saturating_add(offset);
    let (trace_id, span_id, parent_span_id) = ids(e.what.trace);
    if e.what.trace.is_some() {
        attributes.push(text("artemis.trace.source", "traceparent"));
    }
    Some(Span {
        trace_id,
        span_id,
        parent_span_id,
        name,
        kind: match (f.protocol, server) {
            (crate::http_capture::PROTO_KAFKA, _) if e.what.op == "publish" => KIND_PRODUCER,
            (crate::http_capture::PROTO_KAFKA, _) => KIND_CONSUMER,
            (_, true) => KIND_SERVER,
            (_, false) => KIND_CLIENT,
        },
        start: end.saturating_sub(e.latency_ns),
        end,
        attributes,
        status: failed.then_some(SpanStatus { code: STATUS_ERROR }),
    })
}

/// A span's trace, span and parent ids. A request that carried a
/// `traceparent` is in that trace, as a child of the span the header names:
/// the server that received it, and a client call that sent it on. A client
/// span never takes the header's span id as its own: a proxy forwards the
/// header it received unchanged, and the id would then name two spans.
/// Without a header, the span starts a trace of its own, joined on read by the hub.
fn ids(trace: Option<crate::http1::TraceParent>) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    match trace {
        Some(t) => (t.trace_id.to_vec(), random_bytes(8), t.parent_id.to_vec()),
        None => (random_bytes(16), random_bytes(8), Vec::new()),
    }
}

fn resource(pod: &Pod) -> RawResource {
    let kv = |key: &str, value: &str| RawKeyValue {
        key: key.to_string(),
        value: intake::string_value(value),
    };
    if pod.labels.contains_key(crate::cgroup::DOCKER_LABEL) {
        // A VM's Docker container (agent 0.20.0): the host is named by the
        // intake's identity, the container here.
        return RawResource {
            attributes: vec![
                kv(
                    "service.name",
                    &crate::podtags::service_name(pod, &pod.name),
                ),
                kv("container.name", &pod.name),
                kv("container.id", &pod.uid),
                kv("telemetry.sdk.name", "artemis-sensor"),
            ],
            dropped_attributes_count: 0,
        };
    }
    let mut attributes = vec![
        kv(
            "service.name",
            &crate::podtags::service_name(pod, &pod.name),
        ),
        kv("k8s.namespace.name", &pod.namespace),
        kv("k8s.pod.name", &pod.name),
        kv("k8s.pod.uid", &pod.uid),
        kv("telemetry.sdk.name", "artemis-sensor"),
    ];
    // The workload, not its current ReplicaSet.
    if let Some((kind, owner)) = pod.owners.first() {
        let owner = match (kind.as_str(), owner.rsplit_once('-')) {
            ("ReplicaSet", Some((workload, _))) => workload,
            _ => owner.as_str(),
        };
        attributes.push(kv("k8s.owner.name", owner));
    }
    RawResource {
        attributes,
        dropped_attributes_count: 0,
    }
}

/// Leaves out the events of pods in `namespaces` (the hub's own, by default:
/// tracing the pipeline that carries the traces only feeds itself) or in a
/// namespace the cluster's choice does not send (`crate::system::sent`), and
/// returns their processes so the capture stops keeping them.
pub fn without_namespaces(
    events: Vec<Event>,
    ips: &IpMap,
    pods: &[Pod],
    proc_root: &Path,
    namespaces: &[String],
) -> (Vec<Event>, HashSet<u32>) {
    let mut ignored = HashSet::new();
    let by_uid: HashMap<&str, &Pod> = pods.iter().map(|p| (p.cgroup_uid.as_str(), p)).collect();
    let mut owners: HashMap<u32, Option<String>> = HashMap::new();
    let kept = events
        .into_iter()
        .filter(|e| {
            let local = e
                .flow
                .local_ip()
                .and_then(|ip| ips.pods.get(&ip).cloned())
                .or_else(|| {
                    owners
                        .entry(e.flow.tgid)
                        .or_insert_with(|| {
                            crate::flows::pod_of_process(proc_root, e.flow.tgid, &by_uid)
                        })
                        .clone()
                });
            let namespace = local
                .as_deref()
                .and_then(|l| l.split_once('/'))
                .map(|(ns, _)| ns);
            // `namespaces` are the hub's own and the system list; the
            // administrator's choice changes while running, so it is asked live.
            if namespace
                .is_some_and(|ns| namespaces.iter().any(|n| n == ns) || !crate::system::sent(ns))
            {
                ignored.insert(e.flow.tgid);
                false
            } else {
                true
            }
        })
        .collect();
    (kept, ignored)
}

/// The OTLP messages for a window's events: resolved to their pods, enriched
/// like every other span, in bounded messages. Events of a process no pod
/// owns, or of a pod that exports for itself, go nowhere.
pub fn encode(
    events: Vec<Event>,
    ips: &IpMap,
    pods: &[Pod],
    proc_root: &Path,
    id: &intake::Identity,
    offset: u64,
    routes: &mut Routes,
) -> Vec<Vec<u8>> {
    let by_name: HashMap<String, &Pod> = pods
        .iter()
        .map(|p| (format!("{}/{}", p.namespace, p.name), p))
        .collect();
    let by_uid: HashMap<&str, &Pod> = pods.iter().map(|p| (p.cgroup_uid.as_str(), p)).collect();
    let mut owners: HashMap<u32, Option<String>> = HashMap::new();
    let mut by_pod: BTreeMap<String, Vec<Span>> = BTreeMap::new();
    for e in &events {
        let local = e
            .flow
            .local_ip()
            .and_then(|ip| ips.pods.get(&ip).cloned())
            .or_else(|| {
                owners
                    .entry(e.flow.tgid)
                    .or_insert_with(|| {
                        crate::flows::pod_of_process(proc_root, e.flow.tgid, &by_uid)
                    })
                    .clone()
            });
        let Some(pod) = local.and_then(|l| by_name.get(&l).map(|p| (l, *p))) else {
            continue;
        };
        if pod.1.labels.get(SDK_LABEL).map(String::as_str) == Some("sdk") {
            continue;
        }
        let service = crate::podtags::service_name(pod.1, &pod.1.name);
        if let Some(span) = build(e, ips, offset, &service, routes) {
            by_pod.entry(pod.0).or_default().push(span);
        }
    }
    let index = PodIndex::new(pods);
    let mut messages = Vec::new();
    let scope = Scope {
        name: "artemis-sensor".into(),
    };
    let mut pending = TraceRequest {
        resource_spans: Vec::new(),
    };
    let mut count = 0;
    for (name, spans) in by_pod {
        let pod = by_name[&name];
        for chunk in spans.chunks(MESSAGE_SPANS) {
            pending.resource_spans.push(ResourceSpans {
                resource: Some(resource(pod)),
                scope_spans: vec![ScopeSpans {
                    scope: Some(scope.clone()),
                    spans: chunk.to_vec(),
                }
                .encode_to_vec()],
                schema_url: String::new(),
            });
            count += chunk.len();
            if count >= MESSAGE_SPANS {
                intake::enrich(&mut pending, &index, id, None);
                messages.push(pending.encode_to_vec());
                pending.resource_spans.clear();
                count = 0;
            }
        }
    }
    if !pending.resource_spans.is_empty() {
        intake::enrich(&mut pending, &index, id, None);
        messages.push(pending.encode_to_vec());
    }
    messages
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    #[test]
    fn a_route_has_no_query_and_no_identifiers() {
        assert_eq!(route("/api/orders/123?token=s3cret#x"), "/api/orders/*");
        assert_eq!(
            route("/api/u/3f2a7c1e-aaaa-bbbb-cccc-1234567890ab/profile"),
            "/api/u/*/profile"
        );
        assert_eq!(route("http://hub.example/metrics?x=1"), "/metrics");
        assert_eq!(route("http://hub.example"), "/");
        assert_eq!(route("//routez/"), "/routez");
        assert_eq!(
            route("/temporal.api.matchingservice.v1.MatchingService/Poll"),
            "/temporal.api.matchingservice.v1.MatchingService/Poll"
        );
        assert_eq!(route("/"), "/");
        assert_eq!(route("*"), "");
        assert_eq!(
            route("/temporal.server.api.Svc/Poll"),
            "/temporal.server.api.Svc/Poll"
        );
        let long = format!("/a{}", "/b".repeat(40));
        assert_eq!(route(&long).split('/').count(), ROUTE_SEGMENTS + 2);
    }

    #[test]
    fn a_statement_keeps_its_verb_and_table_and_nothing_else() {
        let s = |q: &str| summarize(q.as_bytes()).map(|w| (w.op, w.target));
        let pair = |o: &str, t: &str| Some((o.to_string(), t.to_string()));
        assert_eq!(
            s("select a, b from public.users where pw = 'hunter2'"),
            pair("SELECT", "public.users")
        );
        assert_eq!(
            s("INSERT INTO \"orders\" (id) VALUES ('x')"),
            pair("INSERT", "orders")
        );
        assert_eq!(s("UPDATE `t` SET a = 1"), pair("UPDATE", "t"));
        assert_eq!(s("/* c */ -- d\n DELETE FROM t"), pair("DELETE", "t"));
        assert_eq!(s("SELECT 1"), pair("SELECT", ""));
        assert_eq!(s("SELECT * FROM (SELECT 'x') q"), pair("SELECT", ""));
        assert_eq!(s("BEGIN"), pair("BEGIN", ""));
        assert_eq!(s("hunter2 is not sql"), None);
        let everything = format!("{:?}", s("UPDATE users SET pw = 'hunter2' WHERE id = 7"));
        assert!(!everything.contains("hunter2"), "{everything}");
    }

    #[test]
    fn short_versioned_segments_stay_in_the_route() {
        assert_eq!(route("/api/v2/oauth2/123"), "/api/v2/oauth2/*");
        assert_eq!(route("/d/2026-11-02/a1b2c3d4"), "/d/*/*");
    }

    #[test]
    fn noise_gets_no_span() {
        use crate::http_capture::{PROTO_PGSQL, PROTO_REDIS};
        let what = |op: &str, target: &str| What {
            op: op.into(),
            target: target.into(),
            ..What::default()
        };
        let server = flow(2, 1);
        assert!(worth_a_span(&server, &what("GET", "/orders")));
        assert!(!worth_a_span(&server, &what("GET", "/healthz")));
        assert!(!worth_a_span(&server, &what("GET", "/api/liveness/")));
        assert!(!worth_a_span(&server, &what("GET", "/metrics")));
        let pg = flow(1, PROTO_PGSQL);
        assert!(worth_a_span(&pg, &what("SELECT", "t")));
        assert!(!worth_a_span(&pg, &what("COMMIT", "")));
        assert!(!worth_a_span(&flow(2, PROTO_PGSQL), &what("SELECT", "t")));
        let redis = flow(1, PROTO_REDIS);
        assert!(worth_a_span(&redis, &what("get", "")));
        assert!(!worth_a_span(&redis, &what("xreadgroup", "")));
        assert!(!worth_a_span(&flow(2, PROTO_REDIS), &what("GET", "")));
    }

    #[test]
    fn the_hubs_own_namespace_makes_no_spans() {
        let mut hub = event(2, 1, "POST", "/loki/api/v1/push", 204);
        hub.flow.tgid = 7;
        hub.flow.laddr[..4].copy_from_slice(&[10, 0, 0, 9]);
        let mut ips = ips();
        ips.pods.insert(
            "10.0.0.9".parse().unwrap(),
            "artemis-hub/loki-write-0".into(),
        );
        let events = vec![event(2, 1, "GET", "/orders", 200), hub];
        let (kept, ignored) = without_namespaces(
            events,
            &ips,
            &pods(),
            Path::new("/nonexistent"),
            &["artemis-hub".to_string()],
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].what.target, "/orders");
        assert_eq!(ignored, HashSet::from([7]));
    }

    #[test]
    fn a_service_cannot_grow_routes_without_bound() {
        let mut r = Routes::default();
        for i in 0..Routes::PER_SERVICE {
            assert_eq!(r.limit("s", format!("/{i}")), format!("/{i}"));
        }
        assert_eq!(r.limit("s", "/one-more".into()), "/*");
        assert_eq!(r.limit("s", "/0".into()), "/0");
        assert_eq!(r.limit("other", "/one-more".into()), "/one-more");
    }

    #[test]
    fn grpc_paths_are_recognised() {
        assert_eq!(grpc_method("/a.b.C/Do"), Some(("a.b.C", "Do")));
        assert_eq!(grpc_method("/api/orders"), None);
        assert_eq!(grpc_method("/a.b/c/d"), None);
    }

    fn flow(role: u8, protocol: u8) -> RawFlow {
        let mut f = RawFlow::default();
        f.role = role;
        f.protocol = protocol;
        f.family = 2;
        f.laddr[..4].copy_from_slice(&[10, 0, 0, 1]);
        f.raddr[..4].copy_from_slice(&[10, 0, 0, 2]);
        f.lport = 8080;
        f.rport = 5432;
        f
    }

    fn pods() -> Vec<Pod> {
        let mut p = Pod {
            namespace: "shop".into(),
            name: "orders-66676bcc6b-abcde".into(),
            uid: "u1".into(),
            ip: "10.0.0.1".into(),
            phase: "Running".into(),
            ..Default::default()
        };
        p.owners
            .push(("ReplicaSet".into(), "orders-66676bcc6b".into()));
        p.labels
            .insert("app.kubernetes.io/name".into(), "generic-service".into());
        vec![p]
    }

    fn ips() -> IpMap {
        let mut m = IpMap::default();
        let local: IpAddr = "10.0.0.1".parse().unwrap();
        m.pods.insert(local, "shop/orders-66676bcc6b-abcde".into());
        m.services
            .insert("10.0.0.2".parse().unwrap(), "shop/postgres".into());
        m
    }

    fn id() -> intake::Identity {
        intake::Identity {
            cluster: "c".into(),
            node: "n".into(),
            project: "p".into(),
            env: "e".into(),
            vm: false,
        }
    }

    fn event(role: u8, protocol: u8, op: &str, target: &str, status: u16) -> Event {
        Event {
            flow: flow(role, protocol),
            at: 2_000,
            latency_ns: 500,
            status,
            what: What {
                op: op.into(),
                target: target.into(),
                ..What::default()
            },
            tid: 0,
            caller: 0,
        }
    }

    fn decode(messages: &[Vec<u8>]) -> Vec<(Vec<RawKeyValue>, Span)> {
        let mut out = Vec::new();
        for m in messages {
            for rs in TraceRequest::decode(m.as_slice()).unwrap().resource_spans {
                for raw in &rs.scope_spans {
                    for s in ScopeSpans::decode(raw.as_slice()).unwrap().spans {
                        out.push((rs.resource.clone().unwrap().attributes, s));
                    }
                }
            }
        }
        out
    }

    fn resource_value(attrs: &[RawKeyValue], key: &str) -> Option<String> {
        attrs.iter().find(|a| a.key == key).map(|a| {
            crate::otlp::AnyValue::decode(a.value.as_slice())
                .unwrap()
                .string_value
        })
    }

    fn attribute<'a>(s: &'a Span, key: &str) -> Option<&'a Value> {
        s.attributes
            .iter()
            .find(|a| a.key == key)
            .and_then(|a| a.value.as_ref())
    }

    #[test]
    fn a_request_with_a_traceparent_joins_that_trace() {
        let header = crate::http1::traceparent_of(
            b"00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        )
        .unwrap();
        let mut server = event(2, 1, "GET", "/orders", 200);
        server.what.trace = Some(header);
        let mut client = event(1, 1, "GET", "/stock", 200);
        client.what.trace = Some(header);
        let plain = event(2, 1, "GET", "/plain", 200);
        let m = encode(
            vec![server, client, plain],
            &ips(),
            &pods(),
            Path::new("/nonexistent"),
            &id(),
            1_000,
            &mut Routes::default(),
        );
        let spans = decode(&m);
        let joined: Vec<&Span> = spans
            .iter()
            .map(|(_, s)| s)
            .filter(|s| s.trace_id == header.trace_id.to_vec())
            .collect();
        assert_eq!(
            joined.len(),
            2,
            "both spans that carried the header join its trace"
        );
        for s in &joined {
            assert_eq!(s.parent_span_id, header.parent_id.to_vec());
            assert_ne!(
                s.span_id,
                header.parent_id.to_vec(),
                "a forwarded header's id never names a second span"
            );
            assert_eq!(
                attribute(s, "artemis.trace.source").and_then(|v| v.string.as_deref()),
                Some("traceparent")
            );
        }
        let own = spans
            .iter()
            .map(|(_, s)| s)
            .find(|s| s.trace_id != header.trace_id.to_vec())
            .unwrap();
        assert!(own.parent_span_id.is_empty() && own.trace_id.len() == 16);
    }

    #[test]
    fn a_server_span_names_the_workload_not_the_shared_chart() {
        let m = encode(
            vec![event(2, 1, "GET", "/orders/42?secret=1", 503)],
            &ips(),
            &pods(),
            Path::new("/nonexistent"),
            &id(),
            1_000,
            &mut Routes::default(),
        );
        let spans = decode(&m);
        let (res, s) = &spans[0];
        assert_eq!(
            resource_value(res, "service.name").as_deref(),
            Some("orders")
        );
        assert_eq!(
            resource_value(res, "telemetry.sdk.name").as_deref(),
            Some("artemis-sensor")
        );
        assert_eq!(
            resource_value(res, "k8s.cluster.name").as_deref(),
            Some("c")
        );
        assert_eq!(
            resource_value(res, "k8s.owner.name").as_deref(),
            Some("orders")
        );
        assert_eq!(s.name, "GET /orders/*");
        assert_eq!(s.kind, KIND_SERVER);
        assert_eq!((s.start, s.end), (2_500, 3_000));
        assert_eq!(s.status.as_ref().map(|c| c.code), Some(STATUS_ERROR));
        assert_eq!(
            attribute(s, "http.response.status_code").and_then(|v| v.int),
            Some(503)
        );
        assert_eq!(
            attribute(s, "http.route").and_then(|v| v.string.as_deref()),
            Some("/orders/*")
        );
        assert_eq!(s.trace_id.len(), 16);
        assert_eq!(s.span_id.len(), 8);
        let wire = format!("{:?}", m);
        assert!(!wire.contains("secret"));
    }

    #[test]
    fn a_kafka_span_is_a_producer_or_consumer_of_its_topic() {
        let m = encode(
            vec![
                event(1, crate::http_capture::PROTO_KAFKA, "publish", "orders", 0),
                event(1, crate::http_capture::PROTO_KAFKA, "process", "orders", 0),
            ],
            &ips(),
            &pods(),
            Path::new("/nonexistent"),
            &id(),
            0,
            &mut Routes::default(),
        );
        let spans = decode(&m);
        let kinds: Vec<(&str, i32)> = spans
            .iter()
            .map(|(_, s)| (s.name.as_str(), s.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                ("publish orders", KIND_PRODUCER),
                ("process orders", KIND_CONSUMER)
            ]
        );
        assert_eq!(
            attribute(&spans[0].1, "messaging.destination.name").and_then(|v| v.string.as_deref()),
            Some("orders")
        );
    }

    #[test]
    fn a_database_span_names_its_verb_table_and_peer() {
        let m = encode(
            vec![event(
                1,
                crate::http_capture::PROTO_PGSQL,
                "SELECT",
                "users",
                0,
            )],
            &ips(),
            &pods(),
            Path::new("/nonexistent"),
            &id(),
            0,
            &mut Routes::default(),
        );
        let spans = decode(&m);
        let s = &spans[0].1;
        assert_eq!(s.name, "SELECT users");
        assert_eq!(s.kind, KIND_CLIENT);
        assert_eq!(s.status, None);
        assert_eq!(
            attribute(s, "db.system.name").and_then(|v| v.string.as_deref()),
            Some("postgresql")
        );
        assert_eq!(
            attribute(s, "service.peer.name").and_then(|v| v.string.as_deref()),
            Some("postgres")
        );
    }

    fn text_attr(s: &Span, key: &str) -> Option<String> {
        attribute(s, key).and_then(|v| v.string.clone())
    }

    fn int_attr(s: &Span, key: &str) -> Option<i64> {
        attribute(s, key).and_then(|v| v.int)
    }

    /// One connection seen from both ends: the client pod 10.0.0.1:40000
    /// calling the server pod 10.0.0.2:8080.
    fn pair() -> (Event, Event) {
        let mut client = event(1, crate::http_capture::PROTO_HTTP, "GET", "/a", 200);
        client.flow.lport = 40000;
        client.flow.rport = 8080;
        client.tid = 77;
        let mut server = event(2, crate::http_capture::PROTO_HTTP, "GET", "/a", 200);
        server.flow.laddr[..4].copy_from_slice(&[10, 0, 0, 2]);
        server.flow.raddr[..4].copy_from_slice(&[10, 0, 0, 1]);
        server.flow.lport = 8080;
        server.flow.rport = 40000;
        (client, server)
    }

    #[test]
    fn both_ends_of_a_connection_share_the_key() {
        let (c, s) = pair();
        let c = build(&c, &ips(), 0, "a", &mut Routes::default()).unwrap();
        let s = build(&s, &ips(), 0, "b", &mut Routes::default()).unwrap();
        let key = text_attr(&c, "artemis.conn.key").unwrap();
        assert_eq!(key.len(), 16);
        assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(Some(key), text_attr(&s, "artemis.conn.key"));
        assert_eq!(
            text_attr(&c, "artemis.conn.key_alt"),
            text_attr(&s, "artemis.conn.key_alt")
        );
        assert_eq!(int_attr(&c, "network.local.port"), Some(40000));
        assert_eq!(int_attr(&s, "network.local.port"), Some(8080));
        assert_eq!(int_attr(&c, "thread.id"), Some(77));
        assert_eq!(int_attr(&s, "thread.id"), None);
        assert_eq!(int_attr(&c, "artemis.caller.thread.id"), None);
    }

    #[test]
    fn a_client_call_names_the_thread_it_woke() {
        let (mut c, mut s) = pair();
        c.caller = 91;
        s.caller = 91;
        let c = build(&c, &ips(), 0, "a", &mut Routes::default()).unwrap();
        let s = build(&s, &ips(), 0, "b", &mut Routes::default()).unwrap();
        assert_eq!(int_attr(&c, "artemis.caller.thread.id"), Some(91));
        assert_eq!(
            int_attr(&s, "artemis.caller.thread.id"),
            None,
            "servers never"
        );
    }

    #[test]
    fn http_spans_carry_the_raw_path_query_and_user_agent() {
        let (_, mut s) = pair();
        s.what.target = "/orders/12345".into();
        s.what.query = "page=2".into();
        s.what.user_agent = "curl/8.0".into();
        let span = build(&s, &ips(), 0, "b", &mut Routes::default()).unwrap();
        assert_eq!(
            text_attr(&span, "url.path").as_deref(),
            Some("/orders/12345")
        );
        assert_eq!(text_attr(&span, "http.route").as_deref(), Some("/orders/*"));
        assert_eq!(text_attr(&span, "url.query").as_deref(), Some("page=2"));
        assert_eq!(
            text_attr(&span, "user_agent.original").as_deref(),
            Some("curl/8.0")
        );
        s.what.query.clear();
        s.what.user_agent.clear();
        let bare = build(&s, &ips(), 0, "b", &mut Routes::default()).unwrap();
        assert_eq!(text_attr(&bare, "url.query"), None);
        assert_eq!(text_attr(&bare, "user_agent.original"), None);
    }

    #[test]
    fn both_ends_name_the_host_the_request_named() {
        let (mut c, mut s) = pair();
        c.what.host = "shop.example.co.id".into();
        s.what.host = "shop.example.co.id".into();
        let cs = build(&c, &ips(), 0, "a", &mut Routes::default()).unwrap();
        let ss = build(&s, &ips(), 0, "b", &mut Routes::default()).unwrap();
        assert_eq!(
            text_attr(&cs, "artemis.http.host").as_deref(),
            Some("shop.example.co.id")
        );
        assert_eq!(
            text_attr(&ss, "artemis.http.host").as_deref(),
            Some("shop.example.co.id")
        );
        c.what.host.clear();
        let none = build(&c, &ips(), 0, "a", &mut Routes::default()).unwrap();
        assert_eq!(text_attr(&none, "artemis.http.host"), None);
    }

    #[test]
    fn the_key_differs_between_connections() {
        let (c, _) = pair();
        let mut other = c.flow;
        other.lport = 40001;
        let mut e2 = event(1, crate::http_capture::PROTO_HTTP, "GET", "/a", 200);
        e2.flow = other;
        let a = build(&c, &ips(), 0, "a", &mut Routes::default()).unwrap();
        let b = build(&e2, &ips(), 0, "a", &mut Routes::default()).unwrap();
        assert_ne!(
            text_attr(&a, "artemis.conn.key"),
            text_attr(&b, "artemis.conn.key")
        );
        assert_ne!(
            text_attr(&a, "artemis.conn.key_alt"),
            text_attr(&b, "artemis.conn.key_alt")
        );
    }

    #[test]
    fn a_service_address_breaks_the_full_key_but_not_the_client_key() {
        // The client socket names the Service (10.43.0.9:80); the pod behind
        // it sees the same client but its own address and port.
        let (mut c, s) = pair();
        c.flow.raddr[..4].copy_from_slice(&[10, 43, 0, 9]);
        c.flow.rport = 80;
        let c = build(&c, &ips(), 0, "a", &mut Routes::default()).unwrap();
        let s = build(&s, &ips(), 0, "b", &mut Routes::default()).unwrap();
        assert_ne!(
            text_attr(&c, "artemis.conn.key"),
            text_attr(&s, "artemis.conn.key")
        );
        assert_eq!(
            text_attr(&c, "artemis.conn.key_alt"),
            text_attr(&s, "artemis.conn.key_alt")
        );
    }

    #[test]
    fn no_keys_without_a_role_or_a_local_address() {
        let (mut c, _) = pair();
        c.flow.role = 0;
        let s = build(&c, &ips(), 0, "a", &mut Routes::default()).unwrap();
        assert_eq!(text_attr(&s, "artemis.conn.key"), None);
        let (mut c, _) = pair();
        c.flow.laddr = [0; 16];
        let s = build(&c, &ips(), 0, "a", &mut Routes::default()).unwrap();
        assert_eq!(text_attr(&s, "artemis.conn.key"), None);
        assert_eq!(int_attr(&s, "network.local.port"), Some(40000));
    }

    #[test]
    fn a_v4_mapped_v6_socket_gets_the_same_key_as_v4() {
        let (c, s) = pair();
        let mut c6 = c;
        c6.flow.family = 10;
        let map = |a: [u8; 4]| {
            let mut x = [0u8; 16];
            x[10] = 0xff;
            x[11] = 0xff;
            x[12..].copy_from_slice(&a);
            x
        };
        c6.flow.laddr = map([10, 0, 0, 1]);
        c6.flow.raddr = map([10, 0, 0, 2]);
        let c6 = build(&c6, &ips(), 0, "a", &mut Routes::default()).unwrap();
        let s = build(&s, &ips(), 0, "b", &mut Routes::default()).unwrap();
        assert_eq!(
            text_attr(&c6, "artemis.conn.key"),
            text_attr(&s, "artemis.conn.key")
        );
    }

    #[test]
    fn a_pod_that_exports_for_itself_sends_no_spans() {
        let mut p = pods();
        p[0].labels.insert(SDK_LABEL.into(), "sdk".into());
        let m = encode(
            vec![event(2, 1, "GET", "/", 200)],
            &ips(),
            &p,
            Path::new("/nonexistent"),
            &id(),
            0,
            &mut Routes::default(),
        );
        assert!(m.is_empty());
    }

    #[test]
    fn a_process_without_a_pod_sends_no_spans() {
        let mut e = event(2, 1, "GET", "/", 200);
        e.flow.laddr[..4].copy_from_slice(&[10, 9, 9, 9]);
        let m = encode(
            vec![e],
            &ips(),
            &pods(),
            Path::new("/nonexistent"),
            &id(),
            0,
            &mut Routes::default(),
        );
        assert!(m.is_empty());
    }

    #[test]
    fn messages_stay_bounded() {
        let events = (0..2500).map(|_| event(2, 1, "GET", "/", 200)).collect();
        let m = encode(
            events,
            &ips(),
            &pods(),
            Path::new("/nonexistent"),
            &id(),
            0,
            &mut Routes::default(),
        );
        assert_eq!(m.len(), 3);
        assert_eq!(decode(&m).len(), 2500);
    }
}
