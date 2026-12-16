use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

use regex::{Regex, RegexBuilder};
use serde::Serialize;

use crate::{
    engine::{
        Body, Engine, Entry, Error, Filter, Label, SeriesKey, Snapshot, label_name, label_value,
        parse_id,
    },
    pprof::Profile,
    stacks::{Stack, Stacks},
};

/// Profiles one merge (flame graph, diff side, native query) decodes.
pub const MAX_MERGE_PROFILES: usize = 100_000;
/// Profiles one time series reads (stored totals, no pprof decode).
pub const MAX_SERIES_PROFILES: usize = 2_000_000;
pub const NANOS_PER_MILLI: i64 = 1_000_000;

#[derive(Clone, Copy)]
pub struct Range {
    pub start: i64,
    pub end: i64,
}

impl Range {
    pub fn nanos(start: i64, end: i64) -> Result<Self, Error> {
        if start < 0 || end <= start {
            return Err(Error::Invalid("invalid profile time range"));
        }
        Ok(Self { start, end })
    }

    pub fn millis(start: i64, end: i64, allow_all: bool) -> Result<Self, Error> {
        if allow_all && start == 0 && end == 0 {
            return Self::nanos(0, i64::MAX);
        }
        let start = start.checked_mul(NANOS_PER_MILLI);
        let end = end
            .checked_add(1)
            .and_then(|end| end.checked_mul(NANOS_PER_MILLI));
        Self::nanos(
            start.ok_or(Error::Invalid("invalid start time"))?,
            end.ok_or(Error::Invalid("invalid end time"))?,
        )
    }
}

enum Predicate {
    Exact(String),
    Regex(Regex),
}

struct Matcher {
    name: String,
    predicate: Predicate,
    negate: bool,
}

pub struct Selector(Vec<Matcher>);

impl Selector {
    pub fn parse(source: &str) -> Result<Self, Error> {
        static PATTERN: OnceLock<Regex> = OnceLock::new();
        let pattern = PATTERN.get_or_init(|| {
            Regex::new(
                r#"(?s)\A\s*([A-Za-z_][A-Za-z0-9_]*)\s*(!=|=~|!~|=)\s*("(?:[^"\\]|\\.)*")\s*"#,
            )
            .expect("constant selector pattern")
        });
        let source = source.trim();
        if source.len() > 4096 {
            return Err(Error::Limit("label selector bytes"));
        }
        if source.is_empty() {
            return Ok(Self(Vec::new()));
        }
        let mut rest = source
            .strip_prefix('{')
            .and_then(|source| source.strip_suffix('}'))
            .ok_or(Error::Invalid(
                "expected brace-delimited profile label selector",
            ))?
            .trim();
        let mut matchers = Vec::new();
        while !rest.is_empty() {
            if matchers.len() == 32 {
                return Err(Error::Limit("label matchers"));
            }
            let captures = pattern
                .captures(rest)
                .ok_or(Error::Invalid("invalid label matcher"))?;
            let name = &captures[1];
            if !label_name(name) {
                return Err(Error::Invalid("invalid matcher label name"));
            }
            let operation = &captures[2];
            let value: String = serde_json::from_str(&captures[3])
                .map_err(|_| Error::Invalid("invalid quoted matcher value"))?;
            let predicate = if operation.ends_with('~') {
                Predicate::Regex(
                    RegexBuilder::new(&format!(r"\A(?:{value})\z"))
                        .size_limit(262_144)
                        .dfa_size_limit(262_144)
                        .dot_matches_new_line(true)
                        .build()
                        .map_err(|_| Error::Invalid("invalid or excessive matcher regex"))?,
                )
            } else {
                Predicate::Exact(value)
            };
            matchers.push(Matcher {
                name: name.into(),
                predicate,
                negate: operation.starts_with('!'),
            });
            let matched = captures.get(0).expect("selector matched").end();
            rest = &rest[matched..];
            if !rest.is_empty() {
                rest = rest
                    .strip_prefix(',')
                    .ok_or(Error::Invalid("expected comma between matchers"))?
                    .trim();
            }
        }
        Ok(Self(matchers))
    }

    /// The `name="value"` matchers with a non-empty value: every matching
    /// label set carries these pairs, so block postings can select frames.
    pub fn exact(&self) -> Vec<(&str, &str)> {
        self.0
            .iter()
            .filter_map(|matcher| match &matcher.predicate {
                Predicate::Exact(value) if !matcher.negate && !value.is_empty() => {
                    Some((matcher.name.as_str(), value.as_str()))
                }
                _ => None,
            })
            .collect()
    }

    pub fn matches(&self, labels: &[Label]) -> bool {
        self.0.iter().all(|matcher| {
            let label = label_value(labels, &matcher.name).unwrap_or_default();
            let matched = match &matcher.predicate {
                Predicate::Exact(value) => label == value,
                Predicate::Regex(pattern) => pattern.is_match(label),
            };
            matched != matcher.negate
        })
    }
}

