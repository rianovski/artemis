//! PromQL / MetricsQL functions beyond the counter family and
//! `histogram_quantile`: instant transforms, `*_over_time` rollups, label
//! rewriting, `absent`, `time()` and sorting.

use std::ops::Range;

use artemis_protocol::remote_write::Label;
use promql_parser::{label::MatchOp, parser::Expr};

use super::{
    Dialect, Error, Evaluation, Output, Plan, Row, Sample, Samples, charge, drop_metric, nanos,
    seconds, sweep::Leaf,
};
use crate::engine::Timestamp;

const INSTANT: &[&str] = &[
    "abs",
    "ceil",
    "floor",
    "sqrt",
    "exp",
    "ln",
    "log2",
    "log10",
    "sgn",
    "round",
    "clamp",
    "clamp_min",
    "clamp_max",
    "vector",
    "scalar",
    "time",
    "timestamp",
    "absent",
    "sort",
    "sort_desc",
    "label_replace",
    "label_join",
];

const RANGE: &[&str] = &[
    "last_over_time",
    "count_over_time",
    "sum_over_time",
    "avg_over_time",
    "min_over_time",
    "max_over_time",
    "stddev_over_time",
    "stdvar_over_time",
    "quantile_over_time",
    "present_over_time",
    "absent_over_time",
    "changes",
    "deriv",
    "predict_linear",
    "tlast_over_time",
    "tfirst_over_time",
    // MetricsQL; vmalert restores alert state with it.
    "default_rollup",
];

/// MetricsQL functions the hub's dashboards use that upstream PromQL lacks.
pub(super) fn register_metricsql() {
    use promql_parser::parser::{
        function::{Function as Signature, register_extra_functions},
        value::ValueType,
    };
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = register_extra_functions(
            ["tlast_over_time", "tfirst_over_time", "default_rollup"]
                .into_iter()
                .map(|name| {
                    Signature::new(name, vec![ValueType::Matrix], 0, ValueType::Vector, false)
                })
                .collect(),
        );
    });
}

pub(super) fn supported(name: &str) -> bool {
    INSTANT.contains(&name) || RANGE.contains(&name)
}

pub(super) struct Function {
    name: String,
    args: Vec<Plan>,
    text: Vec<String>,
    absent: Vec<Label>,
    pattern: Option<regex::Regex>,
}

fn label_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// The labels `absent` reports: the selector's equality matchers, except a
/// label named twice or also matched another way (Prometheus'
/// createLabelsForAbsentFunction).
fn absent_labels(expr: &Expr) -> Vec<Label> {
    let vs = match expr {
        Expr::VectorSelector(vs) => vs,
        Expr::MatrixSelector(ms) => &ms.vs,
        _ => return Vec::new(),
    };
    let mut labels: Vec<Label> = Vec::new();
    for matcher in &vs.matchers.matchers {
        if matcher.name == "__name__" {
            continue;
        }
        let present = labels.iter().position(|label| label.name == matcher.name);
        match (&matcher.op, present) {
            (MatchOp::Equal, None) => labels.push(Label {
                name: matcher.name.clone(),
                value: matcher.value.clone(),
            }),
            (_, Some(index)) => {
                labels.remove(index);
            }
            _ => {}
        }
    }
    labels.sort_by(|left, right| left.name.cmp(&right.name));
    labels
}

