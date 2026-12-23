use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use promql_parser::parser::{self, Expr};
use serde_json::{Map, Value, json};
use tonic::Status;

use crate::{
    engine::{Engine, Labels, MetricSeries, Row, Snapshot, metric_span},
    model::{self, HOUR_NS, Label, MAX_TIME_NS},
    query::{Direction, MetricExpr, MetricGrouping, Query, VectorOp, duration_ns},
};

pub(crate) enum Read {
    Range {
        query: Query,
        start: u64,
        end: u64,
        direction: Direction,
        limit: usize,
    },
    Metric {
        query: MetricExpr,
        start: u64,
        end: u64,
        step: Option<u64>,
    },
    Series {
        selectors: Vec<Query>,
        start: u64,
        end: u64,
        kind: Discovery,
    },
    Constant {
        value: f64,
        time: u64,
    },
    /// `/index/stats` and `/index/volume`: what a selector's streams hold.
    Index {
        selector: Query,
        start: u64,
        end: u64,
        kind: IndexRead,
    },
}

pub enum IndexRead {
    Stats,
    Volume {
        limit: usize,
        /// Group by these labels (the selector's names when empty).
        targets: Vec<String>,
        /// One answer per label name instead of per label set.
        by_name: bool,
        /// `/index/volume_range`: bytes per step of this many ns.
        step: Option<u64>,
    },
}

/// The most groups a volume answer lists.
pub(crate) const MAX_VOLUME_LIMIT: usize = 10_000;

pub enum Discovery {
    Streams,
    Names,
    Values(String),
}