pub struct Selection {
    pub range: Range,
    pub selector: Selector,
    pub type_id: String,
    pub ids: BTreeSet<[u8; 32]>,
}

impl Selection {
    pub fn new(
        range: Range,
        selector: &str,
        type_id: String,
        ids: Vec<String>,
    ) -> Result<Self, Error> {
        // Pyroscope's `ParseProfileTypeSelector`: five parts, or six with
        // a trailing `delta`; the first five name the type.
        let parts: Vec<_> = type_id.split(':').collect();
        if !(5..=6).contains(&parts.len()) {
            return Err(Error::Invalid("expected five-part profile type ID"));
        }
        let type_id = parts[..5].join(":");
        if ids.len() > 32 {
            return Err(Error::Invalid("invalid profile ID filter"));
        }
        let ids = ids
            .iter()
            .map(|id| {
                id.bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                    .then(|| parse_id(id))
                    .flatten()
                    .ok_or(Error::Invalid("invalid profile ID filter"))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            range,
            selector: Selector::parse(selector)?,
            type_id,
            ids,
        })
    }

    /// Takes what this selection reads, under the engine's lock.
    pub fn snapshot(&self, engine: &Engine, tenant: &str) -> Result<Snapshot, Error> {
        engine.snapshot(tenant, self.range.start, self.range.end)
    }

    /// Calls `visit` with each selected profile and the index of the
    /// selection's type in its series; more than `limit` profiles is 429.
    pub fn visit(
        &self,
        snapshot: &Snapshot,
        limit: usize,
        mut visit: impl FnMut(&SeriesKey, usize, &Entry) -> Result<(), Error>,
    ) -> Result<usize, Error> {
        let wants = |key: &SeriesKey| {
            key.type_index(&self.type_id).is_some() && self.selector.matches(&key.labels)
        };
        let filter = Filter {
            exact: self.selector.exact(),
            wants: &wants,
        };
        let mut count = 0;
        snapshot.visit(&filter, |key, entry| {
            if !self.ids.is_empty() && !self.ids.contains(&entry.id) {
                return Ok(());
            }
            count += 1;
            if count > limit {
                return Err(Error::Limit("profile selection exceeds decode budget"));
            }
            let index = key.type_index(&self.type_id).expect("wanted type");
            visit(key, index, entry)
        })?;
        Ok(count)
    }

    /// Adds one selected profile's values of the series' type `index`.
    fn add(stacks: &mut Stacks, key: &SeriesKey, index: usize, entry: &Entry) -> Result<(), Error> {
        match &entry.body {
            Body::Raw(pprof) => {
                let (_, profile) = Profile::parse(pprof).map_err(Error::Invalid)?;
                let kind = &key.types[index];
                let index = profile
                    .sample_type
                    .iter()
                    .position(|value| {
                        profile.value_type(value).is_ok_and(|(sample, unit)| {
                            sample == kind.sample_type && unit == kind.sample_unit
                        })
                    })
                    .ok_or(Error::Invalid("profile type unavailable"))?;
                stacks.add(&profile, index).map_err(Error::Limit)
            }
            Body::Sealed { samples, .. } => {
                let tables = samples.tables.get()?;
                let types = key.types.len();
                for (row, &stack) in samples.stacks.iter().enumerate() {
                    let value = samples.values[row * types + index];
                    if value != 0 {
                        stacks
                            .add_stack(tables.stack(stack)?, value)
                            .map_err(Error::Limit)?;
                    }
                }
                Ok(())
            }
        }
    }

    /// Merges the selected profiles' stacks, one profile at a time (a head
    /// profile's pprof is decoded; a sealed one reads its frame's tables).
    /// Returns the stacks and the number of profiles.
    pub fn merge(&self, snapshot: &Snapshot) -> Result<(Stacks, usize), Error> {
        let mut result = Stacks::default();
        let count = self.visit(snapshot, MAX_MERGE_PROFILES, |key, index, entry| {
            Self::add(&mut result, key, index, entry)
        })?;
        Ok((result, count))
    }
}

#[derive(Serialize)]
pub struct StackValue {
    pub frames: Stack,
    pub value: String,
}

#[derive(Serialize)]
pub struct Difference {
    pub frames: Stack,
    pub baseline: String,
    pub comparison: String,
    pub delta: String,
}

pub fn difference(baseline: Stacks, comparison: Stacks) -> Vec<Difference> {
    let mut values: BTreeMap<Stack, (i64, i64)> = baseline
        .values
        .into_iter()
        .map(|(stack, value)| (stack, (value, 0)))
        .collect();
    for (stack, value) in comparison.values {
        values.entry(stack).or_default().1 = value;
    }
    values
        .into_iter()
        .map(|(frames, (baseline, comparison))| Difference {
            frames,
            baseline: baseline.to_string(),
            comparison: comparison.to_string(),
            delta: (comparison - baseline).to_string(),
        })
        .collect()
}
