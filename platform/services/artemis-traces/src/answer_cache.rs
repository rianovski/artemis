//! A shared 15 s cache of whole query answers.
//!
//! Every open Traces page refreshes every 5 s ("Live"), and each refresh asks
//! the same searches and metrics queries with `end` set to now. With one scan
//! slot those identical queries queued past Artemis Insight' 30 s and were dropped
//! (499) or refused (429, 2026-12-03). Aligning `start` and `end` down to
//! 15 s makes those queries identical, so one scan answers all of them.

use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use axum::{body::Bytes, http::HeaderValue};

const ALIGN_SECONDS: u64 = 15;
/// The longest a coarse range query is aligned and kept: a 24 h panel with
/// 15 min steps took minutes cold, so Artemis Insight gave up at 30 s and asked
/// again every 30 s with a new `end`; aligned to 5 min, the retry finds the
/// answer the abandoned scan left.
const MAX_ALIGN_SECONDS: u64 = 300;
/// A search whose window ended this long ago no longer changes (late spans
/// land within minutes), so its answer is kept for SETTLED_KEEP_SECONDS:
/// Artemis Insight' endpoint drill-down asked the same past 3-minute windows again
/// on every reload, minutes apart, 8-28 s each under load (2026-12-08).
const SETTLED_AGE_SECONDS: u64 = 600;
const SETTLED_KEEP_SECONDS: u64 = 600;
const MAX_ENTRIES: usize = 2048;
const MAX_ENTRY_BYTES: usize = 4 << 20;
const MAX_TOTAL_BYTES: usize = 384 << 20;

struct Kept {
    made: Instant,
    ttl: Duration,
    content_type: Option<HeaderValue>,
    body: Bytes,
}

static CACHE: Mutex<Option<HashMap<String, Kept>>> = Mutex::new(None);
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);
static EVICTED: AtomicU64 = AtomicU64::new(0);

/// Bytes and entries kept, reads that found or missed an answer, and
/// answers dropped early to make room, for the metrics endpoint.
pub fn usage() -> (usize, usize, u64, u64, u64) {
    let cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    let (bytes, entries) = cache.as_ref().map_or((0, 0), |map| {
        (map.values().map(|kept| kept.body.len()).sum(), map.len())
    });
    (
        bytes,
        entries,
        HITS.load(Relaxed),
        MISSES.load(Relaxed),
        EVICTED.load(Relaxed),
    )
}

/// A read this cache keeps: its query with `start` and `end` aligned.
#[derive(Debug, PartialEq)]
pub struct Aligned {
    pub query: String,
    pub seconds: u64,
}

/// The query with `start` and `end` (Unix seconds) rounded down to 15 s, or
/// to a range query's `step` up to 5 min, for the reads this cache keeps;
/// `None` for any other read, or one without an `end` (its answer would not
/// be a fixed window).
pub fn align(path: &str, query: &str) -> Option<Aligned> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    align_at(path, query, now)
}

/// `align` as of `now` (Unix seconds).
fn align_at(path: &str, query: &str, now: u64) -> Option<Aligned> {
    if !matches!(
        path,
        "/api/search" | "/api/metrics/query_range" | "/api/metrics/query"
    ) {
        return None;
    }
    let value_of = |wanted: &str| {
        query.split('&').find_map(|part| {
            part.split_once('=')
                .filter(|(name, _)| *name == wanted)
                .and_then(|(_, value)| value.parse::<u64>().ok())
        })
    };
    // A reversed window stays as sent, so the store still rejects it.
    if let (Some(start), Some(end)) = (value_of("start"), value_of("end"))
        && start > end
    {
        return None;
    }
    let align = match value_of("step") {
        Some(step) if path == "/api/metrics/query_range" => {
            step.clamp(ALIGN_SECONDS, MAX_ALIGN_SECONDS)
        }
        _ => ALIGN_SECONDS,
    };
    let mut has_end = false;
    let parts: Vec<String> = query
        .split('&')
        .map(|part| match part.split_once('=') {
            Some((name @ ("start" | "end"), value))
                if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) =>
            {
                has_end |= name == "end";
                match value.parse::<u64>() {
                    Ok(seconds) => format!("{name}={}", seconds - seconds % align),
                    Err(_) => part.to_owned(),
                }
            }
            _ => part.to_owned(),
        })
        .collect();
    let settled = path == "/api/search"
        && value_of("end").is_some_and(|end| end.saturating_add(SETTLED_AGE_SECONDS) <= now);
    has_end.then(|| Aligned {
        query: parts.join("&"),
        seconds: if settled { SETTLED_KEEP_SECONDS } else { align },
    })
}