pub(crate) fn parse(path: &str, query: Option<&str>, now_ns: u64) -> Result<Read, Status> {
    let mut parameters = BTreeMap::new();
    let mut selectors = Vec::new();
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or_default().as_bytes()) {
        if key == "match[]" || key == "match" {
            if selectors.len() >= 16 {
                return Err(Status::invalid_argument("too many stream selectors"));
            }
            selectors.push(selector(&value)?);
        } else if parameters
            .insert(key.into_owned(), value.into_owned())
            .is_some()
        {
            return Err(Status::invalid_argument("duplicate query parameter"));
        }
    }

    let read = match path {
        "/loki/api/v1/query_range" => {
            let (start, end) = range(&mut parameters, now_ns)?;
            let direction = match parameters
                .remove("direction")
                .as_deref()
                .unwrap_or("backward")
            {
                "forward" | "FORWARD" => Direction::Forward,
                "backward" | "BACKWARD" => Direction::Backward,
                _ => return Err(Status::invalid_argument("invalid query direction")),
            };
            let limit = parameters
                .remove("limit")
                .map_or(Ok(100), |value| value.parse::<usize>())
                .map_err(|_| Status::invalid_argument("invalid query limit"))?;
            let source = required(&mut parameters, "query")?;
            let step = parameters.remove("step");
            if source.trim_start().starts_with('{') {
                if start == end {
                    return Err(Status::invalid_argument("start must precede end"));
                }
                // Name the part refused: the reason alone hid which of the
                // hub's queries failed (2026-12-02).
                let query = Query::parse(&source).map_err(|error| {
                    let shown: String = source.chars().take(240).collect();
                    Status::invalid_argument(format!(
                        "unsupported log range expression: {error}: {shown}"
                    ))
                })?;
                Read::Range {
                    query,
                    start,
                    end,
                    direction,
                    limit,
                }
            } else {
                let query = MetricExpr::parse(&source)
                    .map_err(|error| Status::invalid_argument(error.to_string()))?;
                let step = step
                    .as_deref()
                    .filter(|step| !step.is_empty())
                    .map_or_else(
                        || Ok(((end - start) / 250_000_000_000).max(1) * 1_000_000_000),
                        metric_step,
                    )?;
                let (start, end) = metric_bounds(start, end, step)?;
                Read::Metric {
                    query,
                    start,
                    end,
                    step: Some(step),
                }
            }
        }
        "/loki/api/v1/query" => {
            let source = required(&mut parameters, "query")?;
            let time = parameters
                .remove("time")
                .map_or(Ok(now_ns), |value| timestamp(&value))?;
            parameters.remove("direction");
            parameters.remove("limit");
            if source.contains('{') {
                // A log query: a metric expression, never constant arithmetic.
                let query = MetricExpr::parse(&source)
                    .map_err(|error| Status::invalid_argument(error.to_string()))?;
                Read::Metric {
                    query,
                    start: time,
                    end: time,
                    step: None,
                }
            } else {
                let expression = parse_constant(&source)?;
                let (value, vector) = constant(&expression, 0)?;
                if !vector {
                    return Err(Status::invalid_argument(
                        "instant query requires a constant vector or log range aggregation",
                    ));
                }
                Read::Constant { value, time }
            }
        }
        "/loki/api/v1/index/stats"
        | "/loki/api/v1/index/volume"
        | "/loki/api/v1/index/volume_range" => {
            let (start, end) = range(&mut parameters, now_ns)?;
            if start == end {
                return Err(Status::invalid_argument("start must precede end"));
            }
            let selector = selector(&required(&mut parameters, "query")?)?;
            let kind = if path.ends_with("/stats") {
                IndexRead::Stats
            } else {
                let limit = parameters
                    .remove("limit")
                    .map_or(Ok(100), |value| value.parse::<usize>())
                    .ok()
                    .filter(|limit| (1..=MAX_VOLUME_LIMIT).contains(limit))
                    .ok_or_else(|| Status::invalid_argument("invalid volume limit"))?;
                let targets: Vec<String> = parameters
                    .remove("targetLabels")
                    .unwrap_or_default()
                    .split(',')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect();
                if targets.iter().any(|name| !model::valid_name(name)) {
                    return Err(Status::invalid_argument("invalid volume target label"));
                }
                let by_name = match parameters.remove("aggregateBy").as_deref() {
                    None | Some("") | Some("series") => false,
                    Some("labels") => true,
                    Some(_) => return Err(Status::invalid_argument("invalid volume aggregateBy")),
                };
                let step = if path.ends_with("/volume_range") {
                    Some(
                        parameters
                            .remove("step")
                            .filter(|step| !step.is_empty())
                            .map_or_else(
                                || Ok(((end - start) / 250_000_000_000).max(1) * 1_000_000_000),
                                |step| metric_step(&step),
                            )?,
                    )
                } else {
                    None
                };
                IndexRead::Volume {
                    limit,
                    targets,
                    by_name,
                    step,
                }
            };
            Read::Index {
                selector,
                start,
                end,
                kind,
            }
        }
        _ => {
            let kind = if path == "/loki/api/v1/series" {
                Discovery::Streams
            } else if path == "/loki/api/v1/labels" {
                Discovery::Names
            } else if let Some(name) = path
                .strip_prefix("/loki/api/v1/label/")
                .and_then(|suffix| suffix.strip_suffix("/values"))
                .filter(|name| model::valid_name(name))
            {
                Discovery::Values(name.into())
            } else {
                return Err(Status::not_found("Loki route not implemented"));
            };
            let (start, end) = range(&mut parameters, now_ns)?;
            if start == end {
                return Err(Status::invalid_argument("start must precede end"));
            }
            if let Some(query) = parameters.remove("query") {
                selectors.push(selector(&query)?);
            }
            if matches!(kind, Discovery::Streams) && selectors.is_empty() {
                return Err(Status::invalid_argument("series requires a match selector"));
            }
            return if parameters.is_empty() {
                Ok(Read::Series {
                    selectors,
                    start,
                    end,
                    kind,
                })
            } else {
                Err(Status::invalid_argument("unsupported discovery parameter"))
            };
        }
    };
    if !parameters.is_empty() || !selectors.is_empty() {
        return Err(Status::invalid_argument("unsupported query parameter"));
    }
    Ok(read)
}

fn required(parameters: &mut BTreeMap<String, String>, key: &str) -> Result<String, Status> {
    parameters
        .remove(key)
        .ok_or_else(|| Status::invalid_argument("missing query expression"))
}

fn selector(source: &str) -> Result<Query, Status> {
    let query = Query::parse(source)
        .map_err(|_| Status::invalid_argument("unsupported stream selector"))?;
    if !query.is_selector() {
        return Err(Status::invalid_argument(
            "discovery requires a stream selector",
        ));
    }
    Ok(query)
}

