use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Serialize;
use std::sync::atomic::AtomicU64;
use tonic::Status;

use crate::{
    engine::{Error, Filter, Reader, Scope, TagValue, entry_value},
    model::{Entry, TraceId},
    tempo,
};

const SECOND: u64 = 1_000_000_000;
const MILLISECOND: u64 = 1_000_000;
const MAX_BUCKETS: u64 = 11_000;
/// 512 refused Artemis Insight's 24-hour service-noise query (a series per
/// server name, address and port); the nodes have 32 GiB and the ingester
/// 10 GiB, so the series and cells a query may hold are raised
/// (2026-12-06). A cell is under 100 bytes: 2M cells are ~200 MB.
const MAX_SERIES: usize = 4_096;
/// Attributes one `by (...)` may name, one fewer for a distribution (its
/// bucket or quantile is a label too). Artemis Insight's dependency table groups
/// client spans by eight peer attributes; at Tempo's five it was refused
/// with "invalid metric grouping" and the table stayed empty (2026-12-06).
/// Groups are vectors, so the bound only keeps keys from growing unbounded.
const MAX_GROUP_BY: usize = 10;
const MAX_CELLS: usize = 2_000_000;
const MAX_LABEL_BYTES: usize = 1 << 20;
const MAX_EXEMPLARS: usize = 1024;
const MAX_RANGE: u64 = 7 * 24 * 60 * 60 * SECOND;
const MINUTE: u64 = 60 * SECOND;
/// Minutes this close to now may still gain spans (late or buffered), so
/// the cache never keeps them.
const SETTLE: u64 = 5 * MINUTE;
/// A kept minute is trusted this long. At 10 min every panel rescanned its
/// whole hour at once, and those reads stalled the WAL's fsyncs on the same
/// volume for minutes (2026-12-02); spans later than SETTLE are counted
/// only once the entry expires.
const CACHE_TTL: Duration = Duration::from_secs(3600);
/// Longest range the cache serves. 24 h panels (15 min steps) rescanned
/// the whole day on every refresh (2026-12-03); an entry past
/// CACHE_ENTRY_CELLS is still not kept. A 24 h query with a 1 d step has
/// its start aligned down to midnight, so it spans up to 48 h: the Traces
/// page's facet counts were never kept and rescanned for 20-28 s on every
/// view (2026-12-06).
const CACHE_RANGE: u64 = 48 * 60 * MINUTE;
const CACHE_ENTRIES: usize = 1024;
/// At 50 000 a 6 h service-noise panel (a series per endpoint and
/// latency bucket) was never kept and rescanned for 15-20 s on every view
/// (2026-12-06). Entries this large are bounded together by CACHE_CELLS.
const CACHE_ENTRY_CELLS: usize = 1_000_000;
/// Cells all entries hold together (~75 bytes each, ~600 MiB); the oldest
/// entries go first.
const CACHE_CELLS: usize = 8_000_000;

/// Per-minute cells by group, for a query without its time range.
type Fine = BTreeMap<Group, BTreeMap<u64, Cell>>;

struct Cached {
    from: u64,
    until: u64,
    cells: Fine,
    made: Instant,
}

impl Cached {
    fn size(&self) -> usize {
        self.cells.values().map(BTreeMap::len).sum()
    }
}

/// The Traces page polls the same metrics queries over the last hour; each
/// scan decodes millions of spans (12-30 s on the hub, 2026-12-02). Kept
/// minutes turn a repeat into a scan of the last few minutes.
static CACHE: Mutex<BTreeMap<String, Cached>> = Mutex::new(BTreeMap::new());

/// Entries and cells the per-minute cache holds, for `/metrics`.
pub(crate) fn cache_usage() -> (usize, usize) {
    let cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let cells = cache
        .values()
        .map(|kept| kept.cells.values().map(BTreeMap::len).sum::<usize>())
        .sum();
    (cache.len(), cells)
}

#[derive(Clone, Copy, PartialEq)]
enum Operation {
    Count,
    Rate,
    Sum,
    Average,
    Min,
    Max,
    Histogram,
    Quantile,
}

impl Operation {
    fn name(self) -> &'static str {
        match self {
            Self::Count => "count_over_time",
            Self::Rate => "rate",
            Self::Sum => "sum_over_time",
            Self::Average => "avg_over_time",
            Self::Min => "min_over_time",
            Self::Max => "max_over_time",
            Self::Histogram => "histogram_over_time",
            Self::Quantile => "quantile_over_time",
        }
    }

    fn counts(self) -> bool {
        matches!(self, Self::Count | Self::Rate)
    }

    fn distribution(self) -> bool {
        matches!(self, Self::Histogram | Self::Quantile)
    }
}

struct Field {
    scope: Scope,
    key: String,
    label: String,
}

impl Field {
    fn parse(source: &str) -> Result<Self, Status> {
        let (scope, key) = tempo::tag_identifier(source)?;
        let scope =
            scope.ok_or_else(|| Status::invalid_argument("expected scoped metric attribute"))?;
        // Tempo labels a series with the attribute as the query wrote it
        // (`name`, `span:name`, `resource.service.name`).
        Ok(Self {
            scope,
            key: key.into(),
            label: source.into(),
        })
    }
}

pub(crate) struct Query {
    expression: String,
    /// The span selector's text: queries with the same one read the same
    /// spans and can share a scan.
    selector: String,
    filters: Vec<Filter>,
    start: u64,
    end: u64,
    step: u64,
    buckets: usize,
    instant: bool,
    op: Operation,
    field: Option<Field>,
    quantiles: Vec<f64>,
    by: Vec<Field>,
    max_series: usize,
    exemplars: usize,
    /// With replication, the traces this ingester answers for.
    share: Option<std::sync::Arc<crate::cluster::Share>>,
}

impl Query {
    /// Answers only for `share` (a querier's `x-artemis-live`).
    pub(crate) fn with_share(
        mut self,
        share: Option<std::sync::Arc<crate::cluster::Share>>,
    ) -> Self {
        self.share = share;
        self
    }

    /// The span attributes a counted span is asked for.
    fn reads(&self) -> Vec<&str> {
        self.by
            .iter()
            .chain(&self.field)
            .filter(|field| field.scope == Scope::Span)
            .map(|field| field.key.as_str())
            .collect()
    }

    /// Whether this read counts `entry` (its trace is this ingester's share).
    fn counts_trace(&self, entry: &Entry) -> bool {
        self.share
            .as_ref()
            .is_none_or(|share| share.answers(&entry.trace_id))
    }

    /// The tenant as caches and shared scans key it: answers for another
    /// share of the ring are not this one's.
    pub(crate) fn scope(&self, tenant: &str) -> String {
        match &self.share {
            Some(share) => format!("{tenant}\0live={}", share.header),
            None => tenant.to_owned(),
        }
    }
    pub(crate) fn parse(raw: &str, instant: bool) -> Result<Self, Status> {
        let mut params = tempo::parameters(raw)?;
        let query = params.remove("query");
        let expression = params
            .remove("q")
            .or(query)
            .ok_or_else(|| Status::invalid_argument("missing TraceQL metrics expression"))?;
        // The metrics pipeline follows the selector's closing brace.
        let (head, tail) = tempo::split_selector(expression.trim())
            .map_err(|_| Status::invalid_argument("expected span selector"))?;
        let filters = tempo::selector(head)?;
        let aggregate = tail
            .trim_start()
            .strip_prefix('|')
            .map(str::trim_start)
            .ok_or_else(|| Status::invalid_argument("expected TraceQL metrics pipeline"))?;
        let (function, rest) = aggregate
            .split_once('(')
            .ok_or_else(|| Status::invalid_argument("expected metric function arguments"))?;
        let (argument, rest) = rest.split_once(')').ok_or_else(|| {
            Status::invalid_argument("expected closing metric function parenthesis")
        })?;
        let op = match function.trim_end() {
            "count_over_time" => Operation::Count,
            "rate" => Operation::Rate,
            "sum_over_time" => Operation::Sum,
            "avg_over_time" => Operation::Average,
            "min_over_time" => Operation::Min,
            "max_over_time" => Operation::Max,
            "histogram_over_time" => Operation::Histogram,
            "quantile_over_time" => Operation::Quantile,
            _ => {
                return Err(Status::invalid_argument(
                    "unsupported TraceQL metrics function",
                ));
            }
        };
        let mut quantiles = Vec::new();
        let field = if op == Operation::Quantile {
            let (field, arguments) = argument
                .split_once(',')
                .ok_or_else(|| Status::invalid_argument("expected at least one quantile"))?;
            for argument in arguments.split(',') {
                let value = argument
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|q| (0.0..=1.0).contains(q))
                    .ok_or_else(|| Status::invalid_argument("quantile must be between 0 and 1"))?;
                quantiles.push(value.abs());
            }
            quantiles.sort_unstable_by(f64::total_cmp);
            quantiles.dedup();
            if quantiles.len() > MAX_SERIES {
                return Err(Status::resource_exhausted("too many quantiles"));
            }
            Some(Field::parse(field.trim())?)
        } else if op.counts() {
            if !argument.trim().is_empty() {
                return Err(Status::invalid_argument("count and rate take no attribute"));
            }
            None
        } else {
            Some(Field::parse(argument.trim())?)
        };
        let mut by = Vec::new();
        let rest = rest.trim();
        if !rest.is_empty() {
            let grouping = rest
                .strip_prefix("by")
                .map(str::trim_start)
                .and_then(|s| s.strip_prefix('('))
                .and_then(|s| s.strip_suffix(')'))
                .ok_or_else(|| Status::invalid_argument("expected by (...) grouping"))?;
            for name in grouping.split(',') {
                let field = Field::parse(name.trim())?;
                if by.len() == MAX_GROUP_BY - usize::from(op.distribution())
                    || by
                        .iter()
                        .any(|existing: &Field| existing.label == field.label)
                {
                    return Err(Status::invalid_argument("invalid metric grouping"));
                }
                by.push(field);
            }
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|time| u64::try_from(time.as_nanos()).ok())
            .ok_or_else(|| Status::unavailable("system clock unavailable"))?;
        let end = bound(params.remove("end"), now)?;
        let since = params
            .remove("since")
            .as_deref()
            .filter(|s| !s.is_empty())
            .map_or(Some(3600 * SECOND), tempo::duration)
            .filter(|duration| *duration > 0)
            .ok_or_else(|| Status::invalid_argument("invalid since duration"))?;
        let start = bound(params.remove("start"), end.min(now).saturating_sub(since))?;
        let width = end
            .checked_sub(start)
            .filter(|width| (1..=MAX_RANGE).contains(width))
            .ok_or_else(|| {
                Status::invalid_argument("metrics bounds require a positive range up to seven days")
            })?;
        let step_param = params.remove("step");
        let exemplars =
            positive_parameter(&mut params, "exemplars", if instant { 0 } else { 100 })?
                .min(MAX_EXEMPLARS);
        let max_series = positive_parameter(&mut params, "maxSeries", MAX_SERIES)?;
        let max_series = if max_series == 0 {
            MAX_SERIES
        } else {
            max_series.min(MAX_SERIES)
        };
        if !params.is_empty() || (instant && step_param.is_some()) {
            return Err(Status::invalid_argument(
                "unsupported metrics query parameter",
            ));
        }
        if instant {
            return Ok(Self {
                share: None,
                expression: expression.trim().to_owned(),
                selector: head.trim().to_owned(),
                filters,
                start,
                end,
                step: width,
                buckets: 1,
                instant,
                op,
                field,
                quantiles,
                by,
                max_series,
                exemplars: 0,
            });
        }

