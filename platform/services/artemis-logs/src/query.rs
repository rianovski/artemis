use std::collections::BTreeSet;

use regex::{Regex, RegexBuilder};
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::value::RawValue;

use crate::{
    model::{self, Event, Label},
    parsers::{Extracted, Logfmt},
};

const MAX_QUERY_BYTES: usize = 8192;
const MAX_MATCHERS: usize = 32;
const MAX_FILTERS: usize = 16;
const MAX_REGEX_BYTES: usize = 1024;
const MAX_JSON_DEPTH: usize = 16;
pub(crate) const MAX_PARSED_FIELDS: usize = 64;
pub(crate) const PARSER_QUERY_BYTES: usize = 64 << 20;

#[derive(Debug, thiserror::Error)]
#[error("invalid LogQL subset: {0}")]
pub struct Error(pub(crate) &'static str);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Backward,
}

#[derive(Debug)]
enum Predicate {
    Equal(String),
    Regex(Regex),
}
impl Predicate {
    fn matches(&self, value: &str) -> bool {
        match self {
            Self::Equal(expected) => value == expected,
            Self::Regex(regex) => regex.is_match(value),
        }
    }
}

#[derive(Debug)]
struct LabelMatcher {
    name: String,
    predicate: Predicate,
    negate: bool,
}

#[derive(Debug)]
enum LinePredicate {
    Contains(String),
    Regex(Regex),
}

#[derive(Debug)]
struct LineFilter {
    predicate: LinePredicate,
    negate: bool,
}

/// A label filter stage: matchers and numeric comparisons combined with
/// `and` (or `,`), `or` and parentheses.
#[derive(Debug)]
enum LabelExpr {
    Matcher(LabelMatcher),
    Numeric {
        name: String,
        operator: Comparison,
        value: f64,
    },
    And(Vec<LabelExpr>),
    Or(Vec<LabelExpr>),
}

#[derive(Clone, Copy, Debug)]
enum Comparison {
    Equal,
    NotEqual,
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
}

impl LabelExpr {
    /// Loki's label filter semantics: a numeric comparison drops the line
    /// when the label is absent and keeps it with `__error__="LabelFilterErr"`
    /// when the value is not a number.
    fn keep(&self, lookup: &dyn Fn(&str) -> Option<String>, error: &mut bool) -> bool {
        match self {
            Self::Matcher(matcher) => {
                let value = lookup(&matcher.name).unwrap_or_default();
                matcher.predicate.matches(&value) != matcher.negate
            }
            Self::Numeric {
                name,
                operator,
                value,
            } => {
                let Some(found) = lookup(name) else {
                    return false;
                };
                let Ok(found) = found.trim().parse::<f64>() else {
                    *error = true;
                    return true;
                };
                match operator {
                    Comparison::Equal => found == *value,
                    Comparison::NotEqual => found != *value,
                    Comparison::Greater => found > *value,
                    Comparison::GreaterEqual => found >= *value,
                    Comparison::Less => found < *value,
                    Comparison::LessEqual => found <= *value,
                }
            }
            Self::And(parts) => parts.iter().all(|part| part.keep(lookup, error)),
            Self::Or(parts) => parts.iter().any(|part| part.keep(lookup, error)),
        }
    }
}

#[derive(Debug)]
enum Filter {
    Line(LineFilter),
    Field(LabelExpr),
    Json,
    Logfmt(Logfmt),
    Regexp(Regex),
    /// `| unwrap name`: the sample value of a range aggregation.
    Unwrap(String),
    /// `| line_format "…"`: the line becomes the rendered template
    /// (`crate::template`). Artemis Insight lists web replay segments with it.
    LineFormat(crate::template::Template),
    /// `| label_format a="…", b=c`: sets `a` to a rendered template and
    /// renames `c` to `b`.
    LabelFormat(Vec<(String, LabelSource)>),
    /// `| drop a, b="v"`: removes `a`, and `b` when its value matches.
    Drop(Vec<Pick>),
    /// `| keep a, b="v"`: removes every label but `a`, and `b` when its
    /// value matches.
    Keep(Vec<Pick>),
}

/// A label a `drop` or `keep` stage names, with the matcher its value must
/// meet, if any.
#[derive(Debug)]
struct Pick {
    name: String,
    matcher: Option<LabelMatcher>,
}

impl Pick {
    fn picks(&self, name: &str, value: Option<&str>) -> bool {
        self.name == name
            && self.matcher.as_ref().is_none_or(|matcher| {
                matcher.predicate.matches(value.unwrap_or_default()) != matcher.negate
            })
    }
}

#[derive(Debug)]
enum LabelSource {
    Template(crate::template::Template),
    Rename(String),
}

/// An event's labels after the pipeline, and its `unwrap` value if any.
pub(crate) type Sample = (Vec<Label>, Option<f64>);

