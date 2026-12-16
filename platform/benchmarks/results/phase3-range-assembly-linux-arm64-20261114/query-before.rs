mod binary;

use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

use artemis_protocol::remote_write::Label;
use promql_parser::{
    label::MatchOp,
    parser::{self, Expr, LabelModifier, VectorSelector},
};
use serde_json::{Value as JsonValue, json};

use crate::engine::{Engine, EngineError, Matcher, Point, Series, Timestamp};

const LOOKBACK_NS: i128 = 300_000_000_000;
const MAX_INPUT_POINTS: usize = 100_000;
const MAX_SERIES: usize = 10_000;
const MAX_OUTPUT_POINTS: usize = 100_000;
const MAX_EVALUATIONS: usize = 11_000;
const MAX_WORK: usize = 2_000_000;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Engine(#[from] EngineError),
}

pub fn nanos(time: Timestamp) -> i128 {
    i128::from(time.millis) * 1_000_000 + i128::from(time.sub_millis_ns)
}
pub fn timestamp(ns: i128) -> Result<Timestamp, Error> {
    Ok(Timestamp {
        millis: i64::try_from(ns.div_euclid(1_000_000))
            .map_err(|_| Error::Invalid("timestamp out of range"))?,
        sub_millis_ns: ns.rem_euclid(1_000_000) as u32,
    })
}
pub fn now() -> Timestamp {
    timestamp(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as i128,
    )
    .expect("system timestamp fits i64 milliseconds")
}
pub fn parse_time(source: &str) -> Result<Timestamp, Error> {
    if let Ok(seconds) = source.parse::<f64>() {
        if !seconds.is_finite() || seconds.abs() > 253_402_300_800.0 {
            return Err(Error::Invalid("timestamp out of range"));
        }
        let negative = source.starts_with('-');
        let unsigned = source.trim_start_matches(['+', '-']);
        let (mantissa, exponent) = unsigned
            .split_once(['e', 'E'])
            .map_or((unsigned, 0), |(mantissa, exponent)| {
                (mantissa, exponent.parse::<i32>().unwrap_or(i32::MAX))
            });
        let decimals = mantissa.split_once('.').map_or(0, |(_, tail)| tail.len());
        let digits: String = mantissa.chars().filter(|ch| *ch != '.').collect();
        let coefficient = digits
            .parse::<i128>()
            .map_err(|_| Error::Invalid("timestamp precision exceeds numeric budget"))?;
        let shift = 9i64 + i64::from(exponent) - decimals as i64;
        let magnitude = if shift >= 0 {
            let power = u32::try_from(shift)
                .ok()
                .and_then(|shift| 10i128.checked_pow(shift))
                .ok_or(Error::Invalid("timestamp out of range"))?;
            coefficient
                .checked_mul(power)
                .ok_or(Error::Invalid("timestamp out of range"))?
        } else if shift < -38 {
            0
        } else {
            let divisor = 10i128.pow((-shift) as u32);
            coefficient / divisor + i128::from(coefficient % divisor >= divisor / 2)
        };
        return timestamp(if negative { -magnitude } else { magnitude });
    }
    let parsed = chrono::DateTime::parse_from_rfc3339(source)
        .map_err(|_| Error::Invalid("time requires Unix seconds or RFC3339"))?;
    timestamp(
        i128::from(parsed.timestamp()) * 1_000_000_000
            + i128::from(parsed.timestamp_subsec_nanos()),
    )
}
pub fn parse_step(source: &str) -> Result<i128, Error> {
    let seconds = source.parse::<f64>().ok();
    if seconds.is_some_and(|n| !n.is_finite() || n <= 0.0 || n > 31_536_000.0) {
        return Err(Error::Invalid("step out of range"));
    }
    let ns = if let Some(seconds) = seconds {
        (seconds * 1e9).round() as i128
    } else {
        promql_parser::util::parse_duration(source)
            .map_err(|_| Error::Invalid("step requires positive seconds or a Prometheus duration"))?
            .as_nanos() as i128
    };
    if ns <= 0 || ns > 31_536_000_000_000_000 {
        return Err(Error::Invalid("step out of range"));
    }
    Ok(ns)
}