        let step = step_param
            .as_deref()
            .filter(|s| !s.is_empty())
            .map_or(Some(default_step(width)), |s| {
                numeric_seconds(s).or_else(|| tempo::duration(s))
            })
            .filter(|step| *step >= MILLISECOND && *step % MILLISECOND == 0 && *step <= MAX_RANGE)
            .ok_or_else(|| {
                Status::invalid_argument(
                    "metric step must be a positive whole number of milliseconds",
                )
            })?;
        // The hub's Tempo (2.8) answers one point per step from `start` to
        // `end` inclusive, each labelled by its bucket's start: buckets
        // [start, start+step) … [end, end+step), both edges aligned down.
        // Spans at or after `end` are not counted: the last point (labelled
        // `end`) holds only what precedes it, 0 when `end` is aligned.
        let start = start - start % step;
        let last = (end - end % step)
            .checked_add(step)
            .ok_or_else(|| Status::invalid_argument("metric end alignment overflow"))?;
        let buckets = (last - start) / step;
        if !(1..=MAX_BUCKETS).contains(&buckets) {
            return Err(Status::invalid_argument(
                "metric query exceeds 11000 buckets",
            ));
        }
        Ok(Self {
            share: None,
            expression: expression.trim().to_owned(),
            selector: head.trim().to_owned(),
            filters,
            start,
            end,
            step,
            buckets: buckets as usize,
            instant,
            op,
            field,
            quantiles,
            by,
            max_series,
            exemplars,
        })
    }

    /// The span of time the query reads.
    pub(crate) fn range(&self) -> (u64, u64) {
        (self.start, self.end)
    }

    pub(crate) fn run(self, engine: &Reader, tenant: &str) -> Result<Response, Error> {
        // A histogram block rollups answer is counted as they are.
        if self.op.distribution() && self.rolled().is_none() {
            let series = self.distributions(engine, tenant)?;
            return Ok(self.response(series));
        }
        let (start, step, instant) = (self.start, self.step, self.instant);
        let groups = self.collect(engine, tenant, (self.start, self.end), |time| {
            if instant {
                0
            } else {
                ((time - start) / step) as usize
            }
        })?;
        self.finish(groups)
    }

    /// How block rollups can answer this query: a count or rate selecting
    /// on cluster, project or service by `=`, grouped by one facet
    /// attribute or by none (every span has one `kind`, so the `kind` rows
    /// add up to all spans). One more `=` on `status` or `kind` keeps only
    /// that value's rows of that key, when the query groups by that key or
    /// by none.
    fn rolled(&self) -> Option<Rolled> {
        if self.op == Operation::Histogram {
            // Of durations, from the rows apart by their power of two.
            return self
                .field
                .as_ref()
                .is_some_and(|field| field.scope == Scope::Intrinsic && field.key == "duration")
                .then(|| self.rolled_compound())
                .flatten();
        }
        if !self.op.counts() || self.field.is_some() {
            return None;
        }
        if self.by.len() > 1 {
            return self.rolled_compound();
        }
        // Error spans by one key the facet rows do not answer together with
        // `status = error` (`name`, `statusMessage`): the error rows do.
        // Those queries decoded every block, past 60 s for a day
        // (2026-12-06).
        self.rolled_facet().or_else(|| self.rolled_compound())
    }

    fn rolled_facet(&self) -> Option<Rolled> {
        let key_of = |scope: Scope, key: &str| {
            crate::rollup::KEYS
                .iter()
                .position(|(s, k)| *s == scope && *k == key)
        };
        let by = match self.by.first() {
            Some(by) => Some(key_of(by.scope, &by.key)?),
            None => None,
        };
        let mut dims: [Option<String>; 3] = Default::default();
        let mut only: Option<(usize, crate::rollup::Value)> = None;
        for filter in &self.filters {
            if filter.pattern.is_some()
                || !filter.any.is_empty()
                || !filter.all.is_empty()
                || filter.ancestors.is_some()
                || !matches!(filter.operator, crate::engine::Operator::Equal)
            {
                return None;
            }
            if filter.scope == Scope::Intrinsic && matches!(filter.key.as_str(), "status" | "kind")
            {
                // Only the values `entry_value` gives these intrinsics.
                let value = match (&filter.value, filter.key.as_str()) {
                    (TagValue::Status(value), "status") => *value,
                    (TagValue::Kind(value), "kind") => *value,
                    _ => return None,
                };
                let key = key_of(Scope::Intrinsic, &filter.key)?;
                if only.is_some() || by.is_some_and(|by| by != key) {
                    return None;
                }
                only = Some((key, crate::rollup::Value::Text(value.to_owned())));
                continue;
            }
            let TagValue::String(value) = &filter.value else {
                return None;
            };
            let dim = crate::rollup::DIMS
                .iter()
                .position(|dim| *dim == filter.key)
                .filter(|_| filter.scope == Scope::Resource)?;
            if dims[dim].replace(value.to_string()).is_some() {
                return None;
            }
        }
        let (key, only) = match only {
            Some((key, value)) => (key, Some(value)),
            None => (by.unwrap_or(KIND_KEY), None),
        };
        Some(Rolled {
            key,
            dims,
            only,
            collapse: by.is_none(),
            pick: None,
            tests: Vec::new(),
            power: false,
        })
    }

    /// `rolled` for a compound row (`rollup::COMPOUNDS`): grouped by any of
    /// the attributes it holds, with `=` on cluster, project or service and
    /// any condition on what it holds, in groups or not (Error Tracking's
    /// counts, the dependency and host tables, facets under a filter, an
    /// endpoint's chart).
    fn rolled_compound(&self) -> Option<Rolled> {
        crate::rollup::COMPOUNDS
            .iter()
            .find_map(|compound| self.rolled_in(compound))
    }

    fn rolled_in(&self, compound: &crate::rollup::Compound) -> Option<Rolled> {
        let power = self.op == Operation::Histogram;
        if power && !compound.power {
            return None;
        }
        let pick = self
            .by
            .iter()
            .map(|by| {
                compound
                    .by
                    .iter()
                    .position(|(scope, key)| *scope == by.scope && *key == by.key)
            })
            .collect::<Option<Vec<usize>>>()?;
        let mut dims: [Option<String>; 3] = Default::default();
        let mut tests = Vec::new();
        let mut selected = compound.only.is_none();
        for filter in &self.filters {
            if filter.ancestors.is_some() {
                return None;
            }
            let single = filter.any.is_empty() && filter.all.is_empty();
            if single
                && filter.scope == Scope::Resource
                && matches!(filter.operator, crate::engine::Operator::Equal)
                && let TagValue::String(value) = &filter.value
                && let Some(dim) = crate::rollup::DIMS
                    .iter()
                    .position(|dim| *dim == filter.key)
            {
                if dims[dim].replace(value.to_string()).is_some() {
                    return None;
                }
                continue;
            }
            let implied = compound
                .only
                .is_some_and(|(intrinsic, wanted)| implies(filter, intrinsic, wanted));
            selected |= implied;
            match RowTest::new(filter, compound.by) {
                Some(test) => tests.push(test),
                // What every row has is not among its values.
                None if implied && single => {}
                None => return None,
            }
        }
        selected.then_some(Rolled {
            key: compound.key,
            dims,
            only: None,
            collapse: false,
            pick: Some(pick),
            tests,
            power,
        })
    }

    fn cache_key(&self, tenant: &str) -> String {
        format!(
            "{}\0{}\0{}",
            self.scope(tenant),
            self.exemplars,
            self.expression
        )
    }

    /// Whether the per-minute cache can answer this query.
    fn cacheable(&self) -> bool {
        !self.instant
            // A histogram counts spans by group and bucket (`cell_group`),
            // so minutes add up; quantiles come from it (a querier asks
            // ingesters for histograms).
            && (!self.op.distribution() || self.op == Operation::Histogram)
            && self.step.is_multiple_of(MINUTE)
            && self.end - self.start <= CACHE_RANGE
    }

    /// Looks up kept minutes, so the read covers only the rest.
    pub(crate) fn prepare(self, tenant: &str) -> Prepared {
        if !self.cacheable() {
            let scan = self.range();
            return Prepared {
                query: self,
                key: None,
                reuse: Fine::new(),
                scan,
            };
        }
        let key = self.cache_key(tenant);
        let mut reuse = Fine::new();
        let mut from = self.start;
        let cache = CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(kept) = cache.get(&key)
            && kept.made.elapsed() < CACHE_TTL
            && kept.from <= self.start
        {
            let until = kept.until.min(self.end - self.end % MINUTE);
            if until > self.start {
                for (group, minutes) in &kept.cells {
                    let cells: BTreeMap<u64, Cell> = minutes
                        .range(self.start..until)
                        .map(|(&minute, cell)| (minute, cell.clone()))
                        .collect();
                    if !cells.is_empty() {
                        reuse.insert(group.clone(), cells);
                    }
                }
                from = until;
            }
        }
        drop(cache);
        let scan = (from, self.end);
        Prepared {
            query: self,
            key: Some(key),
            reuse,
            scan,
        }
    }

    /// Visits `[from, to)` and fills one cell per group and `slot(time)`.
    fn collect<K: Ord + Copy + std::hash::Hash + Send>(
        &self,
        engine: &Reader,
        tenant: &str,
        (from, to): (u64, u64),
        slot: impl Fn(u64) -> K + Sync,
    ) -> Result<BTreeMap<Group, BTreeMap<K, Cell>>, Error> {
        let mut accumulator = Accumulator::new(self);
        if from >= to {
            return accumulator.finish();
        }
        let mut stopped = false;
        let mut shared = HeadShared::new();
        for (from, to) in minute_parts((from, to)) {
            if stopped {
                break;
            }
            let skip = roll(
                engine,
                tenant,
                (from, to),
                &mut [&mut accumulator],
                &slot,
                &mut shared,
            );
            let reads = self.reads();
            engine.visit_except(
                tenant,
                &self.filters,
                from,
                to,
                &skip,
                Some(&reads),
                |entry| {
                    let time = entry.span.start_time_unix_nano;
                    if time < from || time >= to || !self.counts_trace(entry) {
                        return true;
                    }
                    stopped = !accumulator.observe(entry, slot(time));
                    !stopped
                },
            )?;
        }
        accumulator.finish()
    }

    /// Adds `cell` (a disjoint part of the same bucket) into `into`.
    fn merge(&self, into: &mut Cell, cell: Cell) {
        if into.count == 0 {
            *into = cell;
            return;
        }
        into.value = match self.op {
            Operation::Count | Operation::Rate => 0.0,
            Operation::Min => into.value.min(cell.value),
            Operation::Max => into.value.max(cell.value),
            _ => into.value + cell.value,
        };
        into.count += cell.count;
        if into.exemplar.is_none() {
            into.exemplar = cell.exemplar;
        }
    }

    fn finish(
        &self,
        mut groups: BTreeMap<Group, BTreeMap<usize, Cell>>,
    ) -> Result<Response, Error> {
        if groups.is_empty() && self.by.is_empty() && self.op.counts() {
            groups.insert(vec![], BTreeMap::new());
        }
        if groups.len() > self.max_series {
            return Err(Error::Limit("trace metrics series"));
        }
        if self.op.counts() && groups.len() * self.buckets > MAX_CELLS {
            return Err(Error::Limit("trace metrics response points"));
        }
        let mut series = Vec::with_capacity(groups.len());
        let mut exemplar_budget = self.exemplars;
        for (mut group, buckets) in groups {
            let labels = if self.op == Operation::Histogram {
                // The bucket `cell_group` appended, as `histogram` labels it.
                let Some(Some(GroupValue::Int(power))) = group.pop() else {
                    continue;
                };
                let field = self.field.as_ref().expect("distribution field");
                let unit = if field.scope == Scope::Intrinsic && field.key == "duration" {
                    SECOND as f64
                } else {
                    1.0
                };
                let mut labels = self.labels(group);
                labels.push(Label {
                    key: "__bucket".into(),
                    value: LabelValue::Double(upper_bound(power as u8) / unit),
                });
                labels
            } else {
                self.labels(group)
            };
            if self.instant {
                if let Some(cell) = buckets.get(&0) {
                    series.push(Series {
                        labels,
                        value: Some(Number(self.sample(cell))),
                        samples: vec![],
                        exemplars: vec![],
                    });
                } else if self.op.counts() {
                    series.push(Series {
                        labels,
                        value: Some(Number(0.0)),
                        samples: vec![],
                        exemplars: vec![],
                    });
                }
                continue;
            }
            let mut samples = Vec::new();
            let mut exemplars = Vec::new();
            let present = |index, cell: Option<&Cell>| {
                self.sample_at(index, cell.map_or(0.0, |cell| self.sample(cell)))
            };
            // Histograms are dense too, as `distribution_series` makes them.
            if self.op.counts() || self.op == Operation::Histogram {
                samples.extend((0..self.buckets).map(|index| present(index, buckets.get(&index))));
            } else {
                samples.extend(
                    buckets
                        .iter()
                        .map(|(&index, cell)| present(index, Some(cell))),
                );
            }
            for cell in buckets.values() {
                if let Some((time, id)) = cell.exemplar
                    && exemplar_budget > 0
                {
                    exemplars.push(Exemplar::new(time, id, self.sample(cell)));
                    exemplar_budget -= 1;
                }
            }
            if !samples.is_empty() {
                series.push(Series {
                    labels,
                    value: None,
                    samples,
                    exemplars,
                });
            }
        }
        Ok(self.response(series))
    }

    fn visit(
        &self,
        engine: &Reader,
        tenant: &str,
        mut observe: impl FnMut(&Entry, usize) -> bool,
    ) -> Result<(), Error> {
        // Buckets are [start + i·step, start + (i+1)·step), labelled by
        // their start, as Tempo labels them.
        let reads = Some(self.reads());
        engine.visit(
            tenant,
            &self.filters,
            self.start,
            self.end,
            reads.as_deref(),
            |entry| {
                let time = entry.span.start_time_unix_nano;
                if time < self.start || time >= self.end || !self.counts_trace(entry) {
                    return true;
                }
                observe(
                    entry,
                    if self.instant {
                        0
                    } else {
                        ((time - self.start) / self.step) as usize
                    },
                )
            },
        )
    }

    /// The group a counted cell of `entry` falls in: a histogram adds the
    /// bucket (`power`) as its last value; None when it has no bucket.
    fn cell_group(&self, entry: &Entry) -> Option<Group> {
        let mut group = self.group(entry);
        if self.op == Operation::Histogram {
            group.push(Some(GroupValue::Int(i64::from(self.power(entry)?))));
        }
        Some(group)
    }

    /// The power-of-two bucket of `entry`'s distribution field: values in
    /// (2^p, 2^(p+1)] fall in p. None below 2 or without a value.
    fn power(&self, entry: &Entry) -> Option<u8> {
        let field = self.field.as_ref()?;
        let value = match entry_value(entry, field.scope, &field.key) {
            Some(TagValue::Duration(ns)) => ns,
            Some(TagValue::Int(n)) if n >= 2 => n as u64,
            _ => return None,
        };
        crate::rollup::power(value)
    }

    fn group(&self, entry: &Entry) -> Group {
        self.by
            .iter()
            .map(|field| entry_value(entry, field.scope, &field.key).map(GroupValue::from_tag))
            .collect()
    }

    fn sample_at(&self, index: usize, value: f64) -> Sample {
        Sample {
            timestamp_ms: (self.start + index as u64 * self.step) / MILLISECOND,
            value: Number(value),
        }
    }

    fn distributions(&self, engine: &Reader, tenant: &str) -> Result<Vec<Series>, Error> {
        let field = self.field.as_ref().expect("distribution field");
        let is_duration = field.scope == Scope::Intrinsic && field.key == "duration";
        let unit = if is_duration { SECOND as f64 } else { 1.0 };
        let histogram = self.op == Operation::Histogram;
        let mut groups = BTreeMap::<Group, Distribution>::new();
        let mut label_bytes = 0;
        let mut series_count = 0;
        let mut cells = 0;
        let mut exemplars = self.exemplars;
        let mut error = None;
        self.visit(engine, tenant, |entry, index| {
            let value = match entry_value(entry, field.scope, &field.key) {
                Some(TagValue::Duration(ns)) => ns,
                Some(TagValue::Int(n)) if n >= 2 => n as u64,
                _ => return true,
            };
            if value < 2 {
                return true;
            }
            // Store the exponent, so insertion needs no floating-point operations.
            let power = (value - 1).ilog2() as u8;
            let mask = 1_u64 << power;
            let group = match groups.entry(self.group(entry)) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let size = entry
                        .key()
                        .iter()
                        .flatten()
                        .map(GroupValue::size)
                        .sum::<usize>();
                    label_bytes += size * self.quantiles.len().max(1);
                    series_count += self.quantiles.len();
                    entry.insert(Distribution {
                        label_bytes: size,
                        ..Distribution::default()
                    })
                }
            };
            if histogram && group.powers & mask == 0 {
                series_count += 1;
                if group.powers != 0 {
                    label_bytes += group.label_bytes;
                }
                group.powers |= mask;
            }
            if series_count > self.max_series || series_count * self.buckets > MAX_CELLS {
                error = Some(Error::Limit("trace metrics distribution series or points"));
                return false;
            }
            if label_bytes > MAX_LABEL_BYTES {
                error = Some(Error::Limit("trace metrics label bytes"));
                return false;
            }
            let bin = group.bins.entry((index, power)).or_insert_with(|| {
                cells += 1;
                Bin::default()
            });
            if cells > MAX_CELLS {
                error = Some(Error::Limit("trace metrics cells"));
                return false;
            }
            bin.count += 1;
            if exemplars > 0 {
                let slot = if histogram {
                    &mut bin.exemplar
                } else {
                    group.exemplars.entry(index).or_default()
                };
                if slot.is_none() {
                    *slot = Some((entry.span.start_time_unix_nano, entry.trace_id, value));
                    exemplars -= 1;
                }
            }
            true
        })?;
        if let Some(error) = error {
            return Err(error);
        }
        let mut series = Vec::with_capacity(series_count);
        for (group, distribution) in groups {
            let labels = self.labels(group);
            if histogram {
                self.histogram(&labels, distribution, unit, &mut series);
            } else {
                self.quantiles(&labels, distribution, unit, &mut series);
            }
        }
        Ok(series)
    }

    fn histogram(
        &self,
        labels: &[Label],
        distribution: Distribution,
        unit: f64,
        output: &mut Vec<Series>,
    ) {
        let mut offsets = [0; 64];
        let mut powers = distribution.powers;
        while powers != 0 {
            let power = powers.trailing_zeros() as u8;
            powers &= powers - 1;
            offsets[usize::from(power)] = output.len();
            output.push(self.distribution_series(labels, "__bucket", upper_bound(power) / unit));
        }
        for ((index, power), bin) in distribution.bins {
            let series = &mut output[offsets[usize::from(power)]];
            series.set(index, f64::from(bin.count));
            if let Some((time, trace_id, _)) = bin.exemplar {
                series
                    .exemplars
                    .push(Exemplar::new(time, trace_id, f64::from(bin.count)));
            }
        }
    }

    fn quantiles(
        &self,
        labels: &[Label],
        distribution: Distribution,
        unit: f64,
        output: &mut Vec<Series>,
    ) {
        let start = output.len();
        output.extend(
            self.quantiles
                .iter()
                .map(|&q| self.distribution_series(labels, "p", q)),
        );
        let series = &mut output[start..];
        let mut bins = distribution.bins.into_iter().peekable();
        let mut counts = Vec::new();
        while let Some(&((index, _), _)) = bins.peek() {
            counts.clear();
            while let Some(((_, power), bin)) = bins.next_if(|((slot, _), _)| *slot == index) {
                counts.push((power, bin.count));
            }
            let exemplar = distribution
                .exemplars
                .get(&index)
                .and_then(|sample| *sample);
            let mut nearest = (f64::INFINITY, 0);
            for (position, (series, value)) in series
                .iter_mut()
                .zip(quantile_values(&counts, &self.quantiles))
                .enumerate()
            {
                series.set(index, value / unit);
                if let Some((_, _, raw)) = exemplar {
                    let distance = (value - raw as f64).abs();
                    if distance < nearest.0 {
                        nearest = (distance, position);
                    }
                }
            }
            if let Some((time, trace_id, raw)) = exemplar {
                series[nearest.1]
                    .exemplars
                    .push(Exemplar::new(time, trace_id, raw as f64 / unit));
            }
        }
    }

    fn distribution_series(&self, labels: &[Label], key: &str, value: f64) -> Series {
        let mut labels = labels.to_vec();
        labels.push(Label {
            key: key.into(),
            value: LabelValue::Double(value),
        });
        Series {
            labels,
            value: self.instant.then_some(Number(0.0)),
            samples: if self.instant {
                Vec::new()
            } else {
                (0..self.buckets)
                    .map(|index| self.sample_at(index, 0.0))
                    .collect()
            },
            exemplars: Vec::new(),
        }
    }

    fn response(&self, series: Vec<Series>) -> Response {
        Response {
            series,
            metrics: Jobs {
                completed_jobs: 1,
                total_jobs: 1,
            },
            step: (!self.instant).then(|| self.step.to_string()),
        }
    }

    fn sample(&self, cell: &Cell) -> f64 {
        match self.op {
            Operation::Count => cell.count as f64,
            Operation::Rate => cell.count as f64 * (SECOND as f64 / self.step as f64),
            Operation::Average => cell.value / cell.count as f64,
            Operation::Histogram => cell.count as f64,
            _ => cell.value,
        }
    }

    fn labels(&self, group: Group) -> Vec<Label> {
        if self.by.is_empty() {
            if self.op.distribution() {
                return Vec::new();
            }
            return vec![Label {
                key: "__name__".into(),
                value: LabelValue::String(self.op.name().into()),
            }];
        }
        let labels: Vec<_> = self
            .by
            .iter()
            .zip(group)
            .filter_map(|(field, value)| {
                value.map(|value| Label {
                    key: field.label.clone(),
                    value: value.wire(),
                })
            })
            .collect();
        if labels.is_empty() {
            vec![Label {
                key: self.by[0].label.clone(),
                value: LabelValue::String("nil".into()),
            }]
        } else {
            labels
        }
    }
}

