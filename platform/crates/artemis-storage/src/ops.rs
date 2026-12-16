//! What a store reports about itself for alerting: request latency and
//! server errors by kind, maintenance outcomes, and the process (CPU,
//! resident memory, open files, start time). These are the signals the
//! hub's own alerts read from Tempo, Loki, VictoriaMetrics and Pyroscope.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// Upper bounds of the request duration buckets, in seconds. The hub's
/// slow-query alert fires at 20 s.
pub const BUCKETS: [f64; 13] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 20.0, 60.0,
];

/// A read slower than this is logged with its path and query string, so the
/// request behind a slow p95 can be found. `ARTEMIS_SLOW_QUERY_SECS`
/// overrides it.
pub const SLOW_QUERY_SECS: f64 = 5.0;

fn slow_query_secs() -> f64 {
    static SECS: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *SECS.get_or_init(|| {
        std::env::var("ARTEMIS_SLOW_QUERY_SECS")
            .ok()
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|secs| secs.is_finite() && *secs > 0.0)
            .unwrap_or(SLOW_QUERY_SECS)
    })
}

/// At most this many routes get their own read histogram; later ones count
/// as `other`. Routes only come from requests that were answered (not 404).
const MAX_ROUTES: usize = 48;

/// The longest query string a slow-read log line carries. At 1024 the
/// URL-encoded APM queries (~2 KiB) were cut mid-expression and could not be
/// rerun (2026-12-06); slow reads are a few a minute.
const SLOW_QUERY_CHARS: usize = 8192;

/// A path with its ids taken out: a segment that is a number, or hex of 16
/// characters or more (trace and span ids), becomes `{id}`. Label values in
/// a path (`/label/<name>/values`) keep their name, which is low in number.
pub fn route(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for (index, segment) in path.split('/').enumerate() {
        if index > 0 {
            out.push('/');
        }
        let id = !segment.is_empty()
            && (segment.bytes().all(|byte| byte.is_ascii_digit())
                || (segment.len() >= 16 && segment.bytes().all(|byte| byte.is_ascii_hexdigit())));
        out.push_str(if id { "{id}" } else { segment });
    }
    out
}

/// What a request did: wrote data or read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Write,
    Query,
}

impl Kind {
    const ALL: [Kind; 2] = [Kind::Write, Kind::Query];

    fn label(self) -> &'static str {
        match self {
            Kind::Write => "write",
            Kind::Query => "query",
        }
    }

    /// The kind of an HTTP request to a store's data port: every ingest
    /// route of the four stores names one of these words, except a profile
    /// upload, which is a POST to the profile list.
    pub fn of(post: bool, path: &str) -> Kind {
        const WRITES: [&str; 6] = [
            "/write",
            "/push",
            "/insert",
            "/v1/traces",
            "/v1/logs",
            "/v1/metrics",
        ];
        if WRITES.iter().any(|word| path.contains(word)) || (post && path == "/api/v1/profiles") {
            Kind::Write
        } else {
            Kind::Query
        }
    }
}

#[derive(Default)]
struct Histogram {
    buckets: [AtomicU64; BUCKETS.len()],
    count: AtomicU64,
    sum_bits: AtomicU64,
    errors: AtomicU64,
}

