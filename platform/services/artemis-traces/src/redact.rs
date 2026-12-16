//! Redaction of spans before they are stored or counted, as the hub's
//! collector does it (`otelcol.processor.transform "sanitize"` in
//! `alloy.apm`): resource attributes dropped by name, span attributes dropped
//! by a key pattern, and patterns replaced inside chosen string values. A
//! rule touches only string values, as OTTL's `replace_pattern` does.

use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    common::v1::{AnyValue, KeyValue, any_value::Value},
};
use regex::Regex;
use serde::Deserialize;

const MAX_RULES: usize = 64;
const MAX_NAMES: usize = 64;
const MAX_PATTERN_BYTES: usize = 1024;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RedactConfig {
    /// Resource attributes removed by exact name.
    pub drop_resource_attributes: Vec<String>,
    /// Span attributes whose key matches this pattern are removed.
    pub drop_span_attributes_matching: Option<String>,
    /// Pattern replacements, applied in order.
    pub replace: Vec<ReplaceRule>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplaceRule {
    pub target: Target,
    /// The attribute key; not used for `status_message`.
    #[serde(default)]
    pub attribute: Option<String>,
    pub pattern: String,
    /// `$1` / `${1}` name capture groups, as in OTTL.
    pub replacement: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    SpanAttribute,
    EventAttribute,
    StatusMessage,
}

impl RedactConfig {
    pub fn enabled(&self) -> bool {
        !self.drop_resource_attributes.is_empty()
            || self.drop_span_attributes_matching.is_some()
            || !self.replace.is_empty()
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        Redactor::new(self).map(|_| ())
    }
}

struct Compiled {
    target: Target,
    attribute: Option<String>,
    pattern: Regex,
    replacement: String,
}

pub struct Redactor {
    drop_resource: Vec<String>,
    drop_span: Option<Regex>,
    rules: Vec<Compiled>,
}

fn compile(pattern: &str) -> Result<Regex, &'static str> {
    if pattern.is_empty() || pattern.len() > MAX_PATTERN_BYTES {
        return Err("redact pattern must be 1..1024 bytes");
    }
    Regex::new(pattern).map_err(|_| "redact pattern does not compile")
}

impl Redactor {
    pub fn new(config: &RedactConfig) -> Result<Self, &'static str> {
        if config.drop_resource_attributes.len() > MAX_NAMES || config.replace.len() > MAX_RULES {
            return Err("too many redact rules");
        }
        if config.drop_resource_attributes.iter().any(String::is_empty) {
            return Err("redact attribute names must not be empty");
        }
        let drop_span = config
            .drop_span_attributes_matching
            .as_deref()
            .map(compile)
            .transpose()?;
        let mut rules = Vec::with_capacity(config.replace.len());
        for rule in &config.replace {
            let attribute = match (rule.target, &rule.attribute) {
                (Target::StatusMessage, None) => None,
                (Target::StatusMessage, Some(_)) => {
                    return Err("redact status_message rules take no attribute");
                }
                (_, Some(name)) if !name.is_empty() => Some(name.clone()),
                _ => return Err("redact attribute rules need an attribute"),
            };
            rules.push(Compiled {
                target: rule.target,
                attribute,
                pattern: compile(&rule.pattern)?,
                replacement: rule.replacement.clone(),
            });
        }
        Ok(Self {
            drop_resource: config.drop_resource_attributes.clone(),
            drop_span,
            rules,
        })
    }

    /// Redacts the request in place; returns how many values changed.
    pub fn apply(&self, request: &mut ExportTraceServiceRequest) -> u64 {
        let mut changed = 0u64;
        for resource_spans in &mut request.resource_spans {
            if let Some(resource) = &mut resource_spans.resource {
                let before = resource.attributes.len();
                resource
                    .attributes
                    .retain(|kv| !self.drop_resource.contains(&kv.key));
                changed += (before - resource.attributes.len()) as u64;
            }
            for scope_spans in &mut resource_spans.scope_spans {
                for span in &mut scope_spans.spans {
                    if let Some(drop) = &self.drop_span {
                        let before = span.attributes.len();
                        span.attributes.retain(|kv| !drop.is_match(&kv.key));
                        changed += (before - span.attributes.len()) as u64;
                    }
                    for rule in &self.rules {
                        match rule.target {
                            Target::SpanAttribute => {
                                changed += replace_in(&mut span.attributes, rule);
                            }
                            Target::EventAttribute => {
                                for event in &mut span.events {
                                    changed += replace_in(&mut event.attributes, rule);
                                }
                            }
                            Target::StatusMessage => {
                                if let Some(status) = &mut span.status {
                                    changed += replace_string(&mut status.message, rule);
                                }
                            }
                        }
                    }
                }
            }
        }
        changed
    }
}

fn replace_in(attributes: &mut [KeyValue], rule: &Compiled) -> u64 {
    let Some(name) = &rule.attribute else {
        return 0;
    };
    let mut changed = 0;
    for kv in attributes.iter_mut().filter(|kv| kv.key == *name) {
        if let Some(AnyValue {
            value: Some(Value::StringValue(text)),
        }) = &mut kv.value
        {
            changed += replace_string(text, rule);
        }
    }
    changed
}

