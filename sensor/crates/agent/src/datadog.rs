//! Datadog trace intake (phase 17.0b, `docs/apm.md`): `:8126` on the node IP,
//! where APM points a Datadog tracer (dd-trace) that is already in an
//! application's image. Its traces (`/v0.4/traces`, `/v0.5/traces`, msgpack)
//! become OTLP spans and go through the SDK intake's enrichment and queue,
//! so they look like any other application's spans in the hub.
//!
//! What maps where: the Datadog resource is the span name (it is what
//! Datadog shows as the endpoint), its operation name stays as
//! `datadog.operation`; `meta` and `metrics` become attributes, with the
//! common keys renamed to OpenTelemetry's (`sql.query` → `db.statement`); an
//! error becomes an error status and an `exception` event with the stack.
//! Trace and span IDs keep their value (128-bit trace IDs from `_dd.p.tid`),
//! so a trace that crosses an OpenTelemetry service with W3C context stays one.
//! Stats, telemetry, remote configuration and profiles are answered and dropped.

use crate::intake::{
    accept_request, gunzip, reply, Body, RawKeyValue, RawResource, RawScopeSpans, RawSpan,
    ResourceSpans, Shared, TraceRequest, MAX_BODY,
};
use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode};
use prost::Message;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

// --- msgpack ---------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum Mp {
    Nil,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Str(String),
    Bin(Vec<u8>),
    Array(Vec<Mp>),
    Map(Vec<(Mp, Mp)>),
}

impl Mp {
    fn as_str(&self) -> Option<&str> {
        match self {
            Mp::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        match self {
            Mp::Uint(v) => Some(*v),
            Mp::Int(v) => Some(*v as u64),
            Mp::Float(v) => Some(*v as u64),
            _ => None,
        }
    }
    fn as_i64(&self) -> Option<i64> {
        match self {
            Mp::Int(v) => Some(*v),
            Mp::Uint(v) => Some(*v as i64),
            Mp::Float(v) => Some(*v as i64),
            _ => None,
        }
    }
    fn as_f64(&self) -> Option<f64> {
        match self {
            Mp::Float(v) => Some(*v),
            Mp::Int(v) => Some(*v as f64),
            Mp::Uint(v) => Some(*v as f64),
            _ => None,
        }
    }
    fn as_array(&self) -> Option<&[Mp]> {
        match self {
            Mp::Array(a) => Some(a),
            _ => None,
        }
    }
}

/// Containers nest at most this deep; a payload that goes deeper is refused.
const MAX_DEPTH: usize = 16;
/// Values one payload may hold: each takes more memory decoded than on the wire.
const MAX_VALUES: usize = 2 << 20;

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
    values: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(n)
            .filter(|e| *e <= self.b.len())
            .ok_or("msgpack: truncated")?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn be(&mut self, n: usize) -> Result<u64, String> {
        Ok(self
            .take(n)?
            .iter()
            .fold(0u64, |acc, b| (acc << 8) | u64::from(*b)))
    }
    fn str(&mut self, n: usize) -> Result<Mp, String> {
        Ok(Mp::Str(String::from_utf8_lossy(self.take(n)?).into_owned()))
    }
    fn array(&mut self, n: usize, depth: usize) -> Result<Mp, String> {
        // Each element takes at least one byte: a length beyond what is left is a lie.
        if n > self.b.len() - self.at {
            return Err("msgpack: array longer than the payload".into());
        }
        (0..n)
            .map(|_| self.value(depth + 1))
            .collect::<Result<_, _>>()
            .map(Mp::Array)
    }
    fn map(&mut self, n: usize, depth: usize) -> Result<Mp, String> {
        if n > (self.b.len() - self.at) / 2 {
            return Err("msgpack: map longer than the payload".into());
        }
        let mut out = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            out.push((self.value(depth + 1)?, self.value(depth + 1)?));
        }
        Ok(Mp::Map(out))
    }
    fn value(&mut self, depth: usize) -> Result<Mp, String> {
        if depth > MAX_DEPTH {
            return Err("msgpack: nested too deep".into());
        }
        self.values += 1;
        if self.values > MAX_VALUES {
            return Err("msgpack: too many values".into());
        }
        let t = self.u8()?;
        Ok(match t {
            0x00..=0x7f => Mp::Uint(u64::from(t)),
            0x80..=0x8f => return self.map(usize::from(t & 0x0f), depth),
            0x90..=0x9f => return self.array(usize::from(t & 0x0f), depth),
            0xa0..=0xbf => return self.str(usize::from(t & 0x1f)),
            0xc0 => Mp::Nil,
            0xc2 => Mp::Bool(false),
            0xc3 => Mp::Bool(true),
            0xc4..=0xc6 => {
                let n = self.be(1 << (t - 0xc4))? as usize;
                Mp::Bin(self.take(n)?.to_vec())
            }
            0xca => Mp::Float(f64::from(f32::from_bits(self.be(4)? as u32))),
            0xcb => Mp::Float(f64::from_bits(self.be(8)?)),
            0xcc..=0xcf => Mp::Uint(self.be(1 << (t - 0xcc))?),
            0xd0 => Mp::Int(i64::from(self.u8()? as i8)),
            0xd1 => Mp::Int(i64::from(self.be(2)? as u16 as i16)),
            0xd2 => Mp::Int(i64::from(self.be(4)? as u32 as i32)),
            0xd3 => Mp::Int(self.be(8)? as i64),
            0xd9..=0xdb => {
                let n = self.be(1 << (t - 0xd9))? as usize;
                return self.str(n);
            }
            0xdc | 0xdd => {
                let n = self.be(if t == 0xdc { 2 } else { 4 })? as usize;
                return self.array(n, depth);
            }
            0xde | 0xdf => {
                let n = self.be(if t == 0xde { 2 } else { 4 })? as usize;
                return self.map(n, depth);
            }
            0xe0..=0xff => Mp::Int(i64::from(t as i8)),
            _ => return Err(format!("msgpack: type 0x{t:02x} is not supported")),
        })
    }
}

