use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value},
    resource::v1::Resource,
    trace::v1::{ResourceSpans, ScopeSpans, Span},
};
use prost::Message;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid trace data: {0}")]
    Invalid(&'static str),
    #[error("trace resource limit: {0}")]
    Limit(&'static str),
}

pub type TraceId = [u8; 16];
pub type SpanId = [u8; 8];

pub fn id<const N: usize>(bytes: &[u8]) -> Result<[u8; N], Error> {
    let value: [u8; N] = bytes
        .try_into()
        .map_err(|_| Error::Invalid("identifier length"))?;
    if value.iter().all(|byte| *byte == 0) {
        return Err(Error::Invalid("zero identifier"));
    }
    Ok(value)
}

pub fn trace_id(source: &str) -> Result<TraceId, Error> {
    if source.len() != 32 || !source.is_ascii() {
        return Err(Error::Invalid("trace ID requires 32 hex digits"));
    }
    let mut bytes = [0; 16];
    for (index, chunk) in source.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        bytes[index] = ((chunk[0] as char)
            .to_digit(16)
            .ok_or(Error::Invalid("trace ID hex"))?
            * 16
            + (chunk[1] as char)
                .to_digit(16)
                .ok_or(Error::Invalid("trace ID hex"))?) as u8;
    }
    id(&bytes)
}

#[derive(Clone, PartialEq, Message)]
pub struct Context {
    #[prost(message, optional, tag = "1")]
    pub resource: Option<Resource>,
    #[prost(message, optional, tag = "2")]
    pub scope: Option<InstrumentationScope>,
    #[prost(string, tag = "3")]
    pub resource_schema_url: String,
    #[prost(string, tag = "4")]
    pub scope_schema_url: String,
}

pub struct SharedContext {
    pub value: Context,
    pub encoded: Vec<u8>,
}

#[derive(Clone)]
pub struct Entry {
    pub context: Arc<SharedContext>,
    pub span: Span,
    pub trace_id: TraceId,
    pub span_id: SpanId,
    pub charge: usize,
}

pub struct Normalized {
    pub entries: Vec<Entry>,
    pub ignored_profile_references: usize,
    /// String attribute values and status messages cut to their limit, as
    /// Tempo does, instead of refusing the whole batch.
    pub truncated_values: usize,
}

#[derive(Default)]
struct Budget {
    /// Stored records (`normalize_stored`) skip the per-request totals.
    unbounded: bool,
    nodes: usize,
    encoded: usize,
    charge: usize,
    ignored: usize,
    truncated: usize,
}

impl Budget {
    fn node(&mut self) -> Result<(), Error> {
        self.nodes += 1;
        if !self.unbounded && self.nodes > 1_048_576 {
            return Err(Error::Limit("attribute node count"));
        }
        Ok(())
    }
    fn encoded(&mut self, bytes: usize) -> Result<(), Error> {
        self.encoded += bytes;
        if !self.unbounded && self.encoded > 33_554_432 {
            return Err(Error::Limit("canonical construction bytes"));
        }
        Ok(())
    }
    fn charge(&mut self, bytes: usize) -> Result<(), Error> {
        self.charge += bytes;
        if !self.unbounded && self.charge > 268_435_456 {
            return Err(Error::Limit("canonical construction accounting"));
        }
        Ok(())
    }
}

/// Cuts `value` to at most `max` bytes on a character boundary; returns
/// whether it was cut.
fn truncate(value: &mut String, max: usize) -> bool {
    if value.len() <= max {
        return false;
    }
    let mut end = max;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    true
}

fn string(value: &str, max: usize) -> Result<usize, Error> {
    if value.len() > max {
        return Err(Error::Limit("string length"));
    }
    Ok(32 + value.len())
}

fn value(value: &mut AnyValue, depth: usize, budget: &mut Budget) -> Result<usize, Error> {
    if depth > 8 {
        return Err(Error::Limit("attribute depth"));
    }
    budget.node()?;
    let extra = match &mut value.value {
        Some(any_value::Value::StringValue(value)) => {
            if truncate(value, 4096) {
                budget.truncated += 1;
            }
            string(value, 4096)?
        }
        Some(any_value::Value::BytesValue(value)) => {
            if value.len() > 4096 {
                return Err(Error::Limit("byte attribute length"));
            }
            value.len()
        }
        Some(any_value::Value::ArrayValue(array)) => {
            if array.values.len() > 128 {
                return Err(Error::Limit("array length"));
            }
            let mut cost = 0;
            for child in &mut array.values {
                cost += self::value(child, depth + 1, budget)?;
            }
            cost
        }
        Some(any_value::Value::KvlistValue(list)) => {
            attributes(&mut list.values, depth + 1, budget)?
        }
        Some(any_value::Value::StringValueStrindex(_)) => {
            budget.ignored += 1;
            value.value = None;
            0
        }
        _ => 0,
    };
    Ok(64 + extra)
}

