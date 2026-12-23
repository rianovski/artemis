use std::{collections::BTreeMap, fmt};

use prost::Message;
use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, Visitor},
};

use crate::query;

/// Wire, decoded and journal-record bytes of one push. Room for a few lines
/// at `MAX_LINE_BYTES`: the hub's RUM events reach 200 KB and its RUM tee
/// forwards pushes past 4 MiB decoded (2026-11-30).
pub const MAX_BATCH_BYTES: usize = 16 << 20;
pub const MAX_BATCH_EVENTS: usize = 4096;
pub const MAX_BATCH_STREAMS: usize = 256;
pub const MAX_STREAM_LABELS: usize = 32;
pub const MAX_METADATA_FIELDS: usize = 64;
/// Loki's default `max_line_size` (256 KB).
pub const MAX_LINE_BYTES: usize = 256 << 10;
pub const MAX_NAME_BYTES: usize = 128;
pub const MAX_LABEL_VALUE_BYTES: usize = 512;
pub const MAX_METADATA_VALUE_BYTES: usize = 4096;
pub const HOUR_NS: u64 = 3_600_000_000_000;
pub const MAX_TIME_NS: u64 = i64::MAX as u64;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid log data: {0}")]
    Invalid(&'static str),
    #[error("log input limit: {0}")]
    Limit(&'static str),
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Message)]
pub struct Label {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    pub value: String,
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct Event {
    #[prost(uint64, tag = "1")]
    pub timestamp_ns: u64,
    #[prost(string, tag = "2")]
    pub line: String,
    #[prost(message, repeated, tag = "3")]
    pub metadata: Vec<Label>,
}

#[derive(Clone, PartialEq, Eq, Message)]
pub struct Stream {
    #[prost(message, repeated, tag = "1")]
    pub labels: Vec<Label>,
    #[prost(message, repeated, tag = "2")]
    pub events: Vec<Event>,
}

pub fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= MAX_NAME_BYTES
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub fn label_value<'a>(labels: &'a [Label], name: &str) -> &'a str {
    find_label(labels, name).unwrap_or("")
}

pub(crate) fn find_label<'a>(labels: &'a [Label], name: &str) -> Option<&'a str> {
    labels
        .binary_search_by(|label| label.name.as_str().cmp(name))
        .ok()
        .map(|index| labels[index].value.as_str())
}

/// The marker a pipeline's parsed labels carry for a stream label or
/// structured metadata a `drop` or `keep` stage removed (`\0name`: it
/// sorts before every valid name and is never one).
pub(crate) fn dropped(name: &str) -> String {
    format!("\0{name}")
}

/// Whether a pipeline removed `name` (its parsed labels carry the marker).
pub(crate) fn was_dropped(parsed: &[Label], name: &str) -> bool {
    parsed
        .iter()
        .take_while(|label| label.name.starts_with('\0'))
        .any(|label| &label.name[1..] == name)
}

/// `labels` without those a pipeline removed.
pub(crate) fn without_dropped(labels: &[Label], parsed: &[Label]) -> Vec<Label> {
    labels
        .iter()
        .filter(|label| !was_dropped(parsed, &label.name))
        .cloned()
        .collect()
}

/// A pipeline's parsed labels without its removal markers.
pub(crate) fn parsed_only(parsed: &[Label]) -> &[Label] {
    let markers = parsed
        .iter()
        .take_while(|label| label.name.starts_with('\0'))
        .count();
    &parsed[markers..]
}

fn canonical_labels(labels: &mut [Label], stream: bool) -> Result<(), Error> {
    let (count, value_bytes) = if stream {
        (MAX_STREAM_LABELS, MAX_LABEL_VALUE_BYTES)
    } else {
        (MAX_METADATA_FIELDS, MAX_METADATA_VALUE_BYTES)
    };
    if labels.len() > count || labels.iter().any(|label| label.value.len() > value_bytes) {
        return Err(Error::Limit("label count or bytes"));
    }
    if labels
        .iter()
        .any(|label| !valid_name(&label.name) || (stream && label.name.starts_with("__")))
    {
        return Err(Error::Invalid("label name"));
    }
    labels.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    if labels.windows(2).any(|pair| pair[0].name == pair[1].name) {
        return Err(Error::Invalid("duplicate label name"));
    }
    Ok(())
}