fn range(parameters: &mut BTreeMap<String, String>, now_ns: u64) -> Result<(u64, u64), Status> {
    let end = parameters
        .remove("end")
        .map_or(Ok(now_ns), |value| timestamp(&value))?;
    let start = parameters
        .remove("start")
        .map_or(Ok(end.saturating_sub(HOUR_NS)), |value| timestamp(&value))?;
    if start > end {
        return Err(Status::invalid_argument("start must be at or before end"));
    }
    Ok((start, end))
}

fn metric_step(value: &str) -> Result<u64, Status> {
    let nanos = value.parse::<f64>().ok().and_then(|seconds| {
        let nanos = seconds * 1e9;
        (1_000_000.0..MAX_TIME_NS as f64)
            .contains(&nanos)
            .then_some(nanos as u64)
    });
    nanos
        .or_else(|| duration_ns(value))
        .map(|nanos| nanos / 1_000_000 * 1_000_000)
        .ok_or_else(|| Status::invalid_argument("metric step must be at least 1ms"))
}

fn metric_bounds(start: u64, end: u64, step: u64) -> Result<(u64, u64), Status> {
    if start == end {
        return Ok((start, end));
    }
    // Match the Loki query frontend's step alignment (`align_queries_with_step`):
    // both ends move down to the step grid, so no step lies after the asked end.
    Ok((start / step * step, end / step * step))
}

fn timestamp(value: &str) -> Result<u64, Status> {
    let parsed = if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        // Loki reads an integer of up to ten digits as seconds, longer ones
        // as nanoseconds.
        value.parse::<u64>().ok().and_then(|number| {
            if value.len() <= 10 {
                number.checked_mul(1_000_000_000)
            } else {
                Some(number)
            }
        })
    } else if let Some((seconds, fractional)) = value.split_once('.')
        && !seconds.is_empty()
        && seconds.bytes().all(|byte| byte.is_ascii_digit())
        && (1..=9).contains(&fractional.len())
        && fractional.bytes().all(|byte| byte.is_ascii_digit())
    {
        seconds.parse::<u64>().ok().and_then(|seconds| {
            let nanos = fractional.parse::<u64>().ok()? * 10_u64.pow(9 - fractional.len() as u32);
            seconds.checked_mul(1_000_000_000)?.checked_add(nanos)
        })
    } else {
        artemis_protocol::timestamp::rfc3339_nanos(value)
            .and_then(|nanos| i64::try_from(nanos).ok())
            .and_then(|nanos| u64::try_from(nanos).ok())
    };
    parsed
        .filter(|time| *time <= MAX_TIME_NS)
        .ok_or_else(|| Status::invalid_argument("unsupported query timestamp"))
}

fn parse_constant(source: &str) -> Result<Expr, Status> {
    let invalid = || Status::invalid_argument("invalid constant-vector expression");
    // Duration selectors are never part of constant arithmetic and can panic in
    // the upstream parser before AST validation runs.
    if source.is_empty()
        || source.len() > 4_096
        || source.contains(['[', ']'])
        || source
            .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
            .any(|word| word.eq_ignore_ascii_case("offset"))
    {
        return Err(invalid());
    }
    let (mut depth, mut punctuation) = (0usize, 0usize);
    for ch in source.chars() {
        if !ch.is_alphanumeric() && ch != '_' && !ch.is_whitespace() {
            punctuation += 1;
            if matches!(ch, '(' | '{') {
                depth += 1;
            } else if matches!(ch, ')' | '}') {
                depth = depth.saturating_sub(1);
            }
            if depth > 16 || punctuation > 128 {
                return Err(invalid());
            }
        }
    }
    std::panic::catch_unwind(|| parser::parse(source))
        .map_err(|_| invalid())?
        .map_err(|_| invalid())
}

