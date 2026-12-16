//! Behaviour that differs between Loki versions or that Loki adds at ingest:
//! the `service_name` stream label and `detected_level` structured metadata
//! (Loki 3's `discover_service_name` and `discover_log_levels`), and how a
//! parsed field that collides with structured metadata is named.

use serde::Deserialize;

use crate::model::{Label, Stream};

/// Fields Loki reads a level from, in its order.
const LEVEL_FIELDS: [&str; 9] = [
    "level", "LEVEL", "Level", "severity", "SEVERITY", "Severity", "lvl", "LVL", "Lvl",
];
const MAX_SCANNED_LINE_BYTES: usize = 64 << 10;

/// How a parsed field named like a structured-metadata field is returned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetadataCollision {
    /// `<name>_extracted`, as Loki 3.7 does.
    #[default]
    Suffix,
    /// The parsed value replaces the metadata field, as Loki 3.6 does.
    Replace,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LokiCompat {
    /// Add `detected_level` metadata to every event that has none.
    pub discover_log_levels: bool,
    /// Labels whose value becomes `service_name` when a stream has none, in
    /// order; `unknown_service` when none is present. Empty turns it off.
    /// Loki's default list is `service, app, application, app_name, name,
    /// app_kubernetes_io_name, container, container_name, k8s_container_name,
    /// component, workload, job, k8s_job_name`.
    pub discover_service_name: Vec<String>,
    pub metadata_collision: MetadataCollision,
}

impl LokiCompat {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.discover_service_name.len() > 32
            || self
                .discover_service_name
                .iter()
                .any(|name| !crate::model::valid_name(name))
        {
            return Err("loki_compat.discover_service_name needs at most 32 valid label names");
        }
        Ok(())
    }

    pub fn apply(&self, streams: &mut [Stream]) {
        self.apply_except(streams, &std::collections::BTreeSet::new());
    }

    /// As [`apply`](Self::apply), without discovering a service name for
    /// streams whose labels are in `named` (OTLP resources with
    /// `service.name`, which Loki leaves alone).
    pub fn apply_except(
        &self,
        streams: &mut [Stream],
        named: &std::collections::BTreeSet<Vec<Label>>,
    ) {
        for stream in streams {
            if !self.discover_service_name.is_empty()
                && !named.contains(&stream.labels)
                && !stream
                    .labels
                    .iter()
                    .any(|label| label.name == "service_name")
            {
                let value = self
                    .discover_service_name
                    .iter()
                    .find_map(|name| {
                        stream
                            .labels
                            .iter()
                            .find(|label| &label.name == name && !label.value.is_empty())
                    })
                    .map_or_else(|| "unknown_service".to_owned(), |label| label.value.clone());
                stream.labels.push(Label {
                    name: "service_name".into(),
                    value,
                });
                stream.labels.sort_by(|a, b| a.name.cmp(&b.name));
            }
            if !self.discover_log_levels {
                continue;
            }
            let from_labels = field(&stream.labels).map(str::to_owned);
            for event in &mut stream.events {
                if event
                    .metadata
                    .iter()
                    .any(|label| label.name == "detected_level")
                {
                    continue;
                }
                let level = from_labels
                    .clone()
                    .or_else(|| field(&event.metadata).map(str::to_owned))
                    .or_else(|| {
                        event
                            .metadata
                            .iter()
                            .find(|label| label.name == "severity_text")
                            .map(|label| label.value.clone())
                    })
                    .unwrap_or_else(|| from_line(&event.line).into());
                event.metadata.push(Label {
                    name: "detected_level".into(),
                    value: level,
                });
                event.metadata.sort_by(|a, b| a.name.cmp(&b.name));
            }
        }
    }
}

/// A level field among labels, used as written (Loki does not normalise it).
fn field(labels: &[Label]) -> Option<&str> {
    LEVEL_FIELDS.iter().find_map(|name| {
        labels
            .iter()
            .find(|label| label.name == *name && !label.value.is_empty())
            .map(|label| label.value.as_str())
    })
}

/// The level a JSON or logfmt line names, normalised as Loki does. As
/// observed on the hub's Loki 3.6: a JSON line without a level it knows and
/// a line that is not logfmt fall back to `from_words`; a logfmt line
/// without one is `unknown`.
fn from_line(line: &str) -> &'static str {
    if line.len() > MAX_SCANNED_LINE_BYTES {
        return "unknown";
    }
    if line.trim_start().starts_with('{') {
        let value = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(line)
            .ok()
            .and_then(|object| {
                LEVEL_FIELDS
                    .iter()
                    .find_map(|name| match object.get(*name) {
                        Some(serde_json::Value::String(value)) => Some(value.clone()),
                        _ => None,
                    })
            });
        return match value.as_deref().map(normalise) {
            Some(level) if level != "unknown" => level,
            _ => from_words(line),
        };
    }
    let pairs = logfmt_pairs(line);
    if pairs.is_empty() {
        return from_words(line);
    }
    LEVEL_FIELDS
        .iter()
        .find_map(|name| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| normalise(value))
        })
        .unwrap_or("unknown")
}

