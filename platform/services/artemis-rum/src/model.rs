use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCHEMA_VERSION: u16 = 1;
pub const MAX_EVENTS: usize = 256;
pub const MAX_TIMESTAMP_MS: u64 = 253_402_300_799_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Web,
    Android,
    Ios,
    ReactNative,
    Flutter,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub tenant: String,
    pub project: String,
}

impl Scope {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !valid_name(&self.tenant) || !valid_name(&self.project) {
            return Err("invalid tenant or project");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Consent {
    pub rum: bool,
    pub replay: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionStart {
    pub schema_version: u16,
    pub platform: Platform,
    pub application: String,
    pub release: String,
    pub build_id: String,
    pub consent: Consent,
}

impl SessionStart {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != SCHEMA_VERSION || !self.consent.rum {
            return Err("unsupported schema or RUM consent missing");
        }
        if !safe_text(&self.application, 128)
            || !safe_text(&self.release, 128)
            || !safe_text(&self.build_id, 128)
        {
            return Err("invalid application or release metadata");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub id: String,
    pub scope: Scope,
    pub start: SessionStart,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    pub capability_hash: String,
}

impl Session {
    pub fn validate(&self) -> Result<(), &'static str> {
        self.scope.validate()?;
        self.start.validate()?;
        if !valid_id(&self.id)
            || !hex(&self.capability_hash, 64)
            || self.created_at_ms > MAX_TIMESTAMP_MS
            || self.expires_at_ms <= self.created_at_ms
            || self.expires_at_ms > MAX_TIMESTAMP_MS
        {
            return Err("invalid session identity or lifetime");
        }
        Ok(())
    }

    pub fn public(&self) -> SessionView {
        SessionView {
            id: self.id.clone(),
            scope: self.scope.clone(),
            start: self.start.clone(),
            created_at_ms: self.created_at_ms,
            expires_at_ms: self.expires_at_ms,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionView {
    pub id: String,
    pub scope: Scope,
    pub start: SessionStart,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    View,
    Action,
    Error,
    Network,
    Vital,
    Lifecycle,
    Custom,
}

pub const MAX_ERROR_FRAMES: usize = 64;
pub const MAX_SYMBOL_COORDINATE: u32 = 16_777_215;
pub const MAX_SYMBOL_LINE: u32 = 99_999;

/// Explicit build artifact identity and zero-based JavaScript UTF-16 position.
/// No URL, local path, source text, or caller-selected release is accepted.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorFrame {
    pub artifact_id: Option<String>,
    pub architecture: Option<String>,
    pub generated_line: Option<u32>,
    pub generated_column: Option<u32>,
}
impl ErrorFrame {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self
            .artifact_id
            .as_ref()
            .is_some_and(|v| !symbol_identifier(v, 128))
            || self
                .architecture
                .as_ref()
                .is_some_and(|v| !symbol_identifier(v, 64))
            || self.generated_line.is_some_and(|v| v > MAX_SYMBOL_LINE)
            || self
                .generated_column
                .is_some_and(|v| v > MAX_SYMBOL_COORDINATE)
        {
            return Err("invalid error frame metadata");
        }
        Ok(())
    }
}
pub(crate) fn symbol_identifier(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"._-".contains(&v))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub id: String,
    pub kind: EventKind,
    pub wall_time_ms: u64,
    pub monotonic_ms: u64,
    pub name: String,
    #[serde(default)]
    pub attributes: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_frames: Option<Vec<ErrorFrame>>,
    pub trace_id: Option<String>,
    pub span_id: Option<String>,
}

impl Event {
    pub fn validate(&self) -> Result<(), &'static str> {
        if let Some(frames) = &self.error_frames {
            if !matches!(self.kind, EventKind::Error) || frames.len() > MAX_ERROR_FRAMES {
                return Err("error frames require an error event and at most 64 frames");
            }
            for frame in frames {
                frame.validate()?;
            }
        }
        if !valid_id(&self.id)
            || !safe_text(&self.name, 128)
            || self.wall_time_ms > MAX_TIMESTAMP_MS
            || self.monotonic_ms > 604_800_000
            || self.attributes.len() > 32
            || self.trace_id.as_ref().is_some_and(|id| !valid_id(id))
            || self
                .span_id
                .as_ref()
                .is_some_and(|id| !hex(id, 16) || !id.bytes().any(|b| b != b'0'))
            || (self.span_id.is_some() && self.trace_id.is_none())
        {
            return Err("invalid event identity or bounds");
        }
        for (key, value) in &self.attributes {
            if key.is_empty()
                || key.len() > 64
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                || sensitive_key(key)
                || !match value {
                    Value::Bool(_) => true,
                    Value::Number(number) => number.as_f64().is_some_and(f64::is_finite),
                    Value::String(text) => text.len() <= 1024 && !text.contains('\0'),
                    _ => false,
                }
            {
                return Err("invalid event attribute");
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventBatch {
    pub schema_version: u16,
    pub stream_id: String,
    pub epoch: u64,
    pub batch_id: String,
    pub first_sequence: u64,
    pub events: Vec<Event>,
}

impl EventBatch {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != SCHEMA_VERSION
            || !valid_id(&self.stream_id)
            || !valid_id(&self.batch_id)
            || self.events.is_empty()
            || self.events.len() > MAX_EVENTS
            || self
                .first_sequence
                .checked_add(self.events.len() as u64)
                .is_none()
        {
            return Err("invalid event batch");
        }
        let mut seen = std::collections::BTreeSet::new();
        for event in &self.events {
            event.validate()?;
            if !seen.insert(&event.id) {
                return Err("duplicate event ID within batch");
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    pub batch_id: String,
    pub first_sequence: u64,
    pub last_sequence: u64,
    pub duplicate: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StreamPosition {
    pub stream_id: String,
    pub epoch: u64,
}

impl StreamPosition {
    pub fn cursor(&self) -> String {
        format!("{}:{:020}", self.stream_id, self.epoch)
    }

    pub fn parse(cursor: &str) -> Option<Self> {
        if cursor.len() != 53 {
            return None;
        }
        let (stream_id, epoch) = cursor.split_once(':')?;
        let epoch = epoch.parse().ok()?;
        let position = Self {
            stream_id: stream_id.to_owned(),
            epoch,
        };
        (valid_id(stream_id) && position.cursor() == cursor).then_some(position)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct StreamView {
    pub stream_id: String,
    pub epoch: u64,
    pub next_sequence: u64,
    pub cursor: String,
}

pub fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

pub fn valid_id(value: &str) -> bool {
    hex(value, 32) && value.bytes().any(|byte| byte != b'0')
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn safe_text(value: &str, max_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= max_bytes && !value.chars().any(char::is_control)
}

pub fn sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "secret",
        "token",
        "cookie",
        "authorization",
        "clipboard",
        "request.body",
        "response.body",
    ]
    .iter()
    .any(|name| lower.contains(name))
}