pub fn parse(source: &str) -> Result<Expr, Error> {
    if source.is_empty() || source.len() > 4_096 {
        return Err(Error::Invalid("query exceeds 4096-byte limit or is empty"));
    }
    let (mut quoted, mut escaped, mut depth, mut punctuation) = (None, false, 0usize, 0usize);
    let mut unquoted = String::with_capacity(source.len());
    let mut square_depth = 0usize;
    let mut comment = false;
    for ch in source.chars() {
        if comment {
            unquoted.push(' ');
            if ch == '\n' {
                comment = false;
            }
        } else if let Some(quote) = quoted {
            unquoted.push(' ');
            if escaped {
                escaped = false;
            } else if ch == '\\' && quote != '`' {
                escaped = true;
            } else if ch == quote {
                quoted = None;
            }
        } else if matches!(ch, '"' | '\'' | '`') {
            unquoted.push(' ');
            quoted = Some(ch);
        } else if ch == '#' {
            comment = true;
            unquoted.push(' ');
        } else {
            unquoted.push(if ch == ':' && square_depth == 0 {
                ' '
            } else {
                ch
            });
            if ch == '[' {
                square_depth += 1;
            } else if ch == ']' {
                square_depth = square_depth.saturating_sub(1);
            }
            if !ch.is_alphanumeric() && ch != '_' && !ch.is_whitespace() {
                punctuation += 1;
                if matches!(ch, '(' | '[' | '{') {
                    depth += 1;
                } else if matches!(ch, ')' | ']' | '}') {
                    depth = depth.saturating_sub(1);
                }
                if depth > 32 || punctuation > 128 {
                    return Err(Error::Invalid("query nesting or syntax budget exceeded"));
                }
            }
        }
    }
    // Numeric durations otherwise reach an infallible std Duration constructor in the parser.
    static NUMERIC_DURATION: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let numbers = NUMERIC_DURATION.get_or_init(|| {
        regex::Regex::new(r"(?:\[|:|\boffset\s+)\s*([^\s\]:]+)").expect("constant duration regex")
    });
    for capture in numbers.captures_iter(&unquoted) {
        if promql_parser::util::parse_str_radix(&capture[1])
            .is_ok_and(|number| !number.is_finite() || !(0.0..=31_536_000.0).contains(&number))
        {
            return Err(Error::Invalid("numeric duration out of range"));
        }
    }
    parser::parse(source).map_err(|_| Error::Invalid("invalid PromQL expression"))
}

pub fn selector(vs: &VectorSelector) -> Result<Vec<Matcher>, Error> {
    if vs.offset.is_some() || vs.at.is_some() || !vs.matchers.or_matchers.is_empty() {
        return Err(Error::Invalid(
            "offset, @ modifiers and OR selectors are unsupported",
        ));
    }
    let mut matchers = Vec::new();
    if let Some(name) = &vs.name {
        matchers.push(Matcher::Equal("__name__".into(), name.clone()));
    }
    for matcher in &vs.matchers.matchers {
        match &matcher.op {
            MatchOp::Equal => {
                matchers.push(Matcher::Equal(matcher.name.clone(), matcher.value.clone()))
            }
            MatchOp::NotEqual => matchers.push(Matcher::NotEqual(
                matcher.name.clone(),
                matcher.value.clone(),
            )),
            MatchOp::Re(_) | MatchOp::NotRe(_) => {
                let regex = regex::RegexBuilder::new(&format!("^(?:{})$", matcher.value))
                    .size_limit(262_144)
                    .dfa_size_limit(262_144)
                    .dot_matches_new_line(true)
                    .build()
                    .map_err(|_| Error::Invalid("regular expression budget exceeded"))?;
                matchers.push(Matcher::Regex(
                    matcher.name.clone(),
                    regex,
                    matches!(matcher.op, MatchOp::NotRe(_)),
                ));
            }
        }
    }
    if matchers.len() > 64 {
        return Err(Error::Invalid("too many label matchers"));
    }
    Ok(matchers)
}