fn attributes(
    attrs: &mut Vec<KeyValue>,
    depth: usize,
    budget: &mut Budget,
) -> Result<usize, Error> {
    if depth > 8 || attrs.len() > 128 {
        return Err(Error::Limit("attribute depth/count"));
    }
    let mut charge = 0;
    for attr in attrs.iter_mut() {
        budget.node()?;
        if attr.key_strindex != 0 {
            budget.ignored += 1;
            if attr.key.is_empty() {
                continue;
            }
            attr.key_strindex = 0;
        }
        charge += 128 + string(&attr.key, 256)?;
        if let Some(child) = &mut attr.value {
            charge += value(child, depth, budget)?;
        }
    }
    attrs.retain(|attr| !(attr.key.is_empty() && attr.key_strindex != 0));
    // Stable: of repeated keys the last one sent stays, as Tempo keeps it,
    // instead of refusing the whole request (the hub sends a few).
    attrs.sort_by(|a, b| a.key.cmp(&b.key));
    let mut index = attrs.len();
    while index > 1 {
        index -= 1;
        if attrs[index - 1].key == attrs[index].key {
            attrs.remove(index - 1);
        }
    }
    Ok(charge)
}

fn resource(resource: &mut Resource, budget: &mut Budget) -> Result<usize, Error> {
    let mut charge = attributes(&mut resource.attributes, 0, budget)?;
    if resource.entity_refs.len() > 16 {
        return Err(Error::Limit("entity reference count"));
    }
    let known: BTreeSet<_> = resource
        .attributes
        .iter()
        .map(|attr| attr.key.as_str())
        .collect();
    for entity in &mut resource.entity_refs {
        charge += 256 + string(&entity.schema_url, 1024)? + string(&entity.r#type, 256)?;
        if entity.r#type.is_empty() || entity.id_keys.is_empty() {
            return Err(Error::Invalid("entity type/identity keys"));
        }
        for keys in [&mut entity.id_keys, &mut entity.description_keys] {
            if keys.len() > 32 {
                return Err(Error::Limit("entity key count"));
            }
            keys.sort();
            if keys.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err(Error::Invalid("duplicate entity key"));
            }
            for key in keys.iter() {
                charge += string(key, 256)?;
                if !known.contains(key.as_str()) {
                    return Err(Error::Invalid("entity key has no resource attribute"));
                }
            }
        }
    }
    resource
        .entity_refs
        .sort_by_cached_key(Message::encode_to_vec);
    if resource.encoded_len() > 65_536 {
        return Err(Error::Limit("resource bytes"));
    }
    Ok(charge)
}

fn validate_span(span: &mut Span, budget: &mut Budget) -> Result<usize, Error> {
    id::<16>(&span.trace_id)?;
    id::<8>(&span.span_id)?;
    if !span.parent_span_id.is_empty() {
        id::<8>(&span.parent_span_id)?;
    }
    if span.start_time_unix_nano == 0 || span.end_time_unix_nano < span.start_time_unix_nano {
        return Err(Error::Invalid("span time range"));
    }
    let mut charge = 512
        + string(&span.name, 1024)?
        + string(&span.trace_state, 512)?
        + attributes(&mut span.attributes, 0, budget)?;
    if span.events.len() > 128 || span.links.len() > 128 {
        return Err(Error::Limit("span event/link count"));
    }
    if let Some(status) = &mut span.status {
        if truncate(&mut status.message, 4096) {
            budget.truncated += 1;
        }
        charge += string(&status.message, 4096)?;
    }
    for event in &mut span.events {
        charge += 128 + string(&event.name, 1024)? + attributes(&mut event.attributes, 0, budget)?;
    }
    for link in &mut span.links {
        id::<16>(&link.trace_id)?;
        id::<8>(&link.span_id)?;
        charge +=
            256 + string(&link.trace_state, 512)? + attributes(&mut link.attributes, 0, budget)?;
    }
    if span.encoded_len() > 65_536 {
        return Err(Error::Limit("span bytes"));
    }
    Ok(charge)
}

pub fn normalize(request: ExportTraceServiceRequest) -> Result<Normalized, Error> {
    normalize_with(request, false)
}

/// `normalize` for a record the store wrote itself: every span is checked
/// as on ingest, but the per-request totals (resources, scopes, spans,
/// bytes) are not, because a checkpoint packs up to its record limit, past
/// what one request may carry.
pub fn normalize_stored(request: ExportTraceServiceRequest) -> Result<Normalized, Error> {
    normalize_with(request, true)
}