impl Function {
    pub(super) fn new(
        name: &str,
        args: Vec<Plan>,
        text: Vec<String>,
        raw: &[Box<Expr>],
    ) -> Result<Self, Error> {
        let mut pattern = None;
        match name {
            "label_replace" => {
                if text.len() != 4 || !label_name(&text[0]) {
                    return Err(Error::Invalid(
                        "label_replace needs a valid destination label",
                    ));
                }
                pattern = Some(
                    regex::RegexBuilder::new(&format!("^(?:{})$", text[3]))
                        .size_limit(262_144)
                        .dfa_size_limit(262_144)
                        .dot_matches_new_line(true)
                        .build()
                        .map_err(|_| Error::Invalid("invalid label_replace regular expression"))?,
                );
            }
            "label_join" if text.len() < 2 || !label_name(&text[0]) => {
                return Err(Error::Invalid("label_join needs a valid destination label"));
            }
            _ => {}
        }
        let absent = if name.starts_with("absent") {
            raw.first()
                .map(|expr| absent_labels(expr))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Ok(Self {
            name: name.into(),
            args,
            text,
            absent,
            pattern,
        })
    }

    pub(super) fn sorts(&self) -> bool {
        matches!(self.name.as_str(), "sort" | "sort_desc")
    }

    fn scalar(
        &self,
        index: usize,
        time: Timestamp,
        evaluation: &mut Evaluation,
    ) -> Result<Option<f64>, Error> {
        match self.args.get(index) {
            None => Ok(None),
            Some(plan) => match plan.evaluate(time, evaluation)? {
                Output::Scalar(value) => Ok(Some(value)),
                _ => Err(Error::Invalid("function parameter must be a scalar")),
            },
        }
    }

    fn vector(
        &self,
        index: usize,
        time: Timestamp,
        evaluation: &mut Evaluation,
    ) -> Result<Vec<Sample>, Error> {
        match self.args[index].evaluate(time, evaluation)? {
            Output::Vector(samples) => Ok(samples),
            _ => Err(Error::Invalid(
                "function argument must be an instant vector",
            )),
        }
    }

    pub(super) fn evaluate(
        &self,
        time: Timestamp,
        evaluation: &mut Evaluation,
    ) -> Result<Output, Error> {
        let name = self.name.as_str();
        if RANGE.contains(&name) {
            return self.rollup(time, evaluation);
        }
        Ok(match name {
            "time" => Output::Scalar(seconds(nanos(time))),
            "vector" => Output::Vector(vec![Sample {
                labels: Vec::new(),
                value: self.scalar(0, time, evaluation)?.expect("vector argument"),
            }]),
            "scalar" => {
                let samples = self.vector(0, time, evaluation)?;
                Output::Scalar(if samples.len() == 1 {
                    samples[0].value
                } else {
                    f64::NAN
                })
            }
            "timestamp" => {
                let mut samples = match &self.args[0] {
                    Plan::Select(rows, None, timing) => {
                        super::leaf_samples(Leaf::Latest(rows, *timing), time, evaluation)?
                            .into_iter()
                            .map(|(mut sample, at)| {
                                sample.value = (nanos(at) / 1_000_000) as f64 / 1e3;
                                sample
                            })
                            .collect()
                    }
                    _ => {
                        let mut samples = self.vector(0, time, evaluation)?;
                        for sample in &mut samples {
                            sample.value = seconds(nanos(time));
                        }
                        samples
                    }
                };
                for sample in &mut samples {
                    drop_metric(&mut sample.labels);
                }
                Output::Vector(samples)
            }
            "absent" => Output::Vector(if self.vector(0, time, evaluation)?.is_empty() {
                vec![Sample {
                    labels: self.absent.clone(),
                    value: 1.0,
                }]
            } else {
                Vec::new()
            }),
            "sort" | "sort_desc" => {
                let mut samples = self.vector(0, time, evaluation)?;
                charge(&mut evaluation.work, samples.len())?;
                let descending = name == "sort_desc";
                samples.sort_by(
                    |left, right| match (left.value.is_nan(), right.value.is_nan()) {
                        (true, false) => std::cmp::Ordering::Greater,
                        (false, true) => std::cmp::Ordering::Less,
                        _ => {
                            let order = left.value.total_cmp(&right.value);
                            if descending { order.reverse() } else { order }
                        }
                    },
                );
                Output::Vector(samples)
            }
            "label_replace" => {
                let mut samples = self.vector(0, time, evaluation)?;
                charge(&mut evaluation.work, samples.len())?;
                let pattern = self.pattern.as_ref().expect("compiled at plan time");
                let (destination, replacement, source) =
                    (&self.text[0], &self.text[1], &self.text[2]);
                for sample in &mut samples {
                    let value = value_of(&sample.labels, source);
                    if let Some(captures) = pattern.captures(value) {
                        let mut result = String::new();
                        captures.expand(replacement, &mut result);
                        set_label(&mut sample.labels, destination, result);
                    }
                }
                Output::Vector(samples)
            }
            "label_join" => {
                let mut samples = self.vector(0, time, evaluation)?;
                charge(&mut evaluation.work, samples.len())?;
                for sample in &mut samples {
                    let joined = self.text[2..]
                        .iter()
                        .map(|source| value_of(&sample.labels, source))
                        .collect::<Vec<_>>()
                        .join(&self.text[1]);
                    set_label(&mut sample.labels, &self.text[0], joined);
                }
                Output::Vector(samples)
            }
            _ => {
                let mut samples = self.vector(0, time, evaluation)?;
                charge(&mut evaluation.work, samples.len())?;
                let first = self.scalar(1, time, evaluation)?;
                let second = self.scalar(2, time, evaluation)?;
                if name == "clamp" && second.expect("clamp max") < first.expect("clamp min") {
                    return Ok(Output::Vector(Vec::new()));
                }
                for sample in &mut samples {
                    let v = sample.value;
                    sample.value = match name {
                        "abs" => v.abs(),
                        "ceil" => v.ceil(),
                        "floor" => v.floor(),
                        "sqrt" => v.sqrt(),
                        "exp" => v.exp(),
                        "ln" => v.ln(),
                        "log2" => v.log2(),
                        "log10" => v.log10(),
                        "sgn" if v > 0.0 => 1.0,
                        "sgn" if v < 0.0 => -1.0,
                        "sgn" => v,
                        "round" => {
                            let inverse = 1.0 / first.unwrap_or(1.0);
                            (v * inverse + 0.5).floor() / inverse
                        }
                        "clamp" => first.expect("min").max(second.expect("max").min(v)),
                        "clamp_min" => first.expect("min").max(v),
                        "clamp_max" => first.expect("max").min(v),
                        _ => unreachable!("listed instant function"),
                    };
                    drop_metric(&mut sample.labels);
                }
                Output::Vector(samples)
            }
        })
    }

    fn rollup(&self, time: Timestamp, evaluation: &mut Evaluation) -> Result<Output, Error> {
        let name = self.name.as_str();
        let (matrix, parameter) = match name {
            "quantile_over_time" => (1, self.scalar(0, time, evaluation)?),
            "predict_linear" => (0, self.scalar(1, time, evaluation)?),
            _ => (0, None),
        };
        let Output::Matrix(rows) = self.args[matrix].evaluate(time, evaluation)? else {
            return Err(Error::Invalid("function argument must be a range vector"));
        };
        if name == "absent_over_time" {
            return Ok(Output::Vector(if rows.is_empty() {
                vec![Sample {
                    labels: self.absent.clone(),
                    value: 1.0,
                }]
            } else {
                Vec::new()
            }));
        }
        let rollup = Rollup {
            kind: Kind::parse(name).expect("listed range function"),
            parameter: parameter.unwrap_or(f64::NAN),
        };
        let mut samples = Vec::with_capacity(rows.len());
        for row in rows.into_iter().map(Row::from) {
            let all = 0..row.samples.len();
            charge(&mut evaluation.work, all.len())?;
            let Some(value) = rollup.value(&row.samples, all, nanos(time), evaluation.dialect)
            else {
                continue;
            };
            let mut labels = row.labels;
            if rollup.kind != Kind::Last {
                drop_metric(&mut labels);
            }
            samples.push(Sample { labels, value });
        }
        Ok(Output::Vector(samples))
    }
}

fn value_of<'a>(labels: &'a [Label], name: &str) -> &'a str {
    labels
        .iter()
        .find(|label| label.name == name)
        .map_or("", |label| label.value.as_str())
}