fn constant(expr: &Expr, depth: usize) -> Result<(f64, bool), Status> {
    let unsupported = || {
        Status::invalid_argument("only constant-vector arithmetic is supported for instant queries")
    };
    if depth > 16 {
        return Err(unsupported());
    }
    match expr {
        Expr::NumberLiteral(number) => Ok((number.val, false)),
        Expr::Paren(paren) => constant(&paren.expr, depth + 1),
        Expr::Unary(unary) => {
            constant(&unary.expr, depth + 1).map(|(value, vector)| (-value, vector))
        }
        Expr::Call(call) if call.func.name == "vector" && call.args.args.len() == 1 => {
            let (value, vector) = constant(&call.args.args[0], depth + 1)?;
            if vector {
                Err(unsupported())
            } else {
                Ok((value, true))
            }
        }
        Expr::Binary(binary) if binary.modifier.is_none() => {
            let (left, left_vector) = constant(&binary.lhs, depth + 1)?;
            let (right, right_vector) = constant(&binary.rhs, depth + 1)?;
            let value = match binary.op.to_string().as_str() {
                "+" => left + right,
                "-" => left - right,
                "*" => left * right,
                "/" => left / right,
                "%" => left % right,
                "^" => left.powf(right),
                _ => return Err(unsupported()),
            };
            Ok((value, left_vector || right_vector))
        }
        _ => Err(unsupported()),
    }
}

fn number(value: f64) -> String {
    if value.is_nan() {
        "NaN".into()
    } else if value == f64::INFINITY {
        "+Inf".into()
    } else if value == f64::NEG_INFINITY {
        "-Inf".into()
    } else {
        value.to_string()
    }
}

impl Read {
    /// Takes what the read needs from the engine, under its lock; `run`
    /// then answers from the snapshot without it.
    pub fn snapshot(
        &self,
        engine: &Engine,
        tenant: &str,
    ) -> Result<Snapshot, crate::engine::Error> {
        match self {
            Self::Range {
                query, start, end, ..
            } => engine.snapshot(tenant, &[Some(query)], (*start, *end), false),
            Self::Series {
                selectors,
                start,
                end,
                ..
            } => {
                let selectors: Vec<Option<&Query>> = if selectors.is_empty() {
                    vec![None]
                } else {
                    selectors.iter().map(Some).collect()
                };
                engine.snapshot(tenant, &selectors, (*start, *end), true)
            }
            Self::Metric {
                query, start, end, ..
            } => {
                let range = query.range();
                let span = metric_span(range, *start, *end)?;
                engine.snapshot(tenant, &[Some(&range.stream)], span, false)
            }
            Self::Constant { .. } => engine.snapshot(tenant, &[], (0, 0), false),
            Self::Index {
                selector,
                start,
                end,
                kind,
            } => engine.snapshot_as(
                tenant,
                &[Some(selector)],
                (*start, *end),
                match kind {
                    IndexRead::Volume { step: Some(_), .. } => crate::engine::HeadCopy::All,
                    _ => crate::engine::HeadCopy::Tally,
                },
            ),
        }
    }

