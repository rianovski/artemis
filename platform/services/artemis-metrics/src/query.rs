mod binary;
mod functions;
mod reuse;

pub use reuse::SubqueryCache;

use std::{
    cell::{OnceCell, RefCell},
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write as _,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use artemis_protocol::remote_write::Label;
use promql_parser::{
    label::MatchOp,
    parser::{self, AtModifier, Expr, LabelModifier, Offset, VectorSelector},
};
use serde_json::{Value as JsonValue, json};

use crate::engine::{Engine, EngineError, Matcher, Point, Series, Timestamp, Value};

const LOOKBACK_NS: i128 = 300_000_000_000;
const MAX_EVALUATIONS: usize = 11_000;

/// Per-query budgets (`[query]` in the config). The defaults are the
/// original fixed limits; the hub's largest histogram has 447 k series, so
/// a deployment at its scale raises them.
#[derive(Clone, Copy, Debug, serde::Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct QueryLimits {
    pub max_series: usize,
    pub max_input_points: usize,
    pub max_input_bytes: usize,
    pub max_output_points: usize,
    pub max_work: usize,
}

/// What of each series' labels a label listing keeps.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Projection {
    /// Every label (`/api/v1/series`).
    All,
    /// The label names, each once, as labels with an empty value
    /// (`/api/v1/labels`).
    Names,
    /// The values of one label, each once, as that label alone
    /// (`/api/v1/label/<name>/values`).
    Values(String),
}

impl Projection {
    pub fn apply(&self, sets: Vec<Vec<Label>>) -> Vec<Vec<Label>> {
        match self {
            Projection::All => sets,
            Projection::Names => {
                let names: std::collections::BTreeSet<String> =
                    sets.into_iter().flatten().map(|label| label.name).collect();
                names
                    .into_iter()
                    .map(|name| {
                        vec![Label {
                            name,
                            value: String::new(),
                        }]
                    })
                    .collect()
            }
            Projection::Values(wanted) => {
                let values: std::collections::BTreeSet<String> = sets
                    .into_iter()
                    .flatten()
                    .filter(|label| &label.name == wanted)
                    .map(|label| label.value)
                    .collect();
                values
                    .into_iter()
                    .map(|value| {
                        vec![Label {
                            name: wanted.clone(),
                            value,
                        }]
                    })
                    .collect()
            }
        }
    }
}