type Group = Vec<Option<GroupValue>>;

/// The rollup key whose rows count every span once (`rollup::KEYS`).
const KIND_KEY: usize = 7;

/// Whether a span `filter` accepts has one of `wanted` as its `intrinsic`.
fn implies(filter: &Filter, intrinsic: &str, wanted: &[&str]) -> bool {
    if !filter.any.is_empty() {
        return filter.any.iter().all(|f| implies(f, intrinsic, wanted));
    }
    if !filter.all.is_empty() {
        return filter.all.iter().any(|f| implies(f, intrinsic, wanted));
    }
    filter.scope == Scope::Intrinsic
        && filter.key == intrinsic
        && matches!(filter.operator, crate::engine::Operator::Equal)
        && matches!(&filter.value, TagValue::Status(value) | TagValue::Kind(value) if wanted.contains(value))
}

/// A filter as it is asked of a compound row's values.
#[derive(Clone)]
enum RowTest {
    Any(Vec<RowTest>),
    All(Vec<RowTest>),
    One(usize, Filter),
}

impl RowTest {
    /// None when it asks for something the rows do not hold.
    fn new(filter: &Filter, by: &[(Scope, &str)]) -> Option<Self> {
        let all = |filters: &[Filter]| {
            filters
                .iter()
                .map(|filter| Self::new(filter, by))
                .collect::<Option<Vec<_>>>()
        };
        if filter.ancestors.is_some() {
            return None;
        }
        if !filter.any.is_empty() {
            return all(&filter.any).map(Self::Any);
        }
        if !filter.all.is_empty() {
            return all(&filter.all).map(Self::All);
        }
        let at = by
            .iter()
            .position(|(scope, key)| *scope == filter.scope && *key == filter.key)?;
        Some(Self::One(at, filter.clone()))
    }