    pub fn run(
        self,
        engine: &Snapshot,
        tenant: &str,
        categorized: bool,
    ) -> Result<Value, crate::engine::Error> {
        let data = match self {
            Self::Range {
                query,
                start,
                end,
                direction,
                limit,
            } => {
                let rows = engine.query(tenant, &query, start, end, direction, limit)?;
                let count = rows.len();
                let mut result = json!({"resultType": "streams", "result": streams(rows, categorized, engine.replaces_metadata()),
                                        "stats": {"summary": {"totalEntriesReturned": count}}});
                if categorized {
                    result["encodingFlags"] = json!(["categorize-labels"]);
                }
                result
            }
            Self::Series {
                selectors,
                start,
                end,
                kind,
            } => {
                let streams: BTreeSet<_> = if selectors.is_empty() {
                    engine
                        .discover(tenant, None, start, end, &kind)?
                        .into_iter()
                        .collect()
                } else {
                    let mut streams = BTreeSet::new();
                    for selector in selectors {
                        streams.extend(engine.discover(
                            tenant,
                            Some(&selector),
                            start,
                            end,
                            &kind,
                        )?);
                    }
                    streams
                };
                match kind {
                    Discovery::Streams => Value::Array(
                        streams
                            .iter()
                            .map(|labels| Value::Object(as_map(labels)))
                            .collect(),
                    ),
                    Discovery::Names => {
                        let names: BTreeSet<_> = streams
                            .iter()
                            .flat_map(|labels| labels.iter().map(|label| &label.name))
                            .collect();
                        json!(names)
                    }
                    Discovery::Values(name) => {
                        let values: BTreeSet<_> = streams
                            .iter()
                            .filter_map(|labels| model::find_label(labels, &name))
                            .collect();
                        json!(values)
                    }
                }
            }
            Self::Constant { value, time } => {
                json!({"resultType": "vector", "result": [{"metric": {}, "value": [time as f64 / 1e9, number(value)]}]})
            }
            Self::Index {
                selector,
                start,
                end,
                kind,
            } => {
                if let IndexRead::Volume {
                    limit,
                    targets,
                    by_name,
                    step: Some(step),
                } = kind
                {
                    let names = if targets.is_empty() {
                        selector.matcher_names()
                    } else {
                        targets
                    };
                    let groups = engine.volume_steps(
                        tenant,
                        Some(&selector),
                        (start, end, step),
                        &|labels| volume_groups(labels, &names, by_name),
                    )?;
                    return Ok(volume_range_value(groups, limit));
                }
                let streams = engine.volume(tenant, Some(&selector), start, end)?;
                return Ok(match kind {
                    IndexRead::Stats => {
                        stats_value(streams.values().copied().map(|volume| IndexStats {
                            streams: 1,
                            chunks: volume.chunks,
                            entries: volume.entries,
                            bytes: volume.bytes,
                        }))
                    }
                    IndexRead::Volume {
                        limit,
                        targets,
                        by_name,
                        ..
                    } => {
                        let names = if targets.is_empty() {
                            selector.matcher_names()
                        } else {
                            targets
                        };
                        let mut groups: BTreeMap<Labels, u64> = BTreeMap::new();
                        for (labels, volume) in &streams {
                            for group in volume_groups(labels, &names, by_name) {
                                *groups.entry(group).or_default() += volume.bytes;
                            }
                        }
                        volume_value(groups, limit, end)
                    }
                });
            }
            Self::Metric {
                query,
                start,
                end,
                step,
            } => {
                let series = evaluate(
                    engine,
                    tenant,
                    &query,
                    start,
                    end,
                    step.unwrap_or(1_000_000),
                )?;
                metric_data(series, step.is_some())
            }
        };
        Ok(json!({"status": "success", "data": data}))
    }

    /// For a querier: the range leaf's halves (`Snapshot::metric_parts`).
    pub(crate) fn partial(
        &self,
        engine: &Snapshot,
        tenant: &str,
    ) -> Result<Option<crate::engine::MetricParts>, crate::engine::Error> {
        match self {
            Self::Metric {
                query,
                start,
                end,
                step,
            } => engine
                .metric_parts(
                    tenant,
                    query.range(),
                    *start,
                    *end,
                    step.unwrap_or(1_000_000),
                )
                .map(Some),
            _ => Ok(None),
        }
    }

    /// The time this read covers (first and last ns), for the querier's
    /// history cut-over and the ingesters' holes; None when it reads no
    /// stored data.
    pub(crate) fn span(&self) -> Option<(u64, u64)> {
        match self {
            Self::Range { start, end, .. }
            | Self::Series { start, end, .. }
            | Self::Index { start, end, .. } => Some((*start, *end)),
            Self::Metric {
                query, start, end, ..
            } => Some((start.saturating_sub(query.range().window_ns), *end)),
            Self::Constant { .. } => None,
        }
    }
}

/// `/index/stats` counts, summed over streams or ingesters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct IndexStats {
    pub streams: u64,
    pub chunks: u64,
    pub entries: u64,
    pub bytes: u64,
}

/// Loki's `/index/stats` answer (a bare object, no `status`/`data`).
pub(crate) fn stats_value(parts: impl IntoIterator<Item = IndexStats>) -> Value {
    let total = parts
        .into_iter()
        .fold(IndexStats::default(), |sum, part| IndexStats {
            streams: sum.streams + part.streams,
            chunks: sum.chunks + part.chunks,
            entries: sum.entries + part.entries,
            bytes: sum.bytes + part.bytes,
        });
    json!({"streams": total.streams, "chunks": total.chunks, "entries": total.entries, "bytes": total.bytes})
}

pub(crate) fn parse_stats(value: &Value) -> IndexStats {
    let field = |name: &str| value.get(name).and_then(Value::as_u64).unwrap_or(0);
    IndexStats {
        streams: field("streams"),
        chunks: field("chunks"),
        entries: field("entries"),
        bytes: field("bytes"),
    }
}

