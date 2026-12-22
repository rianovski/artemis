//! Mobile apps' intake: OTLP/HTTP logs from the OpenTelemetry SDKs on iOS and
//! Android (`POST /v1/logs`, protobuf or JSON, optionally gzipped). Each event
//! the guide names becomes one logfmt line under `source="mobile"`, which
//! Artemis Insight' Mobile page reads; anything else in a batch is dropped.
//!
//! This listener faces the internet, so: every request needs an app's key,
//! the key decides which app the data belongs to (whatever `service.name` the
//! body claims), each app has its own rate limit, values are length-limited
//! and a URL never keeps its host or query.

use super::rum::{any_value, attributes, logfmt, pb, KeyVal, Val};
use crate::export::{gzip, Exporter};
use crate::otlp::{encode_log_batch, LogBatch, LogRecordOut};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Request, Response, StatusCode};
use prost::Message;
use serde::Deserialize;
use serde_json::Value as J;
use std::collections::HashMap;
use std::convert::Infallible;
use std::io::Read;
use std::net::SocketAddr;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

#[derive(Debug, Deserialize, Clone)]
pub struct AppKey {
    /// The app's name, its `service_name` on the Mobile page.
    pub name: String,
    /// The environment variable holding its key (apps in the config).
    #[serde(default)]
    pub key_env: String,
    /// SHA-256 (hex) of the keys Artemis Insight made for the app (apps
    /// hub-control lists). The keys themselves never reach the hub.
    #[serde(default)]
    pub key_sha256: Vec<String>,
    /// The workspace the app reports under. Empty takes the agent's own
    /// cluster/project/env (an intake inside a cluster); the hub's intake
    /// serves many apps, so each names its own.
    #[serde(default)]
    pub cluster: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub env: String,
    /// Web pages allowed to send this app's browser RUM (`/v1/rum`), as
    /// `https://host[:port]`. An app without any takes no browser data.
    #[serde(default)]
    pub origins: Vec<String>,
    /// Hash the user's id, name and email on the way in, for an app whose
    /// owner does not allow storing who its users are (an Artemis Insight
    /// project setting). Otherwise they are kept as the app sent them.
    #[serde(default)]
    pub hash_user_ids: bool,
    /// What `GET /v1/config` answers for this app: sampling, privacy, the
    /// captures that run, a kill switch and the intake addresses to use.
    /// Artemis Insight builds it; the intake only serves it.
    #[serde(default)]
    pub config: J,
}

#[derive(Debug, Deserialize, Clone)]
pub struct Config {
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub apps: Vec<AppKey>,
    #[serde(default)]
    pub namespace: String,
    #[serde(default = "default_max_payload")]
    pub max_payload_bytes: usize,
    /// Requests per second, per app.
    #[serde(default = "default_rate")]
    pub rate: f64,
    #[serde(default = "default_burst")]
    pub burst: f64,
}

fn default_port() -> u16 {
    12348
}
fn default_max_payload() -> usize {
    1 << 20
}
fn default_rate() -> f64 {
    20.0
}
fn default_burst() -> f64 {
    100.0
}

const KEY_HEADER: &str = "x-artemis-app-key";
const MAX_VALUE: usize = 1024;
const MAX_STACK: usize = 16 << 10;
const MAX_SESSION: usize = 128;
/// A device's clock or a crash sent days later must not put a line outside
/// what Loki accepts: anything older or in the future is stamped on arrival.
const MAX_AGE_NS: u64 = 24 * 3600 * 1_000_000_000;
const MAX_AHEAD_NS: u64 = 5 * 60 * 1_000_000_000;

// --- What is read of an OTLP request ---

#[derive(Clone, PartialEq, Message)]
struct Request_ {
    #[prost(message, repeated, tag = "1")]
    resource_logs: Vec<ResourceLogs>,
}
#[derive(Clone, PartialEq, Message)]
struct ResourceLogs {
    #[prost(message, optional, tag = "1")]
    resource: Option<Resource>,
    #[prost(message, repeated, tag = "2")]
    scope_logs: Vec<ScopeLogs>,
}
#[derive(Clone, PartialEq, Message)]
struct Resource {
    #[prost(message, repeated, tag = "1")]
    attributes: Vec<pb::KeyValue>,
}
#[derive(Clone, PartialEq, Message)]
struct ScopeLogs {
    #[prost(message, repeated, tag = "2")]
    log_records: Vec<Record>,
}
#[derive(Clone, PartialEq, Message)]
struct Record {
    #[prost(fixed64, tag = "1")]
    time_unix_nano: u64,
    #[prost(message, optional, tag = "5")]
    body: Option<pb::AnyValue>,
    #[prost(message, repeated, tag = "6")]
    attributes: Vec<pb::KeyValue>,
    #[prost(bytes = "vec", tag = "9")]
    trace_id: Vec<u8>,
    #[prost(fixed64, tag = "11")]
    observed_time_unix_nano: u64,
    #[prost(string, tag = "12")]
    event_name: String,
}

fn hex_decode(s: &str) -> Vec<u8> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return vec![];
    }
    (0..s.len() / 2)
        .map_while(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok())
        .collect()
}

fn u64_of(v: &J) -> u64 {
    match v {
        J::String(s) => s.parse().unwrap_or(0),
        J::Number(n) => n.as_u64().unwrap_or(0),
        _ => 0,
    }
}