enum Plan {
    Scalar(f64),
    Select(Vec<Series>, Option<i128>),
    Unary(Box<Plan>),
    Binary(binary::Binary, Box<Plan>, Box<Plan>),
    Aggregate(String, Option<LabelModifier>, Box<Plan>),
    Function(String, Box<Plan>),
    HistogramQuantile(Box<Plan>, Box<Plan>),
    Counter(CounterFunction, i128, Vec<CounterSeries>),
}

#[derive(Clone, Copy)]
enum CounterFunction {
    Rate,
    Increase,
    InstantRate,
    Resets,
}

impl CounterFunction {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "rate" => Self::Rate,
            "increase" => Self::Increase,
            "irate" => Self::InstantRate,
            "resets" => Self::Resets,
            _ => return None,
        })
    }

    fn sample(
        self,
        row: &CounterSeries,
        start: usize,
        end: usize,
        lower: i128,
        upper: i128,
        work: &mut usize,
    ) -> Result<Option<f64>, Error> {
        let points = &row.points[start..end];
        let resets = || {
            // A reset counts only when both its adjacent samples are in the window.
            let left = row.resets.partition_point(|index| *index <= start);
            let right = row.resets[left..].partition_point(|index| *index < end);
            &row.resets[left..left + right]
        };
        if matches!(self, Self::Resets) {
            return Ok((!points.is_empty()).then(|| resets().len() as f64));
        }
        if points.len() < 2 {
            return Ok(None);
        }
        let last = &points[points.len() - 1];
        let (last_time, last_value) = point(last);
        if matches!(self, Self::InstantRate) {
            let (previous_time, previous_value) = point(&points[points.len() - 2]);
            let increase = if last_value < previous_value {
                last_value
            } else {
                last_value - previous_value
            };
            return Ok(Some(increase / seconds(last_time - previous_time)));
        }
        let (first_time, first_value) = point(&points[0]);
        let resets = resets();
        charge(work, resets.len())?;
        let mut increase = last_value - first_value;
        for index in resets {
            increase += row.points[*index - 1].value.expect("stored value").as_f64();
        }
        let observed = seconds(last_time - first_time);
        let average = observed / (points.len() - 1) as f64;
        let extrapolate = |gap| {
            if gap >= average * 1.1 {
                average / 2.0
            } else {
                gap
            }
        };
        let mut before = extrapolate(seconds(first_time - lower));
        let after = extrapolate(seconds(upper - last_time));
        if increase > 0.0 && first_value >= 0.0 {
            before = before.min(observed * (first_value / increase));
        }
        let mut factor = (observed + before + after) / observed;
        if matches!(self, Self::Rate) {
            factor /= seconds(upper - lower);
        }
        Ok(Some(increase * factor))
    }
}

struct CounterSeries {
    labels: Vec<Label>,
    points: Vec<Point>,
    resets: Vec<usize>,
}

impl CounterSeries {
    fn new(mut series: Series) -> Self {
        series
            .points
            .retain(|point| !point.value.expect("stored value").is_stale());
        let resets = series
            .points
            .windows(2)
            .enumerate()
            .filter_map(|(index, pair)| {
                let first = pair[0].value.expect("stored value").as_f64();
                let second = pair[1].value.expect("stored value").as_f64();
                (second < first).then_some(index + 1)
            })
            .collect();
        drop_metric(&mut series.labels);
        Self {
            labels: series.labels,
            points: series.points,
            resets,
        }
    }
}

fn point(point: &Point) -> (i128, f64) {
    (
        nanos(point.timestamp.expect("stored time")),
        point.value.expect("stored value").as_f64(),
    )
}

fn seconds(ns: i128) -> f64 {
    ns as f64 / 1e9
}

fn charge(work: &mut usize, units: usize) -> Result<(), Error> {
    *work += units;
    if *work > MAX_WORK {
        return Err(Error::Invalid("query evaluation work budget exceeded"));
    }
    Ok(())
}

struct Sample {
    labels: Vec<Label>,
    value: f64,
}

#[derive(Default)]
pub(crate) struct Annotations {
    invalid_quantile: bool,
    invalid_bucket: bool,
    repaired_buckets: bool,
}