#[derive(Debug)]
pub struct Query {
    matchers: Vec<LabelMatcher>,
    filters: Vec<Filter>,
}
impl Query {
    pub fn parse(source: &str) -> Result<Self, Error> {
        let mut parser = Parser::new(source)?;
        let (query, _) = Self::parse_stream(&mut parser, false)?;
        if !parser.finished() {
            return Err(Error("unexpected log expression suffix"));
        }
        Ok(query)
    }

    fn parse_stream(parser: &mut Parser<'_>, metric: bool) -> Result<(Self, Option<u64>), Error> {
        parser.require("{")?;
        let mut matchers = Vec::new();
        while !parser.consume("}") {
            if matchers.len() == MAX_MATCHERS {
                return Err(Error("too many label matchers"));
            }
            matchers.push(parser.matcher()?);
            if parser.consume("}") {
                break;
            }
            parser.require(",")?;
        }
        if !matchers
            .iter()
            .any(|matcher| matcher.predicate.matches("") == matcher.negate)
        {
            return Err(Error(
                "a selector must contain a matcher that excludes the empty string",
            ));
        }
        let window = if metric { parser.window()? } else { None };
        let mut filters = Vec::new();
        while !parser.finished() && !parser.starts_with("[") && !parser.starts_with(")") {
            if filters.len() == MAX_FILTERS {
                return Err(Error("too many pipeline filters"));
            }
            let operation = parser.operation(&[
                ("|=", false, false),
                ("|~", false, true),
                ("!=", true, false),
                ("!~", true, true),
            ]);
            if let Some((negate, regex)) = operation {
                let value = parser.literal()?;
                let predicate = if regex {
                    LinePredicate::Regex(compile(&value, false)?)
                } else {
                    LinePredicate::Contains(value)
                };
                filters.push(Filter::Line(LineFilter { predicate, negate }));
            } else {
                parser.require("|")?;
                if parser.starts_with("(") {
                    filters.push(Filter::Field(parser.label_or(None)?));
                    continue;
                }
                let name = parser.name()?;
                let stage = match name.as_str() {
                    "json" if !parser.has_matcher_operator() => {
                        if filters.iter().any(|stage| matches!(stage, Filter::Json)) {
                            return Err(Error("only one JSON parser stage is supported"));
                        }
                        Filter::Json
                    }
                    "logfmt" if !parser.has_matcher_operator() => Filter::Logfmt(parser.logfmt()?),
                    "line_format" if !parser.has_matcher_operator() => {
                        Filter::LineFormat(crate::template::Template::parse(&parser.literal()?)?)
                    }
                    "label_format" if !parser.has_matcher_operator() => {
                        let mut formats = Vec::new();
                        loop {
                            let target = parser.name()?;
                            if target.starts_with("__") || formats.len() == MAX_PARSED_FIELDS {
                                return Err(Error("invalid label_format target"));
                            }
                            parser.require("=")?;
                            let trimmed = parser.tail.trim_start();
                            let source = if trimmed.starts_with(['"', '`']) {
                                LabelSource::Template(crate::template::Template::parse(
                                    &parser.literal()?,
                                )?)
                            } else {
                                LabelSource::Rename(parser.name()?)
                            };
                            formats.push((target, source));
                            if !parser.consume(",") {
                                break;
                            }
                        }
                        Filter::LabelFormat(formats)
                    }
                    stage @ ("drop" | "keep") if !parser.has_matcher_operator() => {
                        let mut picks = Vec::new();
                        loop {
                            if picks.len() == MAX_PARSED_FIELDS {
                                return Err(Error("too many drop or keep labels"));
                            }
                            let name = parser.name()?;
                            let matcher = if parser.tail.trim_start().starts_with(['=', '!']) {
                                Some(parser.named_matcher(name.clone())?)
                            } else {
                                None
                            };
                            picks.push(Pick { name, matcher });
                            if !parser.consume(",") {
                                break;
                            }
                        }
                        if stage == "drop" {
                            Filter::Drop(picks)
                        } else {
                            Filter::Keep(picks)
                        }
                    }
                    "unwrap" if metric && !parser.has_matcher_operator() => {
                        if filters
                            .iter()
                            .any(|stage| matches!(stage, Filter::Unwrap(_)))
                        {
                            return Err(Error("only one unwrap stage is supported"));
                        }
                        Filter::Unwrap(parser.name()?)
                    }
                    "regexp" if !parser.has_matcher_operator() => {
                        let regex = compile(&parser.literal()?, false)?;
                        let mut names = regex.capture_names().flatten();
                        if names.clone().next().is_none()
                            || names.clone().count() > MAX_PARSED_FIELDS
                            || names.any(|name| !model::valid_name(name) || name.starts_with("__"))
                        {
                            return Err(Error("regexp requires 1 to 64 valid named captures"));
                        }
                        Filter::Regexp(regex)
                    }
                    _ => Filter::Field(parser.label_or(Some(name))?),
                };
                filters.push(stage);
            }
        }
        Ok((Self { matchers, filters }, window))
    }

