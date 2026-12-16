use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use opentelemetry_proto::tonic::{
    collector::logs::v1::ExportLogsServiceRequest,
    common::v1::{AnyValue, KeyValue, any_value},
    logs::v1::LogRecord,
};
use prost::Message;
use serde::Deserialize;
use serde_json::{Number, Value};

use crate::model::{self, Error, Event, Label, Stream};

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Projection {
    pub indexed_resource_attributes: Vec<String>,
    /// `artemis` (default) or `loki`: Loki 3's `otlp_config` naming (see
    /// [`Mapping`]).
    pub mapping: Mapping,
    /// Log attributes whose key matches this regular expression (the whole
    /// key) are dropped, as Loki's `log_attributes` `action: drop` does.
    pub drop_log_attributes: Option<KeyPattern>,
}

/// How OTLP logs map onto stream labels and structured metadata.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mapping {
    /// Resource and scope attributes that are not indexed keep `resource_`
    /// and `scope_` prefixes; the observed time is `observed_time_unix_nano`.
    #[default]
    Artemis,
    /// As Loki 3.6 with `resource_attributes` `ignore_defaults: true` and
    /// every other attribute as structured metadata: names without prefixes
    /// (`k8s.pod.name` → `k8s_pod_name`), the observed time as
    /// `observed_timestamp`, structured metadata named like a stream label
    /// kept as `<name>_extracted`, and no `service_name` added: pair it with
    /// `loki_compat.discover_service_name`, which Loki runs on OTLP streams
    /// too, except for a resource that has `service.name`.
    Loki,
}

/// A regular expression matched against a whole attribute key.
#[derive(Clone, Debug)]
pub struct KeyPattern(regex::Regex);

impl<'de> Deserialize<'de> for KeyPattern {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let source = String::deserialize(deserializer)?;
        if source.len() > 256 {
            return Err(serde::de::Error::custom("pattern longer than 256 bytes"));
        }
        regex::RegexBuilder::new(&format!("^(?:{source})$"))
            .size_limit(1 << 16)
            .build()
            .map(KeyPattern)
            .map_err(serde::de::Error::custom)
    }
}

impl KeyPattern {
    pub fn matches(&self, key: &str) -> bool {
        self.0.is_match(key)
    }
}

impl Default for Projection {
    fn default() -> Self {
        Self {
            indexed_resource_attributes: vec![
                "service.name".into(),
                "service.namespace".into(),
                "deployment.environment.name".into(),
            ],
            mapping: Mapping::Artemis,
            drop_log_attributes: None,
        }
    }
}

impl Projection {
    pub fn validate(&self) -> Result<(), Error> {
        let names: BTreeSet<_> = self
            .indexed_resource_attributes
            .iter()
            .map(|name| label_name("", name))
            .collect();
        if self.indexed_resource_attributes.len() > 16
            || names.len() != self.indexed_resource_attributes.len()
            || self
                .indexed_resource_attributes
                .iter()
                .any(|name| name.is_empty() || name.len() > 256)
            || names
                .iter()
                .any(|name| !model::valid_name(name) || name.starts_with("__"))
            || self.indexed_resource_attributes.iter().any(|name| {
                !matches!(name.as_str(), "service.name" | "service_name")
                    && label_name("", name) == "service_name"
            })
        {
            return Err(Error::Invalid("indexed OTLP resource attributes"));
        }
        Ok(())
    }
}

pub struct Projected {
    pub streams: Vec<Stream>,
    /// Label sets of streams whose resource has `service.name` (Loki mapping
    /// only): Loki does not discover a `service_name` for them.
    pub named: BTreeSet<Vec<Label>>,
    pub ignored_dictionary_references: usize,
}

fn label_name(prefix: &str, key: &str) -> String {
    let mut name = String::from(prefix);
    if prefix.is_empty() && key.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        name.push('_');
    }
    name.extend(key.chars().map(|character| {
        if character.is_ascii_alphanumeric() || character == '_' {
            character
        } else {
            '_'
        }
    }));
    name
}

fn push_text(metadata: &mut Vec<Label>, name: &str, value: impl Into<String>) {
    let value = value.into();
    if !value.is_empty() {
        metadata.push(Label {
            name: name.into(),
            value,
        });
    }
}

fn push_integer(metadata: &mut Vec<Label>, name: &str, value: impl Into<i128>) {
    let value = value.into();
    if value != 0 {
        push_text(metadata, name, value.to_string());
    }
}

fn text(value: Value) -> String {
    match value {
        Value::String(string) => string,
        value => value.to_string(),
    }
}

fn id(value: &[u8], len: usize) -> Result<String, Error> {
    if value.is_empty() {
        return Ok(String::new());
    }
    if value.len() != len || value.iter().all(|byte| *byte == 0) {
        return Err(Error::Invalid("OTLP trace or span ID"));
    }
    Ok(value.iter().map(|byte| format!("{byte:02x}")).collect())
}