impl Annotations {
    pub(crate) fn add_to(self, response: &mut JsonValue) {
        let mut warnings = Vec::new();
        if self.invalid_quantile {
            warnings.push("PromQL warning: quantile fraction must be between 0 and 1");
        }
        if self.invalid_bucket {
            warnings.push("PromQL warning: ignored sample with missing or invalid le label");
        }
        if !warnings.is_empty() {
            response["warnings"] = json!(warnings);
        }
        if self.repaired_buckets {
            response["infos"] =
                json!(["PromQL info: histogram_quantile corrected non-monotonic bucket counts"]);
        }
    }
}

#[derive(Default)]
struct Evaluation {
    work: usize,
    annotations: Annotations,
}

impl Evaluation {
    fn histogram_quantile(
        &mut self,
        fraction: f64,
        samples: Vec<Sample>,
    ) -> Result<Vec<Sample>, Error> {
        charge(&mut self.work, samples.len())?;
        self.annotations.invalid_quantile |= !(0.0..=1.0).contains(&fraction);
        let mut histograms = BTreeMap::<Vec<Label>, Vec<(f64, f64)>>::new();
        for mut sample in samples {
            let upper = sample
                .labels
                .iter()
                .find(|label| label.name == "le")
                .and_then(|label| label.value.parse::<f64>().ok())
                .filter(|value| !value.is_nan());
            let Some(upper) = upper else {
                self.annotations.invalid_bucket = true;
                continue;
            };
            sample.labels.retain(|label| label.name != "le");
            histograms
                .entry(sample.labels)
                .or_default()
                .push((upper, sample.value));
        }
        let mut output = Vec::with_capacity(histograms.len());
        for (mut labels, mut buckets) in histograms {
            let sorting_work = buckets.len() * buckets.len().ilog2() as usize;
            charge(&mut self.work, sorting_work)?;
            let value = bucket_quantile(fraction, &mut buckets, &mut self.annotations);
            drop_metric(&mut labels);
            output.push(Sample { labels, value });
        }
        Ok(output)
    }
}

fn bucket_quantile(
    fraction: f64,
    buckets: &mut Vec<(f64, f64)>,
    annotations: &mut Annotations,
) -> f64 {
    if fraction.is_nan() {
        return f64::NAN;
    }
    if fraction < 0.0 {
        return f64::NEG_INFINITY;
    }
    if fraction > 1.0 {
        return f64::INFINITY;
    }

    buckets.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    if buckets.last().expect("nonempty histogram").0 != f64::INFINITY {
        return f64::NAN;
    }
    buckets.dedup_by(|current, previous| {
        if current.0 == previous.0 {
            previous.1 += current.1;
            true
        } else {
            false
        }
    });
    let mut previous = buckets[0].1;
    for (_, count) in &mut buckets[1..] {
        let scale = previous.abs() + count.abs();
        let difference = (*count - previous).abs();
        let small = if previous == 0.0 || *count == 0.0 || scale < f64::MIN_POSITIVE {
            difference < 1e-12 * f64::MIN_POSITIVE
        } else {
            difference / scale.min(f64::MAX) < 1e-12
        };
        if small || *count < previous {
            annotations.repaired_buckets |= !small;
            *count = previous;
        } else {
            previous = *count;
        }
    }
    if buckets.len() < 2 || previous == 0.0 {
        return f64::NAN;
    }
    let rank = fraction * previous;
    let finite = &buckets[..buckets.len() - 1];
    let index =
        finite.partition_point(|(_, count)| count.is_nan() || rank.is_nan() || *count < rank);
    let Some(&(upper, count)) = finite.get(index) else {
        return finite.last().expect("finite bucket").0;
    };
    if index == 0 && upper <= 0.0 {
        return upper;
    }
    let (lower, preceding) = index
        .checked_sub(1)
        .map_or((0.0, 0.0), |index| finite[index]);
    lower + (upper - lower) * ((rank - preceding) / (count - preceding))
}

enum Output {
    Scalar(f64),
    Vector(Vec<Sample>),
    Matrix(Vec<Series>),
}