fn normalize_with(
    mut request: ExportTraceServiceRequest,
    unbounded: bool,
) -> Result<Normalized, Error> {
    if !unbounded && request.resource_spans.len() > 256 {
        return Err(Error::Limit("resource count"));
    }
    let mut budget = Budget {
        unbounded,
        ..Budget::default()
    };
    let mut entries = Vec::new();
    let mut scopes = 0;
    for resource_spans in &mut request.resource_spans {
        let mut resource_charge = 512 + string(&resource_spans.schema_url, 1024)?;
        if let Some(value) = &mut resource_spans.resource {
            resource_charge += resource(value, &mut budget)?;
        }
        for scope_spans in &mut resource_spans.scope_spans {
            scopes += 1;
            if !unbounded && scopes > 256 {
                return Err(Error::Limit("scope count"));
            }
            let mut context_charge = resource_charge + 512 + string(&scope_spans.schema_url, 1024)?;
            if let Some(scope) = &mut scope_spans.scope {
                context_charge += string(&scope.name, 256)?
                    + string(&scope.version, 256)?
                    + attributes(&mut scope.attributes, 0, &mut budget)?;
                if scope.encoded_len() > 16_384 {
                    return Err(Error::Limit("scope bytes"));
                }
            }
            let context = Context {
                resource: resource_spans.resource.clone(),
                scope: scope_spans.scope.clone(),
                resource_schema_url: resource_spans.schema_url.clone(),
                scope_schema_url: scope_spans.schema_url.clone(),
            };
            let encoded = context.encode_to_vec();
            budget.encoded(encoded.len())?;
            let context = Arc::new(SharedContext {
                value: context,
                encoded,
            });
            for mut span in std::mem::take(&mut scope_spans.spans) {
                if !unbounded && entries.len() >= 4096 {
                    return Err(Error::Limit("batch span count"));
                }
                let charge = validate_span(&mut span, &mut budget)? + context_charge;
                budget.encoded(span.encoded_len())?;
                budget.charge(charge)?;
                entries.push(Entry {
                    trace_id: id(&span.trace_id)?,
                    span_id: id(&span.span_id)?,
                    span,
                    context: Arc::clone(&context),
                    charge,
                });
            }
        }
    }
    Ok(Normalized {
        entries,
        ignored_profile_references: budget.ignored,
        truncated_values: budget.truncated,
    })
}

pub fn pack<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> ExportTraceServiceRequest {
    let mut groups: BTreeMap<&[u8], (&Context, Vec<Span>)> = BTreeMap::new();
    for entry in entries {
        groups
            .entry(&entry.context.encoded)
            .or_insert_with(|| (&entry.context.value, Vec::new()))
            .1
            .push(entry.span.clone());
    }
    ExportTraceServiceRequest {
        resource_spans: groups
            .into_values()
            .map(|(context, spans)| ResourceSpans {
                resource: context.resource.clone(),
                schema_url: context.resource_schema_url.clone(),
                scope_spans: vec![ScopeSpans {
                    scope: context.scope.clone(),
                    schema_url: context.scope_schema_url.clone(),
                    spans,
                }],
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string_attr(key: &str, value: &str) -> KeyValue {
        KeyValue {
            key: key.into(),
            value: Some(AnyValue {
                value: Some(any_value::Value::StringValue(value.into())),
            }),
            ..Default::default()
        }
    }

    fn request(spans: Vec<Span>) -> ExportTraceServiceRequest {
        ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(Resource {
                    attributes: vec![string_attr("service.name", "api")],
                    ..Default::default()
                }),
                scope_spans: vec![ScopeSpans {
                    spans,
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }
    }

    fn span(n: u8, attributes: Vec<KeyValue>) -> Span {
        Span {
            trace_id: vec![1; 16],
            span_id: vec![n.max(1); 8],
            name: "GET".into(),
            start_time_unix_nano: 1_000,
            end_time_unix_nano: 2_000,
            attributes,
            ..Default::default()
        }
    }

    #[test]
    fn a_repeated_attribute_key_keeps_the_last_value() {
        let normalized = normalize(request(vec![span(
            1,
            vec![
                string_attr("http.route", "/a"),
                string_attr("db.system", "pg"),
                string_attr("http.route", "/b"),
            ],
        )]))
        .unwrap();
        let attrs = &normalized.entries[0].span.attributes;
        assert_eq!(attrs.len(), 2);
        let route = attrs.iter().find(|a| a.key == "http.route").unwrap();
        assert_eq!(
            route.value.as_ref().unwrap().value,
            Some(any_value::Value::StringValue("/b".into()))
        );
    }

    #[test]
    fn a_large_batch_is_not_refused_on_attribute_totals() {
        // 4000 spans with 20 attributes each: 80k attribute nodes, past
        // the old 32k cap, well inside a 16 MiB batch.
        let spans = (0..4000u32)
            .map(|i| {
                let mut s = span(
                    1,
                    (0..20)
                        .map(|k| string_attr(&format!("k{k}"), "v"))
                        .collect(),
                );
                s.span_id = (i as u64 + 1).to_be_bytes().to_vec();
                s
            })
            .collect();
        assert_eq!(normalize(request(spans)).unwrap().entries.len(), 4000);
    }
}