struct Decoder {
    nodes: usize,
    ignored: usize,
}

impl Decoder {
    fn map(
        &mut self,
        attributes: Vec<KeyValue>,
        depth: usize,
    ) -> Result<BTreeMap<String, Value>, Error> {
        if attributes.len() > model::MAX_METADATA_FIELDS {
            return Err(Error::Limit("OTLP attribute count"));
        }
        let mut output = BTreeMap::new();
        for attribute in attributes {
            if attribute.key_strindex != 0 {
                self.ignored += 1;
                if attribute.key.is_empty() {
                    continue;
                }
            }
            if attribute.key.is_empty() || attribute.key.len() > 256 {
                return Err(Error::Invalid("OTLP attribute key"));
            }
            let value = self.value(attribute.value, depth)?;
            if output.insert(attribute.key, value).is_some() {
                return Err(Error::Invalid("duplicate OTLP attribute key"));
            }
        }
        Ok(output)
    }

    fn value(&mut self, input: Option<AnyValue>, depth: usize) -> Result<Value, Error> {
        use any_value::Value as Any;
        self.nodes += 1;
        if depth > 8 || self.nodes > 32_768 {
            return Err(Error::Limit("OTLP value depth or nodes"));
        }
        match input.and_then(|value| value.value) {
            None => Ok(Value::Null),
            Some(Any::StringValue(value)) => Ok(Value::String(value)),
            Some(Any::BoolValue(value)) => Ok(Value::Bool(value)),
            Some(Any::IntValue(value)) => Ok(Value::Number(Number::from(value))),
            Some(Any::DoubleValue(value)) => Ok(Number::from_f64(value)
                .map_or_else(|| Value::String(value.to_string()), Value::Number)),
            Some(Any::BytesValue(value)) => Ok(Value::String(BASE64.encode(value))),
            Some(Any::ArrayValue(array)) => {
                if array.values.len() > model::MAX_METADATA_FIELDS {
                    return Err(Error::Limit("OTLP array entries"));
                }
                array
                    .values
                    .into_iter()
                    .map(|value| self.value(Some(value), depth + 1))
                    .collect::<Result<Vec<_>, _>>()
                    .map(Value::Array)
            }
            Some(Any::KvlistValue(list)) => self
                .map(list.values, depth + 1)
                .map(|map| Value::Object(map.into_iter().collect())),
            Some(Any::StringValueStrindex(_)) => {
                self.ignored += 1;
                Ok(Value::Null)
            }
        }
    }

    fn record(
        &mut self,
        record: LogRecord,
        inherited: &[Label],
        received_at_ns: u64,
        projection: &Projection,
    ) -> Result<Event, Error> {
        let timestamp_ns = if record.time_unix_nano != 0 {
            record.time_unix_nano
        } else if record.observed_time_unix_nano != 0 {
            record.observed_time_unix_nano
        } else {
            received_at_ns
        };
        if record.observed_time_unix_nano > model::MAX_TIME_NS {
            return Err(Error::Invalid(
                "observed timestamp outside signed nanoseconds",
            ));
        }
        let mut metadata = inherited.to_vec();
        let trace = id(&record.trace_id, 16)?;
        let span = id(&record.span_id, 8)?;
        if trace.is_empty() && !span.is_empty() {
            return Err(Error::Invalid("OTLP span ID requires a trace ID"));
        }
        push_text(&mut metadata, "trace_id", trace);
        push_text(&mut metadata, "span_id", span);
        push_text(&mut metadata, "severity_text", record.severity_text);
        push_text(&mut metadata, "event_name", record.event_name);
        push_integer(&mut metadata, "severity_number", record.severity_number);
        push_integer(
            &mut metadata,
            match projection.mapping {
                Mapping::Artemis => "observed_time_unix_nano",
                Mapping::Loki => "observed_timestamp",
            },
            record.observed_time_unix_nano,
        );
        push_integer(&mut metadata, "flags", record.flags);
        push_integer(
            &mut metadata,
            "dropped_attributes_count",
            record.dropped_attributes_count,
        );
        metadata.extend(
            self.map(record.attributes, 0)?
                .into_iter()
                .filter(|(key, _)| {
                    !projection
                        .drop_log_attributes
                        .as_ref()
                        .is_some_and(|pattern| pattern.matches(key))
                })
                .map(|(key, value)| Label {
                    name: label_name("", &key),
                    value: text(value),
                }),
        );
        let line = match self.value(record.body, 0)? {
            Value::Null => String::new(),
            value => text(value),
        };
        Ok(Event {
            timestamp_ns,
            line,
            metadata,
        })
    }
}