    fn holds(&self, values: &[Option<GroupValue>]) -> bool {
        match self {
            Self::Any(tests) => tests.iter().any(|test| test.holds(values)),
            Self::All(tests) => tests.iter().all(|test| test.holds(values)),
            Self::One(at, filter) => {
                filter.accepts(values[*at].as_ref().map(|value| tag_of(filter, value)))
            }
        }
    }
}

/// `value` as `entry_value` gave it for the key `filter` asks for.
fn tag_of<'v>(filter: &Filter, value: &'v GroupValue) -> TagValue<'v> {
    match value {
        GroupValue::Text(text) => match (filter.scope, filter.key.as_str()) {
            (Scope::Intrinsic, "status") => TagValue::Status(
                (0..3)
                    .map(|code| crate::engine::status_name(Some(code)))
                    .find(|name| name == text)
                    .unwrap_or("unset"),
            ),
            (Scope::Intrinsic, "kind") => TagValue::Kind(
                (0..6)
                    .map(crate::engine::kind_name)
                    .find(|name| name == text)
                    .unwrap_or("unspecified"),
            ),
            _ => TagValue::String(text.as_str().into()),
        },
        GroupValue::Int(value) => TagValue::Int(*value),
        GroupValue::Float(bits) => TagValue::Float(f64::from_bits(*bits)),
        GroupValue::Bool(value) => TagValue::Bool(*value),
    }
}

/// What `Query::rolled` reads of a block's rollup.
#[derive(Clone)]
struct Rolled {
    key: usize,
    dims: [Option<String>; 3],
    /// Only rows of this value count.
    only: Option<crate::rollup::Value>,
    /// One group for all rows (a query without `by`).
    collapse: bool,
    /// For compound rows: which of a row's values each `by` key reads, in
    /// the query's order.
    pick: Option<Vec<usize>>,
    /// For compound rows: what the values of a counted row must pass.
    tests: Vec<RowTest>,
    /// For compound rows: the group ends with the duration's power of two.
    power: bool,
}

impl Rolled {
    /// The group a compound row's spans count in; None for none.
    fn group(&self, values: &[Option<GroupValue>]) -> Option<Group> {
        if !self.tests.iter().all(|test| test.holds(values)) {
            return None;
        }
        let mut group: Group = self
            .pick
            .iter()
            .flatten()
            .map(|at| values[*at].clone())
            .collect();
        if self.power {
            group.push(Some(values.last()?.clone()?));
        }
        Some(group)
    }
}

/// A metrics query with the minutes the cache already holds.
pub(crate) struct Prepared {
    query: Query,
    key: Option<String>,
    reuse: Fine,
    scan: (u64, u64),
}

impl Prepared {
    /// What is left to read.
    pub(crate) fn range(&self) -> (u64, u64) {
        self.scan
    }

    /// Cells taken from the minute cache.
    pub(crate) fn reused_cells(&self) -> usize {
        self.reuse.values().map(BTreeMap::len).sum()
    }

