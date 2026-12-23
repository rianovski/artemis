//! Encoded spans tested before they are decoded.
//!
//! A search or metrics query that no rollup answers reads every frame of its
//! window. Decoding a span costs far more than decompressing it: an hour of
//! one ingester took 16-50 s to answer a question about one service or one
//! connection, nearly all of it spent on spans the filters then refused
//! (2026-12-23). A `Sieve` refuses most of them from their encoded bytes:
//! times, name, kind and status are read in place, and a span whose bytes do
//! not contain an attribute's value cannot carry it. It never refuses a span
//! the filters accept; what it lets through is decoded and filtered as before.

use memchr::memmem::Finder;

use crate::{
    engine::{Filter, Operator, Scope, TagValue, entry_value, kind_name, status_name},
    model::Entry,
};

/// The fields of an encoded OTLP `Span` that are tested in place.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct RawSpan<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) trace: &'a [u8],
    pub(crate) name: &'a [u8],
    pub(crate) kind: i32,
    pub(crate) start: u64,
    pub(crate) end: u64,
    pub(crate) status: Option<i32>,
}

fn varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = bytes.split_first()?;
        *bytes = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(value);
        }
    }
    None
}

fn take<'a>(bytes: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
    let (taken, rest) = bytes.split_at_checked(count)?;
    *bytes = rest;
    Some(taken)
}

/// One field of a message: its number and, by wire type, its number or bytes.
enum Field<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

fn field<'a>(bytes: &mut &'a [u8]) -> Option<(u64, Field<'a>)> {
    let key = varint(bytes)?;
    let value = match key & 7 {
        0 => Field::Number(varint(bytes)?),
        1 => Field::Number(u64::from_le_bytes(take(bytes, 8)?.try_into().ok()?)),
        2 => {
            let length = usize::try_from(varint(bytes)?).ok()?;
            Field::Bytes(take(bytes, length)?)
        }
        5 => Field::Number(u64::from(u32::from_le_bytes(
            take(bytes, 4)?.try_into().ok()?,
        ))),
        _ => return None,
    };
    Some((key >> 3, value))
}

impl<'a> RawSpan<'a> {
    /// None for bytes that are not a span as this store writes them; the
    /// caller then decodes them and reports what is wrong.
    pub(crate) fn read(bytes: &'a [u8]) -> Option<Self> {
        let mut span = Self {
            bytes,
            ..Self::default()
        };
        let mut rest = bytes;
        while !rest.is_empty() {
            match field(&mut rest)? {
                (1, Field::Bytes(id)) => span.trace = id,
                (5, Field::Bytes(name)) => span.name = name,
                (6, Field::Number(kind)) => span.kind = kind as i32,
                (7, Field::Number(start)) => span.start = start,
                (8, Field::Number(end)) => span.end = end,
                (15, Field::Bytes(mut status)) => {
                    let mut code = 0;
                    while !status.is_empty() {
                        if let (3, Field::Number(number)) = field(&mut status)? {
                            code = number as i32;
                        }
                    }
                    span.status = Some(code);
                }
                _ => {}
            }
        }
        Some(span)
    }
}