pub fn decode(b: &[u8]) -> Result<Mp, String> {
    Reader {
        b,
        at: 0,
        values: 0,
    }
    .value(0)
}

// --- Datadog spans -----------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DdSpan {
    pub service: String,
    pub name: String,
    pub resource: String,
    pub trace_id: u64,
    pub span_id: u64,
    pub parent_id: u64,
    pub start: i64,
    pub duration: i64,
    pub error: bool,
    pub meta: BTreeMap<String, String>,
    pub metrics: BTreeMap<String, f64>,
    pub kind: String,
}

fn span_from_map(m: &[(Mp, Mp)]) -> DdSpan {
    let mut s = DdSpan::default();
    for (k, v) in m {
        match k.as_str().unwrap_or_default() {
            "service" => s.service = v.as_str().unwrap_or_default().to_string(),
            "name" => s.name = v.as_str().unwrap_or_default().to_string(),
            "resource" => s.resource = v.as_str().unwrap_or_default().to_string(),
            "trace_id" => s.trace_id = v.as_u64().unwrap_or_default(),
            "span_id" => s.span_id = v.as_u64().unwrap_or_default(),
            "parent_id" => s.parent_id = v.as_u64().unwrap_or_default(),
            "start" => s.start = v.as_i64().unwrap_or_default(),
            "duration" => s.duration = v.as_i64().unwrap_or_default(),
            "error" => s.error = v.as_i64().unwrap_or_default() != 0,
            "type" => s.kind = v.as_str().unwrap_or_default().to_string(),
            "meta" => {
                if let Mp::Map(m) = v {
                    for (k, v) in m {
                        if let (Some(k), Some(v)) = (k.as_str(), v.as_str()) {
                            s.meta.insert(k.to_string(), v.to_string());
                        }
                    }
                }
            }
            "metrics" => {
                if let Mp::Map(m) = v {
                    for (k, v) in m {
                        if let (Some(k), Some(v)) = (k.as_str(), v.as_f64()) {
                            s.metrics.insert(k.to_string(), v);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    s
}

/// `/v0.3` and `/v0.4`: an array of traces, each an array of span maps.
pub fn parse_v04(b: &[u8]) -> Result<Vec<DdSpan>, String> {
    let root = decode(b)?;
    let mut out = Vec::new();
    for trace in root.as_array().ok_or("v0.4: not an array")? {
        for span in trace.as_array().ok_or("v0.4: a trace is not an array")? {
            if let Mp::Map(m) = span {
                out.push(span_from_map(m));
            }
        }
    }
    Ok(out)
}

/// `/v0.5`: `[strings, traces]`; each span is a 12-element array whose text
/// fields are indexes into `strings`.
pub fn parse_v05(b: &[u8]) -> Result<Vec<DdSpan>, String> {
    let root = decode(b)?;
    let parts = root
        .as_array()
        .filter(|a| a.len() == 2)
        .ok_or("v0.5: not [strings, traces]")?;
    let strings: Vec<&str> = parts[0]
        .as_array()
        .ok_or("v0.5: no string table")?
        .iter()
        .map(|s| s.as_str().unwrap_or_default())
        .collect();
    let text = |v: &Mp| -> String {
        v.as_u64()
            .and_then(|i| strings.get(i as usize))
            .map(|s| s.to_string())
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    for trace in parts[1].as_array().ok_or("v0.5: no traces")? {
        for span in trace.as_array().ok_or("v0.5: a trace is not an array")? {
            let f = span
                .as_array()
                .filter(|f| f.len() >= 12)
                .ok_or("v0.5: a span is not 12 fields")?;
            let mut s = DdSpan {
                service: text(&f[0]),
                name: text(&f[1]),
                resource: text(&f[2]),
                trace_id: f[3].as_u64().unwrap_or_default(),
                span_id: f[4].as_u64().unwrap_or_default(),
                parent_id: f[5].as_u64().unwrap_or_default(),
                start: f[6].as_i64().unwrap_or_default(),
                duration: f[7].as_i64().unwrap_or_default(),
                error: f[8].as_i64().unwrap_or_default() != 0,
                kind: text(&f[11]),
                ..Default::default()
            };
            if let Mp::Map(m) = &f[9] {
                for (k, v) in m {
                    s.meta.insert(text(k), text(v));
                }
            }
            if let Mp::Map(m) = &f[10] {
                for (k, v) in m {
                    if let Some(v) = v.as_f64() {
                        s.metrics.insert(text(k), v);
                    }
                }
            }
            out.push(s);
        }
    }
    Ok(out)
}

// --- To OTLP -----------------------------------------------------------------

#[derive(Clone, PartialEq, Message)]
struct Scope {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(string, tag = "2")]
    version: String,
}

#[derive(Clone, PartialEq, Message)]
struct Status {
    #[prost(string, tag = "2")]
    message: String,
    #[prost(int32, tag = "3")]
    code: i32,
}

#[derive(Clone, PartialEq, Message)]
struct Event {
    #[prost(fixed64, tag = "1")]
    time_unix_nano: u64,
    #[prost(string, tag = "2")]
    name: String,
    #[prost(message, repeated, tag = "3")]
    attributes: Vec<RawKeyValue>,
}

const STATUS_ERROR: i32 = 2;

fn attr(key: &str, value: &str) -> RawKeyValue {
    RawKeyValue {
        key: key.to_string(),
        value: crate::intake::string_value(value),
    }
}

/// OTLP `AnyValue` holding an int (field 3): the HTTP status is read as one.
#[derive(Clone, PartialEq, Message)]
struct IntValue {
    #[prost(int64, tag = "3")]
    int_value: i64,
}

fn int_attr(key: &str, value: i64) -> RawKeyValue {
    RawKeyValue {
        key: key.to_string(),
        value: IntValue { int_value: value }.encode_to_vec(),
    }
}

/// On the resource already (see `to_request`), not repeated on each span.
const RESOURCE_KEYS: [&str; 3] = ["env", "version", "language"];

/// Datadog meta keys and their OpenTelemetry names.
const RENAMES: [(&str, &str); 13] = [
    ("http.method", "http.request.method"),
    ("http.url", "url.full"),
    ("http.route", "http.route"),
    ("http.client_ip", "client.address"),
    ("sql.query", "db.statement"),
    ("db.type", "db.system"),
    ("db.instance", "db.name"),
    ("out.host", "server.address"),
    ("peer.hostname", "server.address"),
    ("http.useragent", "user_agent.original"),
    ("error.msg", "exception.message"),
    ("error.message", "exception.message"),
    ("error.type", "exception.type"),
];

/// OTLP span kind: `span.kind` when the tracer sets it, else from the type.
fn kind_of(s: &DdSpan) -> i32 {
    match s.meta.get("span.kind").map(String::as_str) {
        Some("server") => 2,
        Some("client") => 3,
        Some("producer") => 4,
        Some("consumer") => 5,
        Some("internal") => 1,
        _ => match s.kind.as_str() {
            "web" => 2,
            "http" | "grpc" | "sql" | "db" | "cache" | "redis" | "mongodb" | "cassandra"
            | "elasticsearch" => 3,
            "queue" => 4,
            _ => 1,
        },
    }
}

fn trace_id(s: &DdSpan) -> Vec<u8> {
    let high = s
        .meta
        .get("_dd.p.tid")
        .and_then(|h| u64::from_str_radix(h, 16).ok())
        .unwrap_or(0);
    let mut id = high.to_be_bytes().to_vec();
    id.extend_from_slice(&s.trace_id.to_be_bytes());
    id
}

fn to_span(s: &DdSpan) -> RawSpan {
    let start = s.start.max(0) as u64;
    let end = start.saturating_add(s.duration.max(0) as u64);
    let mut attributes = vec![attr("datadog.operation", &s.name)];
    if !s.resource.is_empty() && s.resource != s.name {
        attributes.push(attr("datadog.resource", &s.resource));
    }
    for (k, v) in &s.meta {
        if k.starts_with("_dd.")
            || k == "error.stack"
            || k == "span.kind"
            || RESOURCE_KEYS.contains(&k.as_str())
        {
            continue;
        }
        if k == "http.status_code" {
            if let Ok(code) = v.parse::<i64>() {
                attributes.push(int_attr("http.response.status_code", code));
                continue;
            }
        }
        let key = RENAMES
            .iter()
            .find(|(d, _)| d == k)
            .map(|(_, o)| *o)
            .unwrap_or(k);
        attributes.push(attr(key, v));
    }
    for (k, v) in &s.metrics {
        if k.starts_with("_dd.") || k.starts_with("_sampling") || k == "_top_level" {
            continue;
        }
        let text = if v.fract() == 0.0 && v.abs() < 1e15 {
            format!("{}", *v as i64)
        } else {
            v.to_string()
        };
        attributes.push(attr(k, &text));
    }
    let (events, status) = if s.error {
        let message = s
            .meta
            .get("error.message")
            .or_else(|| s.meta.get("error.msg"))
            .cloned()
            .unwrap_or_default();
        let mut ev = Vec::new();
        for (dd, otel) in [
            ("error.type", "exception.type"),
            ("error.message", "exception.message"),
            ("error.msg", "exception.message"),
            ("error.stack", "exception.stacktrace"),
        ] {
            if let Some(v) = s.meta.get(dd) {
                if !ev.iter().any(|a: &RawKeyValue| a.key == otel) {
                    ev.push(attr(otel, v));
                }
            }
        }
        let events = if ev.is_empty() {
            Vec::new()
        } else {
            vec![Event {
                time_unix_nano: end,
                name: "exception".into(),
                attributes: ev,
            }
            .encode_to_vec()]
        };
        (
            events,
            Some(
                Status {
                    message,
                    code: STATUS_ERROR,
                }
                .encode_to_vec(),
            ),
        )
    } else {
        (Vec::new(), None)
    };
    RawSpan {
        trace_id: trace_id(s),
        span_id: s.span_id.to_be_bytes().to_vec(),
        trace_state: String::new(),
        parent_span_id: if s.parent_id == 0 {
            Vec::new()
        } else {
            s.parent_id.to_be_bytes().to_vec()
        },
        name: if s.resource.is_empty() {
            s.name.clone()
        } else {
            s.resource.clone()
        },
        kind: kind_of(s),
        start_time_unix_nano: start,
        end_time_unix_nano: end,
        attributes,
        dropped_attributes_count: 0,
        events,
        dropped_events_count: 0,
        links: Vec::new(),
        dropped_links_count: 0,
        status,
        flags: 0,
    }
}

/// One OTLP request, one resource per service (and its env and version).
pub fn to_request(spans: &[DdSpan]) -> TraceRequest {
    // dd-trace puts the commit (DD_GIT_COMMIT_SHA) on the first span of a
    // chunk only: it is the service's, so every span of it gets it, as
    // OpenTelemetry's vcs.* (line of code, phase 17.0).
    let mut git: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    for s in spans {
        if let Some(sha) = s.meta.get("_dd.git.commit.sha") {
            let repo = s
                .meta
                .get("_dd.git.repository_url")
                .map_or("", String::as_str);
            git.entry(s.service.as_str())
                .or_insert((sha.as_str(), repo));
        }
    }
    let mut groups: BTreeMap<(String, String, String, String), Vec<RawSpan>> = BTreeMap::new();
    for s in spans {
        let key = (
            s.service.clone(),
            s.meta.get("env").cloned().unwrap_or_default(),
            s.meta.get("version").cloned().unwrap_or_default(),
            s.meta.get("language").cloned().unwrap_or_default(),
        );
        groups.entry(key).or_default().push(to_span(s));
    }
    let scope = Scope {
        name: "dd-trace".into(),
        version: String::new(),
    }
    .encode_to_vec();
    TraceRequest {
        resource_spans: groups
            .into_iter()
            .map(|((service, env, version, language), spans)| {
                let mut attributes = vec![
                    attr("service.name", &service),
                    attr("telemetry.sdk.name", "datadog"),
                ];
                if !env.is_empty() {
                    attributes.push(attr("deployment.environment.name", &env));
                }
                if !version.is_empty() {
                    attributes.push(attr("service.version", &version));
                }
                if !language.is_empty() {
                    attributes.push(attr("telemetry.sdk.language", &language));
                }
                if let Some((sha, repo)) = git.get(service.as_str()) {
                    attributes.push(attr("vcs.ref.head.revision", sha));
                    if !repo.is_empty() {
                        attributes.push(attr("vcs.repository.url.full", repo));
                    }
                }
                ResourceSpans {
                    resource: Some(RawResource {
                        attributes,
                        dropped_attributes_count: 0,
                    }),
                    scope_spans: vec![RawScopeSpans {
                        scope: Some(scope.clone()),
                        spans,
                        schema_url: String::new(),
                    }
                    .encode_to_vec()],
                    schema_url: String::new(),
                }
            })
            .collect(),
    }
}

// --- Serving -----------------------------------------------------------------

const INFO: &str = r#"{"version":"artemis","endpoints":["/v0.4/traces","/v0.5/traces"],"client_drop_p0s":false,"span_meta_structs":false}"#;

async fn handle(
    shared: Arc<Shared>,
    peer: SocketAddr,
    req: Request<Incoming>,
) -> Result<Response<Body>, Infallible> {
    let path = req.uri().path().to_string();
    let gzipped = req
        .headers()
        .get("content-encoding")
        .and_then(|v| v.to_str().ok())
        == Some("gzip");
    if path == "/info" {
        return Ok(reply(
            StatusCode::OK,
            "application/json",
            INFO.as_bytes().to_vec(),
        ));
    }
    let body = match crate::httpd::body(req.into_body(), MAX_BODY, crate::httpd::BODY).await {
        Ok(body) => body,
        Err(status) => return Ok(crate::intake::refuse_body(status)),
    };
    let body = if gzipped {
        gunzip(&body).unwrap_or_default()
    } else {
        body.to_vec()
    };
    let parsed = match path.as_str() {
        "/v0.3/traces" | "/v0.4/traces" => Some(parse_v04(&body)),
        "/v0.5/traces" => Some(parse_v05(&body)),
        // Stats, telemetry, remote configuration, profiles: answered, dropped.
        _ => None,
    };
    match parsed {
        None => Ok(reply(StatusCode::OK, "application/json", b"{}".to_vec())),
        Some(Ok(spans)) => {
            if !spans.is_empty() {
                accept_request(&shared, to_request(&spans), Some(peer.ip()));
            }
            Ok(reply(
                StatusCode::OK,
                "application/json",
                br#"{"rate_by_service":{"service:,env:":1}}"#.to_vec(),
            ))
        }
        Some(Err(e)) => {
            if let Ok(mut r) = shared.received.lock() {
                r.1 += 1;
            }
            Ok(reply(StatusCode::BAD_REQUEST, "text/plain", e.into_bytes()))
        }
    }
}

pub async fn serve(listener: tokio::net::TcpListener, shared: Arc<Shared>) {
    crate::log::info(
        "Datadog trace intake on",
        &[(
            "addr",
            &listener
                .local_addr()
                .map(|a| a.to_string())
                .unwrap_or_default(),
        )],
    );
    let room = Arc::new(tokio::sync::Semaphore::new(crate::httpd::MAX_CONNECTIONS));
    loop {
        let (stream, peer, permit) = crate::httpd::accept(&listener, &room).await;
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let _permit = permit;
            let io = hyper_util::rt::TokioIo::new(stream);
            let svc = hyper::service::service_fn(move |req| handle(Arc::clone(&shared), peer, req));
            let _ = crate::httpd::http1(crate::httpd::IDLE)
                .serve_connection(io, svc)
                .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A tiny msgpack writer for the tests.
    fn w_str(out: &mut Vec<u8>, s: &str) {
        assert!(s.len() < 256);
        if s.len() < 32 {
            out.push(0xa0 | s.len() as u8);
        } else {
            out.extend([0xd9, s.len() as u8]);
        }
        out.extend(s.as_bytes());
    }
    fn w_u64(out: &mut Vec<u8>, v: u64) {
        out.push(0xcf);
        out.extend(v.to_be_bytes());
    }
    fn w_i64(out: &mut Vec<u8>, v: i64) {
        out.push(0xd3);
        out.extend(v.to_be_bytes());
    }

    fn v04(error: bool) -> Vec<u8> {
        let mut b = vec![0x91, 0x91]; // one trace of one span
        b.push(0x8c); // map of 12
        for (k, v) in [
            ("service", "demo-shop-be-cms"),
            ("name", "servlet.request"),
            ("resource", "GET /api/cms/{id}"),
            ("type", "web"),
        ] {
            w_str(&mut b, k);
            w_str(&mut b, v);
        }
        w_str(&mut b, "trace_id");
        w_u64(&mut b, 0x1122334455667788);
        w_str(&mut b, "span_id");
        w_u64(&mut b, 42);
        w_str(&mut b, "parent_id");
        b.push(0x00);
        w_str(&mut b, "start");
        w_i64(&mut b, 1_700_000_000_000_000_000);
        w_str(&mut b, "duration");
        w_i64(&mut b, 25_000_000);
        w_str(&mut b, "error");
        b.push(u8::from(error));
        w_str(&mut b, "meta");
        b.push(0x86);
        for (k, v) in [
            ("env", "dev"),
            ("_dd.p.tid", "6553f1a200000000"),
            ("http.status_code", "500"),
            ("error.type", "java.lang.NullPointerException"),
            ("error.message", "boom"),
            (
                "error.stack",
                "java.lang.NullPointerException: boom\n\tat x.Y.z(Y.java:42)",
            ),
        ] {
            w_str(&mut b, k);
            w_str(&mut b, v);
        }
        w_str(&mut b, "metrics");
        b.extend([0x82]);
        w_str(&mut b, "_sampling_priority_v1");
        b.push(0x01);
        w_str(&mut b, "thread.id");
        b.push(0x2a);
        b
    }

    #[test]
    fn decodes_msgpack_and_refuses_lies() {
        assert_eq!(
            decode(&[0x93, 0x01, 0xa1, b'a', 0xc0]).unwrap(),
            Mp::Array(vec![Mp::Uint(1), Mp::Str("a".into()), Mp::Nil])
        );
        assert_eq!(decode(&[0xd0, 0xff]).unwrap(), Mp::Int(-1));
        assert_eq!(decode(&[0xff]).unwrap(), Mp::Int(-1));
        assert_eq!(
            decode(&[0xcb, 0x3f, 0xf0, 0, 0, 0, 0, 0, 0]).unwrap(),
            Mp::Float(1.0)
        );
        assert!(
            decode(&[0xdd, 0xff, 0xff, 0xff, 0xff]).is_err(),
            "a huge array in a tiny payload"
        );
        assert!(decode(&[0xa5, b'a']).is_err(), "truncated");
        let mut deep = vec![0x91; 40];
        deep.push(0xc0);
        assert!(decode(&deep).is_err(), "nesting");
    }

    #[test]
    fn a_v04_error_span_becomes_an_otlp_error_with_its_stack() {
        let spans = parse_v04(&v04(true)).unwrap();
        assert_eq!(spans.len(), 1);
        let s = &spans[0];
        assert_eq!(
            (s.service.as_str(), s.resource.as_str(), s.span_id, s.error),
            ("demo-shop-be-cms", "GET /api/cms/{id}", 42, true)
        );
        let req = to_request(&spans);
        assert_eq!(req.resource_spans.len(), 1);
        let rs = &req.resource_spans[0];
        let res: BTreeMap<_, _> = rs
            .resource
            .as_ref()
            .unwrap()
            .attributes
            .iter()
            .map(|a| (a.key.clone(), a.value.clone()))
            .collect();
        assert_eq!(
            res["service.name"],
            crate::intake::string_value("demo-shop-be-cms")
        );
        assert_eq!(
            res["deployment.environment.name"],
            crate::intake::string_value("dev")
        );
        let scope = RawScopeSpans::decode(rs.scope_spans[0].as_slice()).unwrap();
        let span = &scope.spans[0];
        assert_eq!(span.name, "GET /api/cms/{id}");
        assert_eq!(span.kind, 2);
        assert_eq!(
            span.trace_id,
            [0x65, 0x53, 0xf1, 0xa2, 0, 0, 0, 0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]
        );
        assert_eq!(span.span_id, 42u64.to_be_bytes());
        assert!(span.parent_span_id.is_empty());
        assert_eq!(
            span.end_time_unix_nano - span.start_time_unix_nano,
            25_000_000
        );
        let status = Status::decode(span.status.as_ref().unwrap().as_slice()).unwrap();
        assert_eq!(
            (status.code, status.message.as_str()),
            (STATUS_ERROR, "boom")
        );
        let event = Event::decode(span.events[0].as_slice()).unwrap();
        assert_eq!(event.name, "exception");
        let keys: Vec<&str> = event.attributes.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "exception.type",
                "exception.message",
                "exception.stacktrace"
            ]
        );
        let attrs: Vec<&str> = span.attributes.iter().map(|a| a.key.as_str()).collect();
        assert!(
            attrs.contains(&"http.response.status_code")
                && attrs.contains(&"thread.id")
                && attrs.contains(&"datadog.operation")
        );
        assert!(!attrs
            .iter()
            .any(|k| k.starts_with("_dd") || k.starts_with("_sampling") || *k == "env"));
        let status = span
            .attributes
            .iter()
            .find(|a| a.key == "http.response.status_code")
            .unwrap();
        assert_eq!(
            IntValue::decode(status.value.as_slice()).unwrap().int_value,
            500
        );
    }

    #[test]
    fn the_commit_on_a_chunks_first_span_goes_on_the_resource() {
        let mut first = DdSpan {
            service: "orders".into(),
            span_id: 1,
            ..Default::default()
        };
        first
            .meta
            .insert("_dd.git.commit.sha".into(), "abcdef1234".into());
        first.meta.insert(
            "_dd.git.repository_url".into(),
            "https://git.example.com/X/_git/orders".into(),
        );
        let second = DdSpan {
            service: "orders".into(),
            span_id: 2,
            ..Default::default()
        };
        let req = to_request(&[first, second]);
        assert_eq!(req.resource_spans.len(), 1);
        let res = &req.resource_spans[0].resource.as_ref().unwrap().attributes;
        let get = |k: &str| res.iter().find(|a| a.key == k).map(|a| a.value.clone());
        assert_eq!(
            get("vcs.ref.head.revision"),
            Some(crate::intake::string_value("abcdef1234"))
        );
        assert!(get("vcs.repository.url.full").is_some());
    }

    #[test]
    fn v05_uses_its_string_table() {
        let mut b = vec![0x92, 0x9a];
        for s in [
            "",
            "orders",
            "postgres.query",
            "SELECT * FROM o WHERE id = ?",
            "sql",
            "env",
            "sit",
            "sql.query",
            "db.type",
            "postgresql",
        ] {
            w_str(&mut b, s);
        }
        b.extend([0x91, 0x91, 0x9c]); // one trace, one span of 12 fields
        b.extend([0x01, 0x02, 0x03]); // service, name, resource
        w_u64(&mut b, 7);
        w_u64(&mut b, 8);
        w_u64(&mut b, 9);
        w_i64(&mut b, 1_000);
        w_i64(&mut b, 500);
        b.push(0x00);
        b.extend([0x83, 0x05, 0x06, 0x07, 0x03, 0x08, 0x09]); // meta
        b.push(0x80); // metrics
        b.push(0x04); // type
        let spans = parse_v05(&b).unwrap();
        assert_eq!(spans[0].service, "orders");
        assert_eq!(spans[0].meta["env"], "sit");
        let req = to_request(&spans);
        let span = &RawScopeSpans::decode(req.resource_spans[0].scope_spans[0].as_slice())
            .unwrap()
            .spans[0];
        assert_eq!(span.kind, 3);
        assert_eq!(span.parent_span_id, 9u64.to_be_bytes());
        let keys: Vec<&str> = span.attributes.iter().map(|a| a.key.as_str()).collect();
        assert!(
            keys.contains(&"db.statement") && keys.contains(&"db.system"),
            "{keys:?}"
        );
    }
}