    pub(crate) fn exact_labels(&self) -> impl Iterator<Item = (&str, &str)> {
        self.matchers
            .iter()
            .filter_map(|matcher| match &matcher.predicate {
                Predicate::Equal(value) if !matcher.negate && !value.is_empty() => {
                    Some((matcher.name.as_str(), value.as_str()))
                }
                _ => None,
            })
    }

    /// The label names the stream selector names, in order, once each.
    pub(crate) fn matcher_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for matcher in &self.matchers {
            if !names.contains(&matcher.name) {
                names.push(matcher.name.clone());
            }
        }
        names
    }

    pub fn matches_labels(&self, labels: &[Label]) -> bool {
        self.matchers.iter().all(|matcher| {
            matcher
                .predicate
                .matches(model::label_value(labels, &matcher.name))
                != matcher.negate
        })
    }

    /// The event's labels after the pipeline, and its line when a
    /// `line_format` stage rewrote it.
    pub(crate) fn filter_event(
        &self,
        labels: &[Label],
        event: &Event,
        parser_bytes: &mut usize,
        replace_metadata: bool,
    ) -> Result<Option<Rewritten>, &'static str> {
        Ok(self
            .run(labels, event, parser_bytes, replace_metadata)?
            .map(|(labels, _, line)| (labels, line)))
    }

    /// The name an `unwrap` stage reads, if any.
    pub(crate) fn unwrapped(&self) -> Option<&str> {
        self.filters.iter().find_map(|filter| match filter {
            Filter::Unwrap(name) => Some(name.as_str()),
            _ => None,
        })
    }

    /// Runs the pipeline; also returns the `unwrap` value when there is one.
    pub(crate) fn filter_sample(
        &self,
        labels: &[Label],
        event: &Event,
        parser_bytes: &mut usize,
        replace_metadata: bool,
    ) -> Result<Option<Sample>, &'static str> {
        Ok(self
            .run(labels, event, parser_bytes, replace_metadata)?
            .map(|(labels, sample, _)| (labels, sample)))
    }

    #[allow(clippy::type_complexity)]
    fn run(
        &self,
        labels: &[Label],
        event: &Event,
        parser_bytes: &mut usize,
        replace_metadata: bool,
    ) -> Result<Option<(Vec<Label>, Option<f64>, Option<String>)>, &'static str> {
        let mut sample = None;
        // The line as `line_format` left it; later stages read this one.
        let mut formatted: Option<String> = None;
        let mut parsed = Extracted::new(labels, &event.metadata, replace_metadata);
        for filter in &self.filters {
            let matched = match filter {
                Filter::Line(filter) => {
                    let line = formatted.as_deref().unwrap_or(&event.line);
                    let matched = match &filter.predicate {
                        LinePredicate::Contains(needle) => line.contains(needle),
                        LinePredicate::Regex(regex) => regex.is_match(line),
                    };
                    matched != filter.negate
                }
                Filter::Field(filter) => {
                    let lookup = |name: &str| parsed.lookup(name);
                    let mut error = false;
                    let keep = filter.keep(&lookup, &mut error);
                    if error {
                        parsed.error("LabelFilterErr");
                    }
                    keep
                }
                Filter::Unwrap(name) => {
                    let value = parsed.lookup(name).unwrap_or_default();
                    match value.trim().parse::<f64>() {
                        Ok(value) => sample = Some(value),
                        Err(_) => parsed.error("SampleExtractionErr"),
                    }
                    true
                }
                Filter::LineFormat(template) => {
                    let line = template.render(&|name: &str| parsed.lookup(name));
                    *parser_bytes = parser_bytes
                        .checked_sub(line.len())
                        .ok_or("log parser bytes")?;
                    formatted = Some(line);
                    true
                }
                Filter::LabelFormat(formats) => {
                    // Every template reads the labels as they were before
                    // this stage, as in Loki.
                    let values: Vec<(String, String)> = {
                        let lookup = |name: &str| parsed.lookup(name);
                        formats
                            .iter()
                            .map(|(target, source)| {
                                let value = match source {
                                    LabelSource::Template(template) => template.render(&lookup),
                                    LabelSource::Rename(from) => lookup(from).unwrap_or_default(),
                                };
                                (target.clone(), value)
                            })
                            .collect()
                    };
                    for (_, source) in formats {
                        if let LabelSource::Rename(from) = source {
                            parsed.remove(from);
                        }
                    }
                    for (target, value) in values {
                        parsed.set(&target, value)?;
                    }
                    true
                }
                Filter::Drop(picks) => {
                    parsed.retain(|name, value| !picks.iter().any(|pick| pick.picks(name, value)));
                    true
                }
                Filter::Keep(picks) => {
                    parsed.retain(|name, value| picks.iter().any(|pick| pick.picks(name, value)));
                    true
                }
                stage => {
                    let line = formatted.as_deref().unwrap_or(&event.line);
                    *parser_bytes = parser_bytes
                        .checked_sub(line.len())
                        .ok_or("log parser bytes")?;
                    match stage {
                        Filter::Json => parse_json(line, &mut parsed),
                        Filter::Logfmt(parser) => parser.parse(line, &mut parsed),
                        Filter::Regexp(regex) => parsed.regexp(regex, line),
                        _ => unreachable!(),
                    }
                    true
                }
            };
            if !matched {
                return Ok(None);
            }
        }
        Ok(Some((parsed.into_labels(), sample, formatted)))
    }

    pub fn is_selector(&self) -> bool {
        self.filters.is_empty()
    }
}