pub fn project(
    request: ExportLogsServiceRequest,
    received_at_ns: u64,
    projection: &Projection,
) -> Result<Projected, Error> {
    projection.validate()?;
    if request.resource_logs.len() > model::MAX_BATCH_STREAMS {
        return Err(Error::Limit("OTLP resource groups"));
    }
    let mut decoder = Decoder {
        nodes: 0,
        ignored: 0,
    };
    let mut streams = BTreeMap::<Vec<Label>, Vec<Event>>::new();
    let mut named = BTreeSet::new();
    let mut groups = 0;
    let mut events = 0;
    let mut bytes = 0usize;

    for resource_logs in request.resource_logs {
        let mut labels = Vec::new();
        let mut metadata = Vec::new();
        let mut has_service_name = false;
        push_text(
            &mut metadata,
            "resource_schema_url",
            resource_logs.schema_url,
        );
        if let Some(resource) = resource_logs.resource {
            push_integer(
                &mut metadata,
                "resource_dropped_attributes_count",
                resource.dropped_attributes_count,
            );
            if !resource.entity_refs.is_empty() {
                let references = serde_json::to_string(&resource.entity_refs)
                    .map_err(|_| Error::Invalid("resource entity references"))?;
                push_text(&mut metadata, "resource_entity_refs", references);
            }
            let attributes = decoder.map(resource.attributes, 0)?;
            has_service_name = attributes.contains_key("service.name");
            for (key, value) in attributes {
                // Loki drops a `service_name` attribute of a resource without
                // service.name: the stream gets a discovered name instead
                // (the Artemis Sensor's VM file logs show as unknown_service).
                if projection.mapping == Mapping::Loki && !has_service_name && key == "service_name"
                {
                    continue;
                }
                let value_is_indexable = value.as_str().is_some_and(|value| {
                    !value.is_empty() && value.len() <= model::MAX_LABEL_VALUE_BYTES
                });
                if value_is_indexable && projection.indexed_resource_attributes.contains(&key) {
                    labels.push(Label {
                        name: label_name("", &key),
                        value: text(value),
                    });
                } else {
                    let prefix = match projection.mapping {
                        Mapping::Artemis => "resource_",
                        Mapping::Loki => "",
                    };
                    metadata.push(Label {
                        name: label_name(prefix, &key),
                        value: text(value),
                    });
                }
            }
        }
        // The Loki mapping leaves service_name to `loki_compat`'s discovery
        // (which falls back to unknown_service), except for a resource with
        // service.name, which Loki neither discovers nor labels.
        let loki_named = projection.mapping == Mapping::Loki && has_service_name;
        if projection.mapping == Mapping::Artemis
            && !labels.iter().any(|label| label.name == "service_name")
        {
            labels.push(Label {
                name: "service_name".into(),
                value: "unknown_service".into(),
            });
        }
        model::canonical_stream_labels(&mut labels)?;
        if loki_named {
            named.insert(labels.clone());
        }
        for scope_logs in resource_logs.scope_logs {
            groups += 1;
            if groups > model::MAX_BATCH_STREAMS {
                return Err(Error::Limit("OTLP scope groups"));
            }
            let mut inherited = metadata.clone();
            push_text(&mut inherited, "scope_schema_url", scope_logs.schema_url);
            if let Some(scope) = scope_logs.scope {
                push_text(&mut inherited, "scope_name", scope.name);
                push_text(&mut inherited, "scope_version", scope.version);
                push_integer(
                    &mut inherited,
                    "scope_dropped_attributes_count",
                    scope.dropped_attributes_count,
                );
                inherited.extend(decoder.map(scope.attributes, 0)?.into_iter().map(
                    |(key, value)| Label {
                        name: label_name("scope_", &key),
                        value: text(value),
                    },
                ));
            }
            for record in scope_logs.log_records {
                events += 1;
                if events > model::MAX_BATCH_EVENTS {
                    return Err(Error::Limit("OTLP log records"));
                }
                let mut event = decoder.record(record, &inherited, received_at_ns, projection)?;
                if projection.mapping == Mapping::Loki {
                    // Loki keeps structured metadata that shares a stream
                    // label's name under `<name>_extracted`.
                    for entry in &mut event.metadata {
                        if labels.iter().any(|label| label.name == entry.name) {
                            entry.name.push_str("_extracted");
                        }
                    }
                }
                bytes = bytes.saturating_add(event.encoded_len());
                if bytes > model::MAX_BATCH_BYTES {
                    return Err(Error::Limit("projected OTLP event bytes"));
                }
                streams.entry(labels.clone()).or_default().push(event);
            }
        }
    }
    let streams = model::normalize(
        streams
            .into_iter()
            .map(|(labels, events)| Stream { labels, events })
            .collect(),
    )?;
    Ok(Projected {
        streams,
        named,
        ignored_dictionary_references: decoder.ignored,
    })
}
