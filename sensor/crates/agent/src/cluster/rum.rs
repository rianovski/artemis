//! Browser RUM: today's `faro.receiver` (Alloy 1.20) in the cluster
//! component. Grafana Faro's Web SDK posts JSON to `/collect`; every log,
//! exception, measurement and event becomes the same logfmt line Alloy
//! writes, under `source="rum"` with the app as `service_name` and `kind` as
//! structured metadata; Faro's own spans go to the hub as OTLP with today's
//! resource tags.
//!
//! The HTTP behaviour is Alloy's: POST/OPTIONS `/collect` and `/-/ready`;
//! CORS for the configured origins only (rs/cors' rules); a global token
//! bucket (50/s, burst 100); gzip bodies; 202 `ok`. Two things are
//! stricter: a body over the size limit is refused while it is read (Alloy
//! only checks `Content-Length`), and source maps are downloaded only from
//! the configured origins (Alloy's default is any URL a stack frame names).

use crate::export::Exporter;
use crate::otlp::{encode_log_batch, LogBatch};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode};
use prost::Message;
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::io::Read;
use std::net::SocketAddr;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub cors_origins: Vec<String>,
    /// The namespace today's pipeline gives every RUM line.
    #[serde(default)]
    pub namespace: String,
    #[serde(default = "default_max_payload")]
    pub max_payload_bytes: usize,
    #[serde(default = "default_rate")]
    pub rate: f64,
    #[serde(default = "default_burst")]
    pub burst: f64,
    #[serde(default = "default_true")]
    pub source_maps: bool,
}

fn default_port() -> u16 {
    12347
}
fn default_max_payload() -> usize {
    1 << 20
}
fn default_rate() -> f64 {
    50.0
}
fn default_burst() -> f64 {
    100.0
}
fn default_true() -> bool {
    true
}

// --- Payload (Faro's JSON, as Alloy's payload package reads it) ---

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct Payload {
    exceptions: Vec<Exception>,
    logs: Vec<Log>,
    measurements: Vec<Measurement>,
    events: Vec<Event>,
    meta: Meta,
    traces: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(default)]