impl Histogram {
    fn observe(&self, seconds: f64, server_error: bool) {
        if let Some(index) = BUCKETS.iter().position(|bound| seconds <= *bound) {
            self.buckets[index].fetch_add(1, Ordering::Relaxed);
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        let _ = self
            .sum_bits
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |bits| {
                Some((f64::from_bits(bits) + seconds).to_bits())
            });
        if server_error {
            self.errors.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// A store's operational counters; one per process, shared by its handlers.
pub struct Ops {
    requests: [Histogram; 2],
    routes: Mutex<BTreeMap<String, Histogram>>,
    maintenance_failures: AtomicU64,
    maintenance_success_secs: AtomicU64,
    guard_stuck: AtomicBool,
    snapshot_failures: AtomicU64,
    snapshot_success_secs: AtomicU64,
    start_secs: f64,
}

impl Default for Ops {
    fn default() -> Self {
        Self {
            requests: Default::default(),
            routes: Mutex::default(),
            maintenance_failures: AtomicU64::new(0),
            maintenance_success_secs: AtomicU64::new(0),
            guard_stuck: AtomicBool::new(false),
            snapshot_failures: AtomicU64::new(0),
            snapshot_success_secs: AtomicU64::new(0),
            start_secs: unix_secs(),
        }
    }
}

fn unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

impl Ops {
    /// One request of `kind` that took `seconds` and answered `status`.
    pub fn observe_request(&self, kind: Kind, seconds: f64, status: u16) {
        self.requests[kind as usize].observe(seconds, status >= 500);
    }

    /// One HTTP request to the data port: counted by kind like
    /// `observe_request`, and a read also by route
    /// (`artemis_<service>_query_duration_seconds`). A read slower than
    /// `SLOW_QUERY_SECS` (or `ARTEMIS_SLOW_QUERY_SECS`) is logged with its
    /// path and query string; for a form POST, `query` is the form body.
    pub fn observe_http(
        &self,
        post: bool,
        path: &str,
        query: Option<&str>,
        seconds: f64,
        status: u16,
    ) {
        let kind = Kind::of(post, path);
        self.observe_request(kind, seconds, status);
        if kind != Kind::Query || status == 404 {
            return;
        }
        let route = route(path);
        if seconds >= slow_query_secs() {
            let query = query.unwrap_or_default();
            let cut = query
                .char_indices()
                .nth(SLOW_QUERY_CHARS)
                .map_or(query.len(), |(at, _)| at);
            tracing::warn!(
                route = %route,
                query = &query[..cut],
                seconds,
                status,
                "slow query"
            );
        }
        let Ok(mut routes) = self.routes.lock() else {
            return;
        };
        let key = if routes.contains_key(&route) || routes.len() < MAX_ROUTES {
            route
        } else {
            "other".to_string()
        };
        routes
            .entry(key)
            .or_default()
            .observe(seconds, status >= 500);
    }

    /// The outcome of one maintenance pass (retention, disk guard, merges).
    pub fn maintenance_done(&self, ok: bool) {
        if ok {
            self.maintenance_success_secs
                .store(unix_secs() as u64, Ordering::Relaxed);
        } else {
            self.maintenance_failures.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The outcome of one online snapshot.
    pub fn snapshot_done(&self, ok: bool) {
        if ok {
            self.snapshot_success_secs
                .store(unix_secs() as u64, Ordering::Relaxed);
        } else {
            self.snapshot_failures.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn set_guard_stuck(&self, stuck: bool) {
        self.guard_stuck.store(stuck, Ordering::Relaxed);
    }

    /// Prometheus text for `/metrics`. `healthy` is whether the store
    /// accepts writes; it turns false when storage failed and needs a
    /// restart.
    pub fn text(&self, service: &str, healthy: bool) -> String {
        let mut out = String::new();
        let name = format!("artemis_{service}_request_duration_seconds");
        let _ = writeln!(out, "# TYPE {name} histogram");
        for kind in Kind::ALL {
            let histogram = &self.requests[kind as usize];
            let label = kind.label();
            let mut cumulative = 0;
            for (bound, bucket) in BUCKETS.iter().zip(&histogram.buckets) {
                cumulative += bucket.load(Ordering::Relaxed);
                let _ = writeln!(
                    out,
                    "{name}_bucket{{kind=\"{label}\",le=\"{bound}\"}} {cumulative}"
                );
            }
            let count = histogram.count.load(Ordering::Relaxed);
            let sum = f64::from_bits(histogram.sum_bits.load(Ordering::Relaxed));
            let _ = writeln!(out, "{name}_bucket{{kind=\"{label}\",le=\"+Inf\"}} {count}");
            let _ = writeln!(out, "{name}_sum{{kind=\"{label}\"}} {sum}");
            let _ = writeln!(out, "{name}_count{{kind=\"{label}\"}} {count}");
        }
        if let Ok(routes) = self.routes.lock()
            && !routes.is_empty()
        {
            let name = format!("artemis_{service}_query_duration_seconds");
            let _ = writeln!(out, "# TYPE {name} histogram");
            for (route, histogram) in routes.iter() {
                let route = route.replace('\\', "\\\\").replace('"', "\\\"");
                let mut cumulative = 0;
                for (bound, bucket) in BUCKETS.iter().zip(&histogram.buckets) {
                    cumulative += bucket.load(Ordering::Relaxed);
                    let _ = writeln!(
                        out,
                        "{name}_bucket{{route=\"{route}\",le=\"{bound}\"}} {cumulative}"
                    );
                }
                let count = histogram.count.load(Ordering::Relaxed);
                let sum = f64::from_bits(histogram.sum_bits.load(Ordering::Relaxed));
                let _ = writeln!(
                    out,
                    "{name}_bucket{{route=\"{route}\",le=\"+Inf\"}} {count}"
                );
                let _ = writeln!(out, "{name}_sum{{route=\"{route}\"}} {sum}");
                let _ = writeln!(out, "{name}_count{{route=\"{route}\"}} {count}");
            }
        }
        let errors = format!("artemis_{service}_request_server_errors_total");
        let _ = writeln!(out, "# TYPE {errors} counter");
        for kind in Kind::ALL {
            let value = self.requests[kind as usize].errors.load(Ordering::Relaxed);
            let _ = writeln!(out, "{errors}{{kind=\"{}\"}} {value}", kind.label());
        }
        let _ = write!(
            out,
            "# TYPE artemis_{service}_healthy gauge\n\
             artemis_{service}_healthy {}\n\
             # TYPE artemis_{service}_maintenance_failures_total counter\n\
             artemis_{service}_maintenance_failures_total {}\n\
             # TYPE artemis_{service}_maintenance_last_success_timestamp_seconds gauge\n\
             artemis_{service}_maintenance_last_success_timestamp_seconds {}\n\
             # TYPE artemis_{service}_disk_guard_stuck gauge\n\
             artemis_{service}_disk_guard_stuck {}\n\
             # TYPE artemis_{service}_snapshot_failures_total counter\n\
             artemis_{service}_snapshot_failures_total {}\n\
             # TYPE artemis_{service}_snapshot_last_success_timestamp_seconds gauge\n\
             artemis_{service}_snapshot_last_success_timestamp_seconds {}\n",
            u8::from(healthy),
            self.maintenance_failures.load(Ordering::Relaxed),
            self.maintenance_success_secs.load(Ordering::Relaxed),
            u8::from(self.guard_stuck.load(Ordering::Relaxed)),
            self.snapshot_failures.load(Ordering::Relaxed),
            self.snapshot_success_secs.load(Ordering::Relaxed),
        );
        out.push_str(&process_text(self.start_secs));
        out
    }
}

/// The standard `process_*` families Prometheus client libraries export.
/// Resident memory and open files come from `/proc` and are left out where
/// there is none.
fn process_text(start_secs: f64) -> String {
    let mut out = String::new();
    if let Ok(usage) = cpu_seconds() {
        let _ = writeln!(
            out,
            "# TYPE process_cpu_seconds_total counter\nprocess_cpu_seconds_total {usage}"
        );
    }
    if let Some(bytes) = resident_bytes() {
        let _ = writeln!(
            out,
            "# TYPE process_resident_memory_bytes gauge\nprocess_resident_memory_bytes {bytes}"
        );
    }
    if let Ok(entries) = std::fs::read_dir("/proc/self/fd") {
        let _ = writeln!(
            out,
            "# TYPE process_open_fds gauge\nprocess_open_fds {}",
            entries.count()
        );
    }
    let _ = writeln!(
        out,
        "# TYPE process_start_time_seconds gauge\nprocess_start_time_seconds {start_secs}"
    );
    out
}

fn cpu_seconds() -> Result<f64, ()> {
    // /proc/self/stat fields 14 and 15 are user and system time in clock
    // ticks; elsewhere fall back to nothing rather than guess.
    let stat = std::fs::read_to_string("/proc/self/stat").map_err(|_| ())?;
    let rest = stat.rsplit_once(") ").ok_or(())?.1;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let ticks = |index: usize| {
        fields
            .get(index)
            .and_then(|value| value.parse::<f64>().ok())
    };
    // Fields after the command start at the state (field 3), so 14 and 15
    // are at 11 and 12. The kernel's USER_HZ is 100 on every Linux ABI.
    Ok((ticks(11).ok_or(())? + ticks(12).ok_or(())?) / 100.0)
}

fn resident_bytes() -> Option<u64> {
    // VmRSS is in kB, so no page size is needed: asking rustix for one reads
    // the aux vector, which panics in a static (musl) build where neither
    // PR_GET_AUXV nor /proc/self/auxv is available, as under QEMU.
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    parse_vm_rss(&status)
}

fn parse_vm_rss(status: &str) -> Option<u64> {
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    let mut fields = line["VmRSS:".len()..].split_whitespace();
    let value: u64 = fields.next()?.parse().ok()?;
    match fields.next()? {
        "kB" => Some(value * 1024),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resident_memory_is_read_from_vm_rss() {
        let status = "Name:\tartemis\nVmPeak:\t  9000 kB\nVmRSS:\t    2048 kB\nThreads:\t4\n";
        assert_eq!(parse_vm_rss(status), Some(2048 * 1024));
        assert_eq!(parse_vm_rss("Name:\tx\n"), None);
        assert_eq!(parse_vm_rss("VmRSS:\t12 pages\n"), None);
    }

    #[test]
    fn routes_drop_ids_and_reads_are_counted_by_route() {
        assert_eq!(
            route("/api/traces/a2d36f91c4c527c080c321fc8e0d7ac6"),
            "/api/traces/{id}"
        );
        assert_eq!(
            route("/api/v2/traces/0123456789abcdef"),
            "/api/v2/traces/{id}"
        );
        assert_eq!(
            route("/loki/api/v1/label/app/values"),
            "/loki/api/v1/label/app/values"
        );
        assert_eq!(route("/api/v1/query_range"), "/api/v1/query_range");
        let ops = Ops::default();
        ops.observe_http(
            false,
            "/api/traces/a2d36f91c4c527c080c321fc8e0d7ac6",
            None,
            0.3,
            200,
        );
        ops.observe_http(
            false,
            "/api/traces/b2d36f91c4c527c080c321fc8e0d7ac6",
            None,
            7.0,
            200,
        );
        ops.observe_http(true, "/v1/traces", None, 0.01, 200);
        ops.observe_http(false, "/nope", None, 0.01, 404);
        let text = ops.text("traces", true);
        assert!(
            text.contains(
                r#"artemis_traces_query_duration_seconds_count{route="/api/traces/{id}"} 2"#
            ),
            "{text}"
        );
        assert!(text.contains(
            r#"artemis_traces_query_duration_seconds_bucket{route="/api/traces/{id}",le="0.5"} 1"#
        ));
        assert!(!text.contains(r#"route="/v1/traces""#));
        assert!(!text.contains(r#"route="/nope""#));
        assert!(text.contains(r#"artemis_traces_request_duration_seconds_count{kind="query"} 3"#));
        for index in 0..MAX_ROUTES + 5 {
            ops.observe_http(false, &format!("/r{index}"), None, 0.01, 200);
        }
        let text = ops.text("traces", true);
        assert!(text.contains(r#"route="other""#));
        assert!(text.matches("_query_duration_seconds_count{").count() == MAX_ROUTES + 1);
    }

    #[test]
    fn requests_are_bucketed_cumulatively_by_kind() {
        let ops = Ops::default();
        ops.observe_request(Kind::of(true, "/api/v1/write"), 0.02, 204);
        ops.observe_request(Kind::of(false, "/api/v1/query"), 3.0, 200);
        ops.observe_request(Kind::of(false, "/api/search"), 30.0, 503);
        ops.maintenance_done(false);
        let text = ops.text("traces", false);
        let has = |line: &str| text.lines().any(|candidate| candidate == line);
        assert!(
            has(r#"artemis_traces_request_duration_seconds_bucket{kind="write",le="0.025"} 1"#),
            "{text}"
        );
        assert!(has(
            r#"artemis_traces_request_duration_seconds_bucket{kind="query",le="2.5"} 0"#
        ));
        assert!(has(
            r#"artemis_traces_request_duration_seconds_bucket{kind="query",le="5"} 1"#
        ));
        assert!(has(
            r#"artemis_traces_request_duration_seconds_bucket{kind="query",le="20"} 1"#
        ));
        assert!(has(
            r#"artemis_traces_request_duration_seconds_bucket{kind="query",le="60"} 2"#
        ));
        assert!(has(
            r#"artemis_traces_request_duration_seconds_count{kind="query"} 2"#
        ));
        assert!(has(
            r#"artemis_traces_request_duration_seconds_sum{kind="query"} 33"#
        ));
        assert!(has(
            r#"artemis_traces_request_server_errors_total{kind="query"} 1"#
        ));
        assert!(has(
            r#"artemis_traces_request_server_errors_total{kind="write"} 0"#
        ));
        assert!(has("artemis_traces_healthy 0"));
        assert!(has("artemis_traces_maintenance_failures_total 1"));
        assert!(has(
            "artemis_traces_maintenance_last_success_timestamp_seconds 0"
        ));
        assert!(has("artemis_traces_snapshot_failures_total 0"));
        assert!(has(
            "artemis_traces_snapshot_last_success_timestamp_seconds 0"
        ));
        ops.maintenance_done(true);
        ops.snapshot_done(false);
        ops.snapshot_done(true);
        let after = ops.text("traces", true);
        assert!(!after.contains("maintenance_last_success_timestamp_seconds 0\n"));
        assert!(!after.contains("snapshot_last_success_timestamp_seconds 0\n"));
        assert!(after.contains("artemis_traces_snapshot_failures_total 1\n"));
        assert!(text.contains("process_start_time_seconds "));
    }

    #[test]
    fn ingest_paths_of_every_store_are_writes() {
        for path in [
            "/api/v1/write",
            "/insert/0/prometheus/api/v1/write",
            "/loki/api/v1/push",
            "/v1/traces",
            "/v1/logs",
            "/v1/metrics",
            "/push.v1.PusherService/Push",
            "/otlp/v1/logs",
        ] {
            assert_eq!(Kind::of(true, path), Kind::Write, "{path}");
        }
        assert_eq!(Kind::of(true, "/api/v1/profiles"), Kind::Write);
        assert_eq!(Kind::of(false, "/api/v1/profiles"), Kind::Query);
        for path in [
            "/api/v1/query_range",
            "/loki/api/v1/query_range",
            "/api/search",
            "/api/traces/abc",
            "/pyroscope/render",
            "/querier.v1.QuerierService/SelectMergeStacktraces",
            "/api/v1/profiles/query",
            "/api/v1/series",
        ] {
            assert_eq!(Kind::of(true, path), Kind::Query, "{path}");
        }
    }
}