struct Planner<'a> {
    engine: &'a Engine,
    tenant: &'a str,
    start: Timestamp,
    end: Timestamp,
    input_points: usize,
    input_bytes: usize,
    nodes: usize,
}

impl Planner<'_> {
    fn build(&mut self, expr: &Expr, depth: usize) -> Result<Plan, Error> {
        self.nodes += 1;
        if depth > 32 || self.nodes > 128 {
            return Err(Error::Invalid("expression budget exceeded"));
        }
        let mut select = |vs: &VectorSelector, range: Option<i128>| -> Result<Plan, Error> {
            if range.is_some_and(|ns| ns <= 0 || ns > 2_592_000_000_000_000) {
                return Err(Error::Invalid("range selector exceeds 30 days"));
            }
            let lower = timestamp(nanos(self.start) - range.unwrap_or(LOOKBACK_NS))?;
            let matchers = selector(vs)?;
            let rows = if range.is_none() {
                self.engine.select_instant_window(
                    self.tenant,
                    &matchers,
                    lower,
                    (self.start, self.end),
                    MAX_SERIES,
                    MAX_INPUT_POINTS - self.input_points,
                )?
            } else {
                self.engine.select(
                    self.tenant,
                    &matchers,
                    lower,
                    self.end,
                    MAX_SERIES,
                    MAX_INPUT_POINTS - self.input_points,
                )?
            };
            self.input_points += rows.iter().map(|series| series.points.len()).sum::<usize>();
            self.input_bytes += rows
                .iter()
                .map(|series| {
                    128 * series.points.len()
                        + series
                            .labels
                            .iter()
                            .map(|label| 128 + label.name.len() + label.value.len())
                            .sum::<usize>()
                })
                .sum::<usize>();
            if self.input_bytes > 16_777_216 {
                return Err(Error::Invalid("query input byte budget exceeded"));
            }
            Ok(Plan::Select(rows, range))
        };
        Ok(match expr {
            Expr::NumberLiteral(number) => Plan::Scalar(number.val),
            Expr::VectorSelector(vs) => select(vs, None)?,
            Expr::MatrixSelector(ms) => select(&ms.vs, Some(ms.range.as_nanos() as i128))?,
            Expr::Paren(paren) => self.build(&paren.expr, depth + 1)?,
            Expr::Unary(unary) => Plan::Unary(Box::new(self.build(&unary.expr, depth + 1)?)),
            Expr::Binary(binary) => Plan::Binary(
                binary::Binary::new(binary.op, binary.modifier.clone())?,
                Box::new(self.build(&binary.lhs, depth + 1)?),
                Box::new(self.build(&binary.rhs, depth + 1)?),
            ),
            Expr::Aggregate(aggregate) => {
                let op = aggregate.op.to_string();
                if aggregate.param.is_some()
                    || !["sum", "count", "avg", "min", "max", "group"].contains(&op.as_str())
                {
                    return Err(Error::Invalid("unsupported aggregation"));
                }
                Plan::Aggregate(
                    op,
                    aggregate.modifier.clone(),
                    Box::new(self.build(&aggregate.expr, depth + 1)?),
                )
            }
            Expr::Call(call) if call.func.name == "histogram_quantile" => Plan::HistogramQuantile(
                Box::new(self.build(&call.args.args[0], depth + 1)?),
                Box::new(self.build(&call.args.args[1], depth + 1)?),
            ),
            Expr::Call(call)
                if call.args.args.len() == 1
                    && CounterFunction::parse(call.func.name).is_some() =>
            {
                let function = CounterFunction::parse(call.func.name).expect("matched function");
                let Plan::Select(rows, Some(range)) = self.build(&call.args.args[0], depth + 1)?
                else {
                    return Err(Error::Invalid("counter function requires a range selector"));
                };
                Plan::Counter(
                    function,
                    range,
                    rows.into_iter().map(CounterSeries::new).collect(),
                )
            }
            Expr::Call(call)
                if call.args.args.len() == 1
                    && [
                        "abs",
                        "ceil",
                        "floor",
                        "sqrt",
                        "last_over_time",
                        "count_over_time",
                        "sum_over_time",
                        "avg_over_time",
                        "vector",
                        "scalar",
                    ]
                    .contains(&call.func.name) =>
            {
                Plan::Function(
                    call.func.name.into(),
                    Box::new(self.build(&call.args.args[0], depth + 1)?),
                )
            }
            _ => {
                return Err(Error::Invalid(
                    "expression is outside the implemented PromQL subset",
                ));
            }
        })
    }
}