/// How a range aggregation turns the samples in each window into a value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RangeOp {
    Count,
    Rate,
    Bytes,
    BytesRate,
    Sum,
    Average,
    Min,
    Max,
    Quantile(f64),
}

impl RangeOp {
    /// Count-like operations need no unwrap and can be summed per step.
    pub(crate) fn counts(self) -> bool {
        matches!(
            self,
            Self::Count | Self::Rate | Self::Bytes | Self::BytesRate
        )
    }
}

/// A log range aggregation such as `count_over_time({…} [5m])` or
/// `quantile_over_time(0.9, {…} | unwrap x [5m]) by (a)`.
#[derive(Debug)]
pub(crate) struct MetricQuery {
    pub(crate) stream: Query,
    pub(crate) window_ns: u64,
    pub(crate) grouping: MetricGrouping,
    pub(crate) op: RangeOp,
    /// The whole expression this is the range aggregation of.
    pub(crate) source: std::sync::Arc<str>,
}

impl MetricQuery {
    /// What decides which group an event counts for and its sample: the
    /// pipeline and grouping, whatever streams and windows are read.
    pub(crate) fn tally_key(&self, replace_metadata: bool) -> String {
        format!(
            "{replace_metadata}|{:?}|{:?}",
            self.grouping, self.stream.filters
        )
    }
}

#[derive(Debug)]
pub(crate) enum MetricGrouping {
    Stream,
    All,
    By(BTreeSet<String>),
    Without(BTreeSet<String>),
}

impl MetricGrouping {
    pub(crate) fn keeps(&self, name: &str) -> bool {
        match self {
            Self::Stream => true,
            Self::All => false,
            Self::By(labels) => labels.contains(name),
            Self::Without(labels) => !labels.contains(name),
        }
    }
}

/// A vector aggregation over another expression.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum VectorOp {
    Sum,
    Count,
    Max,
    Min,
    Average,
    TopK(usize),
    BottomK(usize),
}

/// A LogQL metric expression: a range aggregation, possibly wrapped in
/// vector aggregations (`topk(5, count by (a) (sum by (a, b) (…)))`).
#[derive(Debug)]
pub(crate) enum MetricExpr {
    Range(MetricQuery),
    Vector {
        op: VectorOp,
        grouping: MetricGrouping,
        inner: Box<MetricExpr>,
    },
}

const MAX_METRIC_DEPTH: usize = 8;

impl MetricExpr {
    /// The range aggregation at the bottom of the expression.
    pub(crate) fn range(&self) -> &MetricQuery {
        match self {
            Self::Range(range) => range,
            Self::Vector { inner, .. } => inner.range(),
        }
    }

    pub(crate) fn range_mut(&mut self) -> &mut MetricQuery {
        match self {
            Self::Range(range) => range,
            Self::Vector { inner, .. } => inner.range_mut(),
        }
    }

    pub(crate) fn parse(source: &str) -> Result<Self, Error> {
        let mut parser = Parser::new(source)?;
        let expression = Self::parse_inner(&mut parser, 0)?;
        if !parser.finished() {
            return Err(Error("unexpected log metric suffix"));
        }
        let mut expression = expression.push_down();
        expression.range_mut().source = source.into();
        Ok(expression)
    }

