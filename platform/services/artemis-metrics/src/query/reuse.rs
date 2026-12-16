//! Answers of an outermost subquery's inner expression, kept across queries.
//!
//! A subquery evaluates its inner expression at the multiples of its step,
//! so a dashboard asking for `avg_over_time((...)[12h:5m])` every minute or
//! two asks for the same 144 instants each time but the newest. Each query
//! used to select twelve hours of span histograms again for that (8-10 s,
//! 2026-12-06). Here the answers at instants old enough that their data has
//! settled are kept for a while; the planner then selects only from the
//! first instant missing.
//!
//! The key is the inner expression's text, its step and the tenant: an
//! instant's answer does not depend on the outer query, so `x[12h:5m]` and
//! `x[12h:5m] offset 12h` share the instants they have in common.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use super::{Annotations, Sample};

/// Data this recent may still arrive (late remote writes, ruler lag), so
/// answers at these instants are not kept.
pub const SETTLE_NS: i128 = 15 * 60 * 1_000_000_000;
/// How long a kept answer is served: data written late, or a backfill,
/// shows up after at most this long.
pub const TTL: Duration = Duration::from_secs(30 * 60);
/// Answers at instants at least `OLD_NS` old when kept are served for
/// `OLD_TTL`: their data settled long before. With every instant of a
/// `[12h:5m]` window kept for TTL alone, all 144 expired together each
/// half hour and the whole twelve hours were read again on every querier
/// (7-10 s, the slowest of the APM panels, 2026-12-07).
pub const OLD_NS: i128 = 2 * 3_600 * 1_000_000_000;
pub const OLD_TTL: Duration = Duration::from_secs(3 * 3_600);

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) struct Key {
    pub tenant: String,
    pub expr: String,
    pub step: i128,
}

#[derive(Clone)]
pub(super) struct Answer {
    pub samples: Arc<Vec<Sample>>,
    pub annotations: Annotations,
    stored: Instant,
    /// How long it is served (`TTL`, or `OLD_TTL` for an old instant).
    ttl: Duration,
    bytes: usize,
}

/// The answers kept for a key from a subquery's first instant on, without a
/// gap: the planner selects from the instant after the last one.
#[derive(Clone, Default)]
pub(super) struct Prefix {
    pub answers: Vec<(i128, Arc<Vec<Sample>>)>,
    pub annotations: Annotations,
}

impl Prefix {
    pub fn last(&self) -> Option<i128> {
        self.answers.last().map(|(at, _)| *at)
    }
}

struct State {
    keys: HashMap<Key, BTreeMap<i128, Answer>>,
    order: VecDeque<(Key, i128, Instant, Duration)>,
    bytes: usize,
}

pub struct SubqueryCache {
    max_bytes: usize,
    settle_ns: i128,
    ttl: Duration,
    old_ttl: Duration,
    state: Mutex<State>,
    /// Instants answered from the cache, and kept, for `/metrics`.
    reused: std::sync::atomic::AtomicU64,
    stored: std::sync::atomic::AtomicU64,
}

fn size(samples: &[Sample]) -> usize {
    64 + samples
        .iter()
        .map(|sample| {
            48 + sample
                .labels
                .iter()
                .map(|label| 48 + label.name.len() + label.value.len())
                .sum::<usize>()
        })
        .sum::<usize>()
}

impl SubqueryCache {
    pub fn new(max_bytes: usize) -> Self {
        Self::with_timing(max_bytes, SETTLE_NS, TTL)
    }