pub fn get(key: &str) -> Option<(Option<HeaderValue>, Bytes)> {
    let cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    let found = cache
        .as_ref()
        .and_then(|map| map.get(key))
        .filter(|kept| kept.made.elapsed() < kept.ttl)
        .map(|kept| (kept.content_type.clone(), kept.body.clone()));
    if found.is_some() {
        HITS.fetch_add(1, Relaxed);
    } else {
        MISSES.fetch_add(1, Relaxed);
    }
    found
}

pub fn put(key: String, seconds: u64, content_type: Option<HeaderValue>, body: Bytes) {
    if body.len() > MAX_ENTRY_BYTES {
        return;
    }
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    let map = cache.get_or_insert_with(HashMap::new);
    map.retain(|_, kept| kept.made.elapsed() < kept.ttl);
    let mut total: usize = map.values().map(|kept| kept.body.len()).sum();
    // Full: drop the answers closest to expiring rather than refuse this
    // one; settled searches stay 10 minutes and filled the map (2026-12-08).
    if map.len() >= MAX_ENTRIES || total + body.len() > MAX_TOTAL_BYTES {
        let mut order: Vec<(Duration, String)> = map
            .iter()
            .map(|(key, kept)| (kept.ttl.saturating_sub(kept.made.elapsed()), key.clone()))
            .collect();
        order.sort();
        for (_, old) in order {
            if map.len() < MAX_ENTRIES && total + body.len() <= MAX_TOTAL_BYTES {
                break;
            }
            if let Some(kept) = map.remove(&old) {
                total -= kept.body.len();
                EVICTED.fetch_add(1, Relaxed);
            }
        }
    }
    map.insert(
        key,
        Kept {
            made: Instant::now(),
            ttl: Duration::from_secs(seconds),
            content_type,
            body,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligns_windowed_reads_only() {
        assert_eq!(
            align("/api/search", "q=x&start=1000&end=1029&limit=50").map(|a| a.query),
            Some("q=x&start=990&end=1020&limit=50".into())
        );
        assert_eq!(
            align(
                "/api/metrics/query_range",
                "q=a%3Db&end=1796273834&step=60&start=1796270234"
            ),
            Some(Aligned {
                query: "q=a%3Db&end=1796273820&step=60&start=1796270220".into(),
                seconds: 60
            })
        );
        assert_eq!(
            align(
                "/api/metrics/query_range",
                "end=1796274956&step=900&start=1796188556"
            ),
            Some(Aligned {
                query: "end=1796274900&step=900&start=1796188500".into(),
                seconds: 300
            })
        );
        assert_eq!(align("/api/search", "q=x&start=1000"), None);
        assert_eq!(align("/api/search", "start=10&end=1"), None);
        assert_eq!(align("/api/v2/traces/ab", "end=1000"), None);
    }

    #[test]
    fn keeps_settled_searches_longer() {
        let now = 1_796_720_000;
        let past = format!("q=x&start={}&end={}&limit=10", now - 780, now - 600);
        assert_eq!(
            align_at("/api/search", &past, now).map(|a| a.seconds),
            Some(600)
        );
        let recent = format!("q=x&start={}&end={}&limit=10", now - 780, now - 599);
        assert_eq!(
            align_at("/api/search", &recent, now).map(|a| a.seconds),
            Some(15)
        );
        let metrics = format!("q=x&start={}&end={}", now - 7200, now - 3600);
        assert_eq!(
            align_at("/api/metrics/query", &metrics, now).map(|a| a.seconds),
            Some(15)
        );
    }

    #[test]
    fn a_full_cache_drops_the_answers_closest_to_expiring() {
        for n in 0..MAX_ENTRIES {
            put(format!("full-{n}"), 15, None, Bytes::from_static(b"{}"));
        }
        put("full-long".into(), 600, None, Bytes::from_static(b"[]"));
        assert!(get("full-long").is_some());
        let (_, entries, _, _, evicted) = usage();
        assert!(entries <= MAX_ENTRIES);
        assert!(evicted >= 1);
    }

    #[test]
    fn keeps_answers_for_a_short_while() {
        put("k".into(), 600, None, Bytes::from_static(b"{}"));
        assert_eq!(get("k").map(|(_, b)| b), Some(Bytes::from_static(b"{}")));
        assert!(get("other").is_none());
    }
}