fn drop_metric(labels: &mut Vec<Label>) {
    labels.retain(|label| label.name != "__name__");
}
impl Plan {
    fn evaluate(&self, time: Timestamp, evaluation: &mut Evaluation) -> Result<Output, Error> {
        charge(&mut evaluation.work, 1)?;
        Ok(match self {
            Self::Scalar(value) => Output::Scalar(*value),
            Self::Select(rows, range) => {
                let mut vector = Vec::new();
                let mut matrix = Vec::new();
                let lower = nanos(time) - range.unwrap_or(LOOKBACK_NS);
                for row in rows {
                    charge(&mut evaluation.work, 1)?;
                    let end = row
                        .points
                        .partition_point(|point| point.timestamp.expect("stored time") <= time);
                    if range.is_some() {
                        let start = row.points[..end].partition_point(|point| {
                            nanos(point.timestamp.expect("stored time")) <= lower
                        });
                        let points: Vec<_> = row.points[start..end]
                            .iter()
                            .filter(|point| !point.value.expect("stored value").is_stale())
                            .cloned()
                            .collect();
                        charge(&mut evaluation.work, end - start)?;
                        if !points.is_empty() {
                            matrix.push(Series {
                                labels: row.labels.clone(),
                                points,
                            });
                        }
                    } else if let Some(point) = end.checked_sub(1).map(|index| &row.points[index])
                        && nanos(point.timestamp.expect("stored time")) > lower
                        && !point.value.expect("stored value").is_stale()
                    {
                        vector.push(Sample {
                            labels: row.labels.clone(),
                            value: point.value.expect("stored value").as_f64(),
                        });
                    }
                }
                if range.is_some() {
                    Output::Matrix(matrix)
                } else {
                    Output::Vector(vector)
                }
            }
            Self::Counter(function, range, rows) => {
                charge(&mut evaluation.work, rows.len())?;
                let upper = nanos(time);
                let lower = upper - range;
                let mut samples = Vec::new();
                for row in rows {
                    let end = row
                        .points
                        .partition_point(|point| point.timestamp.expect("stored time") <= time);
                    let start = row.points[..end].partition_point(|point| {
                        nanos(point.timestamp.expect("stored time")) <= lower
                    });
                    if let Some(value) =
                        function.sample(row, start, end, lower, upper, &mut evaluation.work)?
                    {
                        samples.push(Sample {
                            labels: row.labels.clone(),
                            value,
                        });
                    }
                }
                Output::Vector(samples)
            }
            Self::Unary(inner) => match inner.evaluate(time, evaluation)? {
                Output::Scalar(value) => Output::Scalar(-value),
                Output::Vector(mut samples) => {
                    for sample in &mut samples {
                        sample.value = -sample.value;
                    }
                    Output::Vector(samples)
                }
                _ => {
                    return Err(Error::Invalid(
                        "unary arithmetic requires scalar or instant vector",
                    ));
                }
            },
            Self::Binary(binary, lhs, rhs) => binary.evaluate(
                lhs.evaluate(time, evaluation)?,
                rhs.evaluate(time, evaluation)?,
                &mut evaluation.work,
            )?,
            Self::Aggregate(op, grouping, inner) => {
                let Output::Vector(samples) = inner.evaluate(time, evaluation)? else {
                    return Err(Error::Invalid("aggregation requires instant vector"));
                };
                let mut groups: BTreeMap<Vec<Label>, (f64, usize)> = BTreeMap::new();
                for sample in samples {
                    let labels = sample
                        .labels
                        .into_iter()
                        .filter(|label| match grouping {
                            Some(LabelModifier::Include(names)) => {
                                names.labels.contains(&label.name)
                            }
                            Some(LabelModifier::Exclude(names)) => {
                                label.name != "__name__" && !names.labels.contains(&label.name)
                            }
                            None => false,
                        })
                        .collect::<Vec<_>>();
                    let group = groups.entry(labels).or_insert((
                        if op == "min" || op == "max" {
                            f64::NAN
                        } else {
                            0.0
                        },
                        0,
                    ));
                    group.0 = match op.as_str() {
                        "min" => {
                            if group.0.is_nan() || sample.value < group.0 {
                                sample.value
                            } else {
                                group.0
                            }
                        }
                        "max" => {
                            if group.0.is_nan() || sample.value > group.0 {
                                sample.value
                            } else {
                                group.0
                            }
                        }
                        _ => group.0 + sample.value,
                    };
                    group.1 += 1;
                }
                Output::Vector(
                    groups
                        .into_iter()
                        .map(|(labels, (value, count))| Sample {
                            labels,
                            value: match op.as_str() {
                                "count" => count as f64,
                                "avg" => value / count as f64,
                                "group" => 1.0,
                                _ => value,
                            },
                        })
                        .collect(),
                )
            }
            Self::HistogramQuantile(fraction, inner) => {
                let Output::Scalar(fraction) = fraction.evaluate(time, evaluation)? else {
                    return Err(Error::Invalid(
                        "histogram quantile requires a scalar fraction",
                    ));
                };
                let Output::Vector(samples) = inner.evaluate(time, evaluation)? else {
                    return Err(Error::Invalid(
                        "histogram quantile requires an instant vector",
                    ));
                };
                Output::Vector(evaluation.histogram_quantile(fraction, samples)?)
            }
            Self::Function(name, inner) => match inner.evaluate(time, evaluation)? {
                Output::Scalar(value) if name == "vector" => Output::Vector(vec![Sample {
                    labels: vec![],
                    value,
                }]),
                Output::Vector(samples) if name == "scalar" => {
                    Output::Scalar(if samples.len() == 1 {
                        samples[0].value
                    } else {
                        f64::NAN
                    })
                }
                Output::Vector(mut samples)
                    if ["abs", "floor", "ceil", "sqrt"].contains(&name.as_str()) =>
                {
                    for sample in &mut samples {
                        sample.value = match name.as_str() {
                            "abs" => sample.value.abs(),
                            "floor" => sample.value.floor(),
                            "ceil" => sample.value.ceil(),
                            _ => sample.value.sqrt(),
                        };
                        drop_metric(&mut sample.labels);
                    }
                    Output::Vector(samples)
                }
                Output::Matrix(rows) if name.ends_with("_over_time") => Output::Vector(
                    rows.into_iter()
                        .map(|row| {
                            let count = row.points.len();
                            let value = match name.as_str() {
                                "last_over_time" => row
                                    .points
                                    .last()
                                    .expect("nonempty range")
                                    .value
                                    .expect("stored value")
                                    .as_f64(),
                                "count_over_time" => count as f64,
                                _ => {
                                    let sum = row
                                        .points
                                        .iter()
                                        .map(|point| point.value.expect("stored value").as_f64())
                                        .sum::<f64>();
                                    if name == "avg_over_time" {
                                        sum / count as f64
                                    } else {
                                        sum
                                    }
                                }
                            };
                            let mut labels = row.labels;
                            if name != "last_over_time" {
                                drop_metric(&mut labels);
                            }
                            Sample { labels, value }
                        })
                        .collect(),
                ),
                _ => return Err(Error::Invalid("unsupported function argument type")),
            },
        })
    }
}