fn set_label(labels: &mut Vec<Label>, name: &str, value: String) {
    match labels.binary_search_by(|label| label.name.as_str().cmp(name)) {
        Ok(index) if value.is_empty() => {
            labels.remove(index);
        }
        Ok(index) => labels[index].value = value,
        Err(_) if value.is_empty() => {}
        Err(index) => labels.insert(
            index,
            Label {
                name: name.into(),
                value,
            },
        ),
    }
}

/// Least-squares slope and intercept, x in seconds from `origin`
/// (Prometheus' linearRegression, constant series included).
fn regression(samples: &Samples, window: Range<usize>, origin: i128) -> (f64, f64) {
    let first = samples.value(window.start);
    if samples.values(window.clone()).all(|value| value == first) {
        return if first.is_infinite() {
            (f64::NAN, f64::NAN)
        } else {
            (0.0, first)
        };
    }
    let (mut n, mut sx, mut sy, mut sxy, mut sx2) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for index in window {
        let x = ((samples.at(index) - origin) / 1_000_000) as f64 / 1e3;
        let y = samples.value(index);
        n += 1.0;
        sx += x;
        sy += y;
        sxy += x * y;
        sx2 += x * x;
    }
    let slope = (sxy - sx * sy / n) / (sx2 - sx * sx / n);
    (slope, sy / n - slope * sx / n)
}

pub(super) fn quantile(fraction: f64, mut values: Vec<f64>) -> f64 {
    if fraction.is_nan() {
        return f64::NAN;
    }
    if fraction < 0.0 {
        return f64::NEG_INFINITY;
    }
    if fraction > 1.0 {
        return f64::INFINITY;
    }
    values.sort_by(f64::total_cmp);
    let rank = fraction * (values.len() - 1) as f64;
    let lower = rank.floor().max(0.0) as usize;
    let upper = (lower + 1).min(values.len() - 1);
    let weight = rank - rank.floor();
    values[lower] * (1.0 - weight) + values[upper] * weight
}

/// A function of the samples in a window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Last,
    LastTime,
    FirstTime,
    Count,
    Present,
    Sum,
    Avg,
    Min,
    Max,
    Stddev,
    Stdvar,
    Quantile,
    Changes,
    Deriv,
    PredictLinear,
}