    fn parse_inner(parser: &mut Parser<'_>, depth: usize) -> Result<Self, Error> {
        if depth > MAX_METRIC_DEPTH {
            return Err(Error("metric expression nesting limit"));
        }
        let operation = parser.name()?;
        let vector = match operation.as_str() {
            "sum" => Some(VectorOp::Sum),
            "count" => Some(VectorOp::Count),
            "max" => Some(VectorOp::Max),
            "min" => Some(VectorOp::Min),
            "avg" => Some(VectorOp::Average),
            "topk" => Some(VectorOp::TopK(0)),
            "bottomk" => Some(VectorOp::BottomK(0)),
            _ => None,
        };
        if let Some(mut op) = vector {
            let prefix = parser.grouping()?;
            parser.require("(")?;
            if let VectorOp::TopK(k) | VectorOp::BottomK(k) = &mut op {
                let value = parser.number()?;
                if value.fract() != 0.0 || !(1.0..=10_000.0).contains(&value) {
                    return Err(Error("topk and bottomk need a whole k from 1 to 10000"));
                }
                *k = value as usize;
                parser.require(",")?;
            }
            let inner = Self::parse_inner(parser, depth + 1)?;
            parser.require(")")?;
            let suffix = parser.grouping()?;
            if prefix.is_some() && suffix.is_some() {
                return Err(Error("duplicate metric grouping"));
            }
            return Ok(Self::Vector {
                op,
                grouping: prefix.or(suffix).unwrap_or(MetricGrouping::All),
                inner: Box::new(inner),
            });
        }
        let op = match operation.as_str() {
            "count_over_time" => RangeOp::Count,
            "rate" => RangeOp::Rate,
            "bytes_over_time" => RangeOp::Bytes,
            "bytes_rate" => RangeOp::BytesRate,
            "sum_over_time" => RangeOp::Sum,
            "avg_over_time" => RangeOp::Average,
            "min_over_time" => RangeOp::Min,
            "max_over_time" => RangeOp::Max,
            "quantile_over_time" => RangeOp::Quantile(0.0),
            _ => return Err(Error("unsupported log metric operation")),
        };
        parser.require("(")?;
        let op = if let RangeOp::Quantile(_) = op {
            let quantile = parser.number()?;
            parser.require(",")?;
            RangeOp::Quantile(quantile)
        } else {
            op
        };
        let (stream, prefix_window) = Query::parse_stream(parser, true)?;
        let window_ns = match prefix_window {
            Some(window) => window,
            None => parser.window()?.ok_or(Error("missing log range window"))?,
        };
        parser.require(")")?;
        if op.counts() != stream.unwrapped().is_none() {
            return Err(Error(if op.counts() {
                "this range aggregation does not take unwrap"
            } else {
                "this range aggregation requires unwrap"
            }));
        }
        let grouping = parser.grouping()?;
        if grouping.is_some() && op.counts() {
            return Err(Error("grouping requires an unwrapped range aggregation"));
        }
        Ok(Self::Range(MetricQuery {
            stream,
            window_ns,
            grouping: grouping.unwrap_or(MetricGrouping::Stream),
            op,
            source: "".into(),
        }))
    }

    /// `sum by (…) (count_over_time(…))` sums inside the engine, as it did
    /// before vector aggregations existed: the result is the same and the
    /// per-stream series are never built.
    fn push_down(self) -> Self {
        match self {
            Self::Vector {
                op: VectorOp::Sum,
                grouping,
                inner,
            } => match *inner {
                Self::Range(mut range)
                    if matches!(range.grouping, MetricGrouping::Stream)
                        && (range.op.counts() || range.op == RangeOp::Sum) =>
                {
                    range.grouping = grouping;
                    Self::Range(range)
                }
                inner => Self::Vector {
                    op: VectorOp::Sum,
                    grouping,
                    inner: Box::new(inner.push_down()),
                },
            },
            Self::Vector {
                op,
                grouping,
                inner,
            } => Self::Vector {
                op,
                grouping,
                inner: Box::new(inner.push_down()),
            },
            range => range,
        }
    }
}

fn parse_json(line: &str, output: &mut Extracted<'_>) {
    let mut fields = output.empty();
    let mut decoder = serde_json::Deserializer::from_str(line);
    let parser = JsonObject {
        fields: &mut fields,
        prefix: String::new(),
        depth: 0,
    };
    // Walk objects in input order so the first duplicate wins, including after
    // keys are flattened or normalized into the same label name.
    if decoder
        .deserialize_map(parser)
        .and_then(|()| decoder.end())
        .is_err()
        || output.merge(fields).is_err()
    {
        output.error("JSONParserErr");
    }
}

struct JsonObject<'a, 'b> {
    fields: &'a mut Extracted<'b>,
    prefix: String,
    depth: usize,
}

impl<'de> Visitor<'de> for JsonObject<'_, '_> {
    type Value = ();

    fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("a bounded JSON log object")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(de::Error::custom("parsed JSON depth limit"));
        }
        while let Some(key) = map.next_key::<String>()? {
            let key = key.trim();
            let mut prefix = self.prefix.clone();
            if key.is_empty() {
                map.next_value::<IgnoredAny>()?;
                continue;
            }
            if !prefix.is_empty() {
                prefix.push('_');
            }
            if prefix.is_empty() && key.starts_with(|ch: char| ch.is_ascii_digit()) {
                prefix.push('_');
            }
            prefix.extend(key.chars().map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '_' {
                    ch
                } else {
                    '_'
                }
            }));
            let raw = map.next_value::<&RawValue>()?.get();
            match raw.as_bytes()[0] {
                b'{' => {
                    let mut decoder = serde_json::Deserializer::from_str(raw);
                    decoder
                        .deserialize_map(JsonObject {
                            fields: self.fields,
                            prefix,
                            depth: self.depth + 1,
                        })
                        .map_err(de::Error::custom)?;
                }
                b'[' | b'n' => {}
                b'"' => {
                    let value: String = serde_json::from_str(raw).map_err(de::Error::custom)?;
                    self.fields
                        .insert(&prefix, &value)
                        .map_err(de::Error::custom)?;
                }
                _ => self
                    .fields
                    .insert(&prefix, raw)
                    .map_err(de::Error::custom)?,
            }
        }
        Ok(())
    }
}

