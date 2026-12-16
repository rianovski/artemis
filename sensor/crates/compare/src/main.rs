//! artemis-compare: the gate between the old agent and the new one.
//!
//! Both agents send to the same hub, the new one under a shadow cluster name.
//! For every metric in the contract it reports, per side, whether the metric
//! is there, whether every series carries the contract's labels, which key
//! groups one side has and the other lacks, and where the values differ by
//! more than the tolerance (gauges by sum, counters by 5-minute rate).
//!
//!   artemis-compare --prometheus http://127.0.0.1:19190 \
//!     --baseline lab-k3s --candidate lab-k3s-next \
//!     [--match 'node="node-drsmoke01"'] [--producer node] [--tolerance 0.05] [--json]
//!
//! Exit status 1 when anything fails, so it can gate a release.

mod report;

use artemis_contract::{Contract, Kind, Metric};
use report::{Finding, MetricReport};
use std::collections::BTreeMap;
use std::process::ExitCode;

struct Options {
    prometheus: String,
    baseline: String,
    candidate: String,
    matcher: String,
    /// Extra matchers for one side only (`--baseline-match`, `--candidate-match`).
    baseline_matcher: String,
    candidate_matcher: String,
    producer: Option<String>,
    tolerance: f64,
    json: bool,
    coverage: Option<String>,
}