/// OTLP/JSON into the same messages protobuf decodes to.
fn from_json(body: &[u8]) -> Result<Request_, String> {
    let v: J = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let list = |v: &J| v.as_array().cloned().unwrap_or_default();
    Ok(Request_ {
        resource_logs: list(&v["resourceLogs"])
            .iter()
            .map(|r| ResourceLogs {
                resource: Some(Resource {
                    attributes: attributes(&r["resource"]["attributes"]),
                }),
                scope_logs: list(&r["scopeLogs"])
                    .iter()
                    .map(|s| ScopeLogs {
                        log_records: list(&s["logRecords"])
                            .iter()
                            .map(|l| Record {
                                time_unix_nano: u64_of(&l["timeUnixNano"]),
                                observed_time_unix_nano: u64_of(&l["observedTimeUnixNano"]),
                                body: l.get("body").map(any_value),
                                attributes: attributes(&l["attributes"]),
                                trace_id: hex_decode(l["traceId"].as_str().unwrap_or_default()),
                                event_name: l["eventName"].as_str().unwrap_or_default().into(),
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect(),
    })
}

// --- Records into lines ---

fn text(attrs: &[pb::KeyValue], key: &str) -> Option<String> {
    let value = attrs.iter().find(|a| a.key == key)?.value.as_ref()?;
    any_text(value)
}

fn any_text(value: &pb::AnyValue) -> Option<String> {
    match value.value.as_ref()? {
        pb::Value::Str(s) => Some(s.clone()),
        pb::Value::Int(i) => Some(i.to_string()),
        pb::Value::Double(d) => Some(d.to_string()),
        pb::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn cut(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

/// A route, never a URL: host, query and fragment go, as they may name people.
fn route_of(raw: &str) -> String {
    let rest = raw
        .split_once("://")
        .map_or(raw, |(_, r)| match r.find('/') {
            Some(i) => &r[i..],
            None => "/",
        });
    rest.split(['?', '#']).next().unwrap_or("").to_string()
}

fn valid_session(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_SESSION
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b':' | b'-'))
}

fn kind_of(event: &str) -> Option<&'static str> {
    Some(match event {
        "app.start" => "app_start",
        "screen.view" => "screen",
        "app.crash" => "crash",
        "app.error" => "error",
        "app.anr" => "anr",
        "app.freeze" => "freeze",
        "app.exit" => "exit",
        "app.memory_warning" => "memory_warning",
        "http.request" => "request",
        "session.start" => "session",
        "action" => "action",
        "network.change" => "network",
        "device.vitals" => "vitals",
        // Events a pilot app sent before custom events had a name space:
        // they are that app's own, kept as custom events.
        "printer.job" | "camera.error" => "custom",
        "journey.step" => "journey",
        e if e.starts_with("custom.") && e.len() <= 64 => "custom",
        _ => return None,
    })
}

/// Attributes kept on a line besides the fixed ones, as (OTLP key, line key).
/// Anything else a device sends is dropped: the list is the contract.
const KEPT: &[(&str, &str)] = &[
    ("user.id", "user_id"),
    ("user.name", "user_name"),
    ("user.email", "user_email"),
    ("user.role", "user_role"),
    ("device.locale", "locale"),
    ("device.timezone", "timezone"),
    ("device.timezone_offset_min", "tz_offset_min"),
    ("screen.orientation", "orientation"),
    ("geo.country.iso_code", "geo_country"),
    ("geo.country.source", "geo_country_source"),
    ("geo.region.name", "geo_region"),
    ("geo.locality.name", "geo_city"),
    ("network.type", "network_type"),
    ("network.carrier", "network_carrier"),
    ("network.previous", "network_previous"),
    ("network.online", "network_online"),
    ("offline_ms", "offline_ms"),
    ("view.id", "view_id"),
    ("screen.kind", "screen_kind"),
    ("ttid_ms", "ttid_ms"),
    ("ttfd_ms", "ttfd_ms"),
    ("ttfd.source", "ttfd_source"),
    ("time_spent_ms", "time_spent_ms"),
    ("frames.total", "frames_total"),
    ("frames.slow", "frames_slow"),
    ("frames.frozen", "frames_frozen"),
    ("refresh_rate", "refresh_rate"),
    ("cpu_ms", "cpu_ms"),
    ("cpu.ticks_per_s", "cpu_ticks_per_s"),
    ("memory_mb", "memory_mb"),
    ("requests", "requests"),
    ("errors", "errors"),
    ("actions", "actions"),
    ("action.type", "action_type"),
    ("action.target", "action_target"),
    ("action.target_type", "action_target_type"),
    ("action.frustration", "frustration"),
    ("action.requests", "action_requests"),
    ("action.errors", "action_errors"),
    ("start.type", "start_type"),
    ("start.restored", "start_restored"),
    ("phase.process_ms", "phase_process_ms"),
    ("phase.application_ms", "phase_application_ms"),
    ("phase.first_frame_ms", "phase_first_frame_ms"),
    ("graphql.operation", "graphql_operation"),
    ("graphql.type", "graphql_type"),
    ("graphql.outcome", "graphql_outcome"),
    ("graphql.error_code", "graphql_error_code"),
    ("graphql.error_count", "graphql_error_count"),
    ("graphql.partial", "graphql_partial"),
    ("http.first_party", "first_party"),
    ("http.response.size", "response_size"),
    ("error.type", "error_type"),
    ("crash.kind", "crash_kind"),
    ("thread.name", "thread"),
    ("anr.source", "anr_source"),
    ("exit.reason", "exit_reason"),
    ("exit.description", "exit_description"),
    ("exit.importance", "exit_importance"),
    ("memory.pss_mb", "memory_pss_mb"),
    ("memory.trim_level", "memory_trim_level"),
    ("memory.available_mb", "memory_available_mb"),
    ("memory.total_mb", "memory_total_mb"),
    ("memory.low", "memory_low"),
    ("memory.app_mb", "memory_app_mb"),
    ("memory.app_max_mb", "memory_app_max_mb"),
    ("battery.level", "battery_level"),
    ("battery.charging", "battery_charging"),
    ("thermal.status", "thermal"),
    ("power.save", "power_save"),
    ("storage.free_mb", "storage_free_mb"),
    ("storage.total_mb", "storage_total_mb"),
    ("session.replay", "replay"),
    ("outcome", "outcome"),
    ("journey.name", "journey"),
    ("journey.step", "journey_step"),
];
const RESOURCE_KEPT: &[(&str, &str)] = &[
    ("device.manufacturer", "device_manufacturer"),
    ("os.api_level", "os_api_level"),
    ("app.build", "app_build"),
    ("deployment.environment.name", "app_env"),
    ("telemetry.sdk.name", "sdk"),
    ("telemetry.sdk.version", "sdk_version"),
    ("screen.resolution", "screen_resolution"),
    ("screen.density_dpi", "screen_dpi"),
    ("screen.density_bucket", "screen_density"),
    ("device.type", "device_type"),
    ("device.cpu_abi", "cpu_abi"),
    ("app.install_source", "install_source"),
];
/// An app's own attributes (`custom.<name>`, from the SDK's `setAttribute`)
/// and events (`custom.<name>`) are the only business fields the intake
/// keeps; it names no app's business itself.
const MAX_CUSTOM: usize = 20;
/// Feature flags and experiments a run is under (`flag.<name>`, from the
/// SDK's `setFeatureFlag`, 0.3.0), kept as `flag_<name>` under their own cap.
const MAX_FLAGS: usize = 20;

/// A name an app chose for an attribute or flag: letters, digits and `_`,
/// at most 48, so it is a safe logfmt key and LogQL label.
fn own_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 48
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// Business fields the first pilot app sent under bare names before the
/// SDK prefixed them, read as that app's custom attributes so builds
/// already installed keep working.
const LEGACY_CUSTOM: &[(&str, &str)] = &[
    ("dealer.code", "dealer_code"),
    ("dealer.name", "dealer_name"),
    ("printer.brand", "printer_brand"),
    ("printer.language", "printer_language"),
    ("printer.transport", "printer_transport"),
    ("printer.document", "printer_document"),
    ("printer.copies", "printer_copies"),
    ("camera.feature", "camera_feature"),
];

/// Per-request choices the line depends on.
#[derive(Default)]
pub(crate) struct LineOpts<'a> {
    /// Hash `user_id`, `user_name` and `user_email` (the app's setting).
    pub hash_users: bool,
    /// The intake address the data came through (its Host), so moving
    /// apps to a new address can be followed.
    pub via: &'a str,
}

/// The first 16 hex of SHA-256 of the trimmed, lower-cased value: the same
/// as the SDKs' own hashing, so an id hashed on the device is left alone.
pub(crate) fn hash_user(value: &str) -> String {
    let v = value.trim();
    if v.len() == 16 && v.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
        return v.to_string();
    }
    let digest = ring::digest::digest(&ring::digest::SHA256, v.to_lowercase().as_bytes());
    digest.as_ref()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A Host header as the line keeps it: lower case, name characters only.
pub(crate) fn via_of(host: &str) -> String {
    let h = host.trim().to_ascii_lowercase();
    if h.is_empty()
        || h.len() > 100
        || !h
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b':'))
    {
        return String::new();
    }
    h
}

/// A value as the line keeps it: numbers stay numbers, the rest is text.
fn val_of(attrs: &[pb::KeyValue], key: &str) -> Option<Val> {
    let value = attrs.iter().find(|a| a.key == key)?.value.as_ref()?;
    match value.value.as_ref()? {
        pb::Value::Int(i) => Some(Val::Float(*i as f64)),
        pb::Value::Double(d) if d.is_finite() => Some(Val::Float(*d)),
        pb::Value::Bool(b) => Some(Val::Str(b.to_string())),
        pb::Value::Str(s) if !s.is_empty() => Some(Val::Str(cut(s.clone(), MAX_VALUE))),
        _ => None,
    }
}

fn line_of(
    resource: &[pb::KeyValue],
    r: &Record,
    opts: &LineOpts,
) -> Option<(&'static str, String)> {
    let event = if r.event_name.is_empty() {
        text(&r.attributes, "event.name")?
    } else {
        r.event_name.clone()
    };
    let kind = kind_of(&event)?;
    let mut kv = KeyVal::default();
    kv.add("kind", kind);
    if kind == "custom" {
        kv.add("event", &event);
    }
    let short =
        |attrs: &[pb::KeyValue], key: &str| cut(text(attrs, key).unwrap_or_default(), MAX_VALUE);
    if let Some(session) = text(&r.attributes, "session.id").filter(|s| valid_session(s)) {
        kv.add("session_id", &session);
    }
    kv.add("app_version", &short(resource, "service.version"));
    kv.add("os_name", &short(resource, "os.name"));
    kv.add("os_version", &short(resource, "os.version"));
    kv.add("device_model", &short(resource, "device.model.identifier"));
    kv.add("screen", &short(&r.attributes, "screen.name"));
    if let Some(ms) = text(&r.attributes, "duration_ms")
        .and_then(|d| d.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d >= 0.0)
    {
        kv.set("duration_ms".into(), Val::Float(ms));
    }
    kv.add("status", &short(&r.attributes, "http.response.status_code"));
    kv.add("http_method", &short(&r.attributes, "http.request.method"));
    let route = text(&r.attributes, "http.route").unwrap_or_default();
    kv.add("http_route", &cut(route_of(&route), MAX_VALUE));
    for (from, to) in KEPT {
        if let Some(v) = val_of(&r.attributes, from) {
            let v = match v {
                Val::Str(text)
                    if opts.hash_users && matches!(*to, "user_id" | "user_name" | "user_email") =>
                {
                    Val::Str(hash_user(&text))
                }
                other => other,
            };
            kv.set(to.to_string(), v);
        }
    }
    if !opts.via.is_empty() {
        kv.add("via", opts.via);
    }
    for (from, to) in RESOURCE_KEPT {
        if let Some(v) = val_of(resource, from) {
            kv.set(to.to_string(), v);
        }
    }
    let mut custom = 0;
    for (from, to) in LEGACY_CUSTOM {
        if let Some(v) = val_of(&r.attributes, from) {
            kv.set(format!("custom_{to}"), v);
            custom += 1;
        }
    }
    for a in &r.attributes {
        if custom >= MAX_CUSTOM {
            break;
        }
        if let Some(name) = a.key.strip_prefix("custom.") {
            if let (true, Some(v)) = (own_name(name), val_of(&r.attributes, &a.key)) {
                kv.set(format!("custom_{name}"), v);
                custom += 1;
            }
        }
    }
    let mut flags = 0;
    for a in &r.attributes {
        if flags >= MAX_FLAGS {
            break;
        }
        if let Some(name) = a.key.strip_prefix("flag.") {
            if let (true, Some(v)) = (own_name(name), val_of(&r.attributes, &a.key)) {
                kv.set(format!("flag_{name}"), v);
                flags += 1;
            }
        }
    }
    let message = text(&r.attributes, "exception.message")
        .or_else(|| r.body.as_ref().and_then(any_text))
        .unwrap_or_default();
    kv.add("message", &cut(message, MAX_VALUE));
    kv.add("exception_type", &short(&r.attributes, "exception.type"));
    let stack = text(&r.attributes, "exception.stacktrace").unwrap_or_default();
    kv.add("stack", &cut(stack, MAX_STACK));
    let trace = if r.trace_id.len() == 16 && r.trace_id.iter().any(|b| *b != 0) {
        r.trace_id.iter().map(|b| format!("{b:02x}")).collect()
    } else {
        text(&r.attributes, "trace_id").unwrap_or_default()
    };
    if trace.len() == 32 && trace.bytes().all(|c| c.is_ascii_hexdigit()) {
        kv.add("trace_id", &trace);
    }
    Some((kind, logfmt(&kv)?))
}

fn stamp(r: &Record, now: u64) -> u64 {
    let t = if r.time_unix_nano != 0 {
        r.time_unix_nano
    } else {
        r.observed_time_unix_nano
    };
    if t == 0 || t > now + MAX_AHEAD_NS || t + MAX_AGE_NS < now {
        now
    } else {
        t
    }
}

fn records_of(req: &Request_, now: u64, opts: &LineOpts) -> Vec<LogRecordOut> {
    let mut out: Vec<LogRecordOut> = Vec::new();
    for resource_logs in &req.resource_logs {
        let resource = resource_logs
            .resource
            .as_ref()
            .map_or(&[][..], |r| &r.attributes);
        for scope in &resource_logs.scope_logs {
            for record in &scope.log_records {
                if let Some((kind, line)) = line_of(resource, record, opts) {
                    // One nanosecond apart: Loki keeps one of two equal lines
                    // with the same time.
                    let t = stamp(record, now) + out.len() as u64;
                    out.push((vec![("kind", kind.to_string())], t, line));
                }
            }
        }
    }
    out
}

// --- Replay ---

/// A replay segment's encoded data may be at most this long, so the line
/// stays under Loki's 256 KiB line limit with its other fields.
const MAX_REPLAY_DATA: usize = 240 << 10;
const MAX_REPLAY_RECORDS: usize = 20_000;
const MAX_SEGMENT_MS: u64 = 10 * 60 * 1000;
const RECORD_KINDS: &[&str] = &["viewport", "full", "inc", "touch"];

/// One wireframe replay segment (JSON, as the SDK sends it) as the line the
/// player reads: the fields to find it by, and the segment itself as base64
/// of gzip under `data`. Anything that is not a well-formed segment is refused.
fn replay_line(body: &[u8], now: u64) -> Result<LogRecordOut, &'static str> {
    let seg: J = serde_json::from_slice(body).map_err(|_| "invalid JSON")?;
    let str_of = |k: &str| seg.get(k).and_then(J::as_str).unwrap_or("");
    let session = str_of("session_id");
    if !valid_session(session) {
        return Err("invalid session_id");
    }
    let num = |k: &str| seg.get(k).and_then(J::as_u64);
    let (Some(seq), Some(start), Some(end)) = (num("seq"), num("start"), num("end")) else {
        return Err("seq, start and end are required");
    };
    if end < start || end - start > MAX_SEGMENT_MS {
        return Err("invalid segment time");
    }
    let Some(records) = seg.get("records").and_then(J::as_array) else {
        return Err("records are required");
    };
    if records.is_empty() || records.len() > MAX_REPLAY_RECORDS {
        return Err("invalid records");
    }
    let mut touches = 0u64;
    let mut full = false;
    for r in records {
        let kind = r.get("k").and_then(J::as_str).unwrap_or("");
        if !RECORD_KINDS.contains(&kind) || r.get("t").and_then(J::as_u64).is_none() {
            return Err("invalid record");
        }
        touches += u64::from(kind == "touch");
        full |= kind == "full";
    }
    let resources = match seg.get("resources") {
        None => serde_json::Map::new(),
        Some(J::Object(m)) => {
            for (k, v) in m {
                if k.len() != 32 || !k.bytes().all(|c| c.is_ascii_hexdigit()) || !v.is_string() {
                    return Err("invalid resources");
                }
            }
            m.clone()
        }
        Some(_) => return Err("invalid resources"),
    };
    // Only the fields the player reads are kept.
    let kept = serde_json::json!({
        "session_id": session, "seq": seq, "start": start, "end": end,
        "records": records, "resources": resources,
    });
    let data = crate::enroll::base64(&gzip(kept.to_string().as_bytes()));
    if data.len() > MAX_REPLAY_DATA {
        return Err("segment too large");
    }
    let mut kv = KeyVal::default();
    kv.add("kind", "replay");
    kv.add("session_id", session);
    kv.add("view_id", &cut(str_of("view_id").to_string(), 64));
    kv.add("screen", &cut(str_of("screen").to_string(), MAX_VALUE));
    kv.set("seq".into(), Val::Float(seq as f64));
    kv.set("start".into(), Val::Float(start as f64));
    kv.set("end".into(), Val::Float(end as f64));
    kv.set("records".into(), Val::Float(records.len() as f64));
    kv.set("touches".into(), Val::Float(touches as f64));
    kv.add("full", if full { "true" } else { "false" });
    kv.set("resources".into(), Val::Float(resources.len() as f64));
    kv.set("bytes".into(), Val::Float(body.len() as f64));
    kv.add("data", &data);
    let line = logfmt(&kv).ok_or("invalid segment")?;
    let t = start.saturating_mul(1_000_000);
    let t = if t > now + MAX_AHEAD_NS || t + MAX_AGE_NS < now {
        now
    } else {
        t + seq % 1000
    };
    Ok((vec![("kind", "replay".to_string())], t, line))
}

// --- Web replay ---

/// rrweb event types: 0 DomContentLoaded … 6 Plugin.
const WEB_EVENT_TYPES: std::ops::RangeInclusive<u64> = 0..=6;
const MAX_WEB_EVENTS: usize = 50_000;
/// A segment's gzip, as base64, is split into lines of at most this many
/// characters (Loki refuses a line over 256 KiB), and at most so many lines.
const WEB_PART: usize = 200 << 10;
const MAX_WEB_PARTS: usize = 24;

/// One segment from the web recorder (rrweb events, as the chart's script
/// sends them to `/v1/rum?replay=1`) as the lines the player reads. A full
/// snapshot of a large page is bigger than a Loki line, so the gzip of the
/// kept segment goes as base64 in `parts` lines, `part` 0.. in order; every
/// line also carries what the session list needs. Anything that is not a
/// well-formed segment is refused.
fn web_replay_lines(body: &[u8], app: &str, now: u64) -> Result<Vec<LogRecordOut>, &'static str> {
    let seg: J = serde_json::from_slice(body).map_err(|_| "invalid JSON")?;
    let str_of = |k: &str| seg.get(k).and_then(J::as_str).unwrap_or("");
    let session = str_of("session_id");
    if !valid_session(session) {
        return Err("invalid session_id");
    }
    let num = |k: &str| seg.get(k).and_then(J::as_u64);
    let (Some(seq), Some(start), Some(end)) = (num("seq"), num("start"), num("end")) else {
        return Err("seq, start and end are required");
    };
    if end < start || end - start > MAX_SEGMENT_MS {
        return Err("invalid segment time");
    }
    let Some(events) = seg.get("events").and_then(J::as_array) else {
        return Err("events are required");
    };
    if events.is_empty() || events.len() > MAX_WEB_EVENTS {
        return Err("invalid events");
    }
    let (mut full, mut clicks) = (false, 0u64);
    for e in events {
        let kind = e.get("type").and_then(J::as_u64);
        if !kind.is_some_and(|k| WEB_EVENT_TYPES.contains(&k))
            || e.get("timestamp").and_then(J::as_f64).is_none()
        {
            return Err("invalid event");
        }
        full |= kind == Some(2);
        // IncrementalSnapshot (3) of MouseInteraction (2) of type Click (2).
        let data = e.get("data");
        let at = |k: &str| data.and_then(|d| d.get(k)).and_then(J::as_u64);
        clicks += u64::from(kind == Some(3) && at("source") == Some(2) && at("type") == Some(2));
    }
    // Only the fields the player reads are kept.
    let kept = serde_json::json!({
        "session_id": session, "seq": seq, "start": start, "end": end, "events": events,
    });
    let data = crate::enroll::base64(&gzip(kept.to_string().as_bytes()));
    let parts = data.len().div_ceil(WEB_PART);
    if parts > MAX_WEB_PARTS {
        return Err("segment too large");
    }
    let component = super::rum::component_of(str_of("app"), app);
    let t = start.saturating_mul(1_000_000);
    let t = if t > now + MAX_AHEAD_NS || t + MAX_AGE_NS < now {
        now
    } else {
        t + (seq % 1000) * 100
    };
    let mut out = Vec::with_capacity(parts);
    for (i, chunk) in data.as_bytes().chunks(WEB_PART).enumerate() {
        let mut kv = KeyVal::default();
        kv.add("kind", "replay");
        kv.add("platform", "web");
        kv.add("session_id", session);
        kv.add("app_component", &component);
        kv.add("view_id", &cut(str_of("view_id").to_string(), 64));
        kv.add("page", &cut(route_of(str_of("url")), MAX_VALUE));
        kv.set("seq".into(), Val::Float(seq as f64));
        kv.set("part".into(), Val::Float(i as f64));
        kv.set("parts".into(), Val::Float(parts as f64));
        kv.set("start".into(), Val::Float(start as f64));
        kv.set("end".into(), Val::Float(end as f64));
        kv.set("records".into(), Val::Float(events.len() as f64));
        kv.set("touches".into(), Val::Float(clicks as f64));
        kv.add("full", if full { "true" } else { "false" });
        kv.set("bytes".into(), Val::Float(body.len() as f64));
        // base64 is ASCII, so any byte boundary is a character boundary.
        kv.add("data", std::str::from_utf8(chunk).unwrap_or_default());
        let line = logfmt(&kv).ok_or("invalid segment")?;
        out.push((vec![("kind", "replay".to_string())], t + i as u64, line));
    }
    Ok(out)
}

// --- HTTP ---

struct Bucket {
    tokens: f64,
    last: Instant,
}

/// A key an app is known by: from the environment (apps in the config), or
/// the SHA-256 Artemis Insight keeps of a key it made (apps hub-control lists).
enum Secret {
    Plain(Vec<u8>),
    Sha256([u8; 32]),
}

/// The apps the intake takes now: the config's own plus the list hub-control
/// writes from Artemis Insight (`ARTEMIS_MOBILE_APPS_FILE`), re-read while
/// running so a new key or site needs no restart.
pub struct Table {
    generation: u64,
    apps: Vec<AppKey>,
    keys: Vec<(Secret, String)>,
}

pub type Apps = Arc<RwLock<Table>>;

fn sha256_of(hex: &str) -> Option<[u8; 32]> {
    let raw = hex_decode(hex);
    (hex.len() == 64 && raw.len() == 32).then(|| {
        let mut out = [0u8; 32];
        out.copy_from_slice(&raw);
        out
    })
}

impl Table {
    /// Whether the app's user fields are hashed on the way in.
    pub(crate) fn hash_user_ids(&self, app: &str) -> Option<bool> {
        self.apps
            .iter()
            .find(|a| a.name == app)
            .map(|a| a.hash_user_ids)
    }

    /// The config's apps with their environment keys, then each listed app
    /// with a workspace and at least one hash. A listed app named like one in
    /// the config (an app moving onto Artemis Insight keys) adds its keys and
    /// sites to it and keeps the config's workspace.
    fn build(fixed: &[AppKey], listed: &[AppKey], generation: u64) -> Table {
        let mut apps = fixed.to_vec();
        let mut keys: Vec<(Secret, String)> = keys_of(fixed)
            .into_iter()
            .map(|(key, app)| (Secret::Plain(key), app))
            .collect();
        for app in listed {
            let hashes: Vec<[u8; 32]> =
                app.key_sha256.iter().filter_map(|h| sha256_of(h)).collect();
            if app.name.is_empty()
                || app.cluster.is_empty()
                || app.project.is_empty()
                || hashes.is_empty()
            {
                crate::log::warn("listed mobile app left out", &[("app", &app.name)]);
                continue;
            }
            keys.extend(
                hashes
                    .into_iter()
                    .map(|h| (Secret::Sha256(h), app.name.clone())),
            );
            match apps.iter_mut().find(|a| a.name == app.name) {
                Some(own) => {
                    for o in &app.origins {
                        if !own.origins.iter().any(|x| x.eq_ignore_ascii_case(o)) {
                            own.origins.push(o.clone());
                        }
                    }
                    own.hash_user_ids |= app.hash_user_ids;
                    if !app.config.is_null() {
                        own.config = app.config.clone();
                    }
                }
                None => apps.push(AppKey {
                    key_env: String::new(),
                    key_sha256: Vec::new(),
                    ..app.clone()
                }),
            }
        }
        Table {
            generation,
            apps,
            keys,
        }
    }

    fn app_of(&self, key: &[u8]) -> Option<String> {
        let digest = ring::digest::digest(&ring::digest::SHA256, key);
        let mut found = None;
        // Every key is compared, so timing does not say which one was close.
        for (secret, app) in &self.keys {
            let hit = match secret {
                Secret::Plain(plain) => same(plain, key),
                Secret::Sha256(hash) => same(hash, digest.as_ref()),
            };
            if hit {
                found = Some(app.clone());
            }
        }
        found
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Every site any app takes browser RUM from.
    pub(crate) fn origins(&self) -> Vec<String> {
        self.apps.iter().flat_map(|a| a.origins.clone()).collect()
    }
}

#[derive(Deserialize, Default)]
struct Listed {
    #[serde(default)]
    revision: String,
    #[serde(default)]
    apps: Vec<AppKey>,
}

/// Reads the listed apps once. A missing file is an empty list (the
/// ConfigMap is optional); one that cannot be read or parsed keeps what runs.
/// `last` is the content applied last, so an unchanged file does nothing.
fn reload(apps: &Apps, fixed: &[AppKey], path: &str, last: &mut Option<Vec<u8>>) -> bool {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            crate::log::warn(
                "reading the mobile app list failed",
                &[("err", &e.to_string())],
            );
            return false;
        }
    };
    if last.as_deref() == Some(&bytes[..]) {
        return false;
    }
    let listed: Listed = if bytes.is_empty() {
        Listed::default()
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(listed) => listed,
            Err(e) => {
                crate::log::warn(
                    "the mobile app list is not valid",
                    &[("err", &e.to_string())],
                );
                *last = Some(bytes);
                return false;
            }
        }
    };
    let Ok(mut table) = apps.write() else {
        return false;
    };
    *table = Table::build(fixed, &listed.apps, table.generation + 1);
    crate::log::info(
        "mobile app list loaded",
        &[
            ("apps", &table.apps.len().to_string()),
            ("revision", &listed.revision),
        ],
    );
    *last = Some(bytes);
    true
}