    pub fn with_timing(max_bytes: usize, settle_ns: i128, ttl: Duration) -> Self {
        Self {
            max_bytes,
            settle_ns,
            ttl,
            old_ttl: ttl.max(OLD_TTL),
            reused: std::sync::atomic::AtomicU64::new(0),
            stored: std::sync::atomic::AtomicU64::new(0),
            state: Mutex::new(State {
                keys: HashMap::new(),
                order: VecDeque::new(),
                bytes: 0,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The answers kept at `first`, `first + step`, ... up to `last`, until
    /// the first one missing.
    pub(super) fn prefix(&self, key: &Key, first: i128, last: i128) -> Prefix {
        let mut prefix = Prefix::default();
        let state = self.lock();
        let Some(answers) = state.keys.get(key) else {
            return prefix;
        };
        let now = Instant::now();
        let mut at = first;
        while at <= last {
            match answers.get(&at) {
                Some(answer) if now.duration_since(answer.stored) < answer.ttl => {
                    prefix.annotations.merge(answer.annotations);
                    prefix.answers.push((at, answer.samples.clone()));
                }
                _ => break,
            }
            at += key.step;
        }
        drop(state);
        self.reused.fetch_add(
            prefix.answers.len() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        prefix
    }

    /// Keeps the answer at `at` if its data has settled by `now_ns`.
    pub(super) fn store(
        &self,
        key: &Key,
        at: i128,
        now_ns: i128,
        samples: &[Sample],
        annotations: Annotations,
    ) {
        if at > now_ns - self.settle_ns {
            return;
        }
        let bytes = size(samples) + key.expr.len() / 8;
        if bytes > self.max_bytes / 16 {
            return;
        }
        let now = Instant::now();
        let ttl = if at <= now_ns - OLD_NS && !self.ttl.is_zero() {
            self.old_ttl
        } else {
            self.ttl
        };
        let mut state = self.lock();
        let state = &mut *state;
        if state
            .keys
            .get(key)
            .and_then(|answers| answers.get(&at))
            .is_some_and(|answer| now.duration_since(answer.stored) < answer.ttl)
        {
            return;
        }
        // Oldest first; an entry replaced since leaves a stale order record
        // behind, recognised by its time.
        while state.bytes + bytes > self.max_bytes
            || state
                .order
                .front()
                .is_some_and(|(_, _, stored, ttl)| now.duration_since(*stored) >= *ttl)
        {
            let Some((old, old_at, stored, _)) = state.order.pop_front() else {
                break;
            };
            if let Some(answers) = state.keys.get_mut(&old) {
                if answers.get(&old_at).is_some_and(|a| a.stored == stored) {
                    let answer = answers.remove(&old_at).expect("present");
                    state.bytes -= answer.bytes;
                }
                if answers.is_empty() {
                    state.keys.remove(&old);
                }
            }
        }
        let answer = Answer {
            samples: Arc::new(samples.to_vec()),
            annotations,
            stored: now,
            ttl,
            bytes,
        };
        if let Some(old) = state
            .keys
            .entry(key.clone())
            .or_default()
            .insert(at, answer)
        {
            state.bytes -= old.bytes;
        }
        state.bytes += bytes;
        state.order.push_back((key.clone(), at, now, ttl));
        self.stored
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }

    /// Prometheus text: instants reused and kept, and bytes held.
    pub fn stats(&self, text: &mut String) {
        use std::sync::atomic::Ordering::Relaxed;
        text.push_str(&format!(
            "# TYPE artemis_metrics_subquery_instants_reused_total counter\n\
             artemis_metrics_subquery_instants_reused_total {}\n\
             # TYPE artemis_metrics_subquery_instants_stored_total counter\n\
             artemis_metrics_subquery_instants_stored_total {}\n\
             # TYPE artemis_metrics_subquery_cache_bytes gauge\n\
             artemis_metrics_subquery_cache_bytes {}\n",
            self.reused.load(Relaxed),
            self.stored.load(Relaxed),
            self.bytes(),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_protocol::remote_write::Label;

    fn sample(value: f64) -> Sample {
        Sample {
            labels: vec![Label {
                name: "service_name".into(),
                value: "api".into(),
            }],
            value,
        }
    }

    fn key() -> Key {
        Key {
            tenant: "t".into(),
            expr: "x".into(),
            step: 10,
        }
    }

    #[test]
    fn keeps_settled_answers_and_stops_at_the_first_gap() {
        let cache = SubqueryCache::with_timing(1 << 20, 100, TTL);
        for at in [10, 20, 40] {
            cache.store(
                &key(),
                at,
                1000,
                &[sample(at as f64)],
                Annotations::default(),
            );
        }
        // Not settled yet: 950 > 1000 - 100.
        cache.store(&key(), 950, 1000, &[sample(1.0)], Annotations::default());
        let prefix = cache.prefix(&key(), 10, 950);
        assert_eq!(prefix.last(), Some(20));
        assert_eq!(cache.prefix(&key(), 40, 950).last(), Some(40));
        assert_eq!(cache.prefix(&key(), 940, 950).last(), None);
        let other = Key {
            tenant: "u".into(),
            ..key()
        };
        assert_eq!(cache.prefix(&other, 10, 950).last(), None);
    }

    #[test]
    fn stats_count_reused_and_stored_instants() {
        let cache = SubqueryCache::with_timing(1 << 20, 100, TTL);
        cache.store(&key(), 10, 1000, &[sample(1.0)], Annotations::default());
        cache.store(&key(), 20, 1000, &[sample(1.0)], Annotations::default());
        assert_eq!(cache.prefix(&key(), 10, 30).answers.len(), 2);
        let mut text = String::new();
        cache.stats(&mut text);
        assert!(
            text.contains("\nartemis_metrics_subquery_instants_reused_total 2\n"),
            "{text}"
        );
        assert!(
            text.contains("\nartemis_metrics_subquery_instants_stored_total 2\n"),
            "{text}"
        );
        assert!(text.lines().all(|line| !line.starts_with(' ')), "{text}");
    }

    #[test]
    fn old_instants_outlive_the_short_ttl() {
        let cache = SubqueryCache::with_timing(1 << 20, 0, Duration::from_millis(40));
        let now_ns = OLD_NS + 1_000;
        cache.store(&key(), 0, now_ns, &[sample(1.0)], Annotations::default());
        cache.store(
            &key(),
            OLD_NS + 500,
            now_ns,
            &[sample(2.0)],
            Annotations::default(),
        );
        std::thread::sleep(Duration::from_millis(80));
        // A store after the short TTL evicts what expired, not the old one.
        cache.store(&key(), 10, now_ns, &[sample(3.0)], Annotations::default());
        assert_eq!(cache.prefix(&key(), 0, 0).last(), Some(0));
        assert_eq!(
            cache.prefix(&key(), OLD_NS + 500, OLD_NS + 500).last(),
            None
        );
    }

    #[test]
    fn expires_and_stays_within_its_bytes() {
        let cache = SubqueryCache::with_timing(1 << 20, 0, Duration::ZERO);
        cache.store(&key(), 10, 1000, &[sample(1.0)], Annotations::default());
        assert_eq!(cache.prefix(&key(), 10, 10).last(), None);

        let one = size(&[sample(0.0)]);
        let cache = SubqueryCache::with_timing(one * 16 * 3, 0, TTL);
        for at in 0..1000 {
            cache.store(
                &key(),
                at * 10,
                100_000,
                &[sample(0.0)],
                Annotations::default(),
            );
            assert!(cache.bytes() <= one * 16 * 3);
        }
        // The newest stay.
        assert_eq!(cache.prefix(&key(), 9990, 9990).last(), Some(9990));
        assert_eq!(cache.prefix(&key(), 0, 0).last(), None);
    }
}
