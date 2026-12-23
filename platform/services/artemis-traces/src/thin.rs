//! What stays of an hour once it is older than every trace is kept for:
//! traces with an error, unusually slow ones, examples of every endpoint and
//! a flat sample. The rest of the hour is dropped by rewriting its blocks.
//!
//! Chosen from the spans that enter a service (server and consumer spans,
//! and roots). "Slow" is against the endpoint's own hour, not only a fixed
//! time: a fifth of the hub's spans last over a second, nearly all of them
//! long polls that always do (2026-12-22).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

use artemis_storage::settings::Thin;

use crate::{
    engine::{Error, attribute},
    model::{Entry, TraceId},
    sealed::{self, Sealed},
};

/// Every endpoint keeps one trace, and its slowest, of each such span.
const EXAMPLE_NS: u64 = 900 * 1_000_000_000;
/// Endpoints told apart per service: names carrying IDs would otherwise
/// each keep their examples, which is every trace.
const SERVICE_ENDPOINTS: usize = 500;
/// Spans kept of one trace in one hour; past it only its spans with an
/// error are. Some traces are never closed and grow by thousands a minute.
pub(crate) const TRACE_SPANS: usize = 10_000;
/// Resource attributes that, with the service and span name, tell one
/// endpoint from another.
const PLACE: [&str; 5] = [
    "service.name",
    "k8s.cluster.name",
    "k8s.namespace.name",
    "deployment.environment.name",
    "deployment.environment",
];

pub(crate) fn failed(entry: &Entry) -> bool {
    entry.span.status.as_ref().is_some_and(|s| s.code == 2)
}

/// Quarter-octave duration bucket.
fn bucket(duration: u64) -> u32 {
    ((duration.max(1) as f64).log2() * 4.0) as u32
}

/// A trace and what it is ranked by.
type Ranked = (u64, TraceId);

#[derive(Default)]
struct Endpoint {
    durations: BTreeMap<u32, u64>,
    /// Per `EXAMPLE_NS`: the trace of the lowest hash, and the slowest.
    examples: BTreeMap<u64, (Ranked, Ranked)>,
    /// Spans of at least the slow threshold.
    slow: Vec<(u32, TraceId)>,
}

struct Chooser<'a> {
    rules: &'a Thin,
    slow_ns: u64,
    kept: HashSet<TraceId>,
    services: HashMap<String, HashMap<String, Endpoint>>,
}

impl<'a> Chooser<'a> {
    fn new(rules: &'a Thin) -> Self {
        Self {
            rules,
            slow_ns: rules.slow_ms.saturating_mul(1_000_000),
            kept: HashSet::new(),
            services: HashMap::new(),
        }
    }

    fn add(&mut self, entry: &Entry) {
        let (id, span) = (entry.trace_id, &entry.span);
        // By the trace's ID alone, so that every hour and every replica
        // sample the same traces.
        let hash = sealed::trace_hash(&id);
        if failed(entry) || hash % 1_000_000 < u64::from(self.rules.sample_ppm) {
            self.kept.insert(id);
        }
        if !(matches!(span.kind, 2 | 5) || span.parent_span_id.is_empty()) {
            return;
        }
        let place = PLACE
            .map(|name| attribute(entry, true, name).unwrap_or_default())
            .join("\n");
        let endpoints = self.services.entry(place).or_default();
        let name = if endpoints.len() < SERVICE_ENDPOINTS || endpoints.contains_key(&span.name) {
            span.name.as_str()
        } else {
            ""
        };
        if !endpoints.contains_key(name) {
            endpoints.insert(name.to_owned(), Endpoint::default());
        }
        let endpoint = endpoints.get_mut(name).expect("inserted");
        let duration = span
            .end_time_unix_nano
            .saturating_sub(span.start_time_unix_nano);
        *endpoint.durations.entry(bucket(duration)).or_default() += 1;
        let (example, slowest) = endpoint
            .examples
            .entry(span.start_time_unix_nano / EXAMPLE_NS)
            .or_insert(((hash, id), (duration, id)));
        *example = (*example).min((hash, id));
        *slowest = (*slowest).max((duration, id));
        if duration >= self.slow_ns {
            endpoint.slow.push((bucket(duration), id));
        }
    }