struct Shared {
    apps: Apps,
    buckets: Mutex<HashMap<String, Bucket>>,
    queue: SyncSender<(String, Vec<LogRecordOut>)>,
    /// Spans, already labelled with the app's workspace; `None` where this
    /// intake has nowhere to send them.
    traces: Option<crate::intake::Batches>,
    ids: Ids,
    cfg: Config,
    /// Browser RUM (Faro payloads), with the app and its workspace.
    rum: Option<SyncSender<(String, Ids, super::rum::Sent)>>,
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl Shared {
    fn app_of(&self, key: &[u8]) -> Option<String> {
        self.apps.read().ok()?.app_of(key)
    }

    /// The app's user hashing setting and the config it is served.
    fn settings(&self, app: &str) -> (bool, J) {
        self.apps
            .read()
            .ok()
            .and_then(|t| {
                t.apps
                    .iter()
                    .find(|a| a.name == app)
                    .map(|a| (a.hash_user_ids, a.config.clone()))
            })
            .unwrap_or((false, J::Null))
    }

    fn workspace(&self, app: &str) -> (String, String, String) {
        match self.apps.read() {
            Ok(table) => workspace_of(&table.apps, &self.ids, app),
            Err(_) => workspace_of(&[], &self.ids, app),
        }
    }

    fn allow(&self, app: &str) -> bool {
        let Ok(mut buckets) = self.buckets.lock() else {
            return true;
        };
        let now = Instant::now();
        let b = buckets.entry(app.to_string()).or_insert(Bucket {
            tokens: self.cfg.burst,
            last: now,
        });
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
}

type Body = http_body_util::combinators::BoxBody<Bytes, Infallible>;

fn reply(status: StatusCode, content_type: &str, body: &'static [u8]) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("Content-Type", content_type)
        .body(Full::new(Bytes::from_static(body)).boxed())
        .expect("valid response")
}

fn refuse(status: StatusCode, msg: &'static str) -> Response<Body> {
    reply(status, "text/plain; charset=utf-8", msg.as_bytes())
}

/// Headers a browser may send to `/v1/rum` (Faro's, and this intake's key).
const RUM_HEADERS: &[&str] = &[
    "content-type",
    "content-encoding",
    // Faro 2.x sends one per batch, so a retried batch is not counted twice.
    "idempotency-key",
    "traceparent",
    "x-api-key",
    KEY_HEADER,
    "x-faro-session-id",
];

impl Shared {
    fn origin_of(&self, app: Option<&str>, origin: &str) -> bool {
        let Ok(table) = self.apps.read() else {
            return false;
        };
        !origin.is_empty()
            && table.apps.iter().any(|a| {
                app.is_none_or(|name| a.name == name)
                    && a.origins.iter().any(|o| o.eq_ignore_ascii_case(origin))
            })
    }
}

fn with_cors(mut r: Response<Body>, origin: &str) -> Response<Body> {
    let h = r.headers_mut();
    h.insert("Vary", hyper::header::HeaderValue::from_static("Origin"));
    if let Ok(v) = hyper::header::HeaderValue::from_str(origin) {
        h.insert("Access-Control-Allow-Origin", v);
    }
    r
}

/// Browser RUM from the Grafana Faro Web SDK: the page sends its app key as
/// `x-api-key` (Faro's `apiKey`) from an origin that app lists. The preflight
/// answers for any listed origin, since it carries no key.
async fn handle_rum(shared: Arc<Shared>, req: Request<Incoming>) -> Response<Body> {
    let origin = req
        .headers()
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if req.method() == hyper::Method::OPTIONS {
        let requested = req
            .headers()
            .get("access-control-request-headers")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let headers_ok = requested
            .split(',')
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .all(|h| RUM_HEADERS.contains(&h.as_str()));
        let mut r = reply(StatusCode::NO_CONTENT, "text/plain; charset=utf-8", b"");
        if shared.origin_of(None, &origin) && headers_ok {
            r = with_cors(r, &origin);
            let h = r.headers_mut();
            h.insert(
                "Access-Control-Allow-Methods",
                hyper::header::HeaderValue::from_static("POST"),
            );
            if let Ok(v) = hyper::header::HeaderValue::from_str(&requested) {
                h.insert("Access-Control-Allow-Headers", v);
            }
            h.insert(
                "Access-Control-Max-Age",
                hyper::header::HeaderValue::from_static("600"),
            );
        }
        return r;
    }
    if req.method() != hyper::Method::POST {
        return refuse(StatusCode::METHOD_NOT_ALLOWED, "POST only");
    }
    // The web recorder posts replay segments to the same address with
    // `?replay=1`, so the public route in front needs nothing new.
    let replay = req
        .uri()
        .query()
        .is_some_and(|q| q.split('&').any(|p| p == "replay=1"));
    let Some(queue) = shared.rum.clone() else {
        return refuse(StatusCode::NOT_FOUND, "not found");
    };
    let key = req
        .headers()
        .get("x-api-key")
        .or_else(|| req.headers().get(KEY_HEADER))
        .map(|v| v.as_bytes())
        .unwrap_or_default();
    let Some(app) = shared.app_of(key) else {
        return refuse(StatusCode::UNAUTHORIZED, "unknown app key");
    };
    if !shared.origin_of(Some(&app), &origin) {
        return refuse(StatusCode::FORBIDDEN, "origin not allowed for this app");
    }
    if !shared.allow(&app) {
        return with_cors(
            refuse(StatusCode::TOO_MANY_REQUESTS, "too many requests"),
            &origin,
        );
    }
    let gzipped = req
        .headers()
        .get("content-encoding")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("gzip"));
    let limit = shared.cfg.max_payload_bytes;
    let raw = match crate::httpd::body(req.into_body(), limit, crate::httpd::BODY).await {
        Ok(raw) => raw,
        Err(status) => return with_cors(refuse_body(status), &origin),
    };
    let body = if gzipped {
        let mut out = Vec::new();
        if flate2::read::GzDecoder::new(&raw[..])
            .take(limit as u64 * 20)
            .read_to_end(&mut out)
            .is_err()
        {
            return with_cors(
                refuse(StatusCode::BAD_REQUEST, "invalid gzip body"),
                &origin,
            );
        }
        out
    } else {
        raw.to_vec()
    };
    let sent = if replay {
        match web_replay_lines(&body, &app, crate::logs::now_ns()) {
            Ok(records) => super::rum::Sent::Replay(records),
            Err("segment too large") => {
                return with_cors(
                    refuse(StatusCode::PAYLOAD_TOO_LARGE, "segment too large"),
                    &origin,
                )
            }
            Err(msg) => return with_cors(refuse(StatusCode::BAD_REQUEST, msg), &origin),
        }
    } else {
        let Ok(payload) = serde_json::from_slice::<super::rum::Payload>(&body) else {
            return with_cors(
                refuse(StatusCode::BAD_REQUEST, "invalid Faro payload"),
                &origin,
            );
        };
        super::rum::Sent::Faro(Box::new(payload))
    };
    let (cluster, project, env) = shared.workspace(&app);
    // A full queue means the hub is behind: drop rather than grow.
    let _ = queue.try_send((
        app,
        Ids {
            cluster,
            project,
            env,
        },
        sent,
    ));
    with_cors(
        reply(StatusCode::ACCEPTED, "text/plain; charset=utf-8", b"ok"),
        &origin,
    )
}

/// The answer to a body that did not arrive whole.
fn refuse_body(status: StatusCode) -> Response<Body> {
    refuse(
        status,
        if status == StatusCode::REQUEST_TIMEOUT {
            "the body took too long"
        } else {
            "body too large"
        },
    )
}

/// `GET /v1/config`: what Artemis Insight set for the key's app (sampling,
/// privacy, captures, a kill switch, the addresses to send to), as JSON
/// with an ETag so an SDK asking every few minutes mostly gets a 304. An
/// app with nothing set gets `{}` and keeps its own defaults.
fn handle_config(shared: &Shared, req: &Request<Incoming>) -> Response<Body> {
    if req.method() != hyper::Method::GET {
        return refuse(StatusCode::METHOD_NOT_ALLOWED, "GET only");
    }
    let key = req
        .headers()
        .get(KEY_HEADER)
        .map(|v| v.as_bytes())
        .unwrap_or_default();
    let Some(app) = shared.app_of(key) else {
        return refuse(StatusCode::UNAUTHORIZED, "unknown app key");
    };
    if !shared.allow(&app) {
        return refuse(StatusCode::TOO_MANY_REQUESTS, "too many requests");
    }
    let (_, config) = shared.settings(&app);
    let body = match config {
        J::Object(_) => serde_json::to_vec(&config).unwrap_or_else(|_| b"{}".to_vec()),
        _ => b"{}".to_vec(),
    };
    let digest = ring::digest::digest(&ring::digest::SHA256, &body);
    let etag = format!(
        "\"{}\"",
        digest.as_ref()[..12]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let matches = req
        .headers()
        .get("if-none-match")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag));
    let mut r = if matches {
        reply(StatusCode::NOT_MODIFIED, "application/json", b"")
    } else {
        Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", "application/json")
            .body(Full::new(Bytes::from(body)).boxed())
            .unwrap_or_else(|_| reply(StatusCode::INTERNAL_SERVER_ERROR, "text/plain", b""))
    };
    let h = r.headers_mut();
    if let Ok(v) = hyper::header::HeaderValue::from_str(&etag) {
        h.insert("ETag", v);
    }
    h.insert(
        "Cache-Control",
        hyper::header::HeaderValue::from_static("no-cache"),
    );
    r
}