    pub(crate) fn run(self, engine: &Reader, tenant: &str) -> Result<Response, Error> {
        let Some(key) = self.key else {
            return self.query.run(engine, tenant);
        };
        let query = self.query;
        let mut fine = self.reuse;
        let minute = |time: u64| time - time % MINUTE;
        // A cold scan of the whole range also counts the waiting queries of
        // the same selector and range (`WAITING`).
        let others = if self.scan == (query.start, query.end) {
            // The page sends its facets at once; the first can win the slot
            // before the rest are registered. A cold scan takes seconds, so
            // a moment's wait lets them join it.
            std::thread::sleep(SIBLING_GRACE);
            siblings(&query.scope(tenant), tenant, &query, &key)
        } else {
            Vec::new()
        };
        let tail = if others.is_empty() {
            query.collect(engine, tenant, self.scan, minute)?
        } else {
            let (from, to) = self.scan;
            let mut leader = Accumulator::new(&query);
            let mut rest: Vec<Accumulator<u64>> = others
                .iter()
                .map(|(_, other, _)| Accumulator::new(other))
                .collect();
            let mut stopped = false;
            let mut shared = HeadShared::new();
            for (from, to) in minute_parts((from, to)) {
                if stopped {
                    break;
                }
                let skip = {
                    let mut all: Vec<&mut Accumulator<u64>> = vec![&mut leader];
                    all.extend(rest.iter_mut());
                    roll(engine, tenant, (from, to), &mut all, &minute, &mut shared)
                };
                let mut reads = query.reads();
                for (_, other, _) in &others {
                    reads.extend(other.reads());
                }
                engine.visit_except(
                    tenant,
                    &query.filters,
                    from,
                    to,
                    &skip,
                    Some(&reads),
                    |entry| {
                        let time = entry.span.start_time_unix_nano;
                        if time < from || time >= to || !query.counts_trace(entry) {
                            return true;
                        }
                        for other in &mut rest {
                            other.observe(entry, minute(time));
                        }
                        stopped = !leader.observe(entry, minute(time));
                        !stopped
                    },
                )?;
            }
            for ((other_key, other, raw), accumulator) in others.iter().zip(rest) {
                if let Ok(cells) = accumulator.finish() {
                    remember(other_key.clone(), other, &cells, other.start);
                    if let Ok(response) = answer(other, cells) {
                        keep_answer(&query.scope(tenant), raw, response);
                    }
                }
            }
            leader.finish()?
        };
        for (group, minutes) in tail {
            fine.entry(group).or_default().extend(minutes);
        }
        remember(key, &query, &fine, self.scan.0);
        answer(&query, fine)
    }
}

/// `query`'s answer from its per-minute cells.
fn answer(query: &Query, fine: Fine) -> Result<Response, Error> {
    let mut groups: BTreeMap<Group, BTreeMap<usize, Cell>> = BTreeMap::new();
    for (group, minutes) in fine {
        let buckets = groups.entry(group).or_default();
        for (minute, cell) in minutes {
            let index = ((minute - query.start) / query.step) as usize;
            match buckets.entry(index) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(cell);
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    query.merge(slot.get_mut(), cell);
                }
            }
        }
    }
    query.finish(groups)
}

/// Keeps `fine`'s settled minutes of `query` under `key`; `scanned_from`
/// is where this scan began (earlier minutes came from the cache).
fn remember(key: String, query: &Query, fine: &Fine, scanned_from: u64) {
    let settled = now_ns().saturating_sub(SETTLE).min(query.end);
    let settled = settled - settled % MINUTE;
    if settled > query.start {
        let mut kept = Fine::new();
        let mut cells = 0;
        for (group, minutes) in fine {
            let part: BTreeMap<u64, Cell> = minutes
                .range(..settled)
                .map(|(&minute, cell)| (minute, cell.clone()))
                .collect();
            cells += part.len();
            kept.insert(group.clone(), part);
        }
        if cells <= CACHE_ENTRY_CELLS {
            let mut cache = CACHE
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if cache.len() >= CACHE_ENTRIES && !cache.contains_key(&key) {
                cache.retain(|_, kept| kept.made.elapsed() < CACHE_TTL);
                if cache.len() >= CACHE_ENTRIES
                    && let Some(oldest) = cache
                        .iter()
                        .min_by_key(|(_, kept)| kept.made)
                        .map(|(key, _)| key.clone())
                {
                    cache.remove(&oldest);
                }
            }
            // A newer scan restarts the entry's age only when it read
            // every minute itself. A shorter range keeps the earlier
            // minutes a longer one left, so the Traces page's 5 m and
            // 1 h panels of one query do not evict each other.
            let mut from = query.start;
            let mut made = Instant::now();
            if let Some(old) = cache.remove(&key)
                && old.made.elapsed() < CACHE_TTL
            {
                if scanned_from > query.start {
                    made = old.made;
                }
                if old.from < query.start && old.until >= query.start {
                    let floor = settled.saturating_sub(CACHE_RANGE);
                    from = old.from.max(floor - floor % MINUTE).min(query.start);
                    for (group, minutes) in old.cells {
                        let earlier = minutes.range(from..query.start);
                        if earlier.clone().next().is_some() {
                            let into = kept.entry(group).or_default();
                            cells += earlier.clone().count();
                            into.extend(earlier.map(|(&minute, cell)| (minute, cell.clone())));
                        }
                    }
                    made = made.min(old.made);
                }
            }
            if cells <= CACHE_ENTRY_CELLS {
                let mut held: usize = cache.values().map(Cached::size).sum();
                while held + cells > CACHE_CELLS {
                    let Some(oldest) = cache
                        .iter()
                        .min_by_key(|(_, kept)| kept.made)
                        .map(|(key, _)| key.clone())
                    else {
                        break;
                    };
                    if let Some(gone) = cache.remove(&oldest) {
                        held -= gone.size();
                    }
                }
                cache.insert(
                    key,
                    Cached {
                        from,
                        until: settled,
                        cells: kept,
                        made,
                    },
                );
            }
        }
    }
}

/// One query's cells as a scan visits spans (`Query::collect`).
struct Accumulator<'q, K> {
    query: &'q Query,
    groups: BTreeMap<Group, BTreeMap<K, Cell>>,
    cells: usize,
    label_bytes: usize,
    exemplars: usize,
    error: Option<Error>,
}

impl<'q, K: Ord + Copy> Accumulator<'q, K> {
    fn new(query: &'q Query) -> Self {
        Self {
            query,
            groups: BTreeMap::new(),
            cells: 0,
            label_bytes: 0,
            exemplars: query.exemplars,
            error: None,
        }
    }

    /// Counts `entry` into `slot`; false once a limit is hit.
    fn observe(&mut self, entry: &Entry, slot: K) -> bool {
        if self.error.is_some() {
            return false;
        }
        let query = self.query;
        let value = match &query.field {
            None => 1.0,
            Some(field) => match entry_value(entry, field.scope, &field.key) {
                Some(TagValue::Int(i)) => i as f64,
                Some(TagValue::Float(f)) => f,
                Some(TagValue::Duration(ns)) => ns as f64 / SECOND as f64,
                _ => return true,
            },
        };
        let Some(group) = query.cell_group(entry) else {
            return true;
        };
        let slots = match self.groups.entry(group) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                self.label_bytes += entry
                    .key()
                    .iter()
                    .flatten()
                    .map(GroupValue::size)
                    .sum::<usize>();
                if self.label_bytes > MAX_LABEL_BYTES {
                    self.error = Some(Error::Limit("trace metrics label bytes"));
                    return false;
                }
                entry.insert(BTreeMap::new())
            }
        };
        let cells = &mut self.cells;
        let cell = slots.entry(slot).or_insert_with(|| {
            *cells += 1;
            Cell {
                value,
                count: 0,
                exemplar: None,
            }
        });
        if self.cells > MAX_CELLS {
            self.error = Some(Error::Limit("trace metrics cells"));
            return false;
        }
        cell.value = match query.op {
            Operation::Count | Operation::Rate => 0.0,
            _ if cell.count == 0 => value,
            Operation::Min => cell.value.min(value),
            Operation::Max => cell.value.max(value),
            _ => cell.value + value,
        };
        cell.count += 1;
        if self.exemplars > 0 && cell.exemplar.is_none() {
            cell.exemplar = Some((entry.span.start_time_unix_nano, entry.trace_id));
            self.exemplars -= 1;
        }
        if self.groups.len() > query.max_series {
            self.error = Some(Error::Limit("trace metrics series"));
            return false;
        }
        true
    }

    /// Counts `count` spans of one group into `slot`, as `observe` would
    /// one at a time; false once a limit is hit.
    fn observe_count(
        &mut self,
        group: Group,
        slot: K,
        count: usize,
        exemplar: impl FnOnce() -> Option<(u64, TraceId)>,
    ) -> bool {
        if self.error.is_some() {
            return false;
        }
        let query = self.query;
        let slots = match self.groups.entry(group) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                self.label_bytes += entry
                    .key()
                    .iter()
                    .flatten()
                    .map(GroupValue::size)
                    .sum::<usize>();
                if self.label_bytes > MAX_LABEL_BYTES {
                    self.error = Some(Error::Limit("trace metrics label bytes"));
                    return false;
                }
                entry.insert(BTreeMap::new())
            }
        };
        let cells = &mut self.cells;
        let cell = slots.entry(slot).or_insert_with(|| {
            *cells += 1;
            Cell {
                value: 0.0,
                count: 0,
                exemplar: None,
            }
        });
        if self.cells > MAX_CELLS {
            self.error = Some(Error::Limit("trace metrics cells"));
            return false;
        }
        cell.count += count;
        if self.exemplars > 0
            && cell.exemplar.is_none()
            && let Some(exemplar) = exemplar()
        {
            cell.exemplar = Some(exemplar);
            self.exemplars -= 1;
        }
        if self.groups.len() > query.max_series {
            self.error = Some(Error::Limit("trace metrics series"));
            return false;
        }
        true
    }

    fn finish(self) -> Result<BTreeMap<Group, BTreeMap<K, Cell>>, Error> {
        match self.error {
            Some(error) => Err(error),
            None => Ok(self.groups),
        }
    }
}