fn parse_args() -> Result<Options, String> {
    let mut o = Options {
        prometheus: "http://127.0.0.1:9090".into(),
        baseline: String::new(),
        candidate: String::new(),
        matcher: String::new(),
        baseline_matcher: String::new(),
        candidate_matcher: String::new(),
        producer: None,
        tolerance: 0.05,
        json: false,
        coverage: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut value = || args.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--prometheus" => o.prometheus = value()?.trim_end_matches('/').to_string(),
            "--baseline" => o.baseline = value()?,
            "--candidate" => o.candidate = value()?,
            "--match" => o.matcher = value()?,
            "--baseline-match" => o.baseline_matcher = value()?,
            "--candidate-match" => o.candidate_matcher = value()?,
            "--producer" => o.producer = Some(value()?),
            "--tolerance" => {
                o.tolerance = value()?.parse().map_err(|_| "--tolerance takes a number")?
            }
            "--json" => o.json = true,
            "--coverage" => o.coverage = Some(value()?),
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    if o.baseline.is_empty() || o.candidate.is_empty() {
        return Err("--baseline and --candidate are required".into());
    }
    Ok(o)
}

impl Options {
    /// The matchers for one side: the shared ones plus that side's own.
    fn side(&self, baseline: bool) -> String {
        join(
            &self.matcher,
            if baseline {
                &self.baseline_matcher
            } else {
                &self.candidate_matcher
            },
        )
    }
}

/// A minimal Prometheus HTTP API client (instant queries and series).
struct Prometheus {
    base: String,
    agent: ureq::Agent,
    /// Every query is evaluated at this one moment, so both sides see the
    /// same samples.
    at: String,
}

type Labels = BTreeMap<String, String>;

impl Prometheus {
    fn new(base: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(std::time::Duration::from_secs(60))
            .build();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Prometheus {
            base: base.to_string(),
            agent,
            at: now.to_string(),
        }
    }

    fn get(&self, path: &str, params: &[(&str, &str)]) -> Result<serde_json::Value, String> {
        let mut req = self.agent.get(&format!("{}/api/v1/{path}", self.base));
        for (k, v) in params {
            req = req.query(k, v);
        }
        let body: serde_json::Value = req
            .call()
            .map_err(|e| e.to_string())?
            .into_json()
            .map_err(|e| e.to_string())?;
        if body["status"] != "success" {
            return Err(body["error"].as_str().unwrap_or("query failed").to_string());
        }
        Ok(body["data"].clone())
    }

    fn instant(&self, query: &str) -> Result<Vec<(Labels, f64)>, String> {
        let data = self.get("query", &[("query", query), ("time", &self.at)])?;
        let mut out = Vec::new();
        for item in data["result"].as_array().into_iter().flatten() {
            let labels: Labels = serde_json::from_value(item["metric"].clone()).unwrap_or_default();
            let value = item["value"][1]
                .as_str()
                .and_then(|v| v.parse().ok())
                .unwrap_or(f64::NAN);
            out.push((labels, value));
        }
        Ok(out)
    }
}

fn selector(metric: &str, cluster: &str, matcher: &str) -> String {
    let extra = if matcher.is_empty() {
        String::new()
    } else {
        format!(",{matcher}")
    };
    format!("{metric}{{cluster=\"{cluster}\"{extra}}}")
}

fn key_of(labels: &Labels, key: &[String]) -> String {
    key.iter()
        .map(|k| format!("{k}={}", labels.get(k).map(String::as_str).unwrap_or("")))
        .collect::<Vec<_>>()
        .join(",")
}

/// Values per key group on one side: the sum for a gauge, the summed 5-minute
/// rate for a counter.
fn values(
    p: &Prometheus,
    m: &Metric,
    cluster: &str,
    matcher: &str,
) -> Result<BTreeMap<String, f64>, String> {
    let sel = selector(&m.name, cluster, matcher);
    let by = m.key.join(", ");
    // Both sides sample at their own moments, so gauges are compared as
    // their 10-minute average and counters as their 10-minute rate.
    let inner = match m.kind {
        Kind::Counter => format!("rate({sel}[10m])"),
        Kind::Gauge => format!("avg_over_time({sel}[10m])"),
    };
    let q = if by.is_empty() {
        format!("sum({inner})")
    } else {
        format!("sum by ({by}) ({inner})")
    };
    Ok(p.instant(&q)?
        .into_iter()
        .map(|(l, v)| (key_of(&l, &m.key), v))
        .collect())
}

/// Series on one side that lack a contract label.
fn missing_labels(
    p: &Prometheus,
    m: &Metric,
    cluster: &str,
    matcher: &str,
) -> Result<Vec<String>, String> {
    let mut missing = Vec::new();
    for label in &m.labels {
        let q = format!(
            "count({})",
            selector(&m.name, cluster, &join(matcher, &format!("{label}=\"\"")))
        );
        let n: f64 = p.instant(&q)?.first().map(|(_, v)| *v).unwrap_or(0.0);
        if n > 0.0 {
            missing.push(format!("{label} (empty on {n} series)"));
        }
    }
    Ok(missing)
}

fn join(a: &str, b: &str) -> String {
    if a.is_empty() {
        b.to_string()
    } else if b.is_empty() {
        a.to_string()
    } else {
        format!("{a},{b}")
    }
}

/// Whether two values agree within a relative tolerance, with an absolute
/// floor so near-zero values do not fail on sampling noise: 2 MiB for byte
/// gauges, 1 KiB/s for byte counters, 5 millicores for CPU-seconds
/// counters, otherwise 1e-6.
fn close(name: &str, a: f64, b: f64, tolerance: f64) -> bool {
    if a.is_nan() || b.is_nan() {
        return a.is_nan() && b.is_nan();
    }
    let floor = if name.ends_with("_bytes_total") {
        1024.0
    } else if name.ends_with("_seconds_total") {
        0.005
    } else if name.ends_with("_bytes") {
        2.0 * 1024.0 * 1024.0
    } else {
        1e-6
    };
    let diff = (a - b).abs();
    diff <= floor || diff <= tolerance * a.abs().max(b.abs())
}

fn compare_metric(p: &Prometheus, m: &Metric, o: &Options) -> MetricReport {
    let mut r = MetricReport::new(m);
    let (base, cand) = match (
        values(p, m, &o.baseline, &o.side(true)),
        values(p, m, &o.candidate, &o.side(false)),
    ) {
        (Ok(b), Ok(c)) => (b, c),
        (Err(e), _) | (_, Err(e)) => {
            r.add(Finding::QueryFailed(e));
            return r;
        }
    };
    r.baseline_groups = base.len();
    r.candidate_groups = cand.len();
    if base.is_empty() && cand.is_empty() {
        r.add(Finding::AbsentOnBoth);
        return r;
    }
    if cand.is_empty() {
        r.add(Finding::Missing);
        return r;
    }
    // A metric the baseline does not send at all is new on the candidate
    // (Docker containers on a VM): nothing is lost, and the contract's
    // Kubernetes labels cannot apply to it. Its groups are listed as extra.
    if !base.is_empty() {
        match missing_labels(p, m, &o.candidate, &o.side(false)) {
            Ok(labels) => labels
                .into_iter()
                .for_each(|l| r.add(Finding::MissingLabel(l))),
            Err(e) => r.add(Finding::QueryFailed(e)),
        }
    }
    for (key, b) in &base {
        match cand.get(key) {
            None => r.add(Finding::GroupMissing(key.clone())),
            Some(c) if !close(&m.name, *b, *c, o.tolerance) => r.add(Finding::ValueDiffers {
                key: key.clone(),
                baseline: *b,
                candidate: *c,
            }),
            _ => {}
        }
    }
    for key in cand.keys().filter(|k| !base.contains_key(*k)) {
        r.add(Finding::GroupExtra(key.clone()));
    }
    r
}

/// Every metric name the baseline sends that matches `pattern`, beyond the
/// contract: "nothing is cut" covers metrics no page reads yet too. Names the
/// candidate lacks fail; series counts per name are shown.
fn coverage(p: &Prometheus, pattern: &str, o: &Options) -> Result<Vec<MetricReport>, String> {
    let names = |cluster: &str, matcher: String| -> Result<BTreeMap<String, f64>, String> {
        let sel = format!(
            "{{cluster=\"{cluster}\",__name__=~\"{pattern}\"{}}}",
            if matcher.is_empty() {
                String::new()
            } else {
                format!(",{matcher}")
            }
        );
        Ok(
            p.instant(&format!("count by (__name__) (last_over_time({sel}[5m]))"))?
                .into_iter()
                .map(|(l, v)| (l.get("__name__").cloned().unwrap_or_default(), v))
                .collect(),
        )
    };
    let (base, cand) = (
        names(&o.baseline, o.side(true))?,
        names(&o.candidate, o.side(false))?,
    );
    let mut out = Vec::new();
    for (name, n) in &base {
        let mut r = MetricReport::named(name, "coverage");
        r.baseline_groups = *n as usize;
        match cand.get(name) {
            Some(c) => r.candidate_groups = *c as usize,
            None => r.add(Finding::Missing),
        }
        out.push(r);
    }
    for (name, n) in cand.iter().filter(|(n, _)| !base.contains_key(*n)) {
        let mut r = MetricReport::named(name, "coverage");
        r.candidate_groups = *n as usize;
        r.add(Finding::GroupExtra("new on the candidate".into()));
        out.push(r);
    }
    Ok(out)
}

fn main() -> ExitCode {
    let o = match parse_args() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("artemis-compare: {e}");
            return ExitCode::from(2);
        }
    };
    let contract = Contract::load();
    let p = Prometheus::new(&o.prometheus);
    let metrics: Vec<&Metric> = match &o.producer {
        Some(prod) => contract.produced_by(prod).collect(),
        None => contract.metrics.iter().collect(),
    };
    let known = report::load_known(include_str!("../../../contract/known-differences.json"));
    let mut reports: Vec<MetricReport> =
        metrics.iter().map(|m| compare_metric(&p, m, &o)).collect();
    if let Some(pattern) = &o.coverage {
        match coverage(&p, pattern, &o) {
            Ok(r) => reports.extend(r),
            Err(e) => {
                let mut r = MetricReport::named(pattern, "coverage");
                r.add(Finding::QueryFailed(e));
                reports.push(r);
            }
        }
    }
    reports.iter_mut().for_each(|r| r.apply_known(&known));
    let failed = reports.iter().any(MetricReport::failed);
    if o.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report::to_json(&o.baseline, &o.candidate, &reports))
                .unwrap()
        );
    } else {
        report::print_text(&o.baseline, &o.candidate, &reports);
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_has_a_relative_tolerance_and_an_absolute_floor() {
        assert!(close("x", 100.0, 104.0, 0.05));
        assert!(!close("x", 100.0, 106.0, 0.05));
        assert!(close("x", 0.0, 1e-9, 0.05));
        assert!(!close("x", 1.0, f64::NAN, 0.05));
        assert!(close("m_bytes", 17e6, 15.9e6, 0.05));
        assert!(!close("m_bytes", 170e6, 159e6, 0.05));
        assert!(close("n_bytes_total", 2690.0, 2977.0, 0.05));
    }

    #[test]
    fn keys_name_every_key_label_even_when_empty() {
        let mut l = Labels::new();
        l.insert("namespace".into(), "app".into());
        assert_eq!(
            key_of(&l, &["namespace".into(), "pod".into()]),
            "namespace=app,pod="
        );
    }

    #[test]
    fn selector_adds_the_matcher() {
        assert_eq!(selector("up", "c", ""), "up{cluster=\"c\"}");
        assert_eq!(
            selector("up", "c", "node=\"n\""),
            "up{cluster=\"c\",node=\"n\"}"
        );
    }
}