async fn handle(shared: Arc<Shared>, req: Request<Incoming>) -> Result<Response<Body>, Infallible> {
    let path = req.uri().path();
    if path == "/-/ready" {
        return Ok(refuse(StatusCode::OK, "ready"));
    }
    if path == "/v1/rum" {
        return Ok(handle_rum(shared, req).await);
    }
    if path == "/v1/config" {
        return Ok(handle_config(&shared, &req));
    }
    let (traces, replay) = match path {
        "/v1/logs" => (false, false),
        "/v1/traces" if shared.traces.is_some() => (true, false),
        "/v1/replay" => (false, true),
        _ => return Ok(refuse(StatusCode::NOT_FOUND, "not found")),
    };
    if req.method() != hyper::Method::POST {
        return Ok(refuse(StatusCode::METHOD_NOT_ALLOWED, "POST only"));
    }
    let key = req
        .headers()
        .get(KEY_HEADER)
        .map(|v| v.as_bytes())
        .unwrap_or_default();
    let Some(app) = shared.app_of(key) else {
        return Ok(refuse(StatusCode::UNAUTHORIZED, "unknown app key"));
    };
    if !shared.allow(&app) {
        return Ok(refuse(StatusCode::TOO_MANY_REQUESTS, "too many requests"));
    }
    let header = |name: &str| {
        req.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase()
    };
    let json = header("content-type").starts_with("application/json");
    let via = via_of(&header("host"));
    let (hash_users, _) = shared.settings(&app);
    let gzipped = header("content-encoding") == "gzip";
    let limit = shared.cfg.max_payload_bytes;
    let raw = match crate::httpd::body(req.into_body(), limit, crate::httpd::BODY).await {
        Ok(raw) => raw,
        Err(status) => return Ok(refuse_body(status)),
    };
    let body = if gzipped {
        let mut out = Vec::new();
        if flate2::read::GzDecoder::new(&raw[..])
            .take(limit as u64 * 20)
            .read_to_end(&mut out)
            .is_err()
        {
            return Ok(refuse(StatusCode::BAD_REQUEST, "invalid gzip body"));
        }
        out
    } else {
        raw.to_vec()
    };
    if replay {
        return Ok(match replay_line(&body, crate::logs::now_ns()) {
            Ok(record) => {
                let _ = shared.queue.try_send((app, vec![record]));
                reply(StatusCode::OK, "application/json", b"{}")
            }
            Err("segment too large") => refuse(StatusCode::PAYLOAD_TOO_LARGE, "segment too large"),
            Err(msg) => refuse(StatusCode::BAD_REQUEST, msg),
        });
    }
    if traces {
        // OTLP/JSON spans are not read: every SDK the guide names sends protobuf.
        if json {
            return Ok(refuse(StatusCode::UNSUPPORTED_MEDIA_TYPE, "protobuf only"));
        }
        let Ok(mut request) = crate::intake::TraceRequest::decode(&body[..]) else {
            return Ok(refuse(StatusCode::BAD_REQUEST, "invalid OTLP body"));
        };
        let (cluster, project, env) = shared.workspace(&app);
        crate::intake::set_mobile_identity(
            &mut request,
            &crate::intake::MobileIdentity {
                service: &app,
                cluster: &cluster,
                project: &project,
                env: &env,
            },
        );
        if let Some(out) = &shared.traces {
            let _ = out.try_send(request.encode_to_vec());
        }
        return Ok(reply(StatusCode::OK, "application/x-protobuf", b""));
    }
    let decoded = if json {
        from_json(&body)
    } else {
        Request_::decode(&body[..]).map_err(|e| e.to_string())
    };
    let Ok(request) = decoded else {
        return Ok(refuse(StatusCode::BAD_REQUEST, "invalid OTLP body"));
    };
    let records = records_of(
        &request,
        crate::logs::now_ns(),
        &LineOpts {
            hash_users,
            via: &via,
        },
    );
    if !records.is_empty() {
        // A full queue means the hub is behind: drop rather than grow.
        let _ = shared.queue.try_send((app, records));
    }
    // OTLP's success: an empty ExportLogsServiceResponse.
    Ok(if json {
        reply(StatusCode::OK, "application/json", b"{}")
    } else {
        reply(StatusCode::OK, "application/x-protobuf", b"")
    })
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

/// The keys configured apps have in the environment. An app without one is
/// left out and named in the log, never open.
fn keys_of(apps: &[AppKey]) -> Vec<(Vec<u8>, String)> {
    let mut keys = Vec::new();
    for app in apps {
        if app.key_env.is_empty() {
            continue;
        }
        match std::env::var(&app.key_env) {
            Ok(key) if key.len() >= 16 => keys.push((key.into_bytes(), app.name.clone())),
            _ => crate::log::warn("mobile app has no usable key", &[("app", &app.name)]),
        }
    }
    keys
}

pub use super::rum::Ids;

/// The cluster, project and env an app reports under: its own when it names
/// them, else the agent's.
fn workspace_of(apps: &[AppKey], ids: &Ids, app: &str) -> (String, String, String) {
    let own = apps.iter().find(|a| a.name == app);
    let pick = |mine: Option<&String>, agent: &String| match mine {
        Some(v) if !v.is_empty() => v.clone(),
        _ => agent.clone(),
    };
    (
        pick(own.map(|a| &a.cluster), &ids.cluster),
        pick(own.map(|a| &a.project), &ids.project),
        pick(own.map(|a| &a.env), &ids.env),
    )
}

/// Starts the listener and the thread that sends lines every five seconds.
pub fn start(cfg: Config, ids: Ids, logs: Exporter) -> Result<(), String> {
    launch(cfg, ids, logs, None, None, None)
}

/// The hub's intake (`artemis-sensor mobile`): every app names its workspace,
/// and spans go on to the hub's trace pipeline as well. `rum` (logs, spans)
/// takes browser RUM for apps that list origins. `apps_file` is the list
/// hub-control writes from Artemis Insight, re-read every 30 seconds.
pub fn start_hub(
    cfg: Config,
    logs: Exporter,
    traces: Exporter,
    rum: (Exporter, Exporter),
    apps_file: Option<String>,
) -> Result<(), String> {
    for app in &cfg.apps {
        if app.cluster.is_empty() || app.project.is_empty() {
            return Err(format!("mobile app {} names no cluster/project", app.name));
        }
    }
    let ids = Ids {
        cluster: String::new(),
        project: String::new(),
        env: String::new(),
    };
    launch(cfg, ids, logs, Some(traces), Some(rum), apps_file)
}

const APPS_RELOAD: Duration = Duration::from_secs(30);

fn launch(
    cfg: Config,
    ids: Ids,
    logs: Exporter,
    traces: Option<Exporter>,
    rum: Option<(Exporter, Exporter)>,
    apps_file: Option<String>,
) -> Result<(), String> {
    let apps: Apps = Arc::new(RwLock::new(Table::build(&cfg.apps, &[], 0)));
    if let Some(path) = apps_file {
        let mut last = None;
        reload(&apps, &cfg.apps, &path, &mut last);
        let (watched, fixed) = (Arc::clone(&apps), cfg.apps.clone());
        std::thread::Builder::new()
            .name("mobile-apps".into())
            .spawn(move || loop {
                std::thread::sleep(APPS_RELOAD);
                reload(&watched, &fixed, &path, &mut last);
            })
            .map_err(|e| e.to_string())?;
    }
    let addr = SocketAddr::from(([0, 0, 0, 0], cfg.port));
    let rt = crate::httpd::runtime().map_err(|e| e.to_string())?;
    let listener = rt
        .block_on(tokio::net::TcpListener::bind(addr))
        .map_err(|e| format!("{addr}: {e}"))?;
    let (tx, rx) = sync_channel(1000);
    let trace_queue = traces.map(|exporter| {
        let (out, rx) = crate::intake::queue();
        let spool =
            crate::export::Spool::new(std::env::temp_dir().join("artemis-mobile-traces"), 64 << 20);
        std::thread::Builder::new()
            .name("mobile-traces".into())
            .spawn(move || crate::intake::forward(rx, exporter, spool))
            .map(|_| out)
            .map_err(|e| e.to_string())
    });
    let rum_queue = match rum {
        Some((rum_logs, rum_traces)) => {
            let (out, rx) = sync_channel(1000);
            let namespace = cfg.namespace.clone();
            let listed = Arc::clone(&apps);
            std::thread::Builder::new()
                .name("web-rum-send".into())
                .spawn(move || super::rum::hub_loop(rx, namespace, listed, rum_logs, rum_traces))
                .map_err(|e| e.to_string())?;
            Some(out)
        }
        None => None,
    };
    let shared = Arc::new(Shared {
        rum: rum_queue,
        apps: Arc::clone(&apps),
        buckets: Mutex::new(HashMap::new()),
        queue: tx,
        traces: trace_queue.transpose()?,
        ids: ids.clone(),
        cfg: cfg.clone(),
    });
    std::thread::Builder::new()
        .name("mobile".into())
        .spawn(move || rt.block_on(serve(listener, shared)))
        .map_err(|e| e.to_string())?;
    std::thread::Builder::new()
        .name("mobile-send".into())
        .spawn(move || send_loop(rx, cfg, apps, ids, logs))
        .map_err(|e| e.to_string())?;
    crate::log::info("mobile intake listening", &[("addr", &addr.to_string())]);
    Ok(())
}

fn batch(
    app: String,
    records: Vec<LogRecordOut>,
    cfg: &Config,
    apps: &[AppKey],
    ids: &Ids,
) -> LogBatch {
    let (cluster, project, env) = workspace_of(apps, ids, &app);
    LogBatch {
        resource: vec![
            ("service_name", app.clone()),
            ("service.name", app),
            ("source", "mobile".to_string()),
            ("cluster", cluster),
            ("project", project),
            ("env", env),
            ("namespace", cfg.namespace.clone()),
        ],
        records,
    }
}

const MAX_PENDING: usize = 8 << 20;

fn send_loop(
    rx: Receiver<(String, Vec<LogRecordOut>)>,
    cfg: Config,
    apps: Apps,
    ids: Ids,
    mut logs: Exporter,
) {
    let mut buf: Vec<u8> = Vec::new();
    let mut flushed = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok((app, records)) => {
                if buf.len() < MAX_PENDING {
                    let table = apps.read().ok();
                    let known = table.as_ref().map_or(&[][..], |t| &t.apps[..]);
                    buf.extend(encode_log_batch(
                        &batch(app, records, &cfg, known, &ids),
                        crate::logs::now_ns(),
                    ));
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
        crate::export::flush(&mut logs, &mut buf, "mobile logs");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_793_000_000_000_000_000;

    fn json(time: u64) -> String {
        format!(
            r#"{{"resourceLogs":[{{"resource":{{"attributes":[
              {{"key":"service.name","value":{{"stringValue":"someone-else"}}}},
              {{"key":"service.version","value":{{"stringValue":"2.4.0"}}}},
              {{"key":"os.name","value":{{"stringValue":"iOS"}}}},
              {{"key":"os.version","value":{{"stringValue":"18.1"}}}},
              {{"key":"device.model.identifier","value":{{"stringValue":"iPhone16,1"}}}}]}},
             "scopeLogs":[{{"logRecords":[
              {{"timeUnixNano":"{time}","attributes":[
                {{"key":"event.name","value":{{"stringValue":"http.request"}}}},
                {{"key":"session.id","value":{{"stringValue":"s-1"}}}},
                {{"key":"screen.name","value":{{"stringValue":"Check out"}}}},
                {{"key":"http.request.method","value":{{"stringValue":"POST"}}}},
                {{"key":"http.route","value":{{"stringValue":"https://api.example.test/api/orders?token=secret"}}}},
                {{"key":"http.response.status_code","value":{{"intValue":500}}}},
                {{"key":"duration_ms","value":{{"doubleValue":812.5}}}},
                {{"key":"trace_id","value":{{"stringValue":"2c64f1fd89f3f98569713872584f5ba6"}}}}]}},
              {{"eventName":"app.crash","attributes":[
                {{"key":"session.id","value":{{"stringValue":"bad session\"id"}}}},
                {{"key":"exception.type","value":{{"stringValue":"SIGABRT"}}}},
                {{"key":"exception.message","value":{{"stringValue":"index out of range"}}}},
                {{"key":"exception.stacktrace","value":{{"stringValue":"main.swift:12"}}}}]}},
              {{"attributes":[{{"key":"event.name","value":{{"stringValue":"something.else"}}}}]}}
             ]}}]}}]}}"#
        )
    }

    #[test]
    fn rum_preflight_allows_every_header_faro_sends() {
        // What Faro Web SDK 2.12 asks for before its first POST; one missing
        // header and the browser drops every batch.
        for h in [
            "content-type",
            "idempotency-key",
            "x-api-key",
            "x-faro-session-id",
        ] {
            assert!(RUM_HEADERS.contains(&h), "{h}");
        }
    }

    #[test]
    fn events_become_the_lines_the_page_reads() {
        let req = from_json(json(NOW - 1000).as_bytes()).unwrap();
        let records = records_of(&req, NOW, &LineOpts::default());
        assert_eq!(records.len(), 2, "unknown events are dropped");
        let (attrs, time, line) = &records[0];
        assert_eq!(attrs[0], ("kind", "request".to_string()));
        assert_eq!(*time, NOW - 1000);
        assert_eq!(
            line,
            "kind=request session_id=s-1 app_version=2.4.0 os_name=iOS os_version=18.1 device_model=iPhone16,1 \
             screen=\"Check out\" duration_ms=812.5 status=500 http_method=POST http_route=/api/orders \
             trace_id=2c64f1fd89f3f98569713872584f5ba6"
        );
        let crash = &records[1].2;
        assert!(crash.starts_with("kind=crash app_version=2.4.0"), "{crash}");
        assert!(
            !crash.contains("session_id"),
            "a bad session id is dropped: {crash}"
        );
        assert!(
            crash.contains("exception_type=SIGABRT") && crash.contains("stack=main.swift:12"),
            "{crash}"
        );
    }

    fn one_event(attrs: &str) -> String {
        format!(
            r#"{{"resourceLogs":[{{"resource":{{"attributes":[{{"key":"service.version","value":{{"stringValue":"1.0"}}}}]}},
            "scopeLogs":[{{"logRecords":[{{"timeUnixNano":"{t}","attributes":[{attrs}]}}]}}]}}]}}"#,
            t = NOW - 1000
        )
    }

    fn line_with(attrs: &str, opts: &LineOpts) -> String {
        let req = from_json(one_event(attrs).as_bytes()).unwrap();
        records_of(&req, NOW, opts).remove(0).2
    }

    #[test]
    fn the_user_is_kept_as_sent_or_hashed_when_the_app_asks() {
        let attrs = r#"{"key":"event.name","value":{"stringValue":"screen.view"}},
            {"key":"user.id","value":{"stringValue":"NPK-001"}},
            {"key":"user.name","value":{"stringValue":"Budi"}},
            {"key":"user.email","value":{"stringValue":"Budi@Example.co.id"}}"#;
        let plain = line_with(attrs, &LineOpts::default());
        assert!(
            plain.contains("user_id=NPK-001")
                && plain.contains("user_name=Budi")
                && plain.contains("user_email=Budi@Example.co.id"),
            "{plain}"
        );
        let hashed = line_with(
            attrs,
            &LineOpts {
                hash_users: true,
                via: "",
            },
        );
        assert!(
            !hashed.contains("Budi") && !hashed.contains("NPK-001"),
            "{hashed}"
        );
        assert!(
            hashed.contains(&format!("user_email={}", hash_user("budi@example.co.id"))),
            "{hashed}"
        );
        // An id the SDK already hashed stays the same, so old and new lines match.
        let pre = hash_user("npk-001");
        assert_eq!(hash_user(&pre), pre);
        assert_eq!(
            hash_user("NPK-001"),
            pre,
            "trimmed and lower-cased like the SDKs"
        );
    }

    #[test]
    fn feature_flags_are_kept_under_their_own_cap() {
        let mut attrs =
            String::from(r#"{"key":"event.name","value":{"stringValue":"custom.checkout"}},"#);
        for i in 0..25 {
            attrs.push_str(&format!(
                r#"{{"key":"flag.f{i}","value":{{"stringValue":"on"}}}},"#
            ));
        }
        attrs.push_str(r#"{"key":"flag.bad-name","value":{"stringValue":"x"}},{"key":"custom.region","value":{"stringValue":"JKT"}}"#);
        let line = line_with(&attrs, &LineOpts::default());
        assert!(
            line.contains("flag_f0=on") && line.contains("flag_f19=on"),
            "{line}"
        );
        assert!(!line.contains("flag_f20="), "at most 20 flags: {line}");
        assert!(!line.contains("bad"), "{line}");
        assert!(
            line.contains("custom_region=JKT"),
            "flags never crowd out attributes: {line}"
        );
    }

    #[test]
    fn a_pilot_apps_bare_fields_and_events_are_its_custom_ones() {
        let attrs = r#"{"key":"event.name","value":{"stringValue":"printer.job"}},
            {"key":"dealer.code","value":{"stringValue":"D001"}},
            {"key":"printer.brand","value":{"stringValue":"Epson"}},
            {"key":"custom.branch","value":{"stringValue":"JKT"}}"#;
        let line = line_with(attrs, &LineOpts::default());
        assert!(line.starts_with("kind=custom event=printer.job"), "{line}");
        assert!(
            line.contains("custom_dealer_code=D001")
                && line.contains("custom_printer_brand=Epson")
                && line.contains("custom_branch=JKT"),
            "{line}"
        );
        assert!(
            !line.contains(" dealer_code=") && !line.contains(" printer_brand="),
            "{line}"
        );
    }

    #[test]
    fn the_address_data_came_through_is_kept_when_it_is_a_name() {
        let attrs = r#"{"key":"event.name","value":{"stringValue":"screen.view"}}"#;
        let via = via_of("Intake.example.com");
        assert!(line_with(
            attrs,
            &LineOpts {
                hash_users: false,
                via: &via
            }
        )
        .contains("via=intake.example.com"));
        assert_eq!(via_of("evil host/<x>"), "");
    }

    #[test]
    fn a_listed_app_brings_its_user_setting_and_config() {
        let mut app = listed("shop", "aem_shop-key-0123456789", &[]);
        app.hash_user_ids = true;
        app.config = serde_json::json!({"enabled": false});
        let table = Table::build(&[], &[app], 1);
        assert_eq!(table.hash_user_ids("shop"), Some(true));
        assert_eq!(table.apps[0].config["enabled"], serde_json::json!(false));
    }

    #[test]
    fn protobuf_reads_the_same() {
        let record = Record {
            time_unix_nano: NOW,
            event_name: "app.start".into(),
            attributes: vec![
                pb::str_kv("session.id", "s-2"),
                pb::str_kv("duration_ms", "900"),
            ],
            trace_id: vec![0xab; 16],
            ..Default::default()
        };
        let req = Request_ {
            resource_logs: vec![ResourceLogs {
                resource: None,
                scope_logs: vec![ScopeLogs {
                    log_records: vec![record],
                }],
            }],
        };
        let decoded = Request_::decode(&req.encode_to_vec()[..]).unwrap();
        let records = records_of(&decoded, NOW, &LineOpts::default());
        assert_eq!(
            records[0].2,
            format!(
                "kind=app_start session_id=s-2 duration_ms=900 trace_id={}",
                "ab".repeat(16)
            )
        );
    }

    #[test]
    fn where_and_on_what_a_device_runs_is_kept() {
        let record = Record {
            time_unix_nano: NOW,
            event_name: "screen.view".into(),
            attributes: vec![
                pb::str_kv("device.locale", "id-ID"),
                pb::str_kv("device.timezone", "Asia/Jakarta"),
                pb::str_kv("device.timezone_offset_min", "420"),
                pb::str_kv("screen.orientation", "portrait"),
                pb::str_kv("geo.country.iso_code", "ID"),
                pb::str_kv("geo.country.source", "network"),
                pb::str_kv("geo.region.name", "Jakarta"),
                pb::str_kv("geo.locality.name", "South Jakarta"),
                pb::str_kv("geo.location.lat", "-6.2"),
            ],
            ..Default::default()
        };
        let req = Request_ {
            resource_logs: vec![ResourceLogs {
                resource: Some(Resource {
                    attributes: vec![
                        pb::str_kv("screen.resolution", "1080x2400"),
                        pb::str_kv("screen.density_dpi", "420"),
                        pb::str_kv("screen.density_bucket", "xxhdpi"),
                        pb::str_kv("device.type", "phone"),
                        pb::str_kv("device.cpu_abi", "arm64-v8a"),
                        pb::str_kv("app.install_source", "sideload"),
                    ],
                }),
                scope_logs: vec![ScopeLogs {
                    log_records: vec![record],
                }],
            }],
        };
        let line = &records_of(&req, NOW, &LineOpts::default())[0].2;
        for want in [
            "locale=id-ID",
            "timezone=Asia/Jakarta",
            "tz_offset_min=420",
            "orientation=portrait",
            "geo_country=ID",
            "geo_country_source=network",
            "geo_region=Jakarta",
            "geo_city=\"South Jakarta\"",
            "screen_resolution=1080x2400",
            "screen_dpi=420",
            "screen_density=xxhdpi",
            "device_type=phone",
            "cpu_abi=arm64-v8a",
            "install_source=sideload",
        ] {
            assert!(line.contains(want), "{want} missing: {line}");
        }
        assert!(!line.contains("-6.2"), "a coordinate is never kept: {line}");
    }

    #[test]
    fn a_device_clock_cannot_move_a_line_out_of_reach() {
        let at = |t| {
            stamp(
                &Record {
                    time_unix_nano: t,
                    ..Default::default()
                },
                NOW,
            )
        };
        assert_eq!(at(0), NOW);
        assert_eq!(at(NOW - 3600), NOW - 3600);
        assert_eq!(at(NOW + MAX_AHEAD_NS + 1), NOW);
        assert_eq!(at(NOW - MAX_AGE_NS - 1), NOW);
    }

    #[test]
    fn a_route_keeps_neither_host_nor_query() {
        assert_eq!(route_of("https://a.test/x/1?y=2#z"), "/x/1");
        assert_eq!(route_of("https://a.test"), "/");
        assert_eq!(route_of("/api/orders/{id}?t=1"), "/api/orders/{id}");
    }

    #[test]
    fn long_values_are_cut_on_a_character() {
        assert_eq!(cut("éé".into(), 3), "é");
    }

    /// A table of the given apps with plain keys, as the config's would be.
    fn plain_keys(apps: &[AppKey], keys: &[(&[u8], &str)]) -> Apps {
        let mut table = Table::build(apps, &[], 0);
        table.keys = keys
            .iter()
            .map(|(k, a)| (Secret::Plain(k.to_vec()), a.to_string()))
            .collect();
        Arc::new(RwLock::new(table))
    }

    fn sha_hex(key: &str) -> String {
        ring::digest::digest(&ring::digest::SHA256, key.as_bytes())
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn listed(name: &str, key: &str, origins: &[&str]) -> AppKey {
        AppKey {
            name: name.into(),
            key_env: String::new(),
            key_sha256: vec![sha_hex(key)],
            cluster: "web".into(),
            project: name.into(),
            env: String::new(),
            origins: origins.iter().map(|o| o.to_string()).collect(),
            hash_user_ids: false,
            config: J::Null,
        }
    }

    #[test]
    fn a_listed_app_is_known_by_its_key_hash_only() {
        let table = Table::build(
            &[],
            &[listed(
                "shop-web",
                "aem_the-shop-key-0123456789",
                &["https://shop.example.co.id"],
            )],
            1,
        );
        assert_eq!(
            table.app_of(b"aem_the-shop-key-0123456789").as_deref(),
            Some("shop-web")
        );
        assert_eq!(
            table.app_of(sha_hex("aem_the-shop-key-0123456789").as_bytes()),
            None,
            "the hash is not a key"
        );
        assert_eq!(table.app_of(b""), None);
        assert_eq!(
            table.origins(),
            vec!["https://shop.example.co.id".to_string()]
        );
        // Without a workspace or a valid hash an app is left out.
        let mut bad = listed("x", "k", &[]);
        bad.key_sha256 = vec!["zz".into()];
        let mut nowhere = listed("y", "aem_y-key-0123456789", &[]);
        nowhere.cluster.clear();
        assert!(Table::build(&[], &[bad, nowhere], 1).apps.is_empty());
    }

    #[test]
    fn an_app_moving_onto_listed_keys_keeps_its_workspace_and_old_key() {
        std::env::set_var("ARTEMIS_TEST_MOVING_KEY", "old-key-of-demo-workshop");
        let fixed = AppKey {
            name: "demo-workshop".into(),
            key_env: "ARTEMIS_TEST_MOVING_KEY".into(),
            key_sha256: vec![],
            cluster: "mobile".into(),
            project: "demo-workshop".into(),
            env: "poc".into(),
            origins: vec![],
            hash_user_ids: false,
            config: J::Null,
        };
        let mut moved = listed("demo-workshop", "aem_new-demo-key-0123456789", &[]);
        moved.cluster = "mobile".into();
        let table = Table::build(std::slice::from_ref(&fixed), &[moved], 1);
        assert_eq!(table.apps.len(), 1);
        assert_eq!(
            table.app_of(b"old-key-of-demo-workshop").as_deref(),
            Some("demo-workshop")
        );
        assert_eq!(
            table.app_of(b"aem_new-demo-key-0123456789").as_deref(),
            Some("demo-workshop")
        );
        let ids = Ids {
            cluster: String::new(),
            project: String::new(),
            env: String::new(),
        };
        assert_eq!(workspace_of(&table.apps, &ids, "demo-workshop").2, "poc");
    }

    #[test]
    fn the_list_is_reloaded_only_when_it_changes_and_a_bad_one_keeps_what_runs() {
        let dir = std::env::temp_dir().join(format!("artemis-apps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("apps.json");
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path);
        let apps: Apps = Arc::new(RwLock::new(Table::build(&[], &[], 0)));
        let mut last = None;
        assert!(
            reload(&apps, &[], &path_s, &mut last),
            "a missing file is an empty list"
        );
        assert!(!reload(&apps, &[], &path_s, &mut last), "unchanged");
        let one = serde_json::json!({"revision": "r1", "apps": [{
            "name": "shop-web", "cluster": "web", "project": "shop-web", "env": "",
            "origins": ["https://shop.example.co.id"], "key_sha256": [sha_hex("aem_shop-key-0123456789")]}]});
        std::fs::write(&path, one.to_string()).unwrap();
        assert!(reload(&apps, &[], &path_s, &mut last));
        assert_eq!(
            apps.read()
                .unwrap()
                .app_of(b"aem_shop-key-0123456789")
                .as_deref(),
            Some("shop-web")
        );
        let generation = apps.read().unwrap().generation();
        std::fs::write(&path, "{not json").unwrap();
        assert!(!reload(&apps, &[], &path_s, &mut last));
        assert_eq!(
            apps.read().unwrap().generation(),
            generation,
            "a bad list keeps what runs"
        );
        assert!(apps
            .read()
            .unwrap()
            .app_of(b"aem_shop-key-0123456789")
            .is_some());
        std::fs::write(&path, r#"{"revision":"r2","apps":[]}"#).unwrap();
        assert!(reload(&apps, &[], &path_s, &mut last));
        assert!(
            apps.read()
                .unwrap()
                .app_of(b"aem_shop-key-0123456789")
                .is_none(),
            "every key revoked"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn server() -> (u16, Receiver<(String, Vec<LogRecordOut>)>) {
        let (tx, rx) = sync_channel(10);
        let cfg = Config {
            port: 0,
            apps: vec![],
            namespace: String::new(),
            max_payload_bytes: 4096,
            rate: 0.0,
            burst: 2.0,
        };
        let shared = Arc::new(Shared {
            apps: plain_keys(&[], &[(b"key-of-orders-ios", "orders-ios")]),
            buckets: Mutex::new(HashMap::new()),
            queue: tx,
            traces: None,
            ids: Ids {
                cluster: "c".into(),
                project: "p".into(),
                env: "e".into(),
            },
            cfg,
            rum: None,
        });
        let rt = crate::httpd::runtime().unwrap();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || rt.block_on(serve(listener, shared)));
        (port, rx)
    }

    fn rum_server() -> (u16, Receiver<(String, Ids, super::super::rum::Sent)>) {
        let (tx, rx) = sync_channel(10);
        let (queue, _logs) = sync_channel(10);
        let cfg = Config {
            port: 0,
            apps: vec![AppKey {
                name: "portal-web".into(),
                key_env: "UNUSED".into(),
                key_sha256: vec![],
                cluster: "web".into(),
                project: "portal".into(),
                env: "prod".into(),
                origins: vec!["https://portal.example.co.id".into()],
                hash_user_ids: false,
                config: J::Null,
            }],
            namespace: String::new(),
            max_payload_bytes: 4096,
            rate: 0.0,
            burst: 5.0,
        };
        let shared = Arc::new(Shared {
            buckets: Mutex::new(HashMap::new()),
            queue,
            traces: None,
            ids: Ids {
                cluster: String::new(),
                project: String::new(),
                env: String::new(),
            },
            apps: plain_keys(&cfg.apps, &[(b"key-of-portal-web", "portal-web")]),
            cfg,
            rum: Some(tx),
        });
        let rt = crate::httpd::runtime().unwrap();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || rt.block_on(serve(listener, shared)));
        (port, rx)
    }

    fn rum_call(port: u16, head: &str, body: &str) -> String {
        use std::io::Write;
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            s,
            "{head}\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        out
    }

    #[test]
    fn a_web_page_sends_rum_with_its_key_from_its_own_origin() {
        let (port, rx) = rum_server();
        let ok = "https://portal.example.co.id";
        let pre = rum_call(port, &format!("OPTIONS /v1/rum HTTP/1.1\r\nOrigin: {ok}\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: content-type, x-api-key"), "");
        assert!(
            pre.starts_with("HTTP/1.1 204")
                && pre
                    .to_ascii_lowercase()
                    .contains(&format!("access-control-allow-origin: {ok}")),
            "{pre}"
        );
        let other = rum_call(port, "OPTIONS /v1/rum HTTP/1.1\r\nOrigin: https://evil.test\r\nAccess-Control-Request-Method: POST", "");
        assert!(
            !other
                .to_ascii_lowercase()
                .contains("access-control-allow-origin"),
            "{other}"
        );
        let body = r#"{"meta":{"app":{"name":"spoofed"},"user":{"email":"a@b.c"},"session":{"id":"s1"}},"logs":[{"message":"hi","level":"info","timestamp":"2026-11-12T10:00:00Z"}]}"#;
        let post = |origin: &str, key: &str| {
            rum_call(port, &format!("POST /v1/rum HTTP/1.1\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nx-api-key: {key}"), body)
        };
        assert!(post(ok, "wrong").starts_with("HTTP/1.1 401"));
        assert!(post("https://evil.test", "key-of-portal-web").starts_with("HTTP/1.1 403"));
        let sent = post(ok, "key-of-portal-web");
        assert!(sent.starts_with("HTTP/1.1 202"), "{sent}");
        let (app, ids, payload) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            (
                app.as_str(),
                ids.cluster.as_str(),
                ids.project.as_str(),
                ids.env.as_str()
            ),
            ("portal-web", "web", "portal", "prod")
        );
        assert!(matches!(payload, super::super::rum::Sent::Faro(_)));
        // A replay segment goes to the same address with ?replay=1, under the
        // same key and origin checks.
        let replay = |origin: &str, key: &str, body: &str| {
            rum_call(port, &format!("POST /v1/rum?replay=1 HTTP/1.1\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nx-api-key: {key}"), body)
        };
        assert!(
            replay("https://evil.test", "key-of-portal-web", WEB_SEG).starts_with("HTTP/1.1 403")
        );
        assert!(replay(ok, "key-of-portal-web", body).starts_with("HTTP/1.1 400"));
        let sent = replay(ok, "key-of-portal-web", WEB_SEG);
        assert!(sent.starts_with("HTTP/1.1 202"), "{sent}");
        let (app, _, sent) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(app, "portal-web");
        let super::super::rum::Sent::Replay(lines) = sent else {
            panic!("not a replay")
        };
        assert!(lines[0].2.contains("platform=web session_id=4uyXYT4Bs1"));
    }

    fn post(port: u16, key: &str, body: &str) -> String {
        use std::io::Write;
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(s, "POST /v1/logs HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Type: application/json\r\n{key}Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut out = String::new();
        // A refusal answers before reading the body, so the close can reset
        // the connection after the status line arrived.
        let _ = s.read_to_string(&mut out);
        out.lines().next().unwrap_or_default().to_string()
    }

    #[test]
    fn the_key_decides_the_app_and_limits_apply_per_app() {
        let (port, rx) = server();
        let key = "X-Artemis-App-Key: key-of-orders-ios\r\n";
        let body = json(crate::logs::now_ns());
        assert!(post(port, "", &body).contains("401"));
        assert!(post(port, "X-Artemis-App-Key: wrong\r\n", &body).contains("401"));
        assert!(post(port, key, "not json").contains("400"));
        // The bad body spent one of the two tokens.
        assert!(post(port, key, &body).contains("200"));
        let (app, records) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(app, "orders-ios", "not the service.name the body claims");
        assert_eq!(records.len(), 2);
        assert!(post(port, key, &body).contains("429"));
    }

    #[test]
    fn an_app_without_a_key_is_left_out() {
        let cfg = Config {
            port: 0,
            apps: vec![AppKey {
                name: "a".into(),
                key_env: "ARTEMIS_TEST_NO_SUCH_KEY".into(),
                key_sha256: vec![],
                cluster: String::new(),
                project: String::new(),
                env: String::new(),
                origins: vec![],
                hash_user_ids: false,
                config: J::Null,
            }],
            namespace: String::new(),
            max_payload_bytes: 1,
            rate: 1.0,
            burst: 1.0,
        };
        assert!(keys_of(&cfg.apps).is_empty());
    }

    #[test]
    fn the_batch_is_labelled_for_loki() {
        let ids = Ids {
            cluster: "c".into(),
            project: "p".into(),
            env: "e".into(),
        };
        let cfg = Config {
            port: 0,
            apps: vec![],
            namespace: "n".into(),
            max_payload_bytes: 1,
            rate: 1.0,
            burst: 1.0,
        };
        let b = batch("orders-ios".into(), vec![], &cfg, &cfg.apps, &ids);
        assert!(b.resource.contains(&("source", "mobile".to_string())));
        assert!(b
            .resource
            .contains(&("service_name", "orders-ios".to_string())));
        assert!(b.resource.contains(&("cluster", "c".to_string())));
    }

    #[test]
    fn an_app_that_names_its_workspace_reports_there() {
        let ids = Ids {
            cluster: "c".into(),
            project: "p".into(),
            env: "e".into(),
        };
        let cfg = Config {
            port: 0,
            apps: vec![AppKey {
                name: "demo-workshop".into(),
                key_env: "K".into(),
                key_sha256: vec![],
                cluster: "mobile".into(),
                project: "demo-workshop".into(),
                env: String::new(),
                origins: vec![],
                hash_user_ids: false,
                config: J::Null,
            }],
            namespace: String::new(),
            max_payload_bytes: 1,
            rate: 1.0,
            burst: 1.0,
        };
        let b = batch("demo-workshop".into(), vec![], &cfg, &cfg.apps, &ids);
        assert!(b.resource.contains(&("cluster", "mobile".to_string())));
        assert!(b
            .resource
            .contains(&("project", "demo-workshop".to_string())));
        assert!(
            b.resource.contains(&("env", "e".to_string())),
            "unset falls back"
        );
        // Another app keeps the agent's.
        let b = batch("orders-ios".into(), vec![], &cfg, &cfg.apps, &ids);
        assert!(b.resource.contains(&("cluster", "c".to_string())));
    }

    #[test]
    fn the_hub_intake_refuses_an_app_without_a_workspace() {
        let cfg = Config {
            port: 0,
            apps: vec![AppKey {
                name: "a".into(),
                key_env: "K".into(),
                key_sha256: vec![],
                cluster: String::new(),
                project: String::new(),
                env: String::new(),
                origins: vec![],
                hash_user_ids: false,
                config: J::Null,
            }],
            namespace: String::new(),
            max_payload_bytes: 1,
            rate: 1.0,
            burst: 1.0,
        };
        let out = Exporter::plain("http://127.0.0.1:9/v1/logs");
        let traces = Exporter::plain("http://127.0.0.1:9/v1/traces");
        let rum = (
            Exporter::plain("http://127.0.0.1:9/v1/logs"),
            Exporter::plain("http://127.0.0.1:9/v1/traces"),
        );
        assert!(start_hub(cfg, out, traces, rum, None).is_err());
    }

    #[test]
    fn traces_are_not_served_without_somewhere_to_send_them() {
        use std::io::Write;
        let (port, _rx) = server();
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(s, "POST /v1/traces HTTP/1.1\r\nHost: x\r\nConnection: close\r\nX-Artemis-App-Key: key-of-orders-ios\r\nContent-Length: 0\r\n\r\n").unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(out.starts_with("HTTP/1.1 404"), "{out}");
    }

    #[test]
    fn a_replay_segment_becomes_one_findable_line() {
        let now = 1_800_000_000_000_000_000u64;
        let start = now / 1_000_000 - 20_000;
        let body = format!(
            r#"{{"session_id":"0123456789abcdef0123456789abcdef","view_id":"v1","screen":"Home","seq":3,"start":{start},"end":{},"records":[{{"t":{start},"k":"viewport","w":1080,"h":2400,"d":2.75}},{{"t":{start},"k":"full","wf":[]}},{{"t":{start},"k":"touch","a":"down","x":1,"y":2}}],"resources":{{"0123456789abcdef0123456789abcdef":"UklGRg=="}},"extra":"dropped"}}"#,
            start + 5000
        );
        let (labels, t, line) = replay_line(body.as_bytes(), now).unwrap();
        assert_eq!(labels, vec![("kind", "replay".to_string())]);
        assert_eq!(t, start * 1_000_000 + 3);
        assert!(line.starts_with(
            "kind=replay session_id=0123456789abcdef0123456789abcdef view_id=v1 screen=Home seq=3"
        ));
        assert!(line.contains(" records=3 touches=1 full=true resources=1 "));
        let data = line.split(" data=").nth(1).unwrap();
        let raw = crate::enroll::unbase64(data.trim_matches('"')).unwrap();
        let mut json = String::new();
        flate2::read::GzDecoder::new(&raw[..])
            .read_to_string(&mut json)
            .unwrap();
        assert!(json.contains("\"records\"") && !json.contains("extra"));
    }

    #[test]
    fn a_replay_that_is_not_a_segment_is_refused() {
        let now = 1_800_000_000_000_000_000u64;
        let ok = r#"{"session_id":"0123456789abcdef0123456789abcdef","seq":0,"start":1,"end":2,"records":[{"t":1,"k":"full"}]}"#;
        assert!(replay_line(ok.as_bytes(), now).is_ok());
        for bad in [
            ok.replace("0123456789abcdef0123456789abcdef", "a b"),
            ok.replace(r#""k":"full""#, r#""k":"script""#),
            ok.replace(r#""end":2"#, r#""end":0"#),
            ok.replace(r#"[{"t":1,"k":"full"}]"#, "[]"),
            ok.replace(r#""seq":0,"#, ""),
            ok.replace("}]}", r#"}],"resources":{"../etc":"x"}}"#),
        ] {
            assert!(replay_line(bad.as_bytes(), now).is_err(), "{bad}");
        }
    }

    const WEB_SEG: &str = r#"{"session_id":"4uyXYT4Bs1","seq":2,"start":1800000000000,"end":1800000009000,
        "app":"demo-shopv2-fe-promo","url":"https://promo.example/cart?u=ann#x","view_id":"v1",
        "events":[{"type":4,"timestamp":1800000000000,"data":{"href":"x","width":1,"height":1}},
                  {"type":2,"timestamp":1800000000001,"data":{"node":{}}},
                  {"type":3,"timestamp":1800000000500,"data":{"source":2,"type":2,"id":5,"x":1,"y":2}}]}"#;

    #[test]
    fn a_web_segment_becomes_findable_lines_under_its_session() {
        let now = 1_800_000_000_000_000_000u64;
        let lines = web_replay_lines(WEB_SEG.as_bytes(), "demo-shop-web", now).unwrap();
        assert_eq!(lines.len(), 1);
        let (labels, t, line) = &lines[0];
        assert_eq!(labels, &vec![("kind", "replay".to_string())]);
        assert_eq!(*t, 1_800_000_000_000_000_000 + 200);
        assert!(
            line.starts_with("kind=replay platform=web session_id=4uyXYT4Bs1 app_component=demo-shopv2-fe-promo view_id=v1 page=/cart seq=2 part=0 parts=1"),
            "{line}"
        );
        assert!(line.contains("records=3 touches=1 full=true"), "{line}");
        assert!(!line.contains("ann"), "the query never leaves: {line}");
    }

    #[test]
    fn a_large_web_segment_is_split_into_ordered_parts() {
        // Random-ish text gzips poorly, so the segment needs several lines.
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let noise: String = (0..900_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                char::from(b'a' + (x % 26) as u8)
            })
            .collect();
        let seg = WEB_SEG.replace(r#""node":{}"#, &format!(r#""node":{{"t":"{noise}"}}"#));
        let lines = web_replay_lines(seg.as_bytes(), "demo-shop-web", 0).unwrap();
        assert!(lines.len() > 1, "{}", lines.len());
        let n = lines.len();
        for (i, (_, _, line)) in lines.iter().enumerate() {
            assert!(line.contains(&format!(" part={i} parts={n} ")), "{line}");
            assert!(line.len() < 256 << 10, "{}", line.len());
        }
        let data: String = lines
            .iter()
            .map(|(_, _, l)| {
                l.rsplit_once("data=")
                    .unwrap()
                    .1
                    .trim_matches('"')
                    .to_string()
            })
            .collect();
        let raw = super::super::rum::base64_decode(&data).expect("base64");
        let mut out = String::new();
        flate2::read::GzDecoder::new(&raw[..])
            .read_to_string(&mut out)
            .unwrap();
        assert!(out.contains(&noise[..64]) && out.contains(r#""seq":2"#));
    }

    #[test]
    fn a_web_segment_that_is_not_rrweb_is_refused() {
        for bad in [
            WEB_SEG.replace("4uyXYT4Bs1", "a b"),
            WEB_SEG.replace(r#""type":4"#, r#""type":9"#),
            WEB_SEG.replace(r#""timestamp":1800000000000,"#, ""),
            WEB_SEG.replace(r#""end":1800000009000"#, r#""end":1"#),
            WEB_SEG.replace(r#""seq":2,"#, ""),
        ] {
            assert!(
                web_replay_lines(bad.as_bytes(), "demo-shop-web", 0).is_err(),
                "{bad}"
            );
        }
        let empty = r#"{"session_id":"s","seq":0,"start":1,"end":2,"events":[]}"#;
        assert!(web_replay_lines(empty.as_bytes(), "a", 0).is_err());
    }
}