/// Counts into `accumulators` what the rollups of the sealed blocks in
/// `[from, to)` answer, and returns those blocks: the scan skips them.
/// Every query must be one a rollup answers (`Query::rolled`) with the
/// same dimensions (siblings share a selector), and a block is used only
/// when its rollup has every query's key, no span of it starts in a
/// minute cut by `from` or `to`, and the head holds none of its traces.
/// Sealed blocks a metrics query counted from their rollups instead of
/// decoding them.
pub(crate) static ROLLED_BLOCKS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Where block rollup reads go, for `/metrics`: blocks by outcome and
/// microseconds by stage.
pub(crate) struct RollStats {
    pub(crate) cut: AtomicU64,
    pub(crate) head_shared: AtomicU64,
    pub(crate) missing: AtomicU64,
    pub(crate) head_check_us: AtomicU64,
    pub(crate) read_us: AtomicU64,
    pub(crate) count_us: AtomicU64,
    pub(crate) head_visit_us: AtomicU64,
    pub(crate) block_visit_us: AtomicU64,
    /// `Reader::head_may_share` outcomes.
    pub(crate) exact_shared: AtomicU64,
    pub(crate) exact_error: AtomicU64,
    pub(crate) bloom_overflow: AtomicU64,
    pub(crate) bloom_shared: AtomicU64,
}

pub(crate) static ROLL_STATS: RollStats = RollStats {
    cut: AtomicU64::new(0),
    head_shared: AtomicU64::new(0),
    missing: AtomicU64::new(0),
    head_check_us: AtomicU64::new(0),
    read_us: AtomicU64::new(0),
    count_us: AtomicU64::new(0),
    head_visit_us: AtomicU64::new(0),
    block_visit_us: AtomicU64::new(0),
    exact_shared: AtomicU64::new(0),
    exact_error: AtomicU64::new(0),
    bloom_overflow: AtomicU64::new(0),
    bloom_shared: AtomicU64::new(0),
};

pub(crate) fn spent(counter: &AtomicU64, since: std::time::Instant) {
    counter.fetch_add(
        since.elapsed().as_micros() as u64,
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// `[from, to)` as its partial first minute, its whole minutes and its
/// partial last minute, those that are not empty. A range that ends now
/// (Artemis Insight sends seconds) cut every block of its first and last minute
/// out of the rollups, and those blocks were decoded whole for the whole
/// range: 249 blocks of an hour after the rollups were rewritten
/// (2026-12-06). Scanned in parts, the whole minutes answer from rollups
/// and only the frames of the two edge minutes are decoded.
pub(crate) fn minute_parts((from, to): (u64, u64)) -> Vec<(u64, u64)> {
    let first = from.next_multiple_of(MINUTE);
    let last = to - to % MINUTE;
    if first >= last {
        return vec![(from, to)];
    }
    [(from, first), (first, last), (last, to)]
        .into_iter()
        .filter(|(a, b)| a < b)
        .collect()
}

/// `Reader::head_may_share` per block for one scan. A reader's head is a
/// snapshot, so the answer holds for the whole read; asked again for each
/// of a scan's minutes, it was a fifth of the rollup time (1.4 s a minute
/// per ingester, 2026-12-07).
type HeadShared = std::collections::HashMap<u64, bool>;

fn roll<K: Ord + Copy + std::hash::Hash + Send>(
    engine: &Reader,
    tenant: &str,
    (from, to): (u64, u64),
    accumulators: &mut [&mut Accumulator<K>],
    slot: &(impl Fn(u64) -> K + Sync),
    head_shared: &mut HeadShared,
) -> BTreeSet<u64> {
    let mut skip = BTreeSet::new();
    let mut wanted = Vec::with_capacity(accumulators.len());
    for accumulator in accumulators.iter() {
        match accumulator.query.rolled() {
            Some(rolled) => wanted.push(rolled),
            None => return skip,
        }
    }
    if wanted.windows(2).any(|pair| pair[0].dims != pair[1].dims) {
        return skip;
    }
    let stats = &ROLL_STATS;
    let add = |counter: &AtomicU64| counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut blocks = engine.blocks_between(tenant, from, to);
    blocks.retain(|block| {
        if !crate::rollup::whole_minutes(block.min_time, block.max_time, (from, to)) {
            add(&stats.cut);
            return false;
        }
        let began = std::time::Instant::now();
        let shared = *head_shared
            .entry(block.id)
            .or_insert_with(|| engine.head_may_share(tenant, block));
        spent(&stats.head_check_us, began);
        if shared {
            add(&stats.head_shared);
        }
        !shared
    });
    let shares: Vec<_> = accumulators
        .iter()
        .map(|accumulator| accumulator.query.share.as_deref())
        .collect();
    let read = |block: &std::sync::Arc<crate::sealed::Sealed>| {
        let rollup = crate::rollup::Rollup::cached(block.path())?;
        if !wanted.iter().all(|rolled| rollup.has(rolled.key)) {
            return None;
        }
        let counts = wanted
            .iter()
            .zip(&shares)
            .map(|(rolled, share)| {
                let group = |values: &[Option<GroupValue>]| rolled.group(values);
                let group: Option<crate::rollup::GroupOf> = match &rolled.pick {
                    Some(_) => Some(&group),
                    None => None,
                };
                rollup.counts(rolled.key, &rolled.dims, (from, to), *share, group, slot)
            })
            .collect::<Option<Vec<_>>>()?;
        Some((rollup, counts))
    };
    // A few blocks at once, so what one read holds stays small.
    for blocks in blocks.chunks(64) {
        let began = std::time::Instant::now();
        let read = crate::rollup::each(blocks, read);
        spent(&stats.read_us, began);
        let began = std::time::Instant::now();
        for (block, read) in blocks.iter().zip(read) {
            let Some((rollup, counts)) = read else {
                add(&stats.missing);
                continue;
            };
            for ((accumulator, rolled), counts) in accumulators.iter_mut().zip(&wanted).zip(counts)
            {
                for count in counts {
                    if rolled
                        .only
                        .as_ref()
                        .is_some_and(|only| count.value.as_ref() != Some(only))
                    {
                        continue;
                    }
                    let group = if rolled.pick.is_some() {
                        count.parts
                    } else if rolled.collapse {
                        Vec::new()
                    } else {
                        vec![count.value]
                    };
                    accumulator.observe_count(group, count.slot, count.count as usize, || {
                        rollup.exemplar(rolled.key, count.row)
                    });
                }
            }
            skip.insert(block.id);
        }
        spent(&stats.count_us, began);
    }
    ROLLED_BLOCKS.fetch_add(skip.len() as u64, std::sync::atomic::Ordering::Relaxed);
    skip
}

/// Metrics queries waiting for a query slot, by tenant and raw parameters.
/// The Traces page's facets send eight `count_over_time() by (…)` over one
/// selector at once; one slot read them one after another, 12-16 s each
/// cold, and the last ones passed the API's 30 s (499, 2026-12-02). The
/// query that gets the slot counts the waiting ones of its selector and
/// range in the same scan and keeps their minutes, so they answer from
/// the cache.
static WAITING: Mutex<Vec<(u64, String, String)>> = Mutex::new(Vec::new());
static WAITING_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// How long a cold scan waits for queries sent with it to register.
const SIBLING_GRACE: Duration = Duration::from_millis(150);
/// Most waiting queries one scan also counts.
const MAX_SIBLINGS: usize = 16;

/// Registers a metrics range query while it waits; dropped when it ends.
pub(crate) struct Waiting(u64);

impl Waiting {
    pub(crate) fn new(tenant: &str, raw: &str) -> Self {
        let id = WAITING_IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut waiting = WAITING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if waiting.len() < 4 * MAX_SIBLINGS {
            waiting.push((id, tenant.to_owned(), raw.to_owned()));
        }
        Self(id)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        WAITING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(id, _, _)| *id != self.0);
    }
}

/// Whether block rollups answer this metrics query (`Query::rolled`).
pub(crate) fn rolled_up(raw: &str) -> bool {
    Query::parse(raw, false).is_ok_and(|query| query.rolled().is_some())
}

/// Whether `a` and `b` can share one scan without costing either its
/// rollups: `roll` reads them only when every query of the scan is rolled
/// up on the same dimensions. One facet that was not (the status code,
/// before it was a rollup key) made the eight facets of the Traces page
/// decode every block of the hour together (2026-12-06); it now scans
/// alone and the others answer from their rollups.
fn rolls_alike(a: &Query, b: &Query) -> bool {
    match (a.rolled(), b.rolled()) {
        (Some(a), Some(b)) => a.dims == b.dims,
        (None, None) => true,
        _ => false,
    }
}

/// Waiting queries `leader`'s scan can answer too: same tenant, selector
/// and range, cacheable, and not already kept.
fn siblings(
    scope: &str,
    tenant: &str,
    leader: &Query,
    leader_key: &str,
) -> Vec<(String, Query, String)> {
    let raws: Vec<String> = WAITING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .filter(|(_, waiting_scope, _)| waiting_scope == scope)
        .map(|(_, _, raw)| raw.clone())
        .collect();
    let mut out: Vec<(String, Query, String)> = Vec::new();
    for raw in raws {
        let Ok(query) = Query::parse(&raw, false) else {
            continue;
        };
        let query = query.with_share(leader.share.clone());
        if !query.cacheable()
            || query.selector != leader.selector
            || query.start != leader.start
            || query.end != leader.end
            || !rolls_alike(leader, &query)
        {
            continue;
        }
        let key = query.cache_key(tenant);
        if key == leader_key || out.iter().any(|(kept, _, _)| *kept == key) {
            continue;
        }
        out.push((key, query, raw));
        if out.len() == MAX_SIBLINGS {
            break;
        }
    }
    out
}

/// Answers a shared scan made for waiting queries, by tenant and raw
/// parameters, taken by the query they were made for. Exact for its start,
/// end and step, so a group-by too wide for the minute cache is answered too.
static ANSWERS: Mutex<Vec<(String, String, Instant, Response)>> = Mutex::new(Vec::new());
/// How long an answer waits for its query, which gets a slot right after.
const ANSWER_TTL: Duration = Duration::from_secs(120);

fn keep_answer(tenant: &str, raw: &str, response: Response) {
    let mut answers = ANSWERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    answers.retain(|(_, _, made, _)| made.elapsed() < ANSWER_TTL);
    if answers.len() < 4 * MAX_SIBLINGS {
        answers.push((tenant.to_owned(), raw.to_owned(), Instant::now(), response));
    }
}

/// The answer a shared scan left for this query, if any.
pub(crate) fn take_answer(tenant: &str, raw: &str) -> Option<Response> {
    let mut answers = ANSWERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    answers.retain(|(_, _, made, _)| made.elapsed() < ANSWER_TTL);
    let index = answers
        .iter()
        .position(|(kept_tenant, kept_raw, _, _)| kept_tenant == tenant && kept_raw == raw)?;
    Some(answers.swap_remove(index).3)
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| u64::try_from(time.as_nanos()).ok())
        .unwrap_or(0)
}