pub(crate) fn stream_labels(source: &str) -> Result<Vec<Label>, Error> {
    let mut parser = Parser::new(source)?;
    parser.require("{")?;
    let mut labels = Vec::new();
    while !parser.consume("}") {
        if labels.len() == model::MAX_STREAM_LABELS {
            return Err(Error("too many stream labels"));
        }
        let name = parser.name()?;
        parser.require("=")?;
        labels.push(Label {
            name,
            value: parser.literal()?,
        });
        if parser.consume("}") {
            break;
        }
        parser.require(",")?;
    }
    if !parser.finished() {
        return Err(Error("unexpected stream label suffix"));
    }
    model::canonical_stream_labels(&mut labels).map_err(|_| Error("invalid stream labels"))?;
    Ok(labels)
}

fn compile(source: &str, anchored: bool) -> Result<Regex, Error> {
    if source.len() > MAX_REGEX_BYTES {
        return Err(Error("regular expression exceeds byte limit"));
    }
    let expression = if anchored {
        format!(r"\A(?:{source})\z")
    } else {
        source.to_owned()
    };
    RegexBuilder::new(&expression)
        .size_limit(1_048_576)
        .dfa_size_limit(1_048_576)
        .build()
        .map_err(|_| Error("invalid or oversized regular expression"))
}

