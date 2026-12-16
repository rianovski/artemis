//! The agent's own cost, sent with everything else (`artemis_sensor_*`), so
//! Artemis Insight can show each cluster's overhead and every phase can be
//! checked against the resource budget.

use crate::export::Stats;
use crate::labels;
use crate::model::Out;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The image tag `scripts/build-image.sh` builds; the crate version otherwise.
const BUILD: &str = match option_env!("ARTEMIS_BUILD") {
    Some(build) => build,
    None => env!("CARGO_PKG_VERSION"),
};

/// When this process began reporting, so a restart shows without Kubernetes.
static STARTED: OnceLock<f64> = OnceLock::new();

/// A cgroup's memory limit as its file reads: `max` (v2) or a page-rounded
/// near-2^63 (v1) mean none.
fn parse_limit(text: &str) -> Option<f64> {
    text.trim()
        .parse::<u64>()
        .ok()
        .filter(|v| *v > 0 && *v < 1 << 60)
        .map(|v| v as f64)
}

fn memory_limit() -> Option<f64> {
    [
        "/sys/fs/cgroup/memory.max",
        "/sys/fs/cgroup/memory/memory.limit_in_bytes",
    ]
    .iter()
    .find_map(|path| std::fs::read_to_string(path).ok())
    .and_then(|text| parse_limit(&text))
}

/// Resident memory and CPU seconds of this process, from /proc/self.
fn usage() -> (Option<f64>, Option<f64>) {
    let rss = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse::<f64>().ok())
                .map(|kb| kb * 1024.0)
        });
    let cpu = std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|s| {
            let rest = &s[s.rfind(')')? + 1..];
            let f: Vec<&str> = rest.split_whitespace().collect();
            let utime: f64 = f.get(11)?.parse().ok()?;
            let stime: f64 = f.get(12)?.parse().ok()?;
            Some((utime + stime) / 100.0)
        });
    (rss, cpu)
}

pub struct Cycle<'a> {
    pub collect: &'a [(&'static str, Duration)],
    pub series: usize,
    pub export: Stats,
    pub payload_bytes: usize,
}

pub fn collect(c: &Cycle, out: &mut Out) {
    let (rss, cpu) = usage();
    if let Some(v) = rss {
        out.gauge("artemis_sensor_memory_rss_bytes", labels!(), v);
    }
    if let Some(v) = memory_limit() {
        out.gauge("artemis_sensor_memory_limit_bytes", labels!(), v);
    }
    let started = *STARTED.get_or_init(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0)
    });
    out.gauge("artemis_sensor_start_time_seconds", labels!(), started);
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    if let Some(t) = status
        .lines()
        .find_map(|l| l.strip_prefix("Threads:"))
        .and_then(|v| v.trim().parse::<f64>().ok())
    {
        out.gauge("artemis_sensor_threads", labels!(), t);
    }
    if let Ok(fds) = std::fs::read_dir("/proc/self/fd") {
        out.gauge("artemis_sensor_open_fds", labels!(), fds.count() as f64);
    }
    if let Some(v) = cpu {
        out.counter("artemis_sensor_cpu_seconds_total", labels!(), v);
    }
    out.gauge("artemis_sensor_build_info", labels!("version" => BUILD), 1.0);
    // The cluster's namespace choice this agent applies (0: none read yet).
    out.gauge(
        "artemis_sensor_namespace_policy_revision",
        labels!(),
        crate::system::policy_revision() as f64,
    );
    out.gauge("artemis_sensor_series", labels!(), c.series as f64);
    out.gauge(
        "artemis_sensor_payload_bytes",
        labels!(),
        c.payload_bytes as f64,
    );
    for (name, d) in c.collect {
        out.gauge(
            "artemis_sensor_collect_duration_seconds",
            labels!("collector" => name),
            d.as_secs_f64(),
        );
    }
    out.counter(
        "artemis_sensor_export_batches_total",
        labels!("result" => "sent"),
        c.export.sent_batches as f64,
    );
    out.counter(
        "artemis_sensor_export_batches_total",
        labels!("result" => "failed"),
        c.export.failed_batches as f64,
    );
    out.counter(
        "artemis_sensor_export_batches_total",
        labels!("result" => "dropped"),
        c.export.dropped_batches as f64,
    );
    out.counter(
        "artemis_sensor_export_bytes_total",
        labels!(),
        c.export.sent_bytes as f64,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cgroup_without_a_limit_has_none() {
        assert_eq!(parse_limit("536870912\n"), Some(536870912.0));
        assert_eq!(parse_limit("max\n"), None);
        assert_eq!(parse_limit("9223372036854771712\n"), None);
        assert_eq!(parse_limit("0"), None);
    }
}
