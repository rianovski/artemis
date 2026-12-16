use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{MAX_TIMESTAMP_MS, valid_id};

pub const MAX_DECODED_BYTES: usize = 1_048_576;
pub const MAX_COMPRESSED_BYTES: usize = 262_144;
pub const MAX_EVENTS: usize = 512;
pub const MAX_CHUNKS_PER_SESSION: u64 = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    #[serde(rename = "rrweb@2.2.2")]
    Rrweb222,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapReason {
    QueueLimit,
    Background,
    CaptureRestart,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayBatch {
    pub schema_version: u16,
    pub codec: Codec,
    pub privacy_policy_version: u16,
    pub stream_id: String,
    pub epoch: u64,
    pub batch_id: String,
    pub first_sequence: u64,
    pub checkpoint: bool,
    pub checkpoint_sequence: u64,
    pub gap_reason: Option<GapReason>,
    pub events: Vec<Value>,
}

impl ReplayBatch {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != 1
            || self.privacy_policy_version != 1
            || !valid_id(&self.stream_id)
            || !valid_id(&self.batch_id)
            || self.events.is_empty()
            || self.events.len() > MAX_EVENTS
            || self
                .first_sequence
                .checked_add(self.events.len() as u64)
                .is_none()
            || self.checkpoint_sequence > self.first_sequence
            || (self.checkpoint && self.checkpoint_sequence != self.first_sequence)
            || (!self.checkpoint && self.gap_reason.is_some())
        {
            return Err("invalid replay envelope");
        }
        let mut nodes = 0;
        let mut snapshot = false;
        let mut incremental = false;
        for event in &self.events {
            validate_json(event, 0, &mut nodes)?;
            let event = event.as_object().ok_or("invalid rrweb event")?;
            if event
                .keys()
                .any(|k| !["type", "data", "timestamp"].contains(&k.as_str()))
                || !event
                    .get("timestamp")
                    .and_then(Value::as_u64)
                    .is_some_and(|v| v <= MAX_TIMESTAMP_MS)
                || !event.get("data").is_some_and(Value::is_object)
            {
                return Err("invalid rrweb event fields");
            }
            match event.get("type").and_then(Value::as_u64) {
                Some(0 | 1 | 4) => {}
                Some(2) if self.checkpoint && !snapshot && !incremental => {
                    if !event["data"].get("node").is_some_and(Value::is_object) {
                        return Err("checkpoint has no snapshot");
                    }
                    snapshot = true;
                }
                Some(3) if !self.checkpoint || snapshot => incremental = true,
                _ => return Err("unsupported rrweb event or checkpoint ordering"),
            }
        }
        if self.checkpoint != snapshot {
            return Err("checkpoint declaration mismatch");
        }
        Ok(())
    }
}

fn validate_json(value: &Value, depth: usize, nodes: &mut usize) -> Result<(), &'static str> {
    *nodes += 1;
    if depth > 48 || *nodes > 65_536 {
        return Err("replay JSON complexity limit");
    }
    match value {
        Value::String(s) if s.len() > 16_384 || s.contains('\0') => Err("replay string limit"),
        Value::Array(items) => {
            for item in items {
                validate_json(item, depth + 1, nodes)?;
            }
            Ok(())
        }
        Value::Object(items) => {
            if items.len() > 64 || items.keys().any(|k| k.len() > 128 || k.contains('\0')) {
                return Err("replay object limit");
            }
            for item in items.values() {
                validate_json(item, depth + 1, nodes)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chunk {
    pub blob_id: String,
    pub batch_id: String,
    pub stream_id: String,
    pub epoch: u64,
    pub codec: Codec,
    pub privacy_policy_version: u16,
    pub first_sequence: u64,
    pub last_sequence: u64,
    pub checkpoint: bool,
    pub checkpoint_sequence: u64,
    pub gap_from_sequence: Option<u64>,
    pub gap_reason: Option<GapReason>,
    pub received_at_ms: u64,
    pub compressed_bytes: usize,
    pub decoded_bytes: usize,
    pub sha256: String,
    pub compressed_sha256: String,
}

impl Chunk {
    pub fn cursor(&self) -> String {
        format!(
            "{}:{:020}:{:020}",
            self.stream_id, self.epoch, self.first_sequence
        )
    }
}

pub fn valid_cursor(cursor: &str) -> bool {
    let parts: Vec<_> = cursor.split(':').collect();
    parts.len() == 3
        && valid_id(parts[0])
        && parts[1..]
            .iter()
            .all(|s| s.len() == 20 && s.parse::<u64>().is_ok_and(|n| format!("{n:020}") == *s))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayReceipt {
    pub chunk: Chunk,
    pub duplicate: bool,
}

#[derive(Serialize)]
pub struct ReplayPage {
    pub chunks: Vec<Chunk>,
    pub next_cursor: Option<String>,
    pub complete: bool,
}