fn replace_string(text: &mut String, rule: &Compiled) -> u64 {
    let replaced = rule.pattern.replace_all(text, rule.replacement.as_str());
    if replaced == text.as_str() {
        return 0;
    }
    *text = replaced.into_owned();
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry_proto::tonic::{
        resource::v1::Resource,
        trace::v1::{ResourceSpans, ScopeSpans, Span, Status, span::Event},
    };

    const SECRET: &str = r#"(?i)(bearer\s+|password[=: ]+|passwd[=: ]+|token[=: ]+|secret[=: ]+|api[_-]?key[=: ]+)[^\s,;"']+"#;

    fn hub() -> RedactConfig {
        let rule =
            |target, attribute: Option<&str>, pattern: &str, replacement: &str| ReplaceRule {
                target,
                attribute: attribute.map(str::to_owned),
                pattern: pattern.into(),
                replacement: replacement.into(),
            };
        RedactConfig {
            drop_resource_attributes: vec![
                "process.command_args".into(),
                "process.command_line".into(),
            ],
            drop_span_attributes_matching: Some(
                "(?i).*(authorization|cookie|password|passwd|secret|token|api[_.-]?key).*".into(),
            ),
            replace: vec![
                rule(
                    Target::SpanAttribute,
                    Some("db.query.text"),
                    "'[^']*'",
                    "'?'",
                ),
                rule(
                    Target::SpanAttribute,
                    Some("db.query.text"),
                    r"\b[0-9]+\b",
                    "?",
                ),
                rule(Target::SpanAttribute, Some("url.full"), "=([^&#]*)", "=?"),
                rule(Target::StatusMessage, None, SECRET, "${1}[REDACTED]"),
                rule(
                    Target::EventAttribute,
                    Some("exception.message"),
                    SECRET,
                    "${1}[REDACTED]",
                ),
            ],
        }
    }

    fn kv(key: &str, value: &str) -> KeyValue {
        KeyValue {
            key: key.into(),
            value: Some(AnyValue {
                value: Some(Value::StringValue(value.into())),
            }),
            ..Default::default()
        }
    }

    fn text(attributes: &[KeyValue], key: &str) -> Option<String> {
        attributes.iter().find(|kv| kv.key == key).and_then(|kv| {
            match kv.value.as_ref()?.value.as_ref()? {
                Value::StringValue(s) => Some(s.clone()),
                _ => None,
            }
        })
    }

    #[test]
    fn hub_rules_remove_and_mask_secrets() {
        let mut request = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(Resource {
                    attributes: vec![
                        kv("service.name", "orders"),
                        kv("process.command_line", "x --password=p"),
                    ],
                    ..Default::default()
                }),
                scope_spans: vec![ScopeSpans {
                    spans: vec![Span {
                        attributes: vec![
                            kv("http.request.header.authorization", "Bearer abc"),
                            kv("app.api_key", "k"),
                            kv(
                                "db.query.text",
                                "select * from t where id = 42 and name = 'bob'",
                            ),
                            kv("url.full", "https://x/p?a=1&b=two#frag"),
                            kv("http.route", "/p"),
                        ],
                        status: Some(Status {
                            message: "checkout failed token=abc123, Bearer xyz".into(),
                            code: 2,
                        }),
                        events: vec![Event {
                            attributes: vec![kv("exception.message", "password: hunter2")],
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        };
        let changed = Redactor::new(&hub()).unwrap().apply(&mut request);
        let rs = &request.resource_spans[0];
        let span = &rs.scope_spans[0].spans[0];
        assert_eq!(rs.resource.as_ref().unwrap().attributes.len(), 1);
        assert_eq!(span.attributes.len(), 3);
        assert_eq!(
            text(&span.attributes, "db.query.text").unwrap(),
            "select * from t where id = ? and name = '?'"
        );
        assert_eq!(
            text(&span.attributes, "url.full").unwrap(),
            "https://x/p?a=?&b=?#frag"
        );
        assert_eq!(text(&span.attributes, "http.route").unwrap(), "/p");
        assert_eq!(
            span.status.as_ref().unwrap().message,
            "checkout failed token=[REDACTED], Bearer [REDACTED]"
        );
        assert_eq!(
            text(&span.events[0].attributes, "exception.message").unwrap(),
            "password: [REDACTED]"
        );
        // resource, two span keys, two query rules, url, status, event
        assert_eq!(changed, 1 + 2 + 2 + 1 + 1 + 1);
    }

    #[test]
    fn settings_are_checked() {
        assert!(!RedactConfig::default().enabled());
        assert!(hub().enabled());
        assert!(hub().validate().is_ok());
        let mut bad = hub();
        bad.replace[0].pattern = "(".into();
        assert!(bad.validate().is_err());
        let mut bad = hub();
        bad.replace[0].attribute = None;
        assert!(bad.validate().is_err());
        let mut bad = hub();
        bad.replace[3].attribute = Some("x".into());
        assert!(bad.validate().is_err());
    }
}