/// Where a query's samples come from: the local store (`Engine`) or, on a
/// sharded querier, every ingester at once.
pub trait Source: Sync {
    fn select(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        start: Timestamp,
        end: Timestamp,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError>;
    fn select_instant_window(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        window: (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError>;
    /// [`Self::select_instant_window`] for the range argument of
    /// `group by (by) (last_over_time(…))` at one instant: a source may send
    /// one series per value of `by`, cut to those labels, holding the newest
    /// real samples of its members; which series exist is all the group
    /// reads. The default selects every series.
    #[allow(clippy::too_many_arguments)]
    fn select_latest_grouped(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        window: (Timestamp, Timestamp),
        by: &[String],
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        let _ = by;
        self.select_instant_window(
            tenant,
            matchers,
            lookback_start,
            window,
            max_series,
            max_points,
        )
    }
    /// [`Self::select_instant_window`] for a bare selector evaluated at the
    /// steps of `windows`: a source may leave out samples no step reads. The
    /// default selects every sample.
    #[allow(clippy::too_many_arguments)]
    fn select_instant_cut(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        window: (Timestamp, Timestamp),
        windows: crate::thin::Windows,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        let _ = windows;
        self.select_instant_window(
            tenant,
            matchers,
            lookback_start,
            window,
            max_series,
            max_points,
        )
    }
    /// A selection for the functions a `crate::thin::Cut` names, evaluated
    /// over its windows: a source may leave out samples those functions
    /// never read. The default selects every sample.
    fn select_cut(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        (start, end): (Timestamp, Timestamp),
        windows: crate::thin::Cut,
        (max_series, max_points): (usize, usize),
    ) -> Result<Vec<Series>, EngineError> {
        let _ = windows;
        self.select(tenant, matchers, start, end, max_series, max_points)
    }
    fn query_limits(&self) -> QueryLimits;
    fn dialect(&self) -> Dialect;
    /// Whether `select_many` runs selections at once, so a query's plan
    /// fetches them ahead (`build_plan`).
    fn parallel_selects(&self) -> bool {
        false
    }
    /// Every call's selection, in order, each with the full query limits.
    fn select_many(&self, tenant: &str, calls: &[Call]) -> Vec<Result<Vec<Series>, EngineError>> {
        calls.iter().map(|call| call.run(self, tenant)).collect()
    }
    /// Whether a selection for `last_over_time` may keep only the latest
    /// points before the first evaluation: every store behind the source
    /// must keep the latest real ones past staleness markers.
    fn latest_pushdown(&self) -> bool {
        true
    }
    /// Where an outermost subquery's answers are kept across queries
    /// (`reuse`); none by default.
    fn subquery_cache(&self) -> Option<Arc<SubqueryCache>> {
        None
    }
    fn metadata(
        &self,
        tenant: &str,
    ) -> Result<Vec<artemis_protocol::remote_write::MetricMetadata>, EngineError>;
    /// `series`, cut to what `projection` keeps and without duplicates:
    /// a querier asks its ingesters for only that.
    fn label_index(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        range: (Timestamp, Timestamp),
        projection: &Projection,
        (max_series, max_points): (usize, usize),
    ) -> Result<Vec<Vec<Label>>, EngineError> {
        Ok(projection.apply(self.series(tenant, matchers, range, max_series, max_points)?))
    }
    /// The label sets of the series matching `matchers` with a sample in
    /// `[start, end]` (`/api/v1/labels`, `/label/…/values`, `/series`). The
    /// default selects the latest sample of each; a store with an index
    /// answers from it alone.
    fn series(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        (start, end): (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Vec<Label>>, EngineError> {
        Ok(self
            .select_instant_window(tenant, matchers, start, (end, end), max_series, max_points)?
            .into_iter()
            .map(|series| series.labels)
            .collect())
    }
}

impl Source for Engine {
    fn select(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        start: Timestamp,
        end: Timestamp,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        Engine::select(self, tenant, matchers, start, end, max_series, max_points)
    }
    fn select_instant_window(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        window: (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        Engine::select_instant_window(
            self,
            tenant,
            matchers,
            lookback_start,
            window,
            max_series,
            max_points,
        )
    }
    fn select_instant_cut(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        window: (Timestamp, Timestamp),
        windows: crate::thin::Windows,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        Engine::select_instant_cut(
            self,
            tenant,
            matchers,
            lookback_start,
            window,
            windows,
            max_series,
            max_points,
        )
    }
    fn select_cut(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        (start, end): (Timestamp, Timestamp),
        windows: crate::thin::Cut,
        (max_series, max_points): (usize, usize),
    ) -> Result<Vec<Series>, EngineError> {
        Engine::select_thinned(
            self, tenant, matchers, start, end, windows, max_series, max_points,
        )
    }
    fn query_limits(&self) -> QueryLimits {
        Engine::query_limits(self)
    }
    fn dialect(&self) -> Dialect {
        Engine::dialect(self)
    }
    fn metadata(
        &self,
        tenant: &str,
    ) -> Result<Vec<artemis_protocol::remote_write::MetricMetadata>, EngineError> {
        Engine::metadata(self, tenant)
    }
    fn series(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        range: (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Vec<Label>>, EngineError> {
        Engine::series(self, tenant, matchers, range, max_series, max_points)
    }
    fn label_index(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        range: (Timestamp, Timestamp),
        projection: &Projection,
        limits: (usize, usize),
    ) -> Result<Vec<Vec<Label>>, EngineError> {
        Engine::label_index(self, tenant, matchers, range, projection, limits)
    }
}

impl Default for QueryLimits {
    fn default() -> Self {
        Self {
            max_series: 10_000,
            max_input_points: 100_000,
            max_input_bytes: 16_777_216,
            max_output_points: 100_000,
            max_work: 2_000_000,
        }
    }
}

impl QueryLimits {
    pub fn valid(&self) -> bool {
        (1..=10_000_000).contains(&self.max_series)
            && (1..=1_000_000_000).contains(&self.max_input_points)
            && (1_024..=68_719_476_736).contains(&self.max_input_bytes)
            && (1..=100_000_000).contains(&self.max_output_points)
            && (1..=100_000_000_000).contains(&self.max_work)
    }
}

/// Evaluation work done so far against the query's budget.
#[derive(Clone, Copy, Debug)]
struct Work {
    used: usize,
    limit: usize,
}

impl Default for Work {
    fn default() -> Self {
        Self {
            used: 0,
            limit: QueryLimits::default().max_work,
        }
    }
}

/// Whose query semantics to follow where Prometheus and VictoriaMetrics part.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Dialect {
    #[default]
    Prometheus,
    /// NaN points are left out of results; rate and increase use the sample
    /// before the window instead of extrapolating (MetricsQL).
    VictoriaMetrics,
}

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
    let ns = artemis_protocol::timestamp::rfc3339_nanos(source)
        .ok_or(Error::Invalid("time requires Unix seconds or RFC3339"))?;
    timestamp(ns)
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

/// Longest query text accepted: VictoriaMetrics' `-search.maxQueryLen`.
/// The SLO page's latency objective is ~4.5 KB (2026-12-02); the planner's
/// node and depth budgets bound the work, not the text.
pub const MAX_QUERY_BYTES: usize = 16_384;

pub fn parse(source: &str) -> Result<Expr, Error> {
    if source.is_empty() || source.len() > MAX_QUERY_BYTES {
        return Err(Error::Invalid("query exceeds 16384-byte limit or is empty"));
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
                if depth > 32 || punctuation > 512 {
                    return Err(Error::Invalid("query nesting or syntax budget exceeded"));
                }
            }
        }
    }
    // Numeric durations otherwise reach an infallible std Duration constructor in the parser.
    static NUMERIC_DURATION: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let numbers = NUMERIC_DURATION.get_or_init(|| {
        regex::Regex::new(
            r"(?i)(?:\[|:|\boffset\b)\s*[+-]?\s*(0x[0-9a-f]+|(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:e[+-]?[0-9]+)?|inf|nan)(ms|[smhdwy])?",
        )
        .expect("constant duration regex")
    });
    for capture in numbers.captures_iter(&unquoted) {
        if capture.get(2).is_none()
            && promql_parser::util::parse_str_radix(&capture[1])
                .is_ok_and(|number| !number.is_finite() || number.abs() > 31_536_000.0)
        {
            return Err(Error::Invalid("numeric duration out of range"));
        }
    }
    // Parsing runs while the shared engine is locked. Contain upstream parser panics
    // so malformed input cannot poison that lock and disable other tenants.
    functions::register_metricsql();
    std::panic::catch_unwind(|| parser::parse(source))
        .map_err(|_| Error::Invalid("invalid PromQL expression"))?
        .map_err(|_| Error::Invalid("invalid PromQL expression"))
}

pub fn selector(vs: &VectorSelector) -> Result<Vec<Matcher>, Error> {
    if vs.offset.is_some() || vs.at.is_some() || !vs.matchers.or_matchers.is_empty() {
        return Err(Error::Invalid(
            "offset, @ modifiers and OR selectors are unsupported",
        ));
    }
    selector_matchers(vs)
}

fn selector_matchers(vs: &VectorSelector) -> Result<Vec<Matcher>, Error> {
    if !vs.matchers.or_matchers.is_empty() {
        return Err(Error::Invalid("OR selectors are unsupported"));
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
    Select(Vec<Series>, Option<i128>, SelectionTime),
    Unary(Box<Plan>),
    Binary(binary::Binary, Box<Plan>, Box<Plan>),
    /// The last field caches, for an aggregation directly over `rate` and
    /// friends, which group each input series falls in: the series are the
    /// same at every step of a range query.
    Aggregate(String, Option<LabelModifier>, Box<Plan>, OnceCell<Groups>),
    /// quantile, stddev and stdvar: aggregations over every value of a group.
    Statistic(String, Option<LabelModifier>, Option<Box<Plan>>, Box<Plan>),
    Rank(bool, Option<LabelModifier>, Box<Plan>, Box<Plan>),
    Function(functions::Function),
    /// The last field keeps the inner expression's answers by instant: a
    /// subquery's instants fall on multiples of its step, so consecutive
    /// outer steps share all but the newest ones.
    Subquery(
        Box<Plan>,
        i128,
        i128,
        SelectionTime,
        RefCell<BTreeMap<i128, Vec<Sample>>>,
        Option<Box<Shared>>,
    ),
    HistogramQuantile(Box<Plan>, Box<Plan>),
    Counter(CounterFunction, i128, Vec<CounterSeries>, SelectionTime),
    /// `rate` and friends over a subquery (`increase((x)[1h:1m])`): the
    /// counter is read from the subquery's points at each step.
    CounterOver(CounterFunction, i128, SelectionTime, Box<Plan>),
}

/// An outermost subquery whose answers are kept across queries.
struct Shared {
    cache: Arc<SubqueryCache>,
    key: reuse::Key,
    /// Those of the answers taken from the cache, added once.
    annotations: std::cell::Cell<Option<Annotations>>,
}

#[derive(Clone, Copy)]
struct SelectionTime {
    offset: i128,
    at: Option<Timestamp>,
}

impl SelectionTime {
    fn new(vs: &VectorSelector, start: Timestamp, end: Timestamp) -> Result<Self, Error> {
        Self::from_parts(&vs.offset, &vs.at, start, end)
    }

    fn from_parts(
        offset: &Option<Offset>,
        at: &Option<AtModifier>,
        start: Timestamp,
        end: Timestamp,
    ) -> Result<Self, Error> {
        let offset = match offset {
            Some(Offset::Pos(duration)) => duration.as_nanos() as i128,
            Some(Offset::Neg(duration)) => -(duration.as_nanos() as i128),
            None => 0,
        };
        let at = match *at {
            Some(AtModifier::Start) => Some(start),
            Some(AtModifier::End) => Some(end),
            Some(AtModifier::At(time)) => {
                let ns = match time.duration_since(UNIX_EPOCH) {
                    Ok(duration) => duration.as_nanos() as i128,
                    Err(error) => -(error.duration().as_nanos() as i128),
                };
                Some(timestamp(ns)?)
            }
            None => None,
        };
        Ok(Self { offset, at })
    }

    fn resolve(self, time: Timestamp) -> Result<Timestamp, Error> {
        timestamp(nanos(self.at.unwrap_or(time)) - self.offset)
    }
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
        evaluation: &mut Evaluation,
    ) -> Result<Option<f64>, Error> {
        if evaluation.dialect == Dialect::VictoriaMetrics
            && matches!(self, Self::Rate | Self::Increase)
        {
            return Ok(self.victoria(row, start, end, lower));
        }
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
        charge(&mut evaluation.work, resets.len())?;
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

impl CounterFunction {
    /// MetricsQL rate and increase: no extrapolation; the window starts at
    /// the sample just before it (rollupDerivFast and rollupDelta).
    fn victoria(self, row: &CounterSeries, start: usize, end: usize, lower: i128) -> Option<f64> {
        let values = &row.corrected[start..end];
        let time = |index: usize| row.times[index];
        let real_previous = start.checked_sub(1);
        let previous = real_previous.filter(|index| time(*index) > lower - row.max_previous);
        let last = *values.last()?;
        match self {
            Self::Rate => {
                let (value, at) = match previous {
                    Some(index) => (row.corrected[index], time(index)),
                    None if values.len() >= 2 => (values[0], time(start)),
                    None => return None,
                };
                Some((last - value) / seconds(time(end - 1) - at))
            }
            _ => {
                if let Some(index) = previous.or(real_previous) {
                    return Some(last - row.corrected[index]);
                }
                let step = if values.len() > 1 {
                    values[1] - values[0]
                } else if end < row.corrected.len() {
                    row.corrected[end] - values[0]
                } else {
                    0.0
                };
                if values[0].abs() < 10.0 * (step.abs() + 1.0) {
                    Some(last)
                } else if values.len() > 1 {
                    Some(last - values[0])
                } else {
                    Some(0.0)
                }
            }
        }
    }
}

/// VictoriaMetrics' removeCounterResets: a drop of less than an eighth is a
/// partial reset and adds the drop back, a larger one adds the previous value;
/// either way the next sample is compared with this one's raw value.
fn victoria_corrected(points: &[Point]) -> Vec<f64> {
    let mut correction = 0.0;
    let mut previous = points
        .first()
        .map_or(0.0, |point| point.value.expect("stored value").as_f64());
    points
        .iter()
        .map(|point| {
            let value = point.value.expect("stored value").as_f64();
            let drop = value - previous;
            if drop < 0.0 {
                if -drop * 8.0 < previous {
                    correction -= drop;
                } else {
                    correction += previous;
                }
            }
            previous = value;
            value + correction
        })
        .collect()
}

/// getMaxPrevInterval over getScrapeInterval: the 0.6 quantile of the first
/// 20 intervals, widened more for short intervals.
fn victoria_max_previous(points: &[Point]) -> i128 {
    victoria_max_previous_or(points, 60_000_000_000)
}

/// As [`victoria_max_previous`], with `default` as the interval of a series
/// with fewer than two samples.
fn victoria_max_previous_or(points: &[Point], default: i128) -> i128 {
    let mut intervals: Vec<i128> = points
        .windows(2)
        .take(20)
        .map(|pair| {
            nanos(pair[1].timestamp.expect("stored time"))
                - nanos(pair[0].timestamp.expect("stored time"))
        })
        .collect();
    let interval = if intervals.is_empty() {
        default
    } else {
        intervals.sort_unstable();
        let rank = 0.6 * (intervals.len() - 1) as f64;
        let lower = rank.floor() as usize;
        let upper = (lower + 1).min(intervals.len() - 1);
        let weight = rank - rank.floor();
        (intervals[lower] as f64 * (1.0 - weight) + intervals[upper] as f64 * weight) as i128
    };
    let interval = interval.max(1);
    let ms = 1_000_000;
    interval
        + match interval {
            i if i <= 2_000 * ms => 4 * i,
            i if i <= 4_000 * ms => 2 * i,
            i if i <= 8_000 * ms => i,
            i if i <= 16_000 * ms => i / 2,
            i if i <= 32_000 * ms => i / 4,
            i => i / 8,
        }
}

struct CounterSeries {
    labels: Vec<Label>,
    points: Vec<Point>,
    /// Each point's time in nanoseconds, searched at every step.
    times: Vec<i128>,
    resets: Vec<usize>,
    /// Values with resets removed the VictoriaMetrics way.
    corrected: Vec<f64>,
    /// How far before a window its previous sample may lie (VictoriaMetrics).
    max_previous: i128,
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
        let corrected = victoria_corrected(&series.points);
        let max_previous = victoria_max_previous(&series.points);
        let times = series
            .points
            .iter()
            .map(|point| nanos(point.timestamp.expect("stored time")))
            .collect();
        Self {
            labels: series.labels,
            points: series.points,
            times,
            resets,
            corrected,
            max_previous,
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

fn charge(work: &mut Work, units: usize) -> Result<(), Error> {
    work.used += units;
    if work.used > work.limit {
        return Err(Error::Invalid("query evaluation work budget exceeded"));
    }
    Ok(())
}

#[derive(Clone)]
struct Sample {
    labels: Vec<Label>,
    value: f64,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Annotations {
    invalid_quantile: bool,
    invalid_bucket: bool,
    repaired_buckets: bool,
}

impl Annotations {
    fn merge(&mut self, other: Self) {
        self.invalid_quantile |= other.invalid_quantile;
        self.invalid_bucket |= other.invalid_bucket;
        self.repaired_buckets |= other.repaired_buckets;
    }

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
    work: Work,
    annotations: Annotations,
    dialect: Dialect,
    /// The evaluation step: VictoriaMetrics sizes a bare selector's window from it.
    step: i128,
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

/// One selection a plan makes, as `Source` is asked for it.
#[derive(Clone)]
pub enum Call {
    Window {
        matchers: Vec<Matcher>,
        lookback_start: Timestamp,
        window: (Timestamp, Timestamp),
        /// The steps a bare selector is evaluated at, when its selection
        /// may be cut to them (`Source::select_instant_cut`).
        latest: Option<crate::thin::Windows>,
    },
    Cut {
        matchers: Vec<Matcher>,
        range: (Timestamp, Timestamp),
        cut: crate::thin::Cut,
    },
    Plain {
        matchers: Vec<Matcher>,
        start: Timestamp,
        end: Timestamp,
    },
}

fn matchers_key(matchers: &[Matcher]) -> String {
    let mut key = String::new();
    for matcher in matchers {
        let _ = match matcher {
            Matcher::Equal(name, value) => write!(key, "{name}={value:?},"),
            Matcher::NotEqual(name, value) => write!(key, "{name}!={value:?},"),
            Matcher::Regex(name, regex, negate) => {
                write!(
                    key,
                    "{name}{}{:?},",
                    if *negate { "!~" } else { "=~" },
                    regex.as_str()
                )
            }
        };
    }
    key
}

fn time_key(time: Timestamp) -> String {
    format!("{}.{}", time.millis, time.sub_millis_ns)
}

impl Call {
    fn key(&self) -> String {
        match self {
            Call::Window {
                matchers,
                lookback_start,
                window,
                latest,
            } => format!(
                "w {} {} {} {} {latest:?}",
                matchers_key(matchers),
                time_key(*lookback_start),
                time_key(window.0),
                time_key(window.1)
            ),
            Call::Cut {
                matchers,
                range,
                cut,
            } => format!(
                "c {} {} {} {cut:?}",
                matchers_key(matchers),
                time_key(range.0),
                time_key(range.1)
            ),
            Call::Plain {
                matchers,
                start,
                end,
            } => format!(
                "p {} {} {}",
                matchers_key(matchers),
                time_key(*start),
                time_key(*end)
            ),
        }
    }

    /// The selection, with the source's full limits: what is left of the
    /// query's budget is checked when the plan takes it.
    pub fn run<S: Source + ?Sized>(
        &self,
        source: &S,
        tenant: &str,
    ) -> Result<Vec<Series>, EngineError> {
        let limits = source.query_limits();
        self.run_within(source, tenant, (limits.max_series, limits.max_input_points))
    }
}

/// A source that only notes what a plan selects, answering every
/// selection empty: what a plan selects follows from the query, not from
/// the rows.
struct Recorder<'a> {
    inner: &'a dyn Source,
    calls: std::sync::Mutex<Vec<Call>>,
}

impl Recorder<'_> {
    fn note(&self, call: Call) -> Result<Vec<Series>, EngineError> {
        self.calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(call);
        Ok(Vec::new())
    }
}

impl Source for Recorder<'_> {
    fn select(
        &self,
        _: &str,
        matchers: &[Matcher],
        start: Timestamp,
        end: Timestamp,
        _: usize,
        _: usize,
    ) -> Result<Vec<Series>, EngineError> {
        self.note(Call::Plain {
            matchers: matchers.to_vec(),
            start,
            end,
        })
    }
    fn select_instant_window(
        &self,
        _: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        window: (Timestamp, Timestamp),
        _: usize,
        _: usize,
    ) -> Result<Vec<Series>, EngineError> {
        self.note(Call::Window {
            matchers: matchers.to_vec(),
            lookback_start,
            window,
            latest: None,
        })
    }
    fn select_instant_cut(
        &self,
        _: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        window: (Timestamp, Timestamp),
        windows: crate::thin::Windows,
        _: usize,
        _: usize,
    ) -> Result<Vec<Series>, EngineError> {
        self.note(Call::Window {
            matchers: matchers.to_vec(),
            lookback_start,
            window,
            latest: Some(windows),
        })
    }
    fn select_cut(
        &self,
        _: &str,
        matchers: &[Matcher],
        range: (Timestamp, Timestamp),
        cut: crate::thin::Cut,
        _: (usize, usize),
    ) -> Result<Vec<Series>, EngineError> {
        self.note(Call::Cut {
            matchers: matchers.to_vec(),
            range,
            cut,
        })
    }
    fn query_limits(&self) -> QueryLimits {
        self.inner.query_limits()
    }
    fn dialect(&self) -> Dialect {
        self.inner.dialect()
    }
    fn subquery_cache(&self) -> Option<Arc<SubqueryCache>> {
        self.inner.subquery_cache()
    }
    fn latest_pushdown(&self) -> bool {
        self.inner.latest_pushdown()
    }
    fn metadata(
        &self,
        tenant: &str,
    ) -> Result<Vec<artemis_protocol::remote_write::MetricMetadata>, EngineError> {
        self.inner.metadata(tenant)
    }
    fn series(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        range: (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Vec<Label>>, EngineError> {
        self.inner
            .series(tenant, matchers, range, max_series, max_points)
    }
    fn label_index(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        range: (Timestamp, Timestamp),
        projection: &Projection,
        limits: (usize, usize),
    ) -> Result<Vec<Vec<Label>>, EngineError> {
        self.inner
            .label_index(tenant, matchers, range, projection, limits)
    }
}

/// A source answering a plan's selections from those fetched ahead, in
/// the order the plan asks; anything else goes to the source itself.
struct Served<'a> {
    inner: &'a dyn Source,
    answers: std::sync::Mutex<HashMap<String, std::collections::VecDeque<Selected>>>,
}

/// One prefetched selection's answer.
type Selected = Result<Vec<Series>, EngineError>;

impl Served<'_> {
    /// The answer fetched for `call`, held to the budget the plan has left
    /// (the source would have refused past it).
    fn take(
        &self,
        call: Call,
        tenant: &str,
        (max_series, max_points): (usize, usize),
    ) -> Result<Vec<Series>, EngineError> {
        let fetched = self
            .answers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(&call.key())
            .and_then(std::collections::VecDeque::pop_front);
        let rows = match fetched {
            Some(answer) => answer?,
            None => return call.run_within(self.inner, tenant, (max_series, max_points)),
        };
        if rows.len() > max_series {
            return Err(EngineError::Limit("query series"));
        }
        if rows.iter().map(|series| series.points.len()).sum::<usize>() > max_points {
            return Err(EngineError::Limit("query points"));
        }
        Ok(rows)
    }
}

impl Call {
    fn run_within<S: Source + ?Sized>(
        &self,
        source: &S,
        tenant: &str,
        (series, points): (usize, usize),
    ) -> Result<Vec<Series>, EngineError> {
        match self {
            Call::Window {
                matchers,
                lookback_start,
                window,
                latest: None,
            } => source.select_instant_window(
                tenant,
                matchers,
                *lookback_start,
                *window,
                series,
                points,
            ),
            Call::Window {
                matchers,
                lookback_start,
                window,
                latest: Some(windows),
            } => source.select_instant_cut(
                tenant,
                matchers,
                *lookback_start,
                *window,
                *windows,
                series,
                points,
            ),
            Call::Cut {
                matchers,
                range,
                cut,
            } => source.select_cut(tenant, matchers, *range, *cut, (series, points)),
            Call::Plain {
                matchers,
                start,
                end,
            } => source.select(tenant, matchers, *start, *end, series, points),
        }
    }
}

impl Source for Served<'_> {
    fn select(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        start: Timestamp,
        end: Timestamp,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        let call = Call::Plain {
            matchers: matchers.to_vec(),
            start,
            end,
        };
        self.take(call, tenant, (max_series, max_points))
    }
    fn select_instant_window(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        window: (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        let call = Call::Window {
            matchers: matchers.to_vec(),
            lookback_start,
            window,
            latest: None,
        };
        self.take(call, tenant, (max_series, max_points))
    }
    fn select_instant_cut(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        window: (Timestamp, Timestamp),
        windows: crate::thin::Windows,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        let call = Call::Window {
            matchers: matchers.to_vec(),
            lookback_start,
            window,
            latest: Some(windows),
        };
        self.take(call, tenant, (max_series, max_points))
    }
    fn select_cut(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        range: (Timestamp, Timestamp),
        cut: crate::thin::Cut,
        limits: (usize, usize),
    ) -> Result<Vec<Series>, EngineError> {
        let call = Call::Cut {
            matchers: matchers.to_vec(),
            range,
            cut,
        };
        self.take(call, tenant, limits)
    }
    fn query_limits(&self) -> QueryLimits {
        self.inner.query_limits()
    }
    fn dialect(&self) -> Dialect {
        self.inner.dialect()
    }
    fn subquery_cache(&self) -> Option<Arc<SubqueryCache>> {
        self.inner.subquery_cache()
    }
    fn latest_pushdown(&self) -> bool {
        self.inner.latest_pushdown()
    }
    fn metadata(
        &self,
        tenant: &str,
    ) -> Result<Vec<artemis_protocol::remote_write::MetricMetadata>, EngineError> {
        self.inner.metadata(tenant)
    }
    fn series(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        range: (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Vec<Label>>, EngineError> {
        self.inner
            .series(tenant, matchers, range, max_series, max_points)
    }
    fn label_index(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        range: (Timestamp, Timestamp),
        projection: &Projection,
        limits: (usize, usize),
    ) -> Result<Vec<Vec<Label>>, EngineError> {
        self.inner
            .label_index(tenant, matchers, range, projection, limits)
    }
}

/// What a query's planning took from the subquery cache, so the dry run
/// and the real one (`build_plan`) plan the same selections.
type Taken = std::sync::Mutex<HashMap<reuse::Key, reuse::Prefix>>;

fn planner<'a>(
    engine: &'a dyn Source,
    tenant: &'a str,
    (start, end): (Timestamp, Timestamp),
    step: i128,
    taken: &'a Taken,
) -> Planner<'a> {
    Planner {
        engine,
        tenant,
        taken,
        start,
        end,
        input_points: 0,
        input_bytes: 0,
        nodes: 0,
        step,
        latest_only: false,
        group_by: None,
        counter: false,
        extrema: false,
        edges: false,
        subqueries: 0,
        sub_step: None,
    }
}

/// The query's plan. On a source that selects in parallel, a query with
/// more than one selection fetches them all at once first: a 7-day SLO
/// panel's six selectors took 6 × 0.5 s one after another (2026-12-05).
fn build_plan(
    engine: &dyn Source,
    tenant: &str,
    expr: &Expr,
    window: (Timestamp, Timestamp),
    step: i128,
) -> Result<Plan, Error> {
    if engine.parallel_selects() {
        let recorder = Recorder {
            inner: engine,
            calls: std::sync::Mutex::default(),
        };
        let taken = Taken::default();
        let dry = planner(&recorder, tenant, window, step, &taken).build(expr, 0);
        let calls = recorder
            .calls
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if dry.is_ok() && calls.len() > 1 {
            let answers = engine.select_many(tenant, &calls);
            let mut fetched: HashMap<String, std::collections::VecDeque<_>> = HashMap::new();
            for (call, answer) in calls.iter().zip(answers) {
                fetched.entry(call.key()).or_default().push_back(answer);
            }
            let served = Served {
                inner: engine,
                answers: std::sync::Mutex::new(fetched),
            };
            return planner(&served, tenant, window, step, &taken).build(expr, 0);
        }
        return planner(engine, tenant, window, step, &taken).build(expr, 0);
    }
    planner(engine, tenant, window, step, &Taken::default()).build(expr, 0)
}

enum Output {
    Scalar(f64),
    Vector(Vec<Sample>),
    Matrix(Vec<Series>),
}

struct Planner<'a> {
    engine: &'a dyn Source,
    tenant: &'a str,
    taken: &'a Taken,
    start: Timestamp,
    end: Timestamp,
    input_points: usize,
    input_bytes: usize,
    nodes: usize,
    /// The subquery step when a query leaves it out (VictoriaMetrics: the query step).
    step: i128,
    /// Set while planning the range argument of `last_over_time`: only the
    /// latest points before the first evaluation matter, so the selection
    /// keeps just those (a day of every span series outgrew the querier).
    latest_only: bool,
    /// Set while planning `group by (…) (last_over_time(x[d]))` at one
    /// instant: the labels the group keeps (`Source::select_latest_grouped`).
    group_by: Option<Vec<String>>,
    /// Set while planning the range argument of a counter function outside
    /// any subquery: the selection may keep only what the function reads
    /// at the query's own steps (`crate::thin`).
    counter: bool,
    /// Set while planning the range argument of `max_over_time` or
    /// `min_over_time`: the selection may keep only each window's largest
    /// and smallest samples (`crate::thin::cut_extrema`).
    extrema: bool,
    /// Set while planning the range argument of `tfirst_over_time`,
    /// or `tlast_over_time` (`crate::thin::cut_edges`).
    edges: bool,
    /// Subqueries being planned: their evaluations are not the query's.
    subqueries: usize,
    /// The step of the innermost subquery being planned: its evaluations
    /// sit on multiples of it.
    sub_step: Option<i128>,
}

impl Planner<'_> {
    fn build(&mut self, expr: &Expr, depth: usize) -> Result<Plan, Error> {
        self.nodes += 1;
        if depth > 32 || self.nodes > 512 {
            return Err(Error::Invalid("expression budget exceeded"));
        }
        let limits = self.engine.query_limits();
        let mut select = |vs: &VectorSelector, range: Option<i128>| -> Result<Plan, Error> {
            if range.is_some_and(|ns| ns <= 0 || ns > 2_592_000_000_000_000) {
                return Err(Error::Invalid("range selector exceeds 30 days"));
            }
            let timing = SelectionTime::new(vs, self.start, self.end)?;
            let start = timing.resolve(self.start)?;
            let end = timing.resolve(self.end)?;
            // MetricsQL rollups start from the sample before the window.
            let previous = if range.is_some() && self.engine.dialect() == Dialect::VictoriaMetrics {
                LOOKBACK_NS
            } else {
                0
            };
            let lower = timestamp(nanos(start) - range.unwrap_or(LOOKBACK_NS) - previous)?;
            let matchers = selector_matchers(vs)?;
            let instant = if range.is_none() {
                self.instant_windows(&timing)?
            } else {
                None
            };
            let rows = if let Some(windows) = instant {
                self.engine.select_instant_cut(
                    self.tenant,
                    &matchers,
                    lower,
                    (start, end),
                    windows,
                    limits.max_series,
                    limits.max_input_points - self.input_points,
                )?
            } else if let Some(by) = self.group_by.as_ref().filter(|_| self.latest_only) {
                self.engine.select_latest_grouped(
                    self.tenant,
                    &matchers,
                    lower,
                    (start, end),
                    by,
                    limits.max_series,
                    limits.max_input_points - self.input_points,
                )?
            } else if range.is_none() || self.latest_only {
                self.engine.select_instant_window(
                    self.tenant,
                    &matchers,
                    lower,
                    (start, end),
                    limits.max_series,
                    limits.max_input_points - self.input_points,
                )?
            } else if let Some(windows) = self.counter_windows(&timing, range)? {
                let cut = if self.counter {
                    crate::thin::Cut::Counter(windows)
                } else if self.edges {
                    crate::thin::Cut::Edges(windows)
                } else {
                    crate::thin::Cut::Extrema(windows)
                };
                self.engine.select_cut(
                    self.tenant,
                    &matchers,
                    (lower, end),
                    cut,
                    (
                        limits.max_series,
                        limits.max_input_points - self.input_points,
                    ),
                )?
            } else {
                self.engine.select(
                    self.tenant,
                    &matchers,
                    lower,
                    end,
                    limits.max_series,
                    limits.max_input_points - self.input_points,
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
            if self.input_bytes > limits.max_input_bytes {
                return Err(Error::Invalid("query input byte budget exceeded"));
            }
            Ok(Plan::Select(rows, range, timing))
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
            Expr::Aggregate(aggregate)
                if ["topk", "bottomk"].contains(&aggregate.op.to_string().as_str()) =>
            {
                let parameter = aggregate
                    .param
                    .as_ref()
                    .ok_or(Error::Invalid("ranking requires a scalar parameter"))?;
                Plan::Rank(
                    aggregate.op.to_string() == "topk",
                    aggregate.modifier.clone(),
                    Box::new(self.build(parameter, depth + 1)?),
                    Box::new(self.build(&aggregate.expr, depth + 1)?),
                )
            }
            Expr::Aggregate(aggregate)
                if ["quantile", "stddev", "stdvar"]
                    .contains(&aggregate.op.to_string().as_str()) =>
            {
                let parameter = match &aggregate.param {
                    Some(parameter) => Some(Box::new(self.build(parameter, depth + 1)?)),
                    None => None,
                };
                Plan::Statistic(
                    aggregate.op.to_string(),
                    aggregate.modifier.clone(),
                    parameter,
                    Box::new(self.build(&aggregate.expr, depth + 1)?),
                )
            }
            Expr::Aggregate(aggregate) => {
                let op = aggregate.op.to_string();
                if aggregate.param.is_some()
                    || !["sum", "count", "avg", "min", "max", "group"].contains(&op.as_str())
                {
                    return Err(Error::Invalid("unsupported aggregation"));
                }
                // `group by (…) (last_over_time(x[d]))` at one instant
                // asks only which values of the labels have a recent sample:
                // the selection may send one series per value
                // (`Source::select_latest_grouped`). Counting services per
                // project over 24 h moved 51k span series to the querier for
                // 600 groups (2026-12-07).
                let grouped = match (&aggregate.modifier, op.as_str()) {
                    (Some(promql_parser::parser::LabelModifier::Include(names)), "group")
                        if self.subqueries == 0 && self.start == self.end =>
                    {
                        let mut inner = aggregate.expr.as_ref();
                        while let Expr::Paren(paren) = inner {
                            inner = &paren.expr;
                        }
                        matches!(inner, Expr::Call(call)
                            if call.func.name == "last_over_time"
                                && call.args.args.len() == 1
                                && matches!(call.args.args[0].as_ref(), Expr::MatrixSelector(_)))
                        .then(|| names.labels.clone())
                    }
                    _ => None,
                };
                let saved = std::mem::replace(&mut self.group_by, grouped);
                let inner = self.build(&aggregate.expr, depth + 1);
                self.group_by = saved;
                Plan::Aggregate(
                    op,
                    aggregate.modifier.clone(),
                    Box::new(inner?),
                    OnceCell::new(),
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
                let mut argument = call.args.args[0].as_ref();
                while let Expr::Paren(paren) = argument {
                    argument = &paren.expr;
                }
                if let Expr::Subquery(subquery) = argument {
                    let range = subquery.range.as_nanos() as i128;
                    let inner = self.build(argument, depth + 1)?;
                    let Plan::Subquery(_, _, _, timing, _, _) = &inner else {
                        unreachable!("a subquery plans as one");
                    };
                    return Ok(Plan::CounterOver(function, range, *timing, Box::new(inner)));
                }
                self.counter = true;
                let plan = self.build(&call.args.args[0], depth + 1);
                self.counter = false;
                let Plan::Select(rows, Some(range), timing) = plan? else {
                    return Err(Error::Invalid("counter function requires a range selector"));
                };
                Plan::Counter(
                    function,
                    range,
                    rows.into_iter().map(CounterSeries::new).collect(),
                    timing,
                )
            }
            Expr::Call(call) if functions::supported(call.func.name) => {
                let (mut args, mut text) = (Vec::new(), Vec::new());
                for arg in &call.args.args {
                    match arg.as_ref() {
                        Expr::StringLiteral(literal) => text.push(literal.val.clone()),
                        Expr::MatrixSelector(_)
                            if call.func.name == "last_over_time"
                                && self.engine.latest_pushdown() =>
                        {
                            self.latest_only = true;
                            let plan = self.build(arg, depth + 1);
                            self.latest_only = false;
                            args.push(plan?);
                        }
                        Expr::MatrixSelector(_)
                            if matches!(call.func.name, "tfirst_over_time" | "tlast_over_time") =>
                        {
                            self.edges = true;
                            let plan = self.build(arg, depth + 1);
                            self.edges = false;
                            args.push(plan?);
                        }
                        Expr::MatrixSelector(_)
                            if matches!(call.func.name, "max_over_time" | "min_over_time") =>
                        {
                            self.extrema = true;
                            let plan = self.build(arg, depth + 1);
                            self.extrema = false;
                            args.push(plan?);
                        }
                        other => args.push(self.build(other, depth + 1)?),
                    }
                }
                Plan::Function(functions::Function::new(
                    call.func.name,
                    args,
                    text,
                    &call.args.args,
                )?)
            }
            Expr::Subquery(subquery) => {
                let range = subquery.range.as_nanos() as i128;
                let step = subquery
                    .step
                    .map_or(self.step, |step| step.as_nanos() as i128);
                if range <= 0 || range > 2_592_000_000_000_000 || step <= 0 {
                    return Err(Error::Invalid("subquery range or step out of bounds"));
                }
                if range / step > MAX_EVALUATIONS as i128 {
                    return Err(Error::Invalid("subquery exceeds 11000 evaluations"));
                }
                let timing = SelectionTime::from_parts(
                    &subquery.offset,
                    &subquery.at,
                    self.start,
                    self.end,
                )?;
                let (start, end) = (self.start, self.end);
                self.start = timestamp(nanos(timing.resolve(start)?) - range)?;
                self.end = timing.resolve(end)?;
                // The instants this subquery evaluates at, and those of
                // them answered before: selections start after the last.
                let first = (nanos(self.start)).div_euclid(step) * step + step;
                let last = nanos(self.end).div_euclid(step) * step;
                let shared = self.share(&subquery.expr, step);
                let mut prefix = reuse::Prefix::default();
                if let Some(shared) = &shared {
                    let mut taken = self
                        .taken
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    prefix = taken
                        .entry(shared.key.clone())
                        .or_insert_with(|| shared.cache.prefix(&shared.key, first, last))
                        .clone();
                    if let Some(kept) = prefix.last() {
                        self.start = timestamp(kept)?;
                    }
                }
                self.subqueries += 1;
                let outer_step = self.sub_step.replace(step);
                let inner = self.build(&subquery.expr, depth + 1);
                self.sub_step = outer_step;
                self.subqueries -= 1;
                (self.start, self.end) = (start, end);
                let shared = shared.map(|shared| {
                    shared.annotations.set(Some(prefix.annotations));
                    Box::new(shared)
                });
                Plan::Subquery(
                    Box::new(inner?),
                    range,
                    step,
                    timing,
                    RefCell::new(
                        prefix
                            .answers
                            .into_iter()
                            .map(|(at, samples)| (at, (*samples).clone()))
                            .collect(),
                    ),
                    shared,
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

impl Planner<'_> {
    /// The cache an outermost subquery keeps its answers in, if it may:
    /// a nested one evaluates at instants of its outer one's steps, and an
    /// `@` inside may read the query's own start or end.
    fn share(&self, inner: &Expr, step: i128) -> Option<Shared> {
        if self.subqueries > 0 {
            return None;
        }
        let cache = self.engine.subquery_cache()?;
        let expr = inner.to_string();
        if expr.contains('@') {
            return None;
        }
        Some(Shared {
            cache,
            key: reuse::Key {
                tenant: self.tenant.to_owned(),
                expr,
                step,
            },
            annotations: std::cell::Cell::new(None),
        })
    }
}

impl Planner<'_> {
    /// The windows a counter function over `range` reads at this query's
    /// steps, when its selection may be cut to them: MetricsQL, a range of
    /// an hour or more, and times in whole milliseconds.
    /// The steps a bare selector is evaluated at, when a long range query
    /// may select only what they read (`crate::thin::cut_latest`).
    fn instant_windows(
        &self,
        timing: &SelectionTime,
    ) -> Result<Option<crate::thin::Windows>, Error> {
        const MS: i128 = 1_000_000;
        if self.engine.dialect() != Dialect::VictoriaMetrics || !self.engine.latest_pushdown() {
            return Ok(None);
        }
        let (first, last, step) = match self.sub_step {
            None => (nanos(self.start), nanos(self.end), self.step),
            Some(step) => (
                nanos(self.start).div_euclid(step) * step + step,
                nanos(self.end).div_euclid(step) * step,
                step,
            ),
        };
        // An instant query reads one sample a series already.
        if first >= last || step <= 0 || step % MS != 0 {
            return Ok(None);
        }
        if last - first < i128::from(crate::thin::MIN_RANGE_MS) * MS {
            return Ok(None);
        }
        let first = nanos(timing.resolve(timestamp(first)?)?);
        let last = nanos(timing.resolve(timestamp(last)?)?);
        // Evaluations at sub-millisecond times read what one at the
        // millisecond before does only while every step lands alike.
        if first % MS != 0 {
            return Ok(None);
        }
        let windows = crate::thin::Windows {
            first_ms: (first / MS) as i64,
            last_ms: last.div_euclid(MS) as i64,
            step_ms: (step / MS) as i64,
            range_ms: 1,
        };
        Ok(windows.valid().then_some(windows))
    }

    fn counter_windows(
        &self,
        timing: &SelectionTime,
        range: Option<i128>,
    ) -> Result<Option<crate::thin::Windows>, Error> {
        const MS: i128 = 1_000_000;
        let Some(range) = range else {
            return Ok(None);
        };
        if !(self.counter || self.extrema || self.edges)
            || self.engine.dialect() != Dialect::VictoriaMetrics
        {
            return Ok(None);
        }
        let (first, last, step) = match self.sub_step {
            None => (nanos(self.start), nanos(self.end), self.step),
            // A subquery evaluates at the multiples of its step after its
            // window's start (`Plan::Subquery`); nested in another, at most
            // at all of those between the bounds planned, which keeps a
            // superset of the edges and so stays exact.
            Some(step) => (
                nanos(self.start).div_euclid(step) * step + step,
                nanos(self.end).div_euclid(step) * step,
                step,
            ),
        };
        if first > last {
            return Ok(None);
        }
        let first = nanos(timing.resolve(timestamp(first)?)?);
        let last = nanos(timing.resolve(timestamp(last)?)?);
        let step = if first == last { MS } else { step };
        // Short spans select little: a 5-minute rate cuts only when a
        // subquery evaluates it for hours (2026-12-02: 12h of span rates
        // every 5 min OOMed queriers).
        if last - first + range < i128::from(crate::thin::MIN_RANGE_MS) * MS {
            return Ok(None);
        }
        // Samples sit on whole milliseconds, so an evaluation at `t` reads
        // what one at `floor(t)` does, as long as step and range are whole
        // milliseconds too. Instant queries arrive with sub-ms times.
        if step % MS != 0 || range % MS != 0 || step <= 0 {
            return Ok(None);
        }
        let windows = crate::thin::Windows {
            first_ms: first.div_euclid(MS) as i64,
            last_ms: last.div_euclid(MS) as i64,
            step_ms: (step / MS) as i64,
            range_ms: (range / MS) as i64,
        };
        Ok(windows.valid().then_some(windows))
    }
}

fn drop_metric(labels: &mut Vec<Label>) {
    labels.retain(|label| label.name != "__name__");
}

/// Whether VictoriaMetrics still returns a bare selector's last sample `age`
/// after it was written: its window is the step, widened to the largest gap it
/// tolerates between the series' samples. The window is capped at the
/// five-minute lookback, which is all a selection fetches.
fn victoria_fresh(points: &[Point], age: i128, step: i128) -> bool {
    age < step || age < victoria_max_previous_or(points, step)
}

/// The latest non-stale sample of every row within the lookback, with its time.
fn instant_samples(
    rows: &[Series],
    timing: &SelectionTime,
    time: Timestamp,
    evaluation: &mut Evaluation,
) -> Result<Vec<(Sample, Timestamp)>, Error> {
    let mut samples = Vec::new();
    instant_each(rows, timing, time, evaluation, |row, value, at| {
        samples.push((
            Sample {
                labels: rows[row].labels.clone(),
                value,
            },
            at,
        ))
    })?;
    Ok(samples)
}

/// Each row's latest sample at `time` within the lookback, as its row index,
/// value and time.
fn instant_each(
    rows: &[Series],
    timing: &SelectionTime,
    time: Timestamp,
    evaluation: &mut Evaluation,
    mut each: impl FnMut(usize, f64, Timestamp),
) -> Result<(), Error> {
    let time = timing.resolve(time)?;
    let upper = nanos(time);
    let lower = upper - LOOKBACK_NS;
    let victoria = (evaluation.dialect == Dialect::VictoriaMetrics).then_some(evaluation.step);
    for (index, row) in rows.iter().enumerate() {
        charge(&mut evaluation.work, 1)?;
        let end = row
            .points
            .partition_point(|point| point.timestamp.expect("stored time") <= time);
        if let Some(point) = end.checked_sub(1).map(|index| &row.points[index])
            && nanos(point.timestamp.expect("stored time")) > lower
            && victoria.is_none_or(|step| {
                victoria_fresh(
                    &row.points,
                    upper - nanos(point.timestamp.expect("stored time")),
                    step,
                )
            })
            && !point.value.expect("stored value").is_stale()
        {
            each(
                index,
                point.value.expect("stored value").as_f64(),
                point.timestamp.expect("stored time"),
            );
        }
    }
    Ok(())
}
impl Plan {
    fn evaluate(&self, time: Timestamp, evaluation: &mut Evaluation) -> Result<Output, Error> {
        charge(&mut evaluation.work, 1)?;
        Ok(match self {
            Self::Scalar(value) => Output::Scalar(*value),
            Self::Select(rows, None, timing) => Output::Vector(
                instant_samples(rows, timing, time, evaluation)?
                    .into_iter()
                    .map(|(sample, _)| sample)
                    .collect(),
            ),
            Self::Select(rows, Some(range), timing) => {
                let time = timing.resolve(time)?;
                let mut matrix = Vec::new();
                let lower = nanos(time) - range;
                for row in rows {
                    charge(&mut evaluation.work, 1)?;
                    let end = row
                        .points
                        .partition_point(|point| point.timestamp.expect("stored time") <= time);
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
                }
                Output::Matrix(matrix)
            }
            Self::Subquery(inner, range, step, timing, answers, shared) => {
                if let Some(kept) = shared.as_ref().and_then(|shared| shared.annotations.take()) {
                    evaluation.annotations.merge(kept);
                }
                let upper = nanos(timing.resolve(time)?);
                let mut at = (upper - range).div_euclid(*step) * step + step;
                let mut series: BTreeMap<Vec<Label>, Vec<Point>> = BTreeMap::new();
                let outer_step = std::mem::replace(&mut evaluation.step, *step);
                // Instants before this window are not needed again by a range
                // query, whose steps only move forward.
                let mut answers = answers.borrow_mut();
                answers.retain(|instant, _| *instant >= at);
                while at <= upper {
                    let instant = timestamp(at)?;
                    let samples = match answers.get(&at) {
                        Some(samples) => samples.clone(),
                        None => {
                            let samples = match inner.evaluate(instant, evaluation)? {
                                Output::Vector(samples) => samples,
                                Output::Scalar(value) => vec![Sample {
                                    labels: Vec::new(),
                                    value,
                                }],
                                Output::Matrix(_) => {
                                    return Err(Error::Invalid(
                                        "subquery needs an instant expression",
                                    ));
                                }
                            };
                            if let Some(shared) = shared {
                                shared.cache.store(
                                    &shared.key,
                                    at,
                                    nanos(now()),
                                    &samples,
                                    evaluation.annotations,
                                );
                            }
                            answers.insert(at, samples.clone());
                            samples
                        }
                    };
                    charge(&mut evaluation.work, samples.len())?;
                    for sample in samples {
                        series
                            .entry(sample.labels)
                            .or_default()
                            .push(Point::new(instant, Value::float(sample.value)));
                    }
                    at += step;
                }
                evaluation.step = outer_step;
                Output::Matrix(
                    series
                        .into_iter()
                        .map(|(labels, points)| Series { labels, points })
                        .collect(),
                )
            }
            Self::CounterOver(function, range, timing, inner) => {
                let Output::Matrix(series) = inner.evaluate(time, evaluation)? else {
                    return Err(Error::Invalid("counter function requires a range selector"));
                };
                let rows: Vec<CounterSeries> = series.into_iter().map(CounterSeries::new).collect();
                let mut samples = Vec::new();
                counter_each(
                    (*function, *range, &rows, *timing),
                    time,
                    evaluation,
                    |row, value| {
                        samples.push(Sample {
                            labels: rows[row].labels.clone(),
                            value,
                        })
                    },
                )?;
                Output::Vector(samples)
            }
            Self::Counter(function, range, rows, timing) => {
                let mut samples = Vec::new();
                counter_each(
                    (*function, *range, rows, *timing),
                    time,
                    evaluation,
                    |row, value| {
                        samples.push(Sample {
                            labels: rows[row].labels.clone(),
                            value,
                        })
                    },
                )?;
                Output::Vector(samples)
            }
            Self::Unary(inner) => {
                // MetricsQL parses `-x` as `0 - x`, so it never yields -0 (and
                // `x / -0` is +Inf there, -Inf in PromQL).
                let negate = if evaluation.dialect == Dialect::VictoriaMetrics {
                    |value: f64| 0.0 - value
                } else {
                    |value: f64| -value
                };
                match inner.evaluate(time, evaluation)? {
                    Output::Scalar(value) => Output::Scalar(negate(value)),
                    Output::Vector(mut samples) => {
                        for sample in &mut samples {
                            sample.value = negate(sample.value);
                        }
                        Output::Vector(samples)
                    }
                    _ => {
                        return Err(Error::Invalid(
                            "unary arithmetic requires scalar or instant vector",
                        ));
                    }
                }
            }
            Self::Binary(binary, lhs, rhs) => binary.evaluate(
                lhs.evaluate(time, evaluation)?,
                rhs.evaluate(time, evaluation)?,
                &mut evaluation.work,
            )?,
            Self::Rank(top, grouping, parameter, inner) => {
                let Output::Scalar(count) = parameter.evaluate(time, evaluation)? else {
                    return Err(Error::Invalid("ranking requires a scalar parameter"));
                };
                let Output::Vector(samples) = inner.evaluate(time, evaluation)? else {
                    return Err(Error::Invalid("ranking requires an instant vector"));
                };
                Output::Vector(rank_samples(
                    *top,
                    grouping,
                    count,
                    samples,
                    &mut evaluation.work,
                )?)
            }
            Self::Statistic(op, grouping, parameter, inner) => {
                let fraction = match parameter {
                    Some(parameter) => match parameter.evaluate(time, evaluation)? {
                        Output::Scalar(value) => value,
                        _ => return Err(Error::Invalid("quantile requires a scalar parameter")),
                    },
                    None => f64::NAN,
                };
                let Output::Vector(samples) = inner.evaluate(time, evaluation)? else {
                    return Err(Error::Invalid("aggregation requires instant vector"));
                };
                charge(&mut evaluation.work, samples.len())?;
                let mut groups: BTreeMap<Vec<Label>, Vec<f64>> = BTreeMap::new();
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
                    groups.entry(labels).or_default().push(sample.value);
                }
                Output::Vector(
                    groups
                        .into_iter()
                        .map(|(labels, values)| {
                            let value = if op == "quantile" {
                                functions::quantile(fraction, values)
                            } else {
                                let (mut n, mut mean, mut aux) = (0.0, 0.0, 0.0);
                                for value in values {
                                    n += 1.0;
                                    let delta = value - mean;
                                    mean += delta / n;
                                    aux += delta * (value - mean);
                                }
                                if op == "stddev" {
                                    (aux / n).sqrt()
                                } else {
                                    aux / n
                                }
                            };
                            Sample { labels, value }
                        })
                        .collect(),
                )
            }
            Self::Aggregate(op, grouping, inner, cache) => {
                let fused = match &**inner {
                    Self::Counter(_, _, rows, _) => Some(cache.get_or_init(|| {
                        Groups::new(rows.iter().map(|row| &row.labels[..]), grouping)
                    })),
                    Self::Select(rows, None, _) => Some(cache.get_or_init(|| {
                        Groups::new(rows.iter().map(|row| &row.labels[..]), grouping)
                    })),
                    _ => None,
                };
                if let Some(groups) = fused {
                    // What evaluating the inner node charges first.
                    charge(&mut evaluation.work, 1)?;
                    let start = aggregate_start(op);
                    let mut totals = vec![(start, 0usize); groups.labels.len()];
                    let mut add = |row: usize, value: f64| {
                        aggregate_add(op, &mut totals[groups.of[row]], value)
                    };
                    match &**inner {
                        Self::Counter(function, range, rows, timing) => {
                            counter_each((*function, *range, rows, *timing), time, evaluation, add)?
                        }
                        Self::Select(rows, None, timing) => {
                            instant_each(rows, timing, time, evaluation, |row, value, _| {
                                add(row, value)
                            })?
                        }
                        _ => unreachable!("only fused shapes have groups"),
                    }
                    return Ok(Output::Vector(
                        totals
                            .into_iter()
                            .zip(&groups.labels)
                            .filter(|((_, count), _)| *count > 0)
                            .map(|((value, count), labels)| Sample {
                                labels: labels.clone(),
                                value: aggregate_finish(op, value, count),
                            })
                            .collect(),
                    ));
                }
                let Output::Vector(samples) = inner.evaluate(time, evaluation)? else {
                    return Err(Error::Invalid("aggregation requires instant vector"));
                };
                let mut groups: BTreeMap<Vec<Label>, (f64, usize)> = BTreeMap::new();
                for sample in samples {
                    let labels = group_labels(sample.labels, grouping);
                    let group = groups.entry(labels).or_insert((aggregate_start(op), 0));
                    aggregate_add(op, group, sample.value);
                }
                Output::Vector(
                    groups
                        .into_iter()
                        .map(|(labels, (value, count))| Sample {
                            labels,
                            value: aggregate_finish(op, value, count),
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
            Self::Function(function) => function.evaluate(time, evaluation)?,
        })
    }
}

/// Evaluates a counter function (`rate`, `increase`, …) over every row at
/// `time`, handing each row's index and value to `each`.
fn counter_each(
    (function, range, rows, timing): (CounterFunction, i128, &[CounterSeries], SelectionTime),
    time: Timestamp,
    evaluation: &mut Evaluation,
    mut each: impl FnMut(usize, f64),
) -> Result<(), Error> {
    let time = timing.resolve(time)?;
    charge(&mut evaluation.work, rows.len())?;
    let upper = nanos(time);
    let lower = upper - range;
    for (index, row) in rows.iter().enumerate() {
        let end = row.times.partition_point(|at| *at <= upper);
        let start = row.times[..end].partition_point(|at| *at <= lower);
        if let Some(value) = function.sample(row, start, end, lower, upper, evaluation)? {
            each(index, value);
        }
    }
    Ok(())
}

/// The group of each input series of an aggregation, in label order.
struct Groups {
    of: Vec<usize>,
    labels: Vec<Vec<Label>>,
}

impl Groups {
    fn new<'a>(rows: impl Iterator<Item = &'a [Label]>, grouping: &Option<LabelModifier>) -> Self {
        let keys: Vec<Vec<Label>> = rows
            .map(|labels| group_labels(labels.iter().cloned(), grouping))
            .collect();
        let mut labels = keys.clone();
        labels.sort();
        labels.dedup();
        let of = keys
            .iter()
            .map(|key| labels.binary_search(key).expect("a group of its own key"))
            .collect();
        Self { of, labels }
    }
}

fn group_labels(
    labels: impl IntoIterator<Item = Label>,
    grouping: &Option<LabelModifier>,
) -> Vec<Label> {
    labels
        .into_iter()
        .filter(|label| match grouping {
            Some(LabelModifier::Include(names)) => names.labels.contains(&label.name),
            Some(LabelModifier::Exclude(names)) => {
                label.name != "__name__" && !names.labels.contains(&label.name)
            }
            None => false,
        })
        .collect()
}

fn aggregate_start(op: &str) -> f64 {
    if op == "min" || op == "max" {
        f64::NAN
    } else {
        0.0
    }
}

fn aggregate_add(op: &str, group: &mut (f64, usize), value: f64) {
    group.0 = match op {
        "min" if group.0.is_nan() || value < group.0 => value,
        "max" if group.0.is_nan() || value > group.0 => value,
        "min" | "max" => group.0,
        _ => group.0 + value,
    };
    group.1 += 1;
}

fn aggregate_finish(op: &str, value: f64, count: usize) -> f64 {
    match op {
        "count" => count as f64,
        "avg" => value / count as f64,
        "group" => 1.0,
        _ => value,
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

fn rank_samples(
    top: bool,
    grouping: &Option<LabelModifier>,
    count: f64,
    samples: Vec<Sample>,
    work: &mut Work,
) -> Result<Vec<Sample>, Error> {
    if count < 1.0 {
        return Ok(Vec::new());
    }
    if count.is_nan() || count >= 9_223_372_036_854_774_784.0 {
        return Err(Error::Invalid("ranking parameter is NaN or exceeds int64"));
    }
    let count = (count as usize).min(samples.len());
    let mut groups: BTreeMap<Vec<Label>, Vec<Sample>> = BTreeMap::new();
    for sample in samples {
        let labels = sample
            .labels
            .iter()
            .filter(|label| match grouping {
                Some(LabelModifier::Include(names)) => names.labels.contains(&label.name),
                Some(LabelModifier::Exclude(names)) => {
                    label.name != "__name__" && !names.labels.contains(&label.name)
                }
                None => false,
            })
            .cloned()
            .collect();
        charge(work, 1 + sample.labels.len())?;
        groups.entry(labels).or_default().push(sample);
    }
    let compare = |left: &Sample, right: &Sample| {
        let order = match (left.value.is_nan(), right.value.is_nan()) {
            (true, false) => std::cmp::Ordering::Greater,
            (false, true) => std::cmp::Ordering::Less,
            _ => {
                let order = left
                    .value
                    .partial_cmp(&right.value)
                    .unwrap_or(std::cmp::Ordering::Equal);
                if top { order.reverse() } else { order }
            }
        };
        order.then_with(|| left.labels.cmp(&right.labels))
    };
    let mut result = Vec::new();
    for mut group in groups.into_values() {
        let selected = count.min(group.len());
        charge(
            work,
            group.len() + selected * (1 + selected.ilog2() as usize),
        )?;
        if group.len() > count {
            group.select_nth_unstable_by(count, compare);
            group.truncate(count);
        }
        group.sort_unstable_by(compare);
        result.extend(group);
    }
    Ok(result)
}

fn checked_samples(mut samples: Vec<Sample>, ordered: bool) -> Result<Vec<Sample>, Error> {
    let mut unique = HashSet::with_capacity(samples.len());
    for sample in &samples {
        if !unique.insert(&sample.labels) {
            return Err(Error::Invalid("expression produces duplicate label sets"));
        }
    }
    if !ordered {
        samples.sort_unstable_by(|left, right| left.labels.cmp(&right.labels));
    }
    Ok(samples)
}

pub fn instant(
    engine: &dyn Source,
    tenant: &str,
    source: &str,
    time: Timestamp,
) -> Result<JsonValue, Error> {
    instant_annotated(engine, tenant, source, time).map(|(data, _)| data)
}

pub(crate) fn instant_annotated(
    engine: &dyn Source,
    tenant: &str,
    source: &str,
    time: Timestamp,
) -> Result<(JsonValue, Annotations), Error> {
    let expr = parse(source)?;
    let plan = build_plan(engine, tenant, &expr, (time, time), 300_000_000_000)?;
    let mut evaluation = Evaluation {
        dialect: engine.dialect(),
        step: 300_000_000_000,
        work: Work {
            used: 0,
            limit: engine.query_limits().max_work,
        },
        ..Evaluation::default()
    };
    let output = plan.evaluate(time, &mut evaluation)?;
    let data = match output {
        Output::Scalar(value) => json!({"resultType":"scalar", "result": sample_json(time, value)}),
        Output::Vector(mut samples) => {
            if evaluation.dialect == Dialect::VictoriaMetrics {
                samples.retain(|sample| !sample.value.is_nan());
            }
            json!({"resultType":"vector", "result": checked_samples(samples, matches!(&plan, Plan::Rank(..)) || matches!(&plan, Plan::Function(function) if function.sorts()))?.into_iter().map(|sample| json!({"metric":metric(&sample.labels),"value":sample_json(time,sample.value)})).collect::<Vec<_>>()})
        }
        Output::Matrix(rows) => {
            json!({"resultType":"matrix", "result": rows.into_iter().map(|row| json!({"metric":metric(&row.labels),"values":row.points.iter().map(|point| sample_json(point.timestamp.expect("stored time"),point.value.expect("stored value").as_f64())).collect::<Vec<_>>()})).collect::<Vec<_>>()})
        }
    };
    Ok((data, evaluation.annotations))
}

pub fn range(
    engine: &dyn Source,
    tenant: &str,
    source: &str,
    start: Timestamp,
    end: Timestamp,
    step: i128,
) -> Result<JsonValue, Error> {
    range_annotated(engine, tenant, source, start, end, step).map(|(data, _)| data)
}

pub(crate) fn range_annotated(
    engine: &dyn Source,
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
    let plan = build_plan(engine, tenant, &expr, (start, end), step)?;
    let mut rows: HashMap<Vec<Label>, (i128, Vec<JsonValue>)> = HashMap::new();
    let mut count = 0;
    let mut evaluation = Evaluation {
        dialect: engine.dialect(),
        step,
        work: Work {
            used: 0,
            limit: engine.query_limits().max_work,
        },
        ..Evaluation::default()
    };
    for index in 0..evaluations {
        let time = timestamp(nanos(start) + index * step)?;
        let samples = match plan.evaluate(time, &mut evaluation)? {
            Output::Scalar(value) => vec![Sample {
                labels: vec![],
                value,
            }],
            Output::Vector(samples) => samples,
            _ => {
                return Err(Error::Invalid(
                    "range query requires scalar or instant vector expression",
                ));
            }
        };
        count += samples.len();
        if count > engine.query_limits().max_output_points {
            return Err(Error::Invalid("result point budget exceeded"));
        }
        for sample in samples {
            if evaluation.dialect == Dialect::VictoriaMetrics && sample.value.is_nan() {
                continue;
            }
            let (last_step, values) = rows.entry(sample.labels).or_insert((-1, Vec::new()));
            if *last_step == index {
                return Err(Error::Invalid("expression produces duplicate label sets"));
            }
            *last_step = index;
            values.push(sample_json(time, sample.value));
        }
    }
    let mut rows = rows.into_iter().collect::<Vec<_>>();
    rows.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    let result = rows
        .into_iter()
        .map(|(labels, (_, values))| {
            let mut row = serde_json::Map::new();
            row.insert("metric".into(), json!(metric(&labels)));
            row.insert("values".into(), JsonValue::Array(values));
            JsonValue::Object(row)
        })
        .collect();
    let mut data = serde_json::Map::new();
    data.insert("resultType".into(), JsonValue::String("matrix".into()));
    data.insert("result".into(), JsonValue::Array(result));
    let data = JsonValue::Object(data);
    Ok((data, evaluation.annotations))
}

#[cfg(test)]
mod timestamp_tests {
    use super::{nanos, parse_time};

    #[test]
    fn rfc3339_preserves_offsets_fractional_pre_epoch_and_wide_calendar_range() {
        for (source, expected) in [
            ("1970-01-01T07:00:00.000000123+07:00", 123),
            ("1969-12-31T23:59:59.999999999Z", -1),
            ("2016-12-31T23:59:60.123Z", 1_483_228_800_123_000_000),
            ("2262-04-11T23:47:16.854775808Z", i64::MAX as i128 + 1),
            (
                "9999-12-31T23:59:59.999999999Z",
                253_402_300_799_999_999_999,
            ),
        ] {
            assert_eq!(nanos(parse_time(source).unwrap()), expected, "{source}");
        }
        assert!(parse_time("2025-02-29T00:00:00Z").is_err());
    }
}