/// The groups a stream's bytes count toward: its labels among `names` (a
/// stream with none of them counts nowhere), or with `by_name` one group
/// per such label, named only.
fn volume_groups(labels: &[Label], names: &[String], by_name: bool) -> Vec<Labels> {
    let picked: Vec<Label> = labels
        .iter()
        .filter(|label| names.is_empty() || names.contains(&label.name))
        .cloned()
        .collect();
    if by_name {
        picked
            .into_iter()
            .map(|label| {
                Labels::from(vec![Label {
                    name: label.name,
                    value: String::new(),
                }])
            })
            .collect()
    } else if picked.is_empty() {
        Vec::new()
    } else {
        vec![Labels::from(picked)]
    }
}

/// Loki's `/index/volume` answer: the `limit` largest groups by bytes, as
/// an instant vector at `end`.
pub(crate) fn volume_value(groups: BTreeMap<Labels, u64>, limit: usize, end: u64) -> Value {
    let mut groups: Vec<(Labels, u64)> = groups.into_iter().collect();
    groups.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    groups.truncate(limit);
    let time = end as f64 / 1e9;
    let result: Vec<Value> = groups
        .into_iter()
        .map(|(labels, bytes)| json!({"metric": as_map(&labels), "value": [time, bytes.to_string()]}))
        .collect();
    json!({"status": "success", "data": {"resultType": "vector", "result": result}})
}

/// Loki's `/index/volume_range` answer: the `limit` groups with the most
/// bytes over the range, as a matrix of bytes per step.
pub(crate) fn volume_range_value(
    groups: BTreeMap<Labels, BTreeMap<u64, u64>>,
    limit: usize,
) -> Value {
    let mut groups: Vec<(u64, Labels, BTreeMap<u64, u64>)> = groups
        .into_iter()
        .map(|(labels, steps)| (steps.values().sum(), labels, steps))
        .collect();
    groups.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    groups.truncate(limit);
    let result: Vec<Value> = groups
        .into_iter()
        .map(|(_, labels, steps)| {
            let values: Vec<Value> = steps
                .into_iter()
                .map(|(at, bytes)| json!([at as f64 / 1e9, bytes.to_string()]))
                .collect();
            json!({"metric": as_map(&labels), "values": values})
        })
        .collect();
    json!({"status": "success", "data": {"resultType": "matrix", "result": result}})
}

/// The groups of a volume range answer, for a querier to sum.
pub(crate) fn parse_volume_range(value: &Value) -> Vec<(Labels, Vec<(u64, u64)>)> {
    value
        .pointer("/data/result")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let labels = metric_labels(item.get("metric")?.as_object()?);
            let steps = item
                .get("values")?
                .as_array()?
                .iter()
                .filter_map(|pair| {
                    let at = (pair.get(0)?.as_f64()? * 1e9).round() as u64;
                    let bytes = pair.get(1)?.as_str()?.parse::<u64>().ok()?;
                    Some((at, bytes))
                })
                .collect();
            Some((labels, steps))
        })
        .collect()
}

fn metric_labels(metric: &Map<String, Value>) -> Labels {
    let mut labels: Vec<Label> = metric
        .iter()
        .map(|(name, value)| Label {
            name: name.clone(),
            value: value.as_str().unwrap_or_default().to_owned(),
        })
        .collect();
    labels.sort_by(|a, b| a.name.cmp(&b.name));
    Labels::from(labels)
}

/// The groups of a volume answer, for a querier to sum.
pub(crate) fn parse_volume(value: &Value) -> Vec<(Labels, u64)> {
    value
        .pointer("/data/result")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let metric = item.get("metric")?.as_object()?;
            let bytes = item.pointer("/value/1")?.as_str()?.parse::<u64>().ok()?;
            let mut labels: Vec<Label> = metric
                .iter()
                .map(|(name, value)| Label {
                    name: name.clone(),
                    value: value.as_str().unwrap_or_default().to_owned(),
                })
                .collect();
            labels.sort_by(|a, b| a.name.cmp(&b.name));
            Some((Labels::from(labels), bytes))
        })
        .collect()
}