pub fn canonical_stream_labels(labels: &mut [Label]) -> Result<(), Error> {
    if labels.is_empty() {
        return Err(Error::Invalid("empty stream label set"));
    }
    canonical_labels(labels, true)
}

pub fn normalize(streams: Vec<Stream>) -> Result<Vec<Stream>, Error> {
    if streams.len() > MAX_BATCH_STREAMS {
        return Err(Error::Limit("batch streams"));
    }
    let mut total = 0usize;
    let mut bytes = 0usize;
    let mut merged = BTreeMap::<Vec<Label>, Vec<Event>>::new();
    for mut stream in streams {
        total = total.saturating_add(stream.events.len());
        if total > MAX_BATCH_EVENTS {
            return Err(Error::Limit("batch events"));
        }
        canonical_stream_labels(&mut stream.labels)?;
        for event in &mut stream.events {
            if !(1..=MAX_TIME_NS).contains(&event.timestamp_ns) {
                return Err(Error::Invalid(
                    "timestamp outside positive signed nanoseconds",
                ));
            }
            if event.line.len() > MAX_LINE_BYTES {
                return Err(Error::Limit("log line bytes"));
            }
            canonical_labels(&mut event.metadata, false)?;
        }
        bytes = bytes.saturating_add(stream.encoded_len());
        if bytes > MAX_BATCH_BYTES {
            return Err(Error::Limit("normalized log bytes"));
        }
        if !stream.events.is_empty() {
            merged
                .entry(stream.labels)
                .or_default()
                .append(&mut stream.events);
        }
    }
    Ok(merged
        .into_iter()
        .map(|(labels, events)| Stream { labels, events })
        .collect())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonPush {
    streams: Vec<JsonStream>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JsonStream {
    stream: JsonLabels,
    values: Vec<JsonEntry>,
}

#[derive(Deserialize)]
struct JsonEntry(String, String, #[serde(default)] Option<JsonLabels>);

struct JsonLabels(Vec<Label>);
impl<'de> Deserialize<'de> for JsonLabels {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct LabelsVisitor;
        impl<'de> Visitor<'de> for LabelsVisitor {
            type Value = JsonLabels;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object of string labels")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut labels = Vec::new();
                while let Some((name, value)) = map.next_entry::<String, String>()? {
                    if labels.len() == MAX_METADATA_FIELDS {
                        return Err(de::Error::custom("too many labels"));
                    }
                    labels.push(Label { name, value });
                }
                Ok(JsonLabels(labels))
            }
        }
        deserializer.deserialize_map(LabelsVisitor)
    }
}

pub fn decode_json(body: &[u8]) -> Result<Vec<Stream>, Error> {
    if body.len() > MAX_BATCH_BYTES {
        return Err(Error::Limit("JSON bytes"));
    }
    let push: JsonPush =
        serde_json::from_slice(body).map_err(|_| Error::Invalid("Loki push JSON"))?;
    let streams = push
        .streams
        .into_iter()
        .map(|stream| {
            let events = stream
                .values
                .into_iter()
                .map(|JsonEntry(time, line, metadata)| {
                    if time.is_empty() || !time.bytes().all(|byte| byte.is_ascii_digit()) {
                        return Err(Error::Invalid(
                            "Loki timestamp must be a decimal nanosecond string",
                        ));
                    }
                    let timestamp_ns =
                        time.parse().map_err(|_| Error::Invalid("Loki timestamp"))?;
                    Ok(Event {
                        timestamp_ns,
                        line,
                        metadata: metadata.map_or_else(Vec::new, |value| value.0),
                    })
                })
                .collect::<Result<Vec<_>, Error>>()?;
            Ok(Stream {
                labels: stream.stream.0,
                events,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    normalize(streams)
}

#[derive(Clone, PartialEq, Message)]
struct PushRequest {
    #[prost(message, repeated, tag = "1")]
    streams: Vec<PushStream>,
}
#[derive(Clone, PartialEq, Message)]
struct PushStream {
    #[prost(string, tag = "1")]
    labels: String,
    #[prost(message, repeated, tag = "2")]
    entries: Vec<PushEntry>,
}
#[derive(Clone, PartialEq, Message)]
struct PushEntry {
    #[prost(message, optional, tag = "1")]
    timestamp: Option<PushTimestamp>,
    #[prost(string, tag = "2")]
    line: String,
    #[prost(message, repeated, tag = "3")]
    metadata: Vec<Label>,
    #[prost(message, repeated, tag = "4")]
    parsed: Vec<Label>,
}
#[derive(Clone, Copy, PartialEq, Message)]
struct PushTimestamp {
    #[prost(int64, tag = "1")]
    seconds: i64,
    #[prost(int32, tag = "2")]
    nanos: i32,
}

pub fn decode_snappy(body: &[u8]) -> Result<Vec<Stream>, Error> {
    if body.len() > MAX_BATCH_BYTES {
        return Err(Error::Limit("compressed protobuf bytes"));
    }
    let length =
        snap::raw::decompress_len(body).map_err(|_| Error::Invalid("Loki Snappy header"))?;
    if length > MAX_BATCH_BYTES {
        return Err(Error::Limit("decoded protobuf bytes"));
    }
    let protobuf = snap::raw::Decoder::new()
        .decompress_vec(body)
        .map_err(|_| Error::Invalid("Loki Snappy payload"))?;
    let push = PushRequest::decode(protobuf.as_slice())
        .map_err(|_| Error::Invalid("Loki push protobuf"))?;
    let streams = push
        .streams
        .into_iter()
        .map(|stream| {
            let labels = query::stream_labels(&stream.labels)
                .map_err(|_| Error::Invalid("Loki stream labels"))?;
            let events = stream
                .entries
                .into_iter()
                .map(|entry| {
                    if !entry.parsed.is_empty() {
                        return Err(Error::Invalid("parsed labels are a query output field"));
                    }
                    let timestamp = entry
                        .timestamp
                        .ok_or(Error::Invalid("missing Loki timestamp"))?;
                    if timestamp.seconds < 0 || !(0..1_000_000_000).contains(&timestamp.nanos) {
                        return Err(Error::Invalid("Loki timestamp components"));
                    }
                    let timestamp_ns = timestamp
                        .seconds
                        .checked_mul(1_000_000_000)
                        .and_then(|seconds| seconds.checked_add(i64::from(timestamp.nanos)))
                        .ok_or(Error::Invalid("Loki timestamp overflow"))?
                        as u64;
                    Ok(Event {
                        timestamp_ns,
                        line: entry.line,
                        metadata: entry.metadata,
                    })
                })
                .collect::<Result<Vec<_>, Error>>()?;
            Ok(Stream { labels, events })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    normalize(streams)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(lines: &[usize]) -> Vec<Stream> {
        vec![Stream {
            labels: vec![Label {
                name: "service_name".into(),
                value: "rum".into(),
            }],
            events: lines
                .iter()
                .enumerate()
                .map(|(i, len)| Event {
                    timestamp_ns: i as u64 + 1,
                    line: "x".repeat(*len),
                    metadata: vec![],
                })
                .collect(),
        }]
    }

    #[test]
    fn lines_up_to_lokis_size_are_accepted() {
        // The hub's RUM events reach 200 KB; a push carries several.
        assert!(normalize(push(&[205_042, 120_000, 90_000, 5_885])).is_ok());
        assert!(normalize(push(&[MAX_LINE_BYTES])).is_ok());
        assert!(matches!(
            normalize(push(&[MAX_LINE_BYTES + 1])),
            Err(Error::Limit("log line bytes"))
        ));
        assert!(matches!(
            normalize(push(&[MAX_LINE_BYTES; 65])),
            Err(Error::Limit("normalized log bytes"))
        ));
    }
}