struct Frame {
    function: String,
    module: String,
    filename: String,
    lineno: i64,
    colno: i64,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Stacktrace {
    frames: Vec<Frame>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct TraceContext {
    trace_id: String,
    span_id: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Exception {
    #[serde(rename = "type")]
    kind: String,
    value: String,
    stacktrace: Option<Stacktrace>,
    timestamp: Option<String>,
    trace: TraceContext,
    context: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Log {
    message: String,
    level: String,
    context: BTreeMap<String, String>,
    timestamp: Option<String>,
    trace: TraceContext,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Measurement {
    #[serde(rename = "type")]
    kind: String,
    values: BTreeMap<String, f64>,
    timestamp: Option<String>,
    trace: TraceContext,
    context: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Event {
    name: String,
    domain: String,
    attributes: Option<BTreeMap<String, String>>,
    timestamp: Option<String>,
    trace: TraceContext,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct SdkIntegration {
    name: String,
    version: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Sdk {
    name: String,
    version: String,
    integrations: Vec<SdkIntegration>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct App {
    name: String,
    namespace: String,
    release: String,
    version: String,
    environment: String,
    /// On the hub: the name the page sent when it differs from the app its key
    /// is for (one key, several frontends), written as `app_component`.
    #[serde(skip)]
    component: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct User {
    email: String,
    id: String,
    username: String,
    attributes: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Session {
    id: String,
    attributes: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Page {
    id: String,
    url: String,
    attributes: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Browser {
    name: String,
    version: String,
    os: String,
    mobile: bool,
    user_agent: String,
    language: String,
    viewport_width: String,
    viewport_height: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct View {
    name: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default)]
struct Meta {
    sdk: Sdk,
    app: App,
    user: User,
    session: Session,
    page: Page,
    browser: Browser,
    view: View,
}

// --- Ordered key/values and logfmt (go-logfmt's rules) ---

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Val {
    Str(String),
    Float(f64),
}

/// An insertion-ordered map: setting a key that exists keeps its place.
#[derive(Default)]
pub(super) struct KeyVal(Vec<(String, Val)>);

impl KeyVal {
    pub(super) fn set(&mut self, k: String, v: Val) {
        match self.0.iter_mut().find(|(key, _)| *key == k) {
            Some(slot) => slot.1 = v,
            None => self.0.push((k, v)),
        }
    }
    /// Only non-empty strings are added (Alloy's `KeyValAdd`).
    pub(super) fn add(&mut self, k: &str, v: &str) {
        if !v.is_empty() {
            self.set(k.to_string(), Val::Str(v.to_string()));
        }
    }
    fn merge(&mut self, other: KeyVal, prefix: &str) {
        for (k, v) in other.0 {
            self.set(format!("{prefix}{k}"), v);
        }
    }
    fn map(m: &BTreeMap<String, String>) -> KeyVal {
        let mut kv = KeyVal::default();
        for (k, v) in m {
            kv.add(k, v);
        }
        kv
    }
    fn get(&self, k: &str) -> Option<&Val> {
        self.0.iter().find(|(key, _)| key == k).map(|(_, v)| v)
    }
}

fn needs_quote(c: char) -> bool {
    c <= ' ' || c == '=' || c == '"' || c == char::REPLACEMENT_CHARACTER
}

fn quote(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Go's `fmt.Sprint` of a float64: shortest form, exponent below 1e-4 and
/// from 1e21.
fn go_float(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "+Inf" } else { "-Inf" }.into();
    }
    if f == 0.0 {
        return if f.is_sign_negative() { "-0" } else { "0" }.into();
    }
    let e = format!("{f:e}");
    let (mantissa, exp) = e.split_once('e').unwrap_or((&e, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if (-4..21).contains(&exp) {
        return format!("{f}");
    }
    format!(
        "{mantissa}e{}{:02}",
        if exp < 0 { '-' } else { '+' },
        exp.abs()
    )
}

/// One logfmt line, or None when a key is invalid (go-logfmt refuses the
/// whole line then, and Alloy drops it).
pub(super) fn logfmt(kv: &KeyVal) -> Option<String> {
    let mut out = String::new();
    for (k, v) in &kv.0 {
        if k.is_empty() || k.chars().any(needs_quote) {
            return None;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(k);
        out.push('=');
        let s = match v {
            Val::Str(s) => s.clone(),
            Val::Float(f) => go_float(*f),
        };
        if s == "null" || s.chars().any(needs_quote) {
            quote(&s, &mut out);
        } else {
            out.push_str(&s);
        }
    }
    Some(out)
}

// --- Go's time.Time.String() for Faro's RFC 3339 timestamps ---

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if m <= 2 {
            yoe + era * 400 + 1
        } else {
            yoe + era * 400
        },
        m,
        d,
    )
}

/// `2026-10-25T18:03:19.711Z` → `2026-10-25 18:03:19.711 +0000 UTC`. A
/// missing or unreadable timestamp is Go's zero time, as Alloy prints it.
fn go_time(ts: &Option<String>) -> String {
    const ZERO: &str = "0001-01-01 00:00:00 +0000 UTC";
    let Some(s) = ts.as_deref() else {
        return ZERO.into();
    };
    parse_rfc3339(s)
        .map(|(secs, nanos, offset, utc)| {
            let local = secs + offset as i64;
            let (y, mo, d) = civil_from_days(local.div_euclid(86_400));
            let sod = local.rem_euclid(86_400);
            let mut frac = String::new();
            if nanos > 0 {
                frac = format!(".{nanos:09}");
                while frac.ends_with('0') {
                    frac.pop();
                }
            }
            let sign = if offset < 0 { '-' } else { '+' };
            let off = format!(
                "{sign}{:02}{:02}",
                offset.abs() / 3600,
                offset.abs() % 3600 / 60
            );
            let zone = if utc { "UTC".to_string() } else { off.clone() };
            format!(
                "{y:04}-{mo:02}-{d:02} {:02}:{:02}:{:02}{frac} {off} {zone}",
                sod / 3600,
                sod % 3600 / 60,
                sod % 60
            )
        })
        .unwrap_or_else(|| ZERO.into())
}

/// Seconds since the epoch (UTC), nanoseconds, offset in seconds, and whether
/// Go names the zone UTC (an offset of zero; the component runs in UTC).
fn parse_rfc3339(s: &str) -> Option<(i64, u32, i32, bool)> {
    let b = s.as_bytes();
    if b.len() < 20 || !matches!(b[10], b'T' | b't') || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> { s.get(r)?.parse().ok() };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 59 {
        return None;
    }
    let mut i = 19;
    let mut nanos = 0u32;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let digits = &s[start..i];
        if digits.is_empty() || digits.len() > 9 {
            return None;
        }
        nanos = format!("{digits:0<9}").parse().ok()?;
    }
    let offset: i32 = match &s[i..] {
        "Z" | "z" => 0,
        z if z.len() == 6 && (z.starts_with('+') || z.starts_with('-')) && &z[3..4] == ":" => {
            let hh: i32 = z[1..3].parse().ok()?;
            let mm: i32 = z[4..6].parse().ok()?;
            let o = hh * 3600 + mm * 60;
            if z.starts_with('-') {
                -o
            } else {
                o
            }
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se - offset as i64;
    Some((secs, nanos, offset, offset == 0))
}

// --- The lines ---

fn trace_kv(t: &TraceContext) -> KeyVal {
    let mut kv = KeyVal::default();
    kv.add("traceID", &t.trace_id);
    kv.add("spanID", &t.span_id);
    kv
}

fn meta_kv(m: &Meta) -> KeyVal {
    let mut kv = KeyVal::default();
    let mut sdk = KeyVal::default();
    sdk.add("name", &m.sdk.name);
    sdk.add("version", &m.sdk.version);
    if !m.sdk.integrations.is_empty() {
        let list: Vec<String> = m
            .sdk
            .integrations
            .iter()
            .map(|i| format!("{}:{}", i.name, i.version))
            .collect();
        sdk.add("integrations", &list.join(","));
    }
    kv.merge(sdk, "sdk_");
    let mut app = KeyVal::default();
    app.add("name", &m.app.name);
    app.add("namespace", &m.app.namespace);
    app.add("release", &m.app.release);
    app.add("version", &m.app.version);
    app.add("environment", &m.app.environment);
    app.add("component", &m.app.component);
    kv.merge(app, "app_");
    let mut user = KeyVal::default();
    user.add("email", &m.user.email);
    user.add("id", &m.user.id);
    user.add("username", &m.user.username);
    user.merge(KeyVal::map(&m.user.attributes), "attr_");
    kv.merge(user, "user_");
    let mut session = KeyVal::default();
    session.add("id", &m.session.id);
    session.merge(KeyVal::map(&m.session.attributes), "attr_");
    kv.merge(session, "session_");
    let mut page = KeyVal::default();
    page.add("id", &m.page.id);
    page.add("url", &m.page.url);
    page.merge(KeyVal::map(&m.page.attributes), "attr_");
    kv.merge(page, "page_");
    let b = &m.browser;
    let mut browser = KeyVal::default();
    browser.add("name", &b.name);
    browser.add("version", &b.version);
    browser.add("os", &b.os);
    browser.add("mobile", if b.mobile { "true" } else { "false" });
    browser.add("userAgent", &b.user_agent);
    browser.add("language", &b.language);
    browser.add("viewportWidth", &b.viewport_width);
    browser.add("viewportHeight", &b.viewport_height);
    kv.merge(browser, "browser_");
    let mut view = KeyVal::default();
    view.add("name", &m.view.name);
    kv.merge(view, "view_");
    kv
}

fn frame_string(f: &Frame) -> String {
    let module = if f.module.is_empty() {
        String::new()
    } else {
        format!("{}|", f.module)
    };
    format!(
        "\n  at {} ({module}{}:{}:{})",
        f.function, f.filename, f.lineno, f.colno
    )
}

fn exception_kv(e: &Exception, frames: Option<&[Frame]>) -> KeyVal {
    let mut kv = KeyVal::default();
    kv.add("timestamp", &go_time(&e.timestamp));
    kv.add("kind", "exception");
    kv.add("type", &e.kind);
    kv.add("value", &e.value);
    let mut stack = format!("{}: {}", e.kind, e.value);
    for f in frames.unwrap_or_default() {
        stack.push_str(&frame_string(f));
    }
    kv.add("stacktrace", &stack);
    kv.add(
        "hash",
        &xxhash_rust::xxh3::xxh3_64(e.value.as_bytes()).to_string(),
    );
    kv.merge(KeyVal::map(&e.context), "context_");
    kv.merge(trace_kv(&e.trace), "");
    kv
}

fn log_kv(l: &Log) -> KeyVal {
    let mut kv = KeyVal::default();
    kv.add("timestamp", &go_time(&l.timestamp));
    kv.add("kind", "log");
    kv.add("message", &l.message);
    kv.add("level", &l.level);
    kv.merge(KeyVal::map(&l.context), "context_");
    kv.merge(trace_kv(&l.trace), "");
    kv
}

fn measurement_kv(m: &Measurement) -> KeyVal {
    let mut kv = KeyVal::default();
    kv.add("timestamp", &go_time(&m.timestamp));
    kv.add("kind", "measurement");
    kv.add("type", &m.kind);
    for (k, v) in &m.values {
        kv.add(k, &format!("{v:.6}"));
    }
    kv.merge(trace_kv(&m.trace), "");
    kv.merge(KeyVal::map(&m.context), "context_");
    for (k, v) in &m.values {
        kv.set(format!("value_{k}"), Val::Float(*v));
    }
    kv
}

fn event_kv(e: &Event) -> KeyVal {
    let mut kv = KeyVal::default();
    kv.add("timestamp", &go_time(&e.timestamp));
    kv.add("kind", "event");
    kv.add("event_name", &e.name);
    kv.add("event_domain", &e.domain);
    if let Some(a) = &e.attributes {
        kv.merge(KeyVal::map(a), "event_data_");
    }
    kv.merge(trace_kv(&e.trace), "");
    kv
}

/// Every line of one payload in Alloy's order (logs, exceptions,
/// measurements, events), with the metadata appended; (kind, line).
fn lines(p: &Payload, maps: &mut SourceMaps) -> Vec<(String, String)> {
    let meta = meta_kv(&p.meta);
    let mut kvs: Vec<KeyVal> = p.logs.iter().map(log_kv).collect();
    for e in &p.exceptions {
        let frames = e.stacktrace.as_ref().map(|s| {
            s.frames
                .iter()
                .map(|f| {
                    maps.resolve(f, &p.meta.app.release)
                        .unwrap_or_else(|| f.clone())
                })
                .collect::<Vec<_>>()
        });
        kvs.push(exception_kv(e, frames.as_deref()));
    }
    kvs.extend(p.measurements.iter().map(measurement_kv));
    kvs.extend(p.events.iter().map(event_kv));
    kvs.into_iter()
        .filter_map(|mut kv| {
            for (k, v) in &meta.0 {
                kv.set(k.clone(), v.clone());
            }
            let kind = match kv.get("kind") {
                Some(Val::Str(s)) => s.clone(),
                _ => String::new(),
            };
            logfmt(&kv).map(|l| (kind, l))
        })
        .collect()
}

// --- Source maps (go-sourcemap's lookup) ---

#[derive(Debug, Clone, Copy)]
struct Mapping {
    gen_line: i64,
    gen_col: i64,
    source: i64,
    src_line: i64,
    src_col: i64,
    name: i64,
}

#[derive(Debug, Default)]
struct SourceMap {
    sources: Vec<String>,
    names: Vec<String>,
    root: String,
    mappings: Vec<Mapping>,
}

#[derive(Debug, Default)]
struct Consumer {
    /// The map's own URL with the file name removed: relative sources
    /// resolve against it.
    base: Option<String>,
    /// (line offset, column offset, map); a plain map is one section at 0.
    sections: Vec<(i64, i64, SourceMap)>,
}

fn vlq(s: &[u8], i: &mut usize) -> Option<i64> {
    let (mut result, mut shift) = (0i64, 0);
    loop {
        let c = *s.get(*i)?;
        *i += 1;
        let digit = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as i64;
        result += (digit & 31) << shift;
        if digit & 32 == 0 {
            break;
        }
        shift += 5;
        if shift > 60 {
            return None;
        }
    }
    Some(if result & 1 == 1 {
        -(result >> 1)
    } else {
        result >> 1
    })
}

fn parse_mappings(s: &str) -> Option<Vec<Mapping>> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut m = Mapping {
        gen_line: 1,
        gen_col: 0,
        source: 0,
        src_line: 1,
        src_col: 0,
        name: 0,
    };
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b';' => {
                m.gen_line += 1;
                m.gen_col = 0;
                i += 1;
            }
            b',' => i += 1,
            _ => {
                let mut fields = Vec::with_capacity(5);
                while i < b.len() && b[i] != b',' && b[i] != b';' {
                    fields.push(vlq(b, &mut i)?);
                }
                m.gen_col += fields[0];
                let mut seg = m;
                seg.source = -1;
                seg.name = -1;
                if fields.len() >= 4 {
                    m.source += fields[1];
                    m.src_line += fields[2];
                    m.src_col += fields[3];
                    seg.source = m.source;
                    seg.src_line = m.src_line;
                    seg.src_col = m.src_col;
                }
                if fields.len() >= 5 {
                    m.name += fields[4];
                    seg.name = m.name;
                }
                out.push(seg);
            }
        }
    }
    out.sort_by_key(|m| (m.gen_line, m.gen_col));
    Some(out)
}

fn parse_map(v: &serde_json::Value) -> Option<SourceMap> {
    let strings = |k: &str| -> Vec<String> {
        v[k].as_array()
            .map(|a| {
                a.iter()
                    .map(|s| s.as_str().unwrap_or_default().to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    Some(SourceMap {
        sources: strings("sources"),
        names: strings("names"),
        root: v["sourceRoot"].as_str().unwrap_or_default().to_string(),
        mappings: parse_mappings(v["mappings"].as_str()?)?,
    })
}

/// Lexically cleans a slash path (Go's `path.Clean`).
fn clean_path(p: &str) -> String {
    let rooted = p.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..");
                }
            }
            s => parts.push(s),
        }
    }
    let joined = parts.join("/");
    match (rooted, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".into(),
        (false, false) => joined,
    }
}

fn has_scheme(s: &str) -> bool {
    s.split_once(':').is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

/// (scheme://host, path, ?query) of an absolute URL.
fn split_url(u: &str) -> Option<(&str, &str, &str)> {
    let rest_at = u.find("://")? + 3;
    let path_at = u[rest_at..].find('/').map_or(u.len(), |i| rest_at + i);
    let (path, query) = match u[path_at..].find(['?', '#']) {
        Some(q) => (&u[path_at..path_at + q], &u[path_at + q..]),
        None => (&u[path_at..], ""),
    };
    Some((&u[..path_at], path, query))
}

/// Resolves `reference` against `base` (enough of RFC 3986 for script
/// and map URLs).
fn resolve_url(base: &str, reference: &str) -> Option<String> {
    if has_scheme(reference) {
        return Some(reference.to_string());
    }
    let (origin, path, _) = split_url(base)?;
    if let Some(rest) = reference.strip_prefix("//") {
        let scheme = &origin[..origin.find("://")?];
        return Some(format!("{scheme}://{rest}"));
    }
    let (ref_path, ref_query) = match reference.find(['?', '#']) {
        Some(q) => (&reference[..q], &reference[q..]),
        None => (reference, ""),
    };
    let joined = if ref_path.starts_with('/') {
        ref_path.to_string()
    } else {
        let dir = &path[..path.rfind('/').map_or(0, |i| i + 1)];
        format!("{dir}{ref_path}")
    };
    let mut cleaned = clean_path(&format!("/{joined}"));
    if ref_path.ends_with('/') && !cleaned.ends_with('/') {
        cleaned.push('/');
    }
    Some(format!("{origin}{cleaned}{ref_query}"))
}

impl Consumer {
    fn parse(map_url: &str, content: &[u8]) -> Option<Consumer> {
        let v: serde_json::Value = serde_json::from_slice(content).ok()?;
        let base = split_url(map_url).map(|(origin, path, query)| {
            let dir = clean_path(&format!("/{}", &path[..path.rfind('/').unwrap_or(0)]));
            format!("{origin}\u{0}{dir}\u{0}{query}")
        });
        let sections = match v["sections"].as_array() {
            Some(list) => list
                .iter()
                .filter_map(|s| {
                    Some((
                        s["offset"]["line"].as_i64().unwrap_or(0),
                        s["offset"]["column"].as_i64().unwrap_or(0),
                        parse_map(&s["map"])?,
                    ))
                })
                .collect(),
            None => vec![(0, 0, parse_map(&v)?)],
        };
        Some(Consumer { base, sections })
    }

    fn abs_source(&self, root: &str, source: &str) -> String {
        if source.starts_with('/') || has_scheme(source) {
            return source.to_string();
        }
        let source = if root.is_empty() {
            source.to_string()
        } else {
            clean_path(&format!("{root}/{source}"))
        };
        match &self.base {
            Some(b) => {
                let mut it = b.split('\u{0}');
                let (origin, dir, query) = (
                    it.next().unwrap_or_default(),
                    it.next().unwrap_or_default(),
                    it.next().unwrap_or_default(),
                );
                format!("{origin}{}{query}", clean_path(&format!("{dir}/{source}")))
            }
            None => source,
        }
    }

    /// (file, function, line, column) for a generated position.
    fn source(&self, line: i64, col: i64) -> Option<(String, String, i64, i64)> {
        for (off_line, off_col, map) in self.sections.iter().rev() {
            if *off_line < line || (*off_line + 1 == line && *off_col <= col) {
                return self.lookup(map, line - off_line, col - off_col);
            }
        }
        None
    }

    fn lookup(&self, m: &SourceMap, line: i64, col: i64) -> Option<(String, String, i64, i64)> {
        let i = m.mappings.partition_point(|x| {
            if x.gen_line == line {
                x.gen_col < col
            } else {
                x.gen_line < line
            }
        });
        let found = match m.mappings.get(i) {
            // Past the last mapping: the last one, if it is on this line.
            None => m.mappings.last().filter(|f| f.gen_line == line)?,
            Some(f) if f.gen_line > line || f.gen_col > col => m.mappings.get(i.checked_sub(1)?)?,
            Some(f) => f,
        };
        let file = (found.source >= 0)
            .then(|| m.sources.get(found.source as usize))
            .flatten()
            .map(|s| self.abs_source(&m.root, s))
            .unwrap_or_default();
        let name = (found.name >= 0)
            .then(|| m.names.get(found.name as usize).cloned())
            .flatten()
            .unwrap_or_default();
        Some((file, name, found.src_line, found.src_col))
    }
}

pub(super) fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// Source maps found through the scripts stack frames name, cached per
/// script and release. A miss is cached too, and misses are forgotten every
/// hour (Alloy's error cleanup).
struct SourceMaps {
    enabled: bool,
    origins: Vec<String>,
    agent: ureq::Agent,
    cache: HashMap<String, Option<Arc<Consumer>>>,
    misses_cleared: Instant,
}

const MAX_MAPS: usize = 256;
const MAX_MAP_BYTES: u64 = 32 << 20;

impl SourceMaps {
    fn new(enabled: bool, origins: Vec<String>) -> SourceMaps {
        SourceMaps {
            enabled,
            origins,
            agent: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(1))
                .redirects(0)
                .build(),
            cache: HashMap::new(),
            misses_cleared: Instant::now(),
        }
    }

    fn download(&self, url: &str) -> Option<Vec<u8>> {
        let resp = self.agent.get(url).call().ok()?;
        if resp.status() != 200 {
            return None;
        }
        let mut body = Vec::new();
        resp.into_reader()
            .take(MAX_MAP_BYTES)
            .read_to_end(&mut body)
            .ok()?;
        Some(body)
    }

    fn allowed(&self, url: &str) -> bool {
        (url.starts_with("http://") || url.starts_with("https://"))
            && self.origins.iter().any(|o| {
                url.strip_prefix(o.trim_end_matches('/'))
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
    }

    fn fetch(&self, script: &str) -> Option<Consumer> {
        let src = self.download(script)?;
        let text = String::from_utf8_lossy(&src);
        static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let re = RE.get_or_init(|| {
            regex::Regex::new(r"//[#@]\s(source(?:Mapping)?URL)=\s*(?P<url>\S+)\r?\n?$")
                .expect("valid regex")
        });
        let map_ref = re.captures_iter(&text).last()?.name("url")?.as_str();
        if let Some(data) = map_ref.strip_prefix("data:") {
            let (header, body) = data.split_once(',')?;
            let bytes = if header.ends_with(";base64") {
                base64_decode(body)?
            } else {
                percent_decode(body)
            };
            return Consumer::parse(&format!("{script}.map"), &bytes);
        }
        let map_url = resolve_url(script, map_ref)?;
        if !self.allowed(&map_url) {
            return None;
        }
        Consumer::parse(&map_url, &self.download(&map_url)?)
    }

    fn get(&mut self, script: &str, release: &str) -> Option<Arc<Consumer>> {
        if !self.enabled || !self.allowed(script) {
            return None;
        }
        if self.misses_cleared.elapsed() > Duration::from_secs(3600) {
            self.cache.retain(|_, v| v.is_some());
            self.misses_cleared = Instant::now();
        }
        let key = format!("{script}__{release}");
        if let Some(hit) = self.cache.get(&key) {
            return hit.clone();
        }
        let found = self.fetch(script).map(Arc::new);
        if self.cache.len() < MAX_MAPS {
            self.cache.insert(key, found.clone());
        }
        found
    }

    fn resolve(&mut self, f: &Frame, release: &str) -> Option<Frame> {
        let map = self.get(&f.filename, release)?;
        let (file, function, line, col) = map.source(f.lineno, f.colno)?;
        Some(Frame {
            function: if function.is_empty() {
                "?".into()
            } else {
                function
            },
            module: String::new(),
            filename: file,
            lineno: line,
            colno: col,
        })
    }
}

// --- Faro's spans: OTLP JSON to protobuf ---

pub(super) mod pb {
    use prost::Message;

    #[derive(Clone, PartialEq, Message)]
    pub struct TracesData {
        #[prost(message, repeated, tag = "1")]
        pub resource_spans: Vec<ResourceSpans>,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct ResourceSpans {
        #[prost(message, optional, tag = "1")]
        pub resource: Option<Resource>,
        #[prost(message, repeated, tag = "2")]
        pub scope_spans: Vec<ScopeSpans>,
        #[prost(string, tag = "3")]
        pub schema_url: String,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct Resource {
        #[prost(message, repeated, tag = "1")]
        pub attributes: Vec<KeyValue>,
        #[prost(uint32, tag = "2")]
        pub dropped_attributes_count: u32,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct ScopeSpans {
        #[prost(message, optional, tag = "1")]
        pub scope: Option<Scope>,
        #[prost(message, repeated, tag = "2")]
        pub spans: Vec<Span>,
        #[prost(string, tag = "3")]
        pub schema_url: String,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct Scope {
        #[prost(string, tag = "1")]
        pub name: String,
        #[prost(string, tag = "2")]
        pub version: String,
        #[prost(message, repeated, tag = "3")]
        pub attributes: Vec<KeyValue>,
        #[prost(uint32, tag = "4")]
        pub dropped_attributes_count: u32,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct Span {
        #[prost(bytes = "vec", tag = "1")]
        pub trace_id: Vec<u8>,
        #[prost(bytes = "vec", tag = "2")]
        pub span_id: Vec<u8>,
        #[prost(string, tag = "3")]
        pub trace_state: String,
        #[prost(bytes = "vec", tag = "4")]
        pub parent_span_id: Vec<u8>,
        #[prost(string, tag = "5")]
        pub name: String,
        #[prost(int32, tag = "6")]
        pub kind: i32,
        #[prost(fixed64, tag = "7")]
        pub start_time_unix_nano: u64,
        #[prost(fixed64, tag = "8")]
        pub end_time_unix_nano: u64,
        #[prost(message, repeated, tag = "9")]
        pub attributes: Vec<KeyValue>,
        #[prost(uint32, tag = "10")]
        pub dropped_attributes_count: u32,
        #[prost(message, repeated, tag = "11")]
        pub events: Vec<SpanEvent>,
        #[prost(uint32, tag = "12")]
        pub dropped_events_count: u32,
        #[prost(message, repeated, tag = "13")]
        pub links: Vec<Link>,
        #[prost(uint32, tag = "14")]
        pub dropped_links_count: u32,
        #[prost(message, optional, tag = "15")]
        pub status: Option<Status>,
        #[prost(fixed32, tag = "16")]
        pub flags: u32,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct SpanEvent {
        #[prost(fixed64, tag = "1")]
        pub time_unix_nano: u64,
        #[prost(string, tag = "2")]
        pub name: String,
        #[prost(message, repeated, tag = "3")]
        pub attributes: Vec<KeyValue>,
        #[prost(uint32, tag = "4")]
        pub dropped_attributes_count: u32,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct Link {
        #[prost(bytes = "vec", tag = "1")]
        pub trace_id: Vec<u8>,
        #[prost(bytes = "vec", tag = "2")]
        pub span_id: Vec<u8>,
        #[prost(string, tag = "3")]
        pub trace_state: String,
        #[prost(message, repeated, tag = "4")]
        pub attributes: Vec<KeyValue>,
        #[prost(uint32, tag = "5")]
        pub dropped_attributes_count: u32,
        #[prost(fixed32, tag = "6")]
        pub flags: u32,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct Status {
        #[prost(string, tag = "2")]
        pub message: String,
        #[prost(int32, tag = "3")]
        pub code: i32,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct KeyValue {
        #[prost(string, tag = "1")]
        pub key: String,
        #[prost(message, optional, tag = "2")]
        pub value: Option<AnyValue>,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct AnyValue {
        #[prost(oneof = "Value", tags = "1, 2, 3, 4, 5, 6, 7")]
        pub value: Option<Value>,
    }
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Value {
        #[prost(string, tag = "1")]
        Str(String),
        #[prost(bool, tag = "2")]
        Bool(bool),
        #[prost(int64, tag = "3")]
        Int(i64),
        #[prost(double, tag = "4")]
        Double(f64),
        #[prost(message, tag = "5")]
        Array(ArrayValue),
        #[prost(message, tag = "6")]
        KvList(KeyValueList),
        #[prost(bytes = "vec", tag = "7")]
        Bytes(Vec<u8>),
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct ArrayValue {
        #[prost(message, repeated, tag = "1")]
        pub values: Vec<AnyValue>,
    }
    #[derive(Clone, PartialEq, Message)]
    pub struct KeyValueList {
        #[prost(message, repeated, tag = "1")]
        pub values: Vec<KeyValue>,
    }

    pub fn str_kv(key: &str, value: &str) -> KeyValue {
        KeyValue {
            key: key.into(),
            value: Some(AnyValue {
                value: Some(Value::Str(value.into())),
            }),
        }
    }
}

use serde_json::Value as J;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .filter_map(|i| u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok())
        .collect()
}

fn u64_of(v: &J) -> u64 {
    match v {
        J::String(s) => s.parse().unwrap_or(0),
        J::Number(n) => n.as_u64().unwrap_or(0),
        _ => 0,
    }
}

fn u32_of(v: &J) -> u32 {
    u64_of(v) as u32
}

fn enum_of(v: &J, names: &[&str]) -> i32 {
    match v {
        J::Number(n) => n.as_i64().unwrap_or(0) as i32,
        J::String(s) => names.iter().position(|n| n == s).unwrap_or(0) as i32,
        _ => 0,
    }
}

pub(super) fn any_value(v: &J) -> pb::AnyValue {
    use pb::Value as V;
    let value = if let Some(s) = v.get("stringValue").and_then(J::as_str) {
        Some(V::Str(s.into()))
    } else if let Some(b) = v.get("boolValue").and_then(J::as_bool) {
        Some(V::Bool(b))
    } else if let Some(i) = v.get("intValue") {
        Some(V::Int(match i {
            J::String(s) => s.parse().unwrap_or(0),
            J::Number(n) => n.as_i64().unwrap_or(0),
            _ => 0,
        }))
    } else if let Some(d) = v.get("doubleValue") {
        Some(V::Double(match d {
            J::String(s) => s.parse().unwrap_or(0.0),
            J::Number(n) => n.as_f64().unwrap_or(0.0),
            _ => 0.0,
        }))
    } else if let Some(a) = v.get("arrayValue") {
        Some(V::Array(pb::ArrayValue {
            values: a["values"]
                .as_array()
                .map(|l| l.iter().map(any_value).collect())
                .unwrap_or_default(),
        }))
    } else if let Some(k) = v.get("kvlistValue") {
        Some(V::KvList(pb::KeyValueList {
            values: attributes(&k["values"]),
        }))
    } else {
        v.get("bytesValue")
            .and_then(J::as_str)
            .and_then(base64_decode)
            .map(V::Bytes)
    };
    pb::AnyValue { value }
}

pub(super) fn attributes(v: &J) -> Vec<pb::KeyValue> {
    v.as_array()
        .map(|l| {
            l.iter()
                .map(|kv| pb::KeyValue {
                    key: kv["key"].as_str().unwrap_or_default().into(),
                    value: Some(any_value(&kv["value"])),
                })
                .collect()
        })
        .unwrap_or_default()
}

const SPAN_KINDS: &[&str] = &[
    "SPAN_KIND_UNSPECIFIED",
    "SPAN_KIND_INTERNAL",
    "SPAN_KIND_SERVER",
    "SPAN_KIND_CLIENT",
    "SPAN_KIND_PRODUCER",
    "SPAN_KIND_CONSUMER",
];
const STATUS_CODES: &[&str] = &["STATUS_CODE_UNSET", "STATUS_CODE_OK", "STATUS_CODE_ERROR"];

fn span(s: &J) -> pb::Span {
    pb::Span {
        trace_id: hex(s["traceId"].as_str().unwrap_or_default()),
        span_id: hex(s["spanId"].as_str().unwrap_or_default()),
        trace_state: s["traceState"].as_str().unwrap_or_default().into(),
        parent_span_id: hex(s["parentSpanId"].as_str().unwrap_or_default()),
        name: s["name"].as_str().unwrap_or_default().into(),
        kind: enum_of(&s["kind"], SPAN_KINDS),
        start_time_unix_nano: u64_of(&s["startTimeUnixNano"]),
        end_time_unix_nano: u64_of(&s["endTimeUnixNano"]),
        attributes: attributes(&s["attributes"]),
        dropped_attributes_count: u32_of(&s["droppedAttributesCount"]),
        events: s["events"]
            .as_array()
            .map(|l| {
                l.iter()
                    .map(|e| pb::SpanEvent {
                        time_unix_nano: u64_of(&e["timeUnixNano"]),
                        name: e["name"].as_str().unwrap_or_default().into(),
                        attributes: attributes(&e["attributes"]),
                        dropped_attributes_count: u32_of(&e["droppedAttributesCount"]),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        dropped_events_count: u32_of(&s["droppedEventsCount"]),
        links: s["links"]
            .as_array()
            .map(|l| {
                l.iter()
                    .map(|k| pb::Link {
                        trace_id: hex(k["traceId"].as_str().unwrap_or_default()),
                        span_id: hex(k["spanId"].as_str().unwrap_or_default()),
                        trace_state: k["traceState"].as_str().unwrap_or_default().into(),
                        attributes: attributes(&k["attributes"]),
                        dropped_attributes_count: u32_of(&k["droppedAttributesCount"]),
                        flags: u32_of(&k["flags"]),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        dropped_links_count: u32_of(&s["droppedLinksCount"]),
        status: s
            .get("status")
            .filter(|v| v.is_object())
            .map(|st| pb::Status {
                message: st["message"].as_str().unwrap_or_default().into(),
                code: enum_of(&st["code"], STATUS_CODES),
            }),
        flags: u32_of(&s["flags"]),
    }
}

/// Faro's spans with today's resource tags set (the `traces` transform in
/// today's pipeline).
fn traces(v: &J, tags: &[(&str, String)]) -> Option<pb::TracesData> {
    let rs = v["resourceSpans"].as_array()?;
    let resource_spans: Vec<pb::ResourceSpans> = rs
        .iter()
        .map(|r| {
            let mut attrs = attributes(&r["resource"]["attributes"]);
            for (k, val) in tags {
                match attrs.iter_mut().find(|a| a.key == *k) {
                    Some(a) => *a = pb::str_kv(k, val),
                    None => attrs.push(pb::str_kv(k, val)),
                }
            }
            pb::ResourceSpans {
                resource: Some(pb::Resource {
                    attributes: attrs,
                    dropped_attributes_count: u32_of(&r["resource"]["droppedAttributesCount"]),
                }),
                scope_spans: r["scopeSpans"]
                    .as_array()
                    .map(|l| {
                        l.iter()
                            .map(|ss| pb::ScopeSpans {
                                scope: ss.get("scope").filter(|s| s.is_object()).map(|sc| {
                                    pb::Scope {
                                        name: sc["name"].as_str().unwrap_or_default().into(),
                                        version: sc["version"].as_str().unwrap_or_default().into(),
                                        attributes: attributes(&sc["attributes"]),
                                        dropped_attributes_count: u32_of(
                                            &sc["droppedAttributesCount"],
                                        ),
                                    }
                                }),
                                spans: ss["spans"]
                                    .as_array()
                                    .map(|l| l.iter().map(span).collect())
                                    .unwrap_or_default(),
                                schema_url: ss["schemaUrl"].as_str().unwrap_or_default().into(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                schema_url: r["schemaUrl"].as_str().unwrap_or_default().into(),
            }
        })
        .collect();
    (!resource_spans.is_empty()).then_some(pb::TracesData { resource_spans })
}

// --- Server ---

struct Bucket {
    tokens: f64,
    last: Instant,
}

struct Shared {
    cfg: Config,
    bucket: Mutex<Bucket>,
    queue: SyncSender<Payload>,
}

type Body = http_body_util::combinators::BoxBody<Bytes, Infallible>;

/// Go's `http.Error`.
fn error(status: StatusCode, msg: &str, cors: &[(String, String)]) -> Response<Body> {
    let mut b = Response::builder()
        .status(status)
        .header("Content-Type", "text/plain; charset=utf-8")
        .header("X-Content-Type-Options", "nosniff");
    for (k, v) in cors {
        b = b.header(k.as_str(), v.as_str());
    }
    b.body(Full::new(Bytes::from(format!("{msg}\n"))).boxed())
        .expect("valid response")
}

impl Shared {
    fn allow(&self) -> bool {
        let Ok(mut b) = self.bucket.lock() else {
            return true;
        };
        let now = Instant::now();
        b.tokens = (b.tokens + now.duration_since(b.last).as_secs_f64() * self.cfg.rate)
            .min(self.cfg.burst);
        b.last = now;
        if b.tokens >= 1.0 {
            b.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    fn origin_allowed(&self, origin: &str) -> bool {
        self.cfg
            .cors_origins
            .iter()
            .any(|o| o == "*" || o.eq_ignore_ascii_case(origin))
    }
}

const ALLOWED_HEADERS: &[&str] = &[
    "content-type",
    "content-encoding",
    "idempotency-key",
    "traceparent",
    "x-api-key",
    "x-faro-session-id",
    "x-scope-orgid",
    "origin",
];

fn header<'a>(req: &'a Request<Incoming>, name: &str) -> &'a str {
    req.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

async fn handle(shared: Arc<Shared>, req: Request<Incoming>) -> Result<Response<Body>, Infallible> {
    let path = req.uri().path().to_string();
    if path == "/-/ready" {
        return Ok(Response::builder()
            .status(200)
            .body(Full::new(Bytes::from_static(b"ready")).boxed())
            .expect("valid response"));
    }
    if path != "/collect" {
        return Ok(error(StatusCode::NOT_FOUND, "404 page not found", &[]));
    }
    let method = req.method().clone();
    if method != hyper::Method::POST && method != hyper::Method::OPTIONS {
        return Ok(Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .body(Full::new(Bytes::new()).boxed())
            .expect("valid response"));
    }
    let origin = header(&req, "origin").to_string();
    let cors_on = !shared.cfg.cors_origins.is_empty();
    let preflight_method = header(&req, "access-control-request-method").to_string();
    if cors_on && method == hyper::Method::OPTIONS && !preflight_method.is_empty() {
        // rs/cors' preflight: 204 always; the allow headers only when the
        // origin, method and headers are all allowed.
        let mut b = Response::builder().status(StatusCode::NO_CONTENT).header(
            "Vary",
            "Origin, Access-Control-Request-Method, Access-Control-Request-Headers",
        );
        let requested = header(&req, "access-control-request-headers").to_string();
        let headers_ok = requested
            .split(',')
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .all(|h| ALLOWED_HEADERS.contains(&h.as_str()));
        let method_ok = matches!(
            preflight_method.to_ascii_uppercase().as_str(),
            "GET" | "POST" | "HEAD"
        );
        if !origin.is_empty() && shared.origin_allowed(&origin) && method_ok && headers_ok {
            b = b
                .header("Access-Control-Allow-Origin", origin.as_str())
                .header(
                    "Access-Control-Allow-Methods",
                    preflight_method.to_ascii_uppercase(),
                );
            if !requested.is_empty() {
                b = b.header("Access-Control-Allow-Headers", requested.as_str());
            }
        }
        return Ok(b
            .body(Full::new(Bytes::new()).boxed())
            .expect("valid response"));
    }
    let mut cors: Vec<(String, String)> = Vec::new();
    if cors_on {
        cors.push(("Vary".into(), "Origin".into()));
        if !origin.is_empty() && shared.origin_allowed(&origin) && method == hyper::Method::POST {
            cors.push(("Access-Control-Allow-Origin".into(), origin.clone()));
            cors.push(("Access-Control-Expose-Headers".into(), "Retry-After".into()));
        }
    }
    if !shared.allow() {
        return Ok(error(
            StatusCode::TOO_MANY_REQUESTS,
            "Too Many Requests",
            &cors,
        ));
    }
    let gzipped = header(&req, "content-encoding") == "gzip";
    let limit = shared.cfg.max_payload_bytes;
    let raw = match crate::httpd::body(req.into_body(), limit, crate::httpd::BODY).await {
        Ok(raw) => raw,
        Err(StatusCode::REQUEST_TIMEOUT) => {
            return Ok(error(StatusCode::REQUEST_TIMEOUT, "Request Timeout", &cors))
        }
        Err(status) => return Ok(error(status, "Request Entity Too Large", &cors)),
    };
    let body = if gzipped {
        let mut out = Vec::new();
        match flate2::read::GzDecoder::new(&raw[..])
            .take(limit as u64 * 20)
            .read_to_end(&mut out)
        {
            Ok(_) => out,
            Err(_) => {
                return Ok(error(
                    StatusCode::BAD_REQUEST,
                    "failed to decompress gzip body",
                    &cors,
                ))
            }
        }
    } else {
        raw.to_vec()
    };
    let payload: Payload = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(e) => {
            let msg = if body.iter().all(u8::is_ascii_whitespace) {
                "EOF".to_string()
            } else {
                e.to_string()
            };
            return Ok(error(StatusCode::BAD_REQUEST, &msg, &cors));
        }
    };
    // A full queue means the hub is behind: drop rather than grow.
    let _ = shared.queue.try_send(payload);
    let mut b = Response::builder()
        .status(StatusCode::ACCEPTED)
        .header("content-type", "text/plain; charset=utf-8");
    for (k, v) in &cors {
        b = b.header(k.as_str(), v.as_str());
    }
    Ok(b.body(Full::new(Bytes::from_static(b"ok")).boxed())
        .expect("valid response"))
}

async fn serve(listener: tokio::net::TcpListener, shared: Arc<Shared>) {
    let room = Arc::new(tokio::sync::Semaphore::new(crate::httpd::MAX_CONNECTIONS));
    loop {
        let (stream, _, permit) = crate::httpd::accept(&listener, &room).await;
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            let _permit = permit;
            let io = hyper_util::rt::TokioIo::new(stream);
            let svc = hyper::service::service_fn(move |req| handle(Arc::clone(&shared), req));
            let _ = crate::httpd::http1(crate::httpd::IDLE)
                .serve_connection(io, svc)
                .await;
        });
    }
}

/// The identity every line and span carries: cluster, project, env.
#[derive(Clone)]
pub struct Ids {
    pub cluster: String,
    pub project: String,
    pub env: String,
}

/// Starts the listener and the thread that turns payloads into lines and
/// spans and sends them every five seconds (today's batch timeout).
pub fn start(cfg: Config, ids: Ids, logs: Exporter, traces_out: Exporter) -> Result<(), String> {
    let addr = SocketAddr::from(([0, 0, 0, 0], cfg.port));
    let rt = crate::httpd::runtime().map_err(|e| e.to_string())?;
    let listener = rt
        .block_on(tokio::net::TcpListener::bind(addr))
        .map_err(|e| format!("{addr}: {e}"))?;
    let (tx, rx) = sync_channel(1000);
    let shared = Arc::new(Shared {
        bucket: Mutex::new(Bucket {
            tokens: cfg.burst,
            last: Instant::now(),
        }),
        queue: tx,
        cfg: cfg.clone(),
    });
    std::thread::Builder::new()
        .name("rum".into())
        .spawn(move || rt.block_on(serve(listener, shared)))
        .map_err(|e| e.to_string())?;
    std::thread::Builder::new()
        .name("rum-send".into())
        .spawn(move || send_loop(rx, cfg, ids, logs, traces_out))
        .map_err(|e| e.to_string())?;
    crate::log::info("RUM intake listening", &[("addr", &addr.to_string())]);
    Ok(())
}

/// One payload's log batches (one per app) and its spans.
fn convert(
    p: &Payload,
    cfg: &Config,
    ids: &Ids,
    maps: &mut SourceMaps,
    now: u64,
) -> (Vec<LogBatch>, Option<Vec<u8>>) {
    let app = p.meta.app.name.clone();
    let mut resource = vec![];
    if !app.is_empty() {
        resource.push(("service_name", app.clone()));
        resource.push(("service.name", app.clone()));
    }
    resource.extend([
        ("source", "rum".to_string()),
        ("cluster", ids.cluster.clone()),
        ("project", ids.project.clone()),
        ("env", ids.env.clone()),
        ("namespace", cfg.namespace.clone()),
    ]);
    let records: Vec<_> = lines(p, maps)
        .into_iter()
        .enumerate()
        // Lines of one payload one nanosecond apart: Loki keeps only one of
        // two equal lines with the same time.
        .map(|(i, (kind, line))| (vec![("kind", kind)], now + i as u64, line))
        .collect();
    let batches = if records.is_empty() {
        vec![]
    } else {
        vec![LogBatch { resource, records }]
    };
    let tags = [
        ("k8s.cluster.name", ids.cluster.clone()),
        ("artemis.project", ids.project.clone()),
        ("cluster", ids.cluster.clone()),
        ("project", ids.project.clone()),
        ("source", "rum".to_string()),
    ];
    let spans = p
        .traces
        .as_ref()
        .and_then(|t| traces(t, &tags))
        .map(|t| t.encode_to_vec());
    (batches, spans)
}

const MAX_PENDING: usize = 8 << 20;

fn send_loop(
    rx: Receiver<Payload>,
    cfg: Config,
    ids: Ids,
    mut logs: Exporter,
    mut traces_out: Exporter,
) {
    let mut maps = SourceMaps::new(cfg.source_maps, cfg.cors_origins.clone());
    let (mut log_buf, mut span_buf): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    let mut flushed = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(p) => {
                let now = crate::logs::now_ns();
                let (batches, spans) = convert(&p, &cfg, &ids, &mut maps, now);
                for b in &batches {
                    if log_buf.len() < MAX_PENDING {
                        log_buf.extend(encode_log_batch(b, now));
                    }
                }
                if let Some(s) = spans {
                    if span_buf.len() < MAX_PENDING {
                        span_buf.extend(s);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if flushed.elapsed() < Duration::from_secs(5) {
            continue;
        }
        flushed = Instant::now();
        // What does not arrive stays for the next round, up to the bound
        // above; what the hub refuses is dropped.
        crate::export::flush(&mut logs, &mut log_buf, "RUM logs");
        crate::export::flush(&mut traces_out, &mut span_buf, "RUM traces");
    }
}

/// Browser apps sent through the hub's intake (`artemis-sensor mobile`). Each
/// payload arrives with the app its key named and that app's workspace, which
/// win over whatever the page put in `meta`. The user's id, username and
/// email are kept as the page set them, or hashed when the app's owner
/// asked for that (`hash_user_ids`). Source
/// maps are fetched only from the apps' own origins.
/// The name a page sent for itself, kept beside the app its key is for when
/// one key serves several frontends: a label-safe name (lower case, digits,
/// `-`, `_`, `.`, at most 64), or nothing when it is the app's own or unusable.
pub(super) fn component_of(sent: &str, app: &str) -> String {
    let name = sent.trim();
    let ok = !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        });
    if ok && name != app {
        name.to_string()
    } else {
        String::new()
    }
}

/// What the hub's intake hands the RUM sender: a Faro payload, or the lines
/// of one web replay segment, already built.
pub(crate) enum Sent {
    Faro(Box<Payload>),
    Replay(Vec<crate::otlp::LogRecordOut>),
}

pub(crate) fn hub_loop(
    rx: Receiver<(String, Ids, Sent)>,
    namespace: String,
    apps: super::mobile::Apps,
    mut logs: Exporter,
    mut traces_out: Exporter,
) {
    // Source maps are fetched only from the sites apps list, which change
    // when hub-control writes a new app list.
    let (mut seen, origins) = apps
        .read()
        .map(|t| (t.generation(), t.origins()))
        .unwrap_or_default();
    let cfg = Config {
        port: 0,
        cors_origins: origins.clone(),
        namespace,
        max_payload_bytes: default_max_payload(),
        rate: default_rate(),
        burst: default_burst(),
        source_maps: true,
    };
    let mut maps = SourceMaps::new(true, origins);
    let (mut log_buf, mut span_buf): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
    let mut flushed = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok((app, ids, Sent::Replay(records))) => {
                // Under the app's RUM stream, so a session's replay sits with
                // its views and errors and never in the mobile list.
                let resource = vec![
                    ("service_name", app.clone()),
                    ("service.name", app),
                    ("source", "rum".to_string()),
                    ("cluster", ids.cluster.clone()),
                    ("project", ids.project.clone()),
                    ("env", ids.env.clone()),
                    ("namespace", cfg.namespace.clone()),
                ];
                if log_buf.len() < MAX_PENDING {
                    let b = LogBatch { resource, records };
                    log_buf.extend(encode_log_batch(&b, crate::logs::now_ns()));
                }
            }
            Ok((app, ids, Sent::Faro(mut p))) => {
                if let Ok(table) = apps.read() {
                    if table.generation() != seen {
                        seen = table.generation();
                        maps.origins = table.origins();
                    }
                }
                let hash_users = apps
                    .read()
                    .ok()
                    .and_then(|t| t.hash_user_ids(&app))
                    .unwrap_or(false);
                let sent = std::mem::replace(&mut p.meta.app.name, app);
                p.meta.app.component = component_of(&sent, &p.meta.app.name);
                if hash_users {
                    for v in [
                        &mut p.meta.user.id,
                        &mut p.meta.user.email,
                        &mut p.meta.user.username,
                    ] {
                        if !v.is_empty() {
                            *v = super::mobile::hash_user(v);
                        }
                    }
                }
                let now = crate::logs::now_ns();
                let (batches, spans) = convert(&p, &cfg, &ids, &mut maps, now);
                for b in &batches {
                    if log_buf.len() < MAX_PENDING {
                        log_buf.extend(encode_log_batch(b, now));
                    }
                }
                if let Some(s) = spans {
                    if span_buf.len() < MAX_PENDING {
                        span_buf.extend(s);
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if flushed.elapsed() < Duration::from_secs(5) {
            continue;
        }
        flushed = Instant::now();
        crate::export::flush(&mut logs, &mut log_buf, "web RUM logs");
        crate::export::flush(&mut traces_out, &mut span_buf, "web RUM traces");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAYLOAD: &str = r#"{
      "meta": {
        "sdk": {"name": "faro-web", "version": "2.12.1"},
        "app": {"name": "artemis-demo-web", "version": "1.1.0", "environment": "demo"},
        "session": {"id": "4uyXYT4Bs1"},
        "page": {"url": "https://platform.example.com/artemis-demo/"},
        "browser": {"name": "Chrome Headless", "version": "155.0.0.0", "os": "Mac OS 10.15.7",
          "mobile": false,
          "userAgent": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/155.0.0.0 Safari/537.36",
          "language": "en-US", "viewportWidth": "1280", "viewportHeight": "800"}
      },
      "measurements": [{
        "type": "web-vitals", "timestamp": "2026-10-25T18:03:19.711Z",
        "values": {"delta": 360, "element_render_delay": 18, "lcp": 360, "time_to_first_byte": 342},
        "context": {"element": "html>body>main>p.flow", "id": "v6-1792951374880-2792439213916",
          "navigation_entry_id": "KBiwW6jVZw", "navigation_type": "navigate", "rating": "good"}
      }],
      "events": [{
        "name": "faro.tracing.fetch", "domain": "browser", "timestamp": "2026-10-25T18:03:14.901Z",
        "attributes": {"duration_ns": "19709999872", "http.request.method": "POST",
          "http.response.status_code": "0", "server.address": "platform.example.com",
          "server.port": "8446", "session.id": "4uyXYT4Bs1",
          "url.full": "https://platform.example.com:8446/ingest/v1/web/start"},
        "trace": {"trace_id": "d1689bb22175f465f0f631296f95426d", "span_id": "54cdb53fa991cedf"}
      }],
      "traces": {"resourceSpans": [{"resource": {"attributes": [
          {"key": "service.name", "value": {"stringValue": "artemis-demo-web"}}]},
        "scopeSpans": [{"scope": {"name": "@opentelemetry/instrumentation-fetch", "version": "0.57.2"},
          "spans": [{"traceId": "d1689bb22175f465f0f631296f95426d", "spanId": "54cdb53fa991cedf",
            "name": "HTTP POST", "kind": 3, "startTimeUnixNano": "1792951375191000000",
            "endTimeUnixNano": "1792951394901000000",
            "attributes": [{"key": "http.status_code", "value": {"intValue": 0}}],
            "status": {"code": 2}}]}]}]}
    }"#;

    const ENV: &str = r#" sdk_name=faro-web sdk_version=2.12.1 app_name=artemis-demo-web app_version=1.1.0 app_environment=demo session_id=4uyXYT4Bs1 page_url=https://platform.example.com/artemis-demo/ browser_name="Chrome Headless" browser_version=155.0.0.0 browser_os="Mac OS 10.15.7" browser_mobile=false browser_userAgent="Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/155.0.0.0 Safari/537.36" browser_language=en-US browser_viewportWidth=1280 browser_viewportHeight=800"#;

    #[test]
    fn hub_keeps_the_frontend_name_a_shared_key_sends() {
        assert_eq!(
            component_of("demo-shopv2-fe-promo", "demo-shop-web"),
            "demo-shopv2-fe-promo"
        );
        assert_eq!(component_of("demo-shop-web", "demo-shop-web"), "");
        assert_eq!(component_of("", "demo-shop-web"), "");
        assert_eq!(component_of("Bad Name\n", "demo-shop-web"), "");
        assert_eq!(component_of(&"a".repeat(65), "demo-shop-web"), "");
        let mut m = Meta::default();
        m.app.name = "demo-shop-web".into();
        m.app.component = "demo-shopv2-fe-promo".into();
        let line = meta_kv(&m);
        let text = logfmt(&line).unwrap_or_default();
        assert!(
            text.contains("app_name=demo-shop-web")
                && text.contains("app_component=demo-shopv2-fe-promo"),
            "{text}"
        );
        assert!(
            !logfmt(&meta_kv(&Meta::default()))
                .unwrap_or_default()
                .contains("app_component"),
            "absent when not sent"
        );
    }

    #[test]
    fn lines_are_what_alloy_wrote_to_loki() {
        // The two lines are copied from Loki (today's agent, 2026-10-25).
        let p: Payload = serde_json::from_str(PAYLOAD).unwrap();
        let got = lines(&p, &mut SourceMaps::new(false, vec![]));
        let measurement = format!(
            "timestamp=\"2026-10-25 18:03:19.711 +0000 UTC\" kind=measurement type=web-vitals delta=360.000000 element_render_delay=18.000000 lcp=360.000000 time_to_first_byte=342.000000 context_element=html>body>main>p.flow context_id=v6-1792951374880-2792439213916 context_navigation_entry_id=KBiwW6jVZw context_navigation_type=navigate context_rating=good value_delta=360 value_element_render_delay=18 value_lcp=360 value_time_to_first_byte=342{ENV}"
        );
        let event = format!(
            "timestamp=\"2026-10-25 18:03:14.901 +0000 UTC\" kind=event event_name=faro.tracing.fetch event_domain=browser event_data_duration_ns=19709999872 event_data_http.request.method=POST event_data_http.response.status_code=0 event_data_server.address=platform.example.com event_data_server.port=8446 event_data_session.id=4uyXYT4Bs1 event_data_url.full=https://platform.example.com:8446/ingest/v1/web/start traceID=d1689bb22175f465f0f631296f95426d spanID=54cdb53fa991cedf{ENV}"
        );
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], ("measurement".to_string(), measurement));
        assert_eq!(got[1], ("event".to_string(), event));
    }

    #[test]
    fn exceptions_logs_and_values_format_like_go() {
        let p: Payload = serde_json::from_str(
            r#"{"exceptions": [{"type": "TypeError", "value": "x is \"null\"",
                 "stacktrace": {"frames": [{"function": "f", "filename": "https://a/app.js", "lineno": 1, "colno": 20}]},
                 "timestamp": "2026-10-25T18:03:19+07:00"}],
                "logs": [{"message": "null", "level": "info", "timestamp": "2026-10-25T18:03:19.100000000Z",
                  "context": {"a b": "1"}}],
                "measurements": [{"type": "t", "values": {"small": 0.00001, "big": 1e21, "cls": 0.1}}],
                "meta": {"browser": {"mobile": true}}}"#,
        )
        .unwrap();
        let got = lines(&p, &mut SourceMaps::new(false, vec![]));
        // A log whose context key has a space is refused by logfmt, as in Go.
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, "exception");
        assert!(got[0].1.starts_with(
            "timestamp=\"2026-10-25 18:03:19 +0700 +0700\" kind=exception type=TypeError value=\"x is \\\"null\\\"\" stacktrace=\"TypeError: x is \\\"null\\\"\\n  at f (https://a/app.js:1:20)\" hash="
        ));
        assert!(got[0].1.ends_with(" browser_mobile=true"));
        assert_eq!(
            got[1].1,
            "timestamp=\"0001-01-01 00:00:00 +0000 UTC\" kind=measurement type=t big=1000000000000000000000.000000 cls=0.100000 small=0.000010 value_big=1e+21 value_cls=0.1 value_small=1e-05 browser_mobile=true"
        );
    }

    #[test]
    fn hash_is_xxh3_of_the_value() {
        // xxh3 of the empty input, the published test vector.
        assert_eq!(xxhash_rust::xxh3::xxh3_64(b""), 0x2D06800538D394C2);
    }

    #[test]
    fn spans_get_todays_resource_tags() {
        let p: Payload = serde_json::from_str(PAYLOAD).unwrap();
        let cfg: Config = serde_json::from_str(r#"{"namespace": "artemis-demo"}"#).unwrap();
        let ids = Ids {
            cluster: "lab-k3s".into(),
            project: "lab-platform".into(),
            env: "lab".into(),
        };
        let (logs, spans) = convert(&p, &cfg, &ids, &mut SourceMaps::new(false, vec![]), 7);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].records[1].1, 8);
        assert!(logs[0]
            .resource
            .contains(&("namespace", "artemis-demo".into())));
        let t = pb::TracesData::decode(spans.unwrap().as_slice()).unwrap();
        let r = &t.resource_spans[0];
        let keys: Vec<&str> = r
            .resource
            .as_ref()
            .unwrap()
            .attributes
            .iter()
            .map(|a| a.key.as_str())
            .collect();
        assert_eq!(
            keys,
            [
                "service.name",
                "k8s.cluster.name",
                "artemis.project",
                "cluster",
                "project",
                "source"
            ]
        );
        let s = &r.scope_spans[0].spans[0];
        assert_eq!(s.trace_id.len(), 16);
        assert_eq!(s.kind, 3);
        assert_eq!(s.end_time_unix_nano, 1792951394901000000);
        assert_eq!(s.status.as_ref().unwrap().code, 2);
        assert_eq!(
            s.attributes[0].value.as_ref().unwrap().value,
            Some(pb::Value::Int(0))
        );
    }

    #[test]
    fn source_maps_resolve_frames() {
        // A map for one line: generated column 0 → app.ts line 3 column 4,
        // name "boom"; column 10 → line 5 column 0.
        let map =
            r#"{"version":3,"sources":["src/app.ts"],"names":["boom"],"mappings":"AAEIA,UAEJ"}"#;
        let c = Consumer::parse("https://a.example/static/app.js.map", map.as_bytes()).unwrap();
        assert_eq!(
            c.source(1, 5),
            Some((
                "https://a.example/static/src/app.ts".into(),
                "boom".into(),
                3,
                4
            ))
        );
        assert_eq!(c.source(1, 12).map(|s| (s.2, s.3)), Some((5, 0)));
        assert_eq!(
            resolve_url("https://a.example/static/app.js", "app.js.map").as_deref(),
            Some("https://a.example/static/app.js.map")
        );
        assert_eq!(
            resolve_url("https://a.example/static/app.js", "../m/x.map").as_deref(),
            Some("https://a.example/m/x.map")
        );
        let maps = SourceMaps::new(true, vec!["https://a.example".into()]);
        assert!(maps.allowed("https://a.example/static/app.js"));
        assert!(!maps.allowed("https://a.example.evil/app.js"));
        assert!(!maps.allowed("http://10.0.0.1/app.js"));
    }

    #[test]
    fn go_floats() {
        assert_eq!(go_float(360.0), "360");
        assert_eq!(go_float(0.1), "0.1");
        assert_eq!(go_float(1e21), "1e+21");
        assert_eq!(go_float(1e-5), "1e-05");
        assert_eq!(go_float(0.0001), "0.0001");
        assert_eq!(go_float(-2.5e22), "-2.5e+22");
    }
}