/// A metric read's `data` from its series.
pub(crate) fn metric_data(series: Vec<MetricSeries>, matrix: bool) -> Value {
    let result: Vec<_> = series
        .into_iter()
        .filter(|series| !series.samples.is_empty())
        .map(|series| {
            let metric = as_map(&series.labels);
            let values: Vec<_> = series
                .samples
                .into_iter()
                .map(|(ms, value)| (ms as f64 / 1e3, number(value)))
                .collect();
            if matrix {
                json!({"metric": metric, "values": values})
            } else {
                json!({"metric": metric, "value": values[0]})
            }
        })
        .collect();
    json!({"resultType": if matrix { "matrix" } else { "vector" }, "result": result})
}

/// The vector aggregations above the range leaf, over the leaf's series.
pub(crate) fn evaluate_vectors(
    expression: &MetricExpr,
    leaf: Vec<MetricSeries>,
) -> Vec<MetricSeries> {
    match expression {
        MetricExpr::Range(_) => leaf,
        MetricExpr::Vector {
            op,
            grouping,
            inner,
        } => aggregate(*op, grouping, evaluate_vectors(inner, leaf)),
    }
}

/// Evaluates a metric expression: range aggregations in the engine, vector
/// aggregations here, step by step.
fn evaluate(
    engine: &Snapshot,
    tenant: &str,
    expression: &MetricExpr,
    start: u64,
    end: u64,
    step: u64,
) -> Result<Vec<MetricSeries>, crate::engine::Error> {
    match expression {
        MetricExpr::Range(range) => engine.metric(tenant, range, start, end, step),
        MetricExpr::Vector {
            op,
            grouping,
            inner,
        } => Ok(aggregate(
            *op,
            grouping,
            evaluate(engine, tenant, inner, start, end, step)?,
        )),
    }
}

fn group_labels(grouping: &MetricGrouping, labels: &[Label]) -> Labels {
    labels
        .iter()
        .filter(|label| grouping.keeps(&label.name) && !matches!(grouping, MetricGrouping::Stream))
        .cloned()
        .collect()
}

/// A vector aggregation applied at every timestamp, as Prometheus applies it.
fn aggregate(
    op: VectorOp,
    grouping: &MetricGrouping,
    input: Vec<MetricSeries>,
) -> Vec<MetricSeries> {
    // (group, timestamp) -> the input series' values there.
    let mut cells: BTreeMap<(Labels, u64), Vec<(usize, f64)>> = BTreeMap::new();
    for (index, series) in input.iter().enumerate() {
        let group = group_labels(grouping, &series.labels);
        for &(time, value) in &series.samples {
            cells
                .entry((group.clone(), time))
                .or_default()
                .push((index, value));
        }
    }
    if let VectorOp::TopK(k) | VectorOp::BottomK(k) = op {
        // Each input series keeps the timestamps where it ranks in its group.
        let mut kept: BTreeMap<usize, Vec<(u64, f64)>> = BTreeMap::new();
        for ((_, time), mut values) in cells {
            values.sort_by(|a, b| {
                let order = a.1.total_cmp(&b.1);
                if matches!(op, VectorOp::TopK(_)) {
                    order.reverse()
                } else {
                    order
                }
            });
            for (index, value) in values.into_iter().take(k) {
                kept.entry(index).or_default().push((time, value));
            }
        }
        let mut input: Vec<Option<MetricSeries>> = input.into_iter().map(Some).collect();
        return kept
            .into_iter()
            .filter_map(|(index, samples)| {
                input[index].take().map(|series| MetricSeries {
                    labels: series.labels,
                    samples,
                })
            })
            .collect();
    }
    let mut output: BTreeMap<Labels, Vec<(u64, f64)>> = BTreeMap::new();
    for ((group, time), values) in cells {
        let numbers = values.iter().map(|(_, value)| *value);
        let value = match op {
            VectorOp::Sum => numbers.sum(),
            VectorOp::Count => values.len() as f64,
            VectorOp::Max => numbers.fold(f64::NEG_INFINITY, f64::max),
            VectorOp::Min => numbers.fold(f64::INFINITY, f64::min),
            VectorOp::Average => numbers.sum::<f64>() / values.len() as f64,
            VectorOp::TopK(_) | VectorOp::BottomK(_) => unreachable!(),
        };
        output.entry(group).or_default().push((time, value));
    }
    output
        .into_iter()
        .map(|(labels, samples)| MetricSeries { labels, samples })
        .collect()
}