/// A group-by value; the rollups key their counts the same way.
use crate::rollup::Value as GroupValue;

impl GroupValue {
    fn size(&self) -> usize {
        match self {
            Self::Text(value) => value.len(),
            _ => 8,
        }
    }

    fn wire(self) -> LabelValue {
        match self {
            Self::Text(value) => LabelValue::String(value),
            Self::Int(value) => LabelValue::Int(value.to_string()),
            Self::Float(value) => LabelValue::Double(f64::from_bits(value)),
            Self::Bool(value) => LabelValue::Bool(value),
        }
    }
}

#[derive(Clone)]
struct Cell {
    value: f64,
    count: usize,
    exemplar: Option<(u64, TraceId)>,
}

type Observation = (u64, TraceId, u64);

#[derive(Default)]
struct Distribution {
    label_bytes: usize,
    powers: u64,
    bins: BTreeMap<(usize, u8), Bin>,
    exemplars: BTreeMap<usize, Option<Observation>>,
}

#[derive(Default)]
struct Bin {
    count: u32,
    exemplar: Option<Observation>,
}

fn upper_bound(power: u8) -> f64 {
    (1_u128 << (u32::from(power) + 1)) as f64
}

pub(crate) fn quantile_values<'a>(
    bins: &'a [(u8, u32)],
    quantiles: &'a [f64],
) -> impl Iterator<Item = f64> + 'a {
    let total: u32 = bins.iter().map(|&(_, count)| count).sum();
    let mut index = 0;
    let mut consumed = 0;
    quantiles.iter().map(move |&q| {
        let rank = (q * f64::from(total)).ceil().max(1.0) as u32;
        while consumed + bins[index].1 < rank {
            consumed += bins[index].1;
            index += 1;
        }
        let (power, count) = bins[index];
        if consumed + count == rank {
            return upper_bound(power);
        }
        let lower = if index == 0 {
            power
        } else {
            bins[index - 1].0 + 1
        };
        let upper = power + 1;
        let fraction = f64::from(rank - consumed) / f64::from(count);
        (f64::from(lower) + f64::from(upper - lower) * fraction).exp2()
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Sample {
    #[serde(serialize_with = "serialize_timestamp")]
    timestamp_ms: u64,
    value: Number,
}

fn serialize_timestamp<S: serde::Serializer>(
    value: &u64,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

#[derive(Serialize)]
struct Exemplar {
    labels: [Label; 1],
    #[serde(flatten)]
    sample: Sample,
}

impl Exemplar {
    fn new(time: u64, id: TraceId, value: f64) -> Self {
        Self {
            labels: [Label {
                key: "trace:id".into(),
                value: LabelValue::String(format!("{:032x}", u128::from_be_bytes(id))),
            }],
            sample: Sample {
                timestamp_ms: time / MILLISECOND,
                value: Number(value),
            },
        }
    }
}

#[derive(Clone, Serialize)]
struct Label {
    key: String,
    value: LabelValue,
}

#[derive(Clone, Serialize)]
enum LabelValue {
    #[serde(rename = "stringValue")]
    String(String),
    #[serde(rename = "intValue")]
    Int(String),
    #[serde(rename = "doubleValue")]
    Double(f64),
    #[serde(rename = "boolValue")]
    Bool(bool),
}

#[derive(Serialize)]
struct Series {
    labels: Vec<Label>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<Number>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    samples: Vec<Sample>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    exemplars: Vec<Exemplar>,
}

impl Series {
    fn set(&mut self, index: usize, value: f64) {
        if let Some(instant) = &mut self.value {
            *instant = Number(value);
        } else {
            self.samples[index].value = Number(value);
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Jobs {
    completed_jobs: u32,
    total_jobs: u32,
}

#[derive(Serialize)]
pub(crate) struct Response {
    series: Vec<Series>,
    metrics: Jobs,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<String>,
}

struct Number(f64);

impl Serialize for Number {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let value = self.0;
        if value.is_finite() {
            serializer.serialize_f64(value)
        } else if value.is_nan() {
            serializer.serialize_str("NaN")
        } else if value.is_sign_positive() {
            serializer.serialize_str("Infinity")
        } else {
            serializer.serialize_str("-Infinity")
        }
    }
}

fn default_step(width: u64) -> u64 {
    let baseline = width / 240;
    let unit = if width < 60 * SECOND {
        50 * MILLISECOND
    } else {
        [3600, 300, 60, 15, 5, 1]
            .into_iter()
            .map(|unit| unit * SECOND)
            .find(|&unit| baseline > unit)
            .unwrap_or(SECOND)
    };
    (baseline / unit).max(1) * unit
}

fn positive_parameter(
    params: &mut BTreeMap<String, String>,
    key: &str,
    default: usize,
) -> Result<usize, Status> {
    params
        .remove(key)
        .map(|value| value.parse::<u32>())
        .transpose()
        .map_err(|_| Status::invalid_argument("invalid metrics limit"))
        .map(|value| value.map_or(default, |value| value as usize))
}

fn bound(value: Option<String>, default: u64) -> Result<u64, Status> {
    let Some(value) = value.filter(|s| !s.is_empty()) else {
        return Ok(default);
    };
    let nanos = if value.bytes().all(|byte| byte.is_ascii_digit()) && value.len() > 10 {
        value.parse().ok()
    } else if let Some(nanos) = numeric_seconds(&value) {
        Some(nanos)
    } else {
        artemis_protocol::timestamp::rfc3339_nanos(&value)
            .and_then(|time| i64::try_from(time).ok())
            .and_then(|time| u64::try_from(time).ok())
    };
    nanos
        .filter(|time| *time <= i64::MAX as u64)
        .ok_or_else(|| Status::invalid_argument("invalid metrics query timestamp"))
}

fn numeric_seconds(source: &str) -> Option<u64> {
    let (whole, fraction) = source.split_once('.').unwrap_or((source, ""));
    let whole = if whole.is_empty() && !fraction.is_empty() {
        0
    } else {
        whole.parse::<u64>().ok()?
    };
    if !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let fraction = &fraction[..fraction.len().min(9)];
    let nanos = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<u64>().ok()? * 10_u64.pow(9 - fraction.len() as u32)
    };
    whole.checked_mul(SECOND)?.checked_add(nanos)
}

#[cfg(test)]
mod timestamp_tests {
    use super::bound;

    #[test]
    fn rfc3339_preserves_offset_fraction_leap_and_nonnegative_i64_bounds() {
        for (source, expected) in [
            ("1970-01-01T07:00:00.000000123+07:00", 123),
            ("2016-12-31T23:59:60.123Z", 1_483_228_800_123_000_000),
            ("1970-01-01T00:00:00Z", 0),
            ("2262-04-11T23:47:16.854775807Z", i64::MAX as u64),
        ] {
            assert_eq!(
                bound(Some(source.into()), 99).unwrap(),
                expected,
                "{source}"
            );
        }
        for source in [
            "1969-12-31T23:59:59.999999999Z",
            "2262-04-11T23:47:16.854775808Z",
            "9999-12-31T23:59:59Z",
            "2025-02-29T00:00:00Z",
        ] {
            assert!(bound(Some(source.into()), 99).is_err(), "{source}");
        }
    }
}

#[cfg(test)]
mod bucket_label_tests {
    use super::Query;

    /// The hub's Tempo (2.8) answers start..=end, one point per bucket
    /// [t, t + step) labelled t (live comparison, 2026-11-30).
    #[test]
    fn buckets_run_from_start_to_end_inclusive_as_tempo_does() {
        let query = Query::parse(
            "q=%7B%7D+%7C+count_over_time()&start=600&end=1200&step=60",
            false,
        )
        .unwrap();
        let first = query.sample_at(0, 1.0);
        assert_eq!(first.timestamp_ms, 600_000);
        let last = query.sample_at(query.buckets - 1, 1.0);
        assert_eq!(last.timestamp_ms, 1_200_000);
        // Spans at or after `end` stay out of the last point.
        assert_eq!(query.range(), (600_000_000_000, 1_200_000_000_000));
    }
}

#[cfg(test)]
mod rolled_tests {
    use super::{KIND_KEY, Query};

    fn rolled(expression: &str) -> Option<(usize, bool, bool)> {
        let raw = format!(
            "q={}&start=0&end=3600&step=60",
            url::form_urlencoded::byte_serialize(expression.as_bytes()).collect::<String>()
        );
        Query::parse(&raw, false)
            .unwrap()
            .rolled()
            .map(|r| (r.key, r.only.is_some(), r.collapse))
    }

    #[test]
    fn rollups_answer_totals_and_status_or_kind_selections() {
        let project = r#"resource.k8s.cluster.name="c" && resource.artemis.project="p""#;
        assert_eq!(
            rolled(&format!("{{ {project} }} | rate()")),
            Some((KIND_KEY, false, true))
        );
        assert_eq!(
            rolled(&format!(
                "{{ {project} && status=error }} | count_over_time()"
            )),
            Some((2, true, true))
        );
        assert_eq!(
            rolled(&format!(
                "{{ {project} && kind=server }} | rate() by (kind)"
            )),
            Some((KIND_KEY, true, false))
        );
        assert_eq!(
            rolled(&format!("{{ {project} }} | rate() by (name)")),
            Some((1, false, false))
        );
        // Error Tracking's counts read the error rows; any of their keys
        // in any order, but nothing else and only with `status = error`.
        let errors = crate::rollup::ERROR_KEY;
        assert_eq!(
            rolled(&format!(
                "{{ {project} && status=error }} | count_over_time() by (resource.service.name, name, statusMessage, span.http.response.status_code, span.http.status_code)"
            )),
            Some((errors, false, false))
        );
        assert_eq!(
            rolled(&format!(
                "{{ {project} && status=error }} | rate() by (statusMessage, name)"
            )),
            Some((errors, false, false))
        );
        assert_eq!(
            rolled(&format!(
                "{{ {project} }} | rate() by (statusMessage, name)"
            )),
            None
        );
        // Any facet under any condition on others reads the span rows.
        let spans = Some((crate::rollup::SPAN_KEY, false, false));
        for query in [
            "status=error } | rate() by (name, kind)",
            "status=error } | count_over_time() by (span.http.method)",
            "status=ok } | rate() by (resource.service.version)",
            "kind=server } | rate() by (name)",
            "span.http.method=\"GET\" } | rate()",
            "status!=error && name !~ \"poll.*\" } | rate() by (kind)",
            "resource.service.name=\"a\" && (status=error || span.http.response.status_code >= 500) } | rate()",
        ] {
            assert_eq!(
                rolled(&format!("{{ {project} && {query}")),
                spans,
                "{query}"
            );
        }
        // Calls and requests, with quantiles: only where every span asked
        // for has such a row.
        let calls = Some((crate::rollup::CALL_KEY, false, false));
        let requests = Some((crate::rollup::REQUEST_KEY, false, false));
        for (query, key) in [
            (
                "kind=client && name =~ \"GET|POST\" } | rate() by (name, span.server.address, span.network.peer.address, span.server.port, span.rpc.system)",
                calls,
            ),
            (
                "(kind=client || kind=producer) } | histogram_over_time(duration) by (name)",
                calls,
            ),
            (
                "kind=client && span.db.operation.name != nil } | rate() by (span.db.system, span.db.operation.name, span.db.collection.name)",
                calls,
            ),
            (
                "(kind=server || kind=consumer) && name=\"a\" } | histogram_over_time(duration)",
                requests,
            ),
            (
                "kind=server } | rate() by (name, span.client.address, span.network.peer.address, span.user_agent.original)",
                requests,
            ),
            (
                "(kind=server || status=error) } | rate() by (span.client.address)",
                None,
            ),
            (
                "(kind=server || kind=client) } | histogram_over_time(duration)",
                None,
            ),
            ("kind=server } | histogram_over_time(span.size)", None),
            ("kind=server && duration > 1s } | rate()", None),
            ("name =~ \"GET\" } | histogram_over_time(duration)", None),
        ] {
            assert_eq!(rolled(&format!("{{ {project} && {query}")), key, "{query}");
        }
        assert_eq!(
            rolled(&format!(
                "{{ {project} && status=ok }} | rate() by (name, statusMessage)"
            )),
            None
        );
        // The dependency and host tables read the client and server rows.
        assert_eq!(
            rolled(&format!(
                "{{ {project} && kind=client }} | rate() by (span.server.address, span.server.port, span.db.system.name, span.db.system, span.db.namespace)"
            )),
            Some((crate::rollup::CLIENT_KEY, false, false))
        );
        assert_eq!(
            rolled(&format!(
                "{{ {project} && kind=client && span.artemis.http.host != nil }} | rate() by (resource.service.name, span.server.address, span.artemis.http.host)"
            )),
            Some((crate::rollup::CLIENT_KEY, false, false))
        );
        assert_eq!(
            rolled(&format!(
                "{{ {project} && kind=server && span.artemis.http.host != nil }} | rate() by (resource.service.name, span.artemis.http.host)"
            )),
            Some((crate::rollup::SERVER_KEY, false, false))
        );
        assert_eq!(
            rolled(&format!(
                "{{ {project} && kind=client && span.http.url != nil }} | rate() by (span.server.address)"
            )),
            None
        );
        assert_eq!(
            rolled(&format!(
                "{{ {project} && kind=server }} | rate() by (span.server.address)"
            )),
            None
        );
        assert_eq!(rolled("{ span.http.url=\"/\" } | rate()"), None);
        assert_eq!(
            rolled("{ resource.k8s.cluster.name =~ \"c.*\" } | rate() by (name)"),
            None
        );
        assert_eq!(rolled("{ } | quantile_over_time(duration, 0.5)"), None);
        assert_eq!(
            rolled(&format!(
                "{{ {project} }} | count_over_time() by (span.http.response.status_code)"
            )),
            Some((8, false, false))
        );
    }

    /// Every operator over every type of value, alone and in groups: a row's
    /// values pass where its span does.
    #[test]
    fn row_values_pass_as_their_spans_do() {
        use crate::raw::tests::{cases, entries, filters};
        let entry_value = crate::engine::entry_value;
        let mut asked = 0;
        for (key, other) in [
            ("http.response.status_code", "http.method"),
            ("server.address", "http.response.status_code"),
            ("client.address", "http.status_code"),
        ] {
            let (entries, filters) = (entries(key, other), filters(key, other));
            for compound in &crate::rollup::COMPOUNDS {
                for filter in cases(&filters).iter().flatten() {
                    let Some(test) = super::RowTest::new(filter, compound.by) else {
                        continue;
                    };
                    for entry in &entries {
                        let values: Vec<_> = compound
                            .by
                            .iter()
                            .map(|(scope, key)| {
                                entry_value(entry, *scope, key).map(super::GroupValue::from_tag)
                            })
                            .collect();
                        assert_eq!(test.holds(&values), filter.matches(entry), "{filter:?}");
                        asked += 1;
                    }
                }
            }
        }
        assert!(asked > 100_000, "{asked}");
    }

    #[test]
    fn a_grouping_takes_up_to_ten_attributes() {
        let parse = |expression: &str| {
            let raw = format!(
                "q={}&start=0&end=3600&step=60",
                url::form_urlencoded::byte_serialize(expression.as_bytes()).collect::<String>()
            );
            Query::parse(&raw, false)
        };
        // Artemis Insight's dependency table: eight peer attributes.
        assert!(parse(
            "{ kind=client } | rate() by (span.server.address, span.network.peer.address, span.server.port, \
             span.db.system.name, span.db.system, span.messaging.system, span.rpc.system, span.db.namespace)"
        )
        .is_ok());
        let ten = (0..10)
            .map(|i| format!("span.a{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        assert!(parse(&format!("{{ }} | rate() by ({ten})")).is_ok());
        assert!(
            parse(&format!(
                "{{ }} | quantile_over_time(duration, 0.5) by ({ten})"
            ))
            .is_err()
        );
        assert!(parse(&format!("{{ }} | rate() by ({ten}, span.a10)")).is_err());
        assert!(parse("{ } | rate() by (name, name)").is_err());
    }

    #[test]
    fn a_range_splits_into_its_edge_and_whole_minutes() {
        const M: u64 = super::MINUTE;
        assert_eq!(super::minute_parts((M, 3 * M)), vec![(M, 3 * M)]);
        assert_eq!(
            super::minute_parts((M + 5, 3 * M)),
            vec![(M + 5, 2 * M), (2 * M, 3 * M)]
        );
        assert_eq!(
            super::minute_parts((M, 3 * M + 7)),
            vec![(M, 3 * M), (3 * M, 3 * M + 7)]
        );
        assert_eq!(
            super::minute_parts((M + 5, 3 * M + 7)),
            vec![(M + 5, 2 * M), (2 * M, 3 * M), (3 * M, 3 * M + 7)]
        );
        // Within one minute boundary or none: one part.
        assert_eq!(
            super::minute_parts((M + 5, 2 * M + 7)),
            vec![(M + 5, 2 * M + 7)]
        );
        assert_eq!(super::minute_parts((M + 5, M + 9)), vec![(M + 5, M + 9)]);
    }

    #[test]
    fn a_scan_shares_only_with_queries_rolled_up_alike() {
        let parse = |expression: &str| {
            let raw = format!(
                "q={}&start=0&end=3600&step=60",
                url::form_urlencoded::byte_serialize(expression.as_bytes()).collect::<String>()
            );
            Query::parse(&raw, false).unwrap()
        };
        let project = r#"resource.k8s.cluster.name="c" && resource.artemis.project="p""#;
        let service = parse(&format!(
            "{{ {project} }} | count_over_time() by (resource.service.name)"
        ));
        let code = parse(&format!(
            "{{ {project} }} | count_over_time() by (span.http.response.status_code)"
        ));
        let route = parse(&format!(
            "{{ {project} }} | count_over_time() by (span.http.route)"
        ));
        let attribute = parse(&format!(
            "{{ {project} }} | count_over_time() by (span.db.system)"
        ));
        assert!(super::rolls_alike(&service, &code));
        assert!(!super::rolls_alike(&service, &route));
        assert!(super::rolls_alike(&route, &attribute));
    }
}