    fn finish(mut self) -> HashSet<TraceId> {
        for endpoint in self.services.into_values().flat_map(HashMap::into_values) {
            for ((_, example), (duration, slowest)) in endpoint.examples.into_values() {
                self.kept.insert(example);
                if duration >= self.slow_ns {
                    self.kept.insert(slowest);
                }
            }
            // The bucket the 99th percentile falls in.
            let rank = (endpoint.durations.values().sum::<u64>() * 99).div_ceil(100);
            let mut below = 0;
            let usual = endpoint
                .durations
                .iter()
                .find_map(|(bucket, count)| {
                    below += count;
                    (below >= rank).then_some(*bucket)
                })
                .unwrap_or(u32::MAX);
            self.kept.extend(
                endpoint
                    .slow
                    .into_iter()
                    .filter(|(bucket, _)| *bucket > usual)
                    .map(|(_, id)| id),
            );
        }
        self.kept
    }
}

/// The traces of `inputs` (one hour's blocks) to keep. A trace that crosses
/// into `neighbours` is kept here if it was kept there or fails there; one
/// that is only slow there keeps just that part.
pub(crate) fn choose(
    inputs: &[Arc<Sealed>],
    neighbours: &[Arc<Sealed>],
    rules: &Thin,
) -> Result<HashSet<TraceId>, Error> {
    let mut elsewhere = HashSet::new();
    for block in neighbours {
        crate::summary::write_missing(block)?;
        crate::summary::each(block.path(), |id, summary| {
            if block.thinned || summary.services.iter().any(|service| service.errors > 0) {
                elsewhere.insert(id);
            }
        });
    }
    let mut chooser = Chooser::new(rules);
    let mut any = None;
    for block in inputs {
        for frame in 0..block.frame_count() as u32 {
            for entry in block.entries_once(frame)? {
                any.get_or_insert(entry.trace_id);
                if elsewhere.contains(&entry.trace_id) {
                    chooser.kept.insert(entry.trace_id);
                }
                chooser.add(&entry);
            }
        }
    }
    let mut kept = chooser.finish();
    // A block is never written empty.
    if kept.is_empty() {
        kept.extend(any);
    }
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Context, SharedContext};
    use opentelemetry_proto::tonic::trace::v1::Span;

    fn chosen(spans: impl IntoIterator<Item = (u64, String, u64)>) -> HashSet<TraceId> {
        let rules = Thin {
            after_secs: 86_400,
            slow_ms: 1_000,
            sample_ppm: 0,
        };
        let mut chooser = Chooser::new(&rules);
        for (n, name, ms) in spans {
            chooser.add(&entry(n, name, ms));
        }
        chooser.finish()
    }

    fn id(n: u64) -> TraceId {
        u128::from(n).to_be_bytes()
    }

    fn entry(n: u64, name: String, ms: u64) -> Entry {
        let span = Span {
            trace_id: id(n).to_vec(),
            span_id: n.to_be_bytes().to_vec(),
            name,
            kind: 2,
            start_time_unix_nano: 1,
            end_time_unix_nano: 1 + ms * 1_000_000,
            ..Default::default()
        };
        Entry {
            trace_id: id(n),
            span_id: n.to_be_bytes(),
            context: Arc::new(SharedContext {
                value: Context::default(),
                encoded: Vec::new(),
            }),
            span,
            charge: 0,
        }
    }

    #[test]
    fn slow_is_against_the_endpoint_and_a_long_poll_is_not() {
        let polls = (0..1_000).map(|n| (n, "poll".to_owned(), 60_000 + n % 7));
        assert!(chosen(polls).len() <= 2, "an example and the slowest");
        let calls = (0..1_000).map(|n| {
            let ms = if n % 200 == 0 { 5_000 } else { 40 };
            (n, "GET /".to_owned(), ms)
        });
        let kept = chosen(calls);
        assert!((0..5).all(|n| kept.contains(&id(n * 200))), "{kept:?}");
        assert!(kept.len() <= 6);
        // Too few calls for a percentile: the slowest is still kept.
        let few = (0..5).map(|n| (n, "GET /rare".to_owned(), if n == 3 { 9_000 } else { 20 }));
        assert!(chosen(few).contains(&id(3)));
    }

    #[test]
    fn names_that_carry_ids_do_not_each_keep_a_trace() {
        let calls = (0..5_000).map(|n| (n, format!("GET /order/{n}"), 20));
        assert!(chosen(calls).len() <= SERVICE_ENDPOINTS + 1);
    }
}