fn as_map(labels: &[Label]) -> Map<String, Value> {
    labels
        .iter()
        .map(|label| (label.name.clone(), Value::String(label.value.clone())))
        .collect()
}

fn streams(rows: Vec<Row>, categorized: bool, replace_metadata: bool) -> Vec<Value> {
    let mut grouped: BTreeMap<Arc<[Label]>, Vec<Value>> = BTreeMap::new();
    for Row {
        mut labels,
        event,
        parsed,
    } in rows
    {
        let mut value = vec![
            event.timestamp_ns.to_string().into(),
            event.line.clone().into(),
        ];
        // A `drop` or `keep` stage's removals leave every label set.
        let mut parsed = parsed;
        let markers = parsed.len() - model::parsed_only(&parsed).len();
        let dropped: Vec<Label> = parsed.drain(..markers).collect();
        if !dropped.is_empty() {
            labels = model::without_dropped(&labels, &dropped).into();
        }
        // Under Loki 3.6's rule a parsed field replaces same-named metadata.
        let metadata: Vec<Label> = event
            .metadata
            .into_iter()
            .filter(|label| !model::was_dropped(&dropped, &label.name))
            .filter(|label| !replace_metadata || model::find_label(&parsed, &label.name).is_none())
            .collect();
        if categorized {
            let mut categories = Map::new();
            if !metadata.is_empty() {
                categories.insert(
                    "structuredMetadata".into(),
                    Value::Object(as_map(&metadata)),
                );
            }
            if !parsed.is_empty() {
                categories.insert("parsed".into(), Value::Object(as_map(&parsed)));
            }
            value.push(Value::Object(categories));
        } else if !parsed.is_empty() || !metadata.is_empty() {
            // Without categories Loki returns stream labels, structured
            // metadata and parsed fields as one label set.
            let mut merged: BTreeMap<_, _> = labels
                .iter()
                .map(|label| (label.name.clone(), label.value.clone()))
                .collect();
            for Label { name, value } in metadata.into_iter().chain(parsed) {
                merged.entry(name).or_insert(value);
            }
            labels = merged
                .into_iter()
                .map(|(name, value)| Label { name, value })
                .collect();
        }
        grouped.entry(labels).or_default().push(Value::Array(value));
    }
    grouped
        .into_iter()
        .map(|(labels, values)| json!({"stream": as_map(&labels), "values": values}))
        .collect()
}

#[cfg(test)]
mod timestamp_tests {
    use super::{metric_bounds, timestamp};

    #[test]
    fn short_integers_are_seconds_as_in_loki() {
        assert_eq!(timestamp("1796031420").unwrap(), 1_796_031_420_000_000_000);
        assert_eq!(timestamp("0").unwrap(), 0);
        assert_eq!(timestamp("12345678901").unwrap(), 12_345_678_901);
        assert_eq!(
            timestamp("1796031420000000000").unwrap(),
            1_796_031_420_000_000_000
        );
    }

    #[test]
    fn rfc3339_preserves_offset_fraction_leap_and_nonnegative_i64_bounds() {
        for (source, expected) in [
            ("1970-01-01T07:00:00.000000123+07:00", 123),
            ("2016-12-31T23:59:60.123Z", 1_483_228_800_123_000_000),
            ("1970-01-01T00:00:00Z", 0),
            ("2262-04-11T23:47:16.854775807Z", i64::MAX as u64),
        ] {
            assert_eq!(timestamp(source).unwrap(), expected, "{source}");
        }
        for source in [
            "1969-12-31T23:59:59.999999999Z",
            "2262-04-11T23:47:16.854775808Z",
            "9999-12-31T23:59:59Z",
            "2025-02-29T00:00:00Z",
        ] {
            assert!(timestamp(source).is_err(), "{source}");
        }
    }

    #[test]
    fn metric_bounds_move_both_ends_down_to_the_step_grid() {
        let step = 60_000_000_000;
        // Loki 3.6 with align_queries_with_step: an end at 994.05 s ends at 960 s.
        assert_eq!(
            metric_bounds(879_424_000_000, 994_050_000_000, step).unwrap(),
            (840_000_000_000, 960_000_000_000)
        );
        assert_eq!(metric_bounds(5, 5, step).unwrap(), (5, 5));
    }
}