impl Kind {
    /// `absent_over_time` is not one: it answers for all series at once.
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "last_over_time" | "default_rollup" => Self::Last,
            "tlast_over_time" => Self::LastTime,
            "tfirst_over_time" => Self::FirstTime,
            "count_over_time" => Self::Count,
            "present_over_time" => Self::Present,
            "sum_over_time" => Self::Sum,
            "avg_over_time" => Self::Avg,
            "min_over_time" => Self::Min,
            "max_over_time" => Self::Max,
            "stddev_over_time" => Self::Stddev,
            "stdvar_over_time" => Self::Stdvar,
            "quantile_over_time" => Self::Quantile,
            "changes" => Self::Changes,
            "deriv" => Self::Deriv,
            "predict_linear" => Self::PredictLinear,
            _ => return None,
        })
    }
}

/// A [`Kind`] with its scalar parameter, if it has one.
#[derive(Clone, Copy)]
pub(super) struct Rollup {
    kind: Kind,
    parameter: f64,
}

impl Rollup {
    /// `name` over a range selector as a [`Plan::Rollup`]; gives `args` back
    /// when it is another function, or its window or parameter has to be
    /// evaluated at each step.
    pub(super) fn plan(name: &str, mut args: Vec<Plan>) -> Result<Plan, Vec<Plan>> {
        let Some(kind) = Kind::parse(name) else {
            return Err(args);
        };
        let parameter = match (kind, &args[..]) {
            (Kind::Quantile, [Plan::Scalar(parameter), Plan::Select(_, Some(_), _)])
            | (Kind::PredictLinear, [Plan::Select(_, Some(_), _), Plan::Scalar(parameter)]) => {
                *parameter
            }
            (_, [Plan::Select(_, Some(_), _)]) => f64::NAN,
            _ => return Err(args),
        };
        let matrix = args.swap_remove(usize::from(kind == Kind::Quantile));
        let Plan::Select(mut rows, Some(range), timing) = matrix else {
            unreachable!("matched a range selector");
        };
        for row in &mut rows {
            row.samples.retain_real();
            if kind != Kind::Last {
                drop_metric(&mut row.labels);
            }
        }
        Ok(Plan::Rollup(Self { kind, parameter }, range, rows, timing))
    }

    /// The function's value over the samples of `window`, which has some,
    /// evaluated at `at`.
    pub(super) fn value(
        &self,
        samples: &Samples,
        window: Range<usize>,
        at: i128,
        dialect: Dialect,
    ) -> Option<f64> {
        if window.is_empty() {
            return None;
        }
        let count = window.len() as f64;
        let values = || samples.values(window.clone());
        let seconds_at = |index| (samples.at(index) / 1_000_000) as f64 / 1e3;
        // MetricsQL's linear regression gives one sample a slope of 0;
        // PromQL needs two.
        let regresses = dialect == Dialect::VictoriaMetrics || window.len() >= 2;
        Some(match self.kind {
            Kind::Last => samples.value(window.end - 1),
            Kind::LastTime => seconds_at(window.end - 1),
            Kind::FirstTime => seconds_at(window.start),
            Kind::Count => count,
            Kind::Present => 1.0,
            Kind::Sum => values().sum(),
            Kind::Avg => values().sum::<f64>() / count,
            Kind::Min => values().fold(
                f64::NAN,
                |min, v| if min.is_nan() || v < min { v } else { min },
            ),
            Kind::Max => values().fold(
                f64::NAN,
                |max, v| if max.is_nan() || v > max { v } else { max },
            ),
            Kind::Stddev | Kind::Stdvar => {
                let (mut n, mut mean, mut aux) = (0.0, 0.0, 0.0);
                for v in values() {
                    n += 1.0;
                    let delta = v - mean;
                    mean += delta / n;
                    aux += delta * (v - mean);
                }
                let variance: f64 = aux / n;
                if self.kind == Kind::Stddev {
                    variance.sqrt()
                } else {
                    variance
                }
            }
            Kind::Quantile => quantile(self.parameter, values().collect()),
            Kind::Changes => values()
                .zip(values().skip(1))
                .filter(|(a, b)| a != b && !(a.is_nan() && b.is_nan()))
                .count() as f64,
            Kind::Deriv if regresses => {
                let origin = samples.at(window.start);
                regression(samples, window, origin).0
            }
            Kind::PredictLinear if regresses => {
                let (slope, intercept) = regression(samples, window, at);
                intercept + slope * self.parameter
            }
            Kind::Deriv | Kind::PredictLinear => return None,
        })
    }
}