/// One condition as it can be told from an encoded span.
enum Test<'f> {
    Any(Vec<Test<'f>>),
    All(Vec<Test<'f>>),
    /// Decided by the span's context.
    Resource(&'f Filter),
    /// Decided by the fields of `RawSpan`.
    Intrinsic(&'f Filter),
    /// The span holds one of these byte strings, or the filter fails.
    Holds(Vec<Finder<'static>>),
    /// Told only from the decoded span.
    Open,
}

fn holds(needle: Vec<u8>) -> Finder<'static> {
    Finder::new(&needle).into_owned()
}

/// An `AnyValue`'s integer, and the same number as a double: filters compare
/// the two as equal.
fn number_needles(value: i64) -> Vec<Finder<'static>> {
    let mut int = vec![0x18];
    let mut rest = value as u64;
    while rest >= 0x80 {
        int.push(rest as u8 | 0x80);
        rest >>= 7;
    }
    int.push(rest as u8);
    let mut double = vec![0x21];
    double.extend((value as f64).to_le_bytes());
    vec![holds(int), holds(double)]
}

impl<'f> Test<'f> {
    fn new(filter: &'f Filter) -> Self {
        if filter.ancestors.is_some() {
            return Self::Open;
        }
        if !filter.any.is_empty() {
            return Self::Any(filter.any.iter().map(Self::new).collect());
        }
        if !filter.all.is_empty() {
            return Self::All(filter.all.iter().map(Self::new).collect());
        }
        match (filter.scope, filter.operator, &filter.value) {
            (Scope::Resource, _, _) => Self::Resource(filter),
            (Scope::Intrinsic, Operator::Equal, TagValue::String(text))
                if filter.key == "statusMessage" && !text.is_empty() =>
            {
                Self::Holds(vec![holds(text.as_bytes().to_vec())])
            }
            (Scope::Intrinsic, _, _) => match filter.key.as_str() {
                "name" | "duration" | "status" | "kind" => Self::Intrinsic(filter),
                _ => Self::Open,
            },
            (Scope::Span, Operator::Missing, _) => Self::Open,
            (Scope::Span, Operator::Equal, TagValue::String(text)) if !text.is_empty() => {
                Self::Holds(vec![holds(text.as_bytes().to_vec())])
            }
            // -0.0 is another way to write 0.
            (Scope::Span, Operator::Equal, TagValue::Int(value)) if *value != 0 => {
                Self::Holds(number_needles(*value))
            }
            // Every other operator needs the attribute to be there.
            (Scope::Span, _, _) => Self::Holds(vec![holds(filter.key.as_bytes().to_vec())]),
        }
    }

    fn may(&self, span: &RawSpan, context: &Entry) -> bool {
        match self {
            Self::Any(tests) => tests.iter().any(|test| test.may(span, context)),
            Self::All(tests) => tests.iter().all(|test| test.may(span, context)),
            Self::Resource(filter) => {
                filter.accepts(entry_value(context, Scope::Resource, &filter.key))
            }
            Self::Intrinsic(filter) => filter.accepts(Some(match filter.key.as_str() {
                "name" => match std::str::from_utf8(span.name) {
                    Ok(name) => TagValue::String(name.into()),
                    Err(_) => return true,
                },
                "duration" => match span.end.checked_sub(span.start) {
                    Some(duration) => TagValue::Duration(duration),
                    None => return true,
                },
                "status" => TagValue::Status(status_name(span.status)),
                _ => TagValue::Kind(kind_name(span.kind)),
            })),
            Self::Holds(needles) => needles
                .iter()
                .any(|needle| needle.find(span.bytes).is_some()),
            Self::Open => true,
        }
    }
}

/// The filters of one selector, and the time a span must overlap.
pub(crate) struct Sieve<'f> {
    context: Vec<&'f Filter>,
    tests: Vec<Test<'f>>,
    window: (u64, u64),
}

impl<'f> Sieve<'f> {
    pub(crate) fn new(filters: &'f [Filter], window: (u64, u64)) -> Self {
        let (context, rest): (Vec<_>, Vec<_>) =
            filters.iter().partition(|filter| filter.resource_only());
        Self {
            context,
            tests: rest.into_iter().map(Test::new).collect(),
            window,
        }
    }

    /// Whether any span of `context` can pass: decided once per context.
    pub(crate) fn takes_context(&self, context: &Entry) -> bool {
        self.context.iter().all(|filter| filter.matches(context))
    }

    /// Whether a span whose context passed can.
    pub(crate) fn may(&self, span: &RawSpan, context: &Entry) -> bool {
        span.start <= self.window.1
            && span.end >= self.window.0
            && self.tests.iter().all(|test| test.may(span, context))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use opentelemetry_proto::tonic::{
        common::v1::{AnyValue, KeyValue, any_value::Value},
        resource::v1::Resource,
        trace::v1::{Span, Status},
    };
    use prost::Message;

    use super::*;
    use crate::model::{Context, SharedContext};

    fn attribute(key: &str, value: Value) -> KeyValue {
        KeyValue {
            key: key.into(),
            value: Some(AnyValue { value: Some(value) }),
            ..Default::default()
        }
    }

    fn values() -> Vec<Value> {
        vec![
            Value::StringValue(String::new()),
            Value::StringValue("a".into()),
            Value::StringValue("10.0.0.1:443-10.0.0.2:5123".into()),
            Value::StringValue("GET /api/content/".into()),
            Value::IntValue(0),
            Value::IntValue(5),
            Value::IntValue(-5),
            Value::IntValue(300),
            Value::IntValue(182_022_754),
            Value::IntValue(i64::MAX),
            Value::DoubleValue(0.0),
            Value::DoubleValue(-0.0),
            Value::DoubleValue(5.0),
            Value::DoubleValue(300.5),
            Value::BoolValue(true),
            Value::BoolValue(false),
        ]
    }

    /// Spans with every type of value under `key`, half of them with `other`.
    pub(crate) fn entries(key: &str, other: &str) -> Vec<Entry> {
        let mut out = Vec::new();
        for (n, value) in values().into_iter().enumerate() {
            for (kind, code, message) in [
                (0, None, ""),
                (2, Some(0), ""),
                (3, Some(2), "timed out"),
                (5, Some(1), ""),
            ] {
                let mut attributes = vec![attribute(key, value.clone())];
                if n % 2 == 0 {
                    attributes.push(attribute(other, Value::StringValue("k".into())));
                }
                let context = Context {
                    resource: Some(Resource {
                        attributes: vec![attribute(
                            "service.name",
                            Value::StringValue(if n % 3 == 0 { "web" } else { "api" }.into()),
                        )],
                        ..Default::default()
                    }),
                    ..Default::default()
                };
                out.push(Entry {
                    context: Arc::new(SharedContext {
                        encoded: context.encode_to_vec(),
                        value: context,
                    }),
                    span: Span {
                        trace_id: vec![n as u8 + 1; 16],
                        span_id: vec![kind as u8 + 1; 8],
                        name: ["GET /api/content/", "", "naïve"][n % 3].into(),
                        kind,
                        start_time_unix_nano: 1_000 + n as u64,
                        end_time_unix_nano: 1_000 + n as u64 * 2,
                        attributes,
                        status: code.map(|code| Status {
                            code,
                            message: message.into(),
                        }),
                        ..Default::default()
                    },
                    trace_id: [n as u8 + 1; 16],
                    span_id: [kind as u8 + 1; 8],
                    charge: 0,
                });
            }
        }
        out
    }

    /// Every operator over them.
    pub(crate) fn filters(key: &str, other: &str) -> Vec<Filter> {
        let names = [key, other, "absent"];
        let operators = [
            Operator::Equal,
            Operator::NotEqual,
            Operator::Exists,
            Operator::Missing,
            Operator::Less,
            Operator::LessEqual,
            Operator::Greater,
            Operator::GreaterEqual,
        ];
        let wanted: Vec<TagValue<'static>> = values()
            .into_iter()
            .map(|value| match value {
                Value::StringValue(text) => TagValue::String(text.into()),
                Value::IntValue(int) => TagValue::Int(int),
                Value::DoubleValue(float) => TagValue::Float(float),
                Value::BoolValue(bool) => TagValue::Bool(bool),
                _ => unreachable!(),
            })
            .collect();
        let mut out = Vec::new();
        for operator in operators {
            for key in names {
                for value in &wanted {
                    out.push(Filter::new(Scope::Span, key, operator, value.clone()));
                }
            }
            for (key, value) in [
                ("name", TagValue::String("GET /api/content/".into())),
                ("name", TagValue::String("".into())),
                ("statusMessage", TagValue::String("timed out".into())),
                ("statusMessage", TagValue::String("".into())),
                ("duration", TagValue::Duration(5)),
                ("status", TagValue::Status("error")),
                ("status", TagValue::Status("unset")),
                ("kind", TagValue::Kind("server")),
                ("kind", TagValue::Kind("unspecified")),
                ("nothing", TagValue::String("x".into())),
            ] {
                out.push(Filter::new(Scope::Intrinsic, key, operator, value));
            }
            out.push(Filter::new(
                Scope::Resource,
                "service.name",
                operator,
                TagValue::String("web".into()),
            ));
        }
        let pattern = Arc::new(regex::Regex::new("^(?i:get .*|a)$").unwrap());
        for operator in [Operator::Match, Operator::NotMatch] {
            for (scope, key) in [(Scope::Span, key), (Scope::Intrinsic, "name")] {
                let mut filter = Filter::new(scope, key, operator, TagValue::String("".into()));
                filter.pattern = Some(Arc::clone(&pattern));
                out.push(filter);
            }
        }
        out
    }

    /// `single`, each alone, in pairs and in `||` and `&&` groups.
    pub(crate) fn cases(single: &[Filter]) -> Vec<Vec<Filter>> {
        let mut cases: Vec<Vec<Filter>> = single.iter().map(|f| vec![f.clone()]).collect();
        for (n, filter) in single.iter().enumerate() {
            let other = &single[(n * 7 + 3) % single.len()];
            let group = |any: Vec<Filter>, all: Vec<Filter>| {
                let mut filter =
                    Filter::new(Scope::Span, "", Operator::Equal, TagValue::Bool(true));
                filter.any = any;
                filter.all = all;
                filter
            };
            cases.push(vec![filter.clone(), other.clone()]);
            cases.push(vec![group(vec![filter.clone(), other.clone()], vec![])]);
            cases.push(vec![group(
                vec![
                    group(vec![], vec![filter.clone(), other.clone()]),
                    single[n / 2].clone(),
                ],
                vec![],
            )]);
        }
        cases
    }

    /// Every operator over every type of value, alone and in `||` and `&&`
    /// groups: what the filters accept is never refused.
    #[test]
    fn a_span_the_filters_accept_is_never_refused() {
        let entries = entries("k", "other");
        let cases = cases(&filters("k", "other"));
        let (mut accepted, mut refused) = (0, 0);
        for case in &cases {
            for window in [(0, u64::MAX), (1_004, 1_010)] {
                let sieve = Sieve::new(case, window);
                for entry in &entries {
                    let bytes = entry.span.encode_to_vec();
                    let raw = RawSpan::read(&bytes).unwrap();
                    let may = sieve.takes_context(entry) && sieve.may(&raw, entry);
                    let matches = entry.span.start_time_unix_nano <= window.1
                        && entry.span.end_time_unix_nano >= window.0
                        && case.iter().all(|filter| filter.matches(entry));
                    assert!(may || !matches, "{case:?} refused {:?}", entry.span);
                    accepted += usize::from(matches);
                    refused += usize::from(!may);
                }
            }
        }
        assert!(accepted > 1_000 && refused > 10_000, "{accepted} {refused}");
    }

    #[test]
    fn a_span_is_read_in_place() {
        for entry in entries("k", "other") {
            let bytes = entry.span.encode_to_vec();
            let raw = RawSpan::read(&bytes).unwrap();
            assert_eq!(raw.trace, entry.trace_id);
            assert_eq!(raw.name, entry.span.name.as_bytes());
            assert_eq!(raw.kind, entry.span.kind);
            assert_eq!(raw.start, entry.span.start_time_unix_nano);
            assert_eq!(raw.end, entry.span.end_time_unix_nano);
            assert_eq!(raw.status, entry.span.status.map(|status| status.code));
            for cut in 1..bytes.len() {
                // A torn span is read short or not at all, never past its end.
                let _ = RawSpan::read(&bytes[..cut]);
            }
        }
        assert_eq!(RawSpan::read(&[0x0b]), None);
        assert_eq!(RawSpan::read(&[0x0a, 0xff, 0xff, 0xff, 0xff, 0xff]), None);
    }
}