struct Parser<'a> {
    tail: &'a str,
}
impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Result<Self, Error> {
        if source.len() > MAX_QUERY_BYTES {
            return Err(Error("expression exceeds byte limit"));
        }
        Ok(Self { tail: source })
    }

    fn consume(&mut self, token: &str) -> bool {
        self.tail = self.tail.trim_start();
        if let Some(tail) = self.tail.strip_prefix(token) {
            self.tail = tail;
            true
        } else {
            false
        }
    }

    fn require(&mut self, token: &str) -> Result<(), Error> {
        self.consume(token)
            .then_some(())
            .ok_or(Error("unexpected token"))
    }

    fn finished(&self) -> bool {
        self.tail.trim().is_empty()
    }

    fn starts_with(&self, token: &str) -> bool {
        self.tail.trim_start().starts_with(token)
    }

    fn window(&mut self) -> Result<Option<u64>, Error> {
        if !self.consume("[") {
            return Ok(None);
        }
        let (duration, tail) = self
            .tail
            .split_once(']')
            .ok_or(Error("unterminated log range window"))?;
        self.tail = tail;
        duration_ns(duration.trim())
            .map(Some)
            .ok_or(Error("invalid log range window"))
    }

    fn number(&mut self) -> Result<f64, Error> {
        self.tail = self.tail.trim_start();
        let length = self
            .tail
            .bytes()
            .take_while(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+' | b'e' | b'E'))
            .count();
        let value = self.tail[..length]
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .ok_or(Error("a number is required"))?;
        self.tail = &self.tail[length..];
        Ok(value)
    }

    fn grouping(&mut self) -> Result<Option<MetricGrouping>, Error> {
        let without = if self.consume("by") {
            false
        } else if self.consume("without") {
            true
        } else {
            return Ok(None);
        };
        self.require("(")?;
        let mut names = BTreeSet::new();
        while !self.consume(")") {
            names.insert(self.name()?);
            if self.consume(")") {
                break;
            }
            self.require(",")?;
        }
        Ok(Some(if without {
            MetricGrouping::Without(names)
        } else {
            MetricGrouping::By(names)
        }))
    }

    fn name(&mut self) -> Result<String, Error> {
        self.tail = self.tail.trim_start();
        let bytes = self
            .tail
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        let (name, rest) = self.tail.split_at(bytes);
        if !model::valid_name(name) {
            return Err(Error("invalid label name"));
        }
        self.tail = rest;
        Ok(name.into())
    }

    fn operation(&mut self, operations: &[(&str, bool, bool)]) -> Option<(bool, bool)> {
        operations.iter().find_map(|(operator, negate, regex)| {
            self.consume(operator).then_some((*negate, *regex))
        })
    }

    fn matcher(&mut self) -> Result<LabelMatcher, Error> {
        let name = self.name()?;
        self.named_matcher(name)
    }

    fn has_matcher_operator(&self) -> bool {
        // After the parser keyword, a spaced negative operator can start a
        // line filter. An adjacent operator still supports a field named json.
        self.tail.starts_with('!') || self.tail.trim_start().starts_with('=')
    }

    fn logfmt(&mut self) -> Result<Logfmt, Error> {
        let mut parser = Logfmt::default();
        loop {
            self.tail = self.tail.trim_start();
            let end = self
                .tail
                .find(|ch: char| ch.is_whitespace() || matches!(ch, '|' | '!' | '[' | ')'))
                .unwrap_or(self.tail.len());
            match &self.tail[..end] {
                "--strict" if !parser.strict => parser.strict = true,
                "--keep-empty" if !parser.keep_empty => parser.keep_empty = true,
                flag if flag.starts_with("--") => {
                    return Err(Error("unsupported or duplicate logfmt flag"));
                }
                _ => break,
            }
            self.tail = &self.tail[end..];
        }
        if self
            .tail
            .starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_')
        {
            let mut destinations = BTreeSet::new();
            loop {
                let destination = self.name()?;
                if destination.starts_with("__")
                    || !destinations.insert(destination.clone())
                    || destinations.len() > MAX_PARSED_FIELDS
                {
                    return Err(Error("invalid or duplicate logfmt output label"));
                }
                let key = if self.consume("=") {
                    self.literal()?
                } else {
                    destination.clone()
                };
                if !model::valid_name(&key) {
                    return Err(Error("logfmt extraction requires a field name"));
                }
                parser.fields.entry(key).or_default().push(destination);
                if !self.consume(",") {
                    break;
                }
            }
        }
        Ok(parser)
    }

    /// `and_expr ("or" and_expr)*`; `first` is a label name already read.
    fn label_or(&mut self, first: Option<String>) -> Result<LabelExpr, Error> {
        let mut parts = vec![self.label_and(first)?];
        while self.keyword("or") {
            parts.push(self.label_and(None)?);
        }
        Ok(if parts.len() == 1 {
            parts.pop().expect("one part")
        } else {
            LabelExpr::Or(parts)
        })
    }

    fn label_and(&mut self, mut first: Option<String>) -> Result<LabelExpr, Error> {
        let mut parts = Vec::new();
        loop {
            if parts.len() == MAX_FILTERS {
                return Err(Error("too many label filter conditions"));
            }
            parts.push(self.label_primary(first.take())?);
            if !(self.keyword("and") || self.consume(",")) {
                break;
            }
        }
        Ok(if parts.len() == 1 {
            parts.pop().expect("one part")
        } else {
            LabelExpr::And(parts)
        })
    }

    fn label_primary(&mut self, first: Option<String>) -> Result<LabelExpr, Error> {
        if first.is_none() && self.consume("(") {
            let expression = self.label_or(None)?;
            self.require(")")?;
            return Ok(expression);
        }
        let name = match first {
            Some(name) => name,
            None => self.name()?,
        };
        // A number after the operator makes a numeric comparison.
        let operators = [
            (">=", Some(Comparison::GreaterEqual)),
            ("<=", Some(Comparison::LessEqual)),
            ("==", Some(Comparison::Equal)),
            ("!=", Some(Comparison::NotEqual)),
            (">", Some(Comparison::Greater)),
            ("<", Some(Comparison::Less)),
            ("=", Some(Comparison::Equal)),
        ];
        let saved = self.tail;
        self.tail = self.tail.trim_start();
        for (token, operator) in operators {
            if let Some(rest) = self.tail.strip_prefix(token) {
                let rest = rest.trim_start();
                let length = rest
                    .bytes()
                    .take_while(|b| {
                        b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+' | b'e' | b'E')
                    })
                    .count();
                if length > 0 && !rest.starts_with(['"', '`']) {
                    let value = rest[..length]
                        .parse::<f64>()
                        .ok()
                        .filter(|value| value.is_finite())
                        .ok_or(Error("invalid numeric label filter"))?;
                    self.tail = &rest[length..];
                    return Ok(LabelExpr::Numeric {
                        name,
                        operator: operator.expect("operator"),
                        value,
                    });
                }
                break;
            }
        }
        self.tail = saved;
        Ok(LabelExpr::Matcher(self.named_matcher(name)?))
    }

    /// Consumes a whole word such as `or`, not the start of a longer name.
    fn keyword(&mut self, word: &str) -> bool {
        let tail = self.tail.trim_start();
        if let Some(rest) = tail.strip_prefix(word)
            && !rest.starts_with(|ch: char| ch.is_ascii_alphanumeric() || ch == '_')
        {
            self.tail = rest;
            true
        } else {
            false
        }
    }

    fn named_matcher(&mut self, name: String) -> Result<LabelMatcher, Error> {
        let (negate, regex) = self
            .operation(&[
                ("=~", false, true),
                ("!~", true, true),
                ("!=", true, false),
                ("=", false, false),
            ])
            .ok_or(Error("unsupported label matcher operator"))?;
        let value = self.literal()?;
        let predicate = if regex {
            Predicate::Regex(compile(&value, true)?)
        } else {
            Predicate::Equal(value)
        };
        Ok(LabelMatcher {
            name,
            predicate,
            negate,
        })
    }

    fn literal(&mut self) -> Result<String, Error> {
        self.tail = self.tail.trim_start();
        if let Some(raw) = self.tail.strip_prefix('`') {
            let (value, rest) = raw
                .split_once('`')
                .ok_or(Error("unterminated raw string"))?;
            self.tail = rest;
            return Ok(value.into());
        }
        if !self.tail.starts_with('"') {
            return Err(Error("a quoted string is required"));
        }
        let mut decoder = serde_json::Deserializer::from_str(self.tail).into_iter::<String>();
        let value = decoder
            .next()
            .ok_or(Error("missing string"))?
            .map_err(|_| Error("invalid quoted string"))?;
        self.tail = &self.tail[decoder.byte_offset()..];
        Ok(value)
    }
}