fn value_string(value: f64) -> String {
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
fn metric(labels: &[Label]) -> BTreeMap<&str, &str> {
    labels
        .iter()
        .map(|label| (label.name.as_str(), label.value.as_str()))
        .collect()
}
fn sample_json(time: Timestamp, value: f64) -> JsonValue {
    json!([nanos(time) as f64 / 1e9, value_string(value)])
}

fn checked_samples(samples: Vec<Sample>) -> Result<Vec<Sample>, Error> {
    let mut unique = BTreeMap::new();
    for sample in samples {
        if unique.insert(sample.labels, sample.value).is_some() {
            return Err(Error::Invalid("expression produces duplicate label sets"));
        }
    }
    Ok(unique
        .into_iter()
        .map(|(labels, value)| Sample { labels, value })
        .collect())
}

pub fn instant(
    engine: &Engine,
    tenant: &str,
    source: &str,
    time: Timestamp,
) -> Result<JsonValue, Error> {
    instant_annotated(engine, tenant, source, time).map(|(data, _)| data)
}

pub(crate) fn instant_annotated(
    engine: &Engine,
    tenant: &str,
    source: &str,
    time: Timestamp,
) -> Result<(JsonValue, Annotations), Error> {
    let expr = parse(source)?;
    let plan = Planner {
        engine,
        tenant,
        start: time,
        end: time,
        input_points: 0,
        input_bytes: 0,
        nodes: 0,
    }
    .build(&expr, 0)?;
    let mut evaluation = Evaluation::default();
    let output = plan.evaluate(time, &mut evaluation)?;
    let data = match output {
        Output::Scalar(value) => json!({"resultType":"scalar", "result": sample_json(time, value)}),
        Output::Vector(samples) => {
            json!({"resultType":"vector", "result": checked_samples(samples)?.into_iter().map(|sample| json!({"metric":metric(&sample.labels),"value":sample_json(time,sample.value)})).collect::<Vec<_>>()})
        }
        Output::Matrix(rows) => {
            json!({"resultType":"matrix", "result": rows.into_iter().map(|row| json!({"metric":metric(&row.labels),"values":row.points.iter().map(|point| sample_json(point.timestamp.expect("stored time"),point.value.expect("stored value").as_f64())).collect::<Vec<_>>()})).collect::<Vec<_>>()})
        }
    };
    Ok((data, evaluation.annotations))
}

pub fn range(
    engine: &Engine,
    tenant: &str,
    source: &str,
    start: Timestamp,
    end: Timestamp,
    step: i128,
) -> Result<JsonValue, Error> {
    range_annotated(engine, tenant, source, start, end, step).map(|(data, _)| data)
}

pub(crate) fn range_annotated(
    engine: &Engine,
    tenant: &str,
    source: &str,
    start: Timestamp,
    end: Timestamp,
    step: i128,
) -> Result<(JsonValue, Annotations), Error> {
    if start > end || step <= 0 {
        return Err(Error::Invalid("invalid range or step"));
    }
    let evaluations = (nanos(end) - nanos(start)) / step + 1;
    if evaluations > MAX_EVALUATIONS as i128 {
        return Err(Error::Invalid("range exceeds 11000 evaluations"));
    }
    let expr = parse(source)?;
    let plan = Planner {
        engine,
        tenant,
        start,
        end,
        input_points: 0,
        input_bytes: 0,
        nodes: 0,
    }
    .build(&expr, 0)?;
    let mut rows: BTreeMap<Vec<Label>, Vec<JsonValue>> = BTreeMap::new();
    let mut count = 0;
    let mut evaluation = Evaluation::default();
    for index in 0..evaluations {
        let time = timestamp(nanos(start) + index * step)?;
        let samples = match plan.evaluate(time, &mut evaluation)? {
            Output::Scalar(value) => vec![Sample {
                labels: vec![],
                value,
            }],
            Output::Vector(samples) => checked_samples(samples)?,
            _ => {
                return Err(Error::Invalid(
                    "range query requires scalar or instant vector expression",
                ));
            }
        };
        count += samples.len();
        if count > MAX_OUTPUT_POINTS {
            return Err(Error::Invalid("result point budget exceeded"));
        }
        for sample in samples {
            rows.entry(sample.labels)
                .or_default()
                .push(sample_json(time, sample.value));
        }
    }
    let data = json!({"resultType":"matrix","result":rows.into_iter().map(|(labels,values)|json!({"metric":metric(&labels),"values":values})).collect::<Vec<_>>()});
    Ok((data, evaluation.annotations))
}