/// Loki 3's last resort (`detectLevelFromLogLine`) for a line without a
/// level field it knows: the first of these words the line contains. The
/// hub's SBOM lines carry no level and Loki marks some `debug` this way.
fn from_words(line: &str) -> &'static str {
    let any = |words: &[&str]| words.iter().any(|word| line.contains(word));
    if any(&["info:", "INFO:", "info", "INFO"]) {
        "info"
    } else if any(&["err:", "ERR:", "ERROR"]) {
        // Lower-case "error" and "warning" alone do not count: 47 hub SBOM
        // lines holding only "error" are `unknown` in Loki.
        "error"
    } else if any(&["warn:", "WARN:", "WARNING"]) {
        "warn"
    } else if any(&["CRITICAL:", "critical:"]) {
        "critical"
    } else if any(&["debug:", "DEBUG:", "debug", "DEBUG"]) {
        "debug"
    } else {
        "unknown"
    }
}

fn normalise(value: &str) -> &'static str {
    match value.to_ascii_lowercase().as_str() {
        "trace" | "trc" => "trace",
        "debug" | "dbg" => "debug",
        "info" | "inf" => "info",
        "warn" | "warning" | "wrn" => "warn",
        "error" | "err" => "error",
        "critical" | "crit" => "critical",
        "fatal" => "fatal",
        _ => "unknown",
    }
}

/// `key=value` and `key="quoted value"` pairs, enough to find a level.
fn logfmt_pairs(line: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut rest = line;
    while let Some(start) = rest.find(|c: char| !c.is_whitespace()) {
        rest = &rest[start..];
        let key_end = rest
            .find(|c: char| c == '=' || c.is_whitespace())
            .unwrap_or(rest.len());
        let key = &rest[..key_end];
        rest = &rest[key_end..];
        let Some(after) = rest.strip_prefix('=') else {
            continue;
        };
        let (value, tail) = if let Some(quoted) = after.strip_prefix('"') {
            let end = quoted.find('"').unwrap_or(quoted.len());
            (&quoted[..end], quoted.get(end + 1..).unwrap_or(""))
        } else {
            let end = after.find(char::is_whitespace).unwrap_or(after.len());
            (&after[..end], &after[end..])
        };
        pairs.push((key.to_owned(), value.to_owned()));
        rest = tail;
        if pairs.len() >= 64 {
            break;
        }
    }
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Event;

    fn label(name: &str, value: &str) -> Label {
        Label {
            name: name.into(),
            value: value.into(),
        }
    }

    fn detected(labels: Vec<Label>, line: &str, metadata: Vec<Label>) -> (Vec<Label>, String) {
        let mut streams = [Stream {
            labels,
            events: vec![Event {
                timestamp_ns: 1,
                line: line.into(),
                metadata,
            }],
        }];
        LokiCompat {
            discover_log_levels: true,
            discover_service_name: vec!["service".into(), "app".into(), "container".into()],
            ..LokiCompat::default()
        }
        .apply(&mut streams);
        let [stream] = streams;
        let level = stream.events[0]
            .metadata
            .iter()
            .find(|label| label.name == "detected_level")
            .unwrap()
            .value
            .clone();
        (stream.labels, level)
    }

    // Cases observed on Loki 3.6.2.
    #[test]
    fn levels_follow_loki() {
        for (labels, line, metadata, expected) in [
            (
                vec![label("app", "a"), label("level", "debug")],
                "level=warn",
                vec![],
                "debug",
            ),
            (
                vec![label("app", "a")],
                "x",
                vec![label("level", "Error")],
                "Error",
            ),
            (
                vec![label("app", "a")],
                "y",
                vec![label("severity_text", "warn")],
                "warn",
            ),
            (vec![label("app", "a")], "lvl=dbg x=1", vec![], "debug"),
            (
                vec![label("app", "a")],
                r#"{"severity":"WARNING","msg":"x"}"#,
                vec![],
                "warn",
            ),
            (
                vec![label("app", "a")],
                r#"msg="ERROR something failed""#,
                vec![],
                "unknown",
            ),
            // Hub SBOM lines (JSON, no level field), as Loki 3.6 marks them.
            (
                vec![label("app", "a")],
                r#"{"event":"sbom","packages":[["go","github.com/kylelemons/godebug","v1.1.0"]]}"#,
                vec![],
                "debug",
            ),
            (
                vec![label("app", "a")],
                r#"{"event":"sbom","packages":[["go","github.com/infobloxopen/go-trees","x"],["go","godebug","y"]]}"#,
                vec![],
                "info",
            ),
            (
                vec![label("app", "a")],
                r#"{"event":"sbom","packages":[["deb","liberr","1"],["go","otel/trace","2"]]}"#,
                vec![],
                "unknown",
            ),
            (
                vec![label("app", "a")],
                r#"{"event":"sbom","packages":[["go","github.com/pkg/errors","v0.9.1"]]}"#,
                vec![],
                "unknown",
            ),
            (
                vec![label("app", "a")],
                "something CRITICAL happened",
                vec![],
                "unknown",
            ),
            (
                vec![label("app", "a")],
                "trace id=1 level=I",
                vec![],
                "unknown",
            ),
        ] {
            assert_eq!(detected(labels, line, metadata).1, expected, "{line}");
        }
    }

    #[test]
    fn service_name_comes_from_the_first_listed_label() {
        let (labels, _) = detected(vec![label("container", "c")], "x", vec![]);
        assert!(labels.contains(&label("service_name", "c")));
        let (labels, _) = detected(vec![label("cluster", "k")], "x", vec![]);
        assert!(labels.contains(&label("service_name", "unknown_service")));
        let (labels, _) = detected(
            vec![label("service_name", "s"), label("app", "a")],
            "x",
            vec![],
        );
        assert_eq!(
            labels.iter().filter(|l| l.name == "service_name").count(),
            1
        );
    }
}