pub(crate) fn duration_ns(source: &str) -> Option<u64> {
    // Validate every unit and check the total before converting to nanoseconds.
    let mut tail = source;
    let mut total = 0_u64;
    let mut previous = u64::MAX;
    while !tail.is_empty() {
        let digits = tail.bytes().take_while(u8::is_ascii_digit).count();
        let value = tail[..digits].parse::<u64>().ok()?;
        tail = &tail[digits..];
        let (unit, nanos) = [
            ("ms", 1_000_000),
            ("s", 1_000_000_000),
            ("m", 60_000_000_000),
            ("h", model::HOUR_NS),
            ("d", 24 * model::HOUR_NS),
            ("w", 7 * 24 * model::HOUR_NS),
            ("y", 365 * 24 * model::HOUR_NS),
        ]
        .into_iter()
        .find(|(unit, _)| tail.starts_with(unit))?;
        if nanos >= previous {
            return None;
        }
        previous = nanos;
        total = total.checked_add(value.checked_mul(nanos)?)?;
        tail = &tail[unit.len()..];
    }
    (total > 0 && total <= model::MAX_TIME_NS).then_some(total)
}

/// A rewritten event's labels and, when the pipeline changed it, its line.
pub(crate) type Rewritten = (Vec<Label>, Option<String>);

#[cfg(test)]
mod line_format_tests {
    use super::*;

    fn event_with(line: &str) -> Event {
        Event {
            timestamp_ns: 1,
            line: line.into(),
            metadata: vec![],
        }
    }

    #[test]
    fn line_format_rewrites_the_line_from_labels() {
        let query = Query::parse(
            r#"{source="rum"} | kind="replay" |= "session_id=s1" | logfmt | session_id="s1" | part="0" | line_format "{{.seq}} {{ .start }} {{.missing}}|{{.page}}""#,
        )
        .unwrap();
        let labels = vec![
            Label {
                name: "source".into(),
                value: "rum".into(),
            },
            Label {
                name: "kind".into(),
                value: "replay".into(),
            },
        ];
        let event = Event {
            timestamp_ns: 1,
            line: "session_id=s1 part=0 seq=4 start=10 page=\"/a b\" data=xyz".into(),
            metadata: vec![],
        };
        let mut bytes = 1 << 20;
        let (_, line) = query
            .filter_event(&labels, &event, &mut bytes, false)
            .unwrap()
            .unwrap();
        assert_eq!(line.as_deref(), Some("4 10 |/a b"));
        let level = Query::parse(concat!(
            r#"{source="rum"} | regexp `(?:\b(?:status|status_code)=)(?P<status_class>[1-5])\d\d\b`"#,
            r#" | label_format detected_level=`{{ if and (eq .status_class "5") (eq .detected_level "" "unknown" "info") }}error{{ else }}{{ .detected_level }}{{ end }}`"#,
            r#" | detected_level="error""#,
        ))
        .unwrap();
        let event = Event {
            timestamp_ns: 1,
            line: "GET /x status=503".into(),
            metadata: vec![Label {
                name: "detected_level".into(),
                value: "info".into(),
            }],
        };
        let (parsed, _) = level
            .filter_event(&labels, &event, &mut bytes, true)
            .unwrap()
            .expect("raised to error");
        assert_eq!(model::find_label(&parsed, "detected_level"), Some("error"));
        let renamed = Query::parse(r#"{source="rum"} | logfmt | label_format flag="{{ or .flag .custom_flag }}", page=seq"#).unwrap();
        let (parsed, _) = renamed
            .filter_event(
                &labels,
                &event_with("custom_flag=on seq=4"),
                &mut bytes,
                false,
            )
            .unwrap()
            .unwrap();
        assert_eq!(model::find_label(&parsed, "flag"), Some("on"));
        assert_eq!(model::find_label(&parsed, "page"), Some("4"));
        assert_eq!(model::find_label(&parsed, "seq"), None);
        for refused in [
            r#"{source="rum"} | line_format "{{.a | upper}}""#,
            r#"{source="rum"} | line_format "{{.a"#,
        ] {
            assert!(Query::parse(refused).is_err(), "{refused}");
        }
    }
}
