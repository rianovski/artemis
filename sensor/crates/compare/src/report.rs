use artemis_contract::Metric;

/// One entry of contract/known-differences.json.
pub struct Known {
    pub metric: regex::Regex,
    pub key_contains: String,
    pub short: String,
}

pub fn load_known(json: &str) -> Vec<Known> {
    let v: serde_json::Value = serde_json::from_str(json).expect("known-differences.json is valid");
    v["differences"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| Known {
            metric: regex::Regex::new(&format!(
                "^(?:{})$",
                d["metric"].as_str().unwrap_or_default()
            ))
            .expect("valid metric pattern"),
            key_contains: d["key_contains"].as_str().unwrap_or_default().to_string(),
            short: d["reason"]
                .as_str()
                .unwrap_or_default()
                .split(". ")
                .next()
                .unwrap_or_default()
                .to_string(),
        })
        .collect()
}
use serde_json::json;

/// One thing the compare tool found about a metric. Everything except
/// `GroupExtra` and `AbsentOnBoth` fails the gate.
#[derive(Debug)]
pub enum Finding {
    Missing,
    AbsentOnBoth,
    MissingLabel(String),
    GroupMissing(String),
    GroupExtra(String),
    ValueDiffers {
        key: String,
        baseline: f64,
        candidate: f64,
    },
    QueryFailed(String),
    /// A difference listed in contract/known-differences.json.
    Known(String),
}

impl Finding {
    fn fails(&self) -> bool {
        !matches!(
            self,
            Finding::GroupExtra(_) | Finding::AbsentOnBoth | Finding::Known(_)
        )
    }

    fn text(&self) -> String {
        match self {
            Finding::Missing => "missing on the candidate".into(),
            Finding::AbsentOnBoth => "no data on either side".into(),
            Finding::MissingLabel(l) => format!("label {l}"),
            Finding::GroupMissing(k) => format!("group missing: {k}"),
            Finding::GroupExtra(k) => format!("extra group: {k}"),
            Finding::ValueDiffers {
                key,
                baseline,
                candidate,
            } => format!("value {key}: {baseline} vs {candidate}"),
            Finding::QueryFailed(e) => format!("query failed: {e}"),
            Finding::Known(e) => format!("known: {e}"),
        }
    }
}

pub struct MetricReport {
    pub name: String,
    pub producer: String,
    pub baseline_groups: usize,
    pub candidate_groups: usize,
    pub findings: Vec<Finding>,
}

impl MetricReport {
    pub fn new(m: &Metric) -> Self {
        Self::named(&m.name, &m.producer)
    }

    pub fn named(name: &str, producer: &str) -> Self {
        MetricReport {
            name: name.to_string(),
            producer: producer.to_string(),
            baseline_groups: 0,
            candidate_groups: 0,
            findings: Vec::new(),
        }
    }

    /// The finding's key (the label group it is about), if it has one.
    fn key_of(f: &Finding) -> &str {
        match f {
            Finding::GroupMissing(k) | Finding::GroupExtra(k) | Finding::MissingLabel(k) => k,
            Finding::ValueDiffers { key, .. } => key,
            _ => "",
        }
    }

    /// Turns findings a known difference explains into notes.
    pub fn apply_known(&mut self, known: &[Known]) {
        let name = self.name.clone();
        for f in self.findings.iter_mut() {
            if !f.fails() {
                continue;
            }
            let key = Self::key_of(f).to_string();
            if let Some(k) = known
                .iter()
                .find(|k| k.metric.is_match(&name) && key.contains(&k.key_contains))
            {
                *f = Finding::Known(format!("{} ({})", f.text(), k.short));
            }
        }
    }

    pub fn add(&mut self, f: Finding) {
        self.findings.push(f);
    }

    pub fn failed(&self) -> bool {
        self.findings.iter().any(Finding::fails)
    }
}

const SHOWN: usize = 5;

pub fn print_text(baseline: &str, candidate: &str, reports: &[MetricReport]) {
    println!("baseline {baseline} · candidate {candidate}");
    let failed = reports.iter().filter(|r| r.failed()).count();
    for r in reports {
        let status = if r.failed() {
            "FAIL"
        } else if r.findings.is_empty() {
            "ok  "
        } else {
            "note"
        };
        println!(
            "{status} {:<14} {:<55} groups {}/{}",
            r.producer, r.name, r.baseline_groups, r.candidate_groups
        );
        for f in r.findings.iter().take(SHOWN) {
            println!("       {}", f.text());
        }
        if r.findings.len() > SHOWN {
            println!("       … {} more", r.findings.len() - SHOWN);
        }
    }
    println!("{} metrics, {} failed", reports.len(), failed);
}

pub fn to_json(baseline: &str, candidate: &str, reports: &[MetricReport]) -> serde_json::Value {
    json!({
        "baseline": baseline,
        "candidate": candidate,
        "failed": reports.iter().filter(|r| r.failed()).count(),
        "metrics": reports.iter().map(|r| json!({
            "name": r.name, "producer": r.producer, "failed": r.failed(),
            "baseline_groups": r.baseline_groups, "candidate_groups": r.candidate_groups,
            "findings": r.findings.iter().map(Finding::text).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flow_replacements_cannot_pass_under_the_old_scrape_exception() {
        let known = load_known(include_str!("../../../contract/known-differences.json"));
        let mut report = MetricReport::named("unified_pixie_conn_requests_30s", "node:flows");
        report.add(Finding::Missing);
        report.add(Finding::GroupMissing("src_pod=app/orders-1".into()));
        report.add(Finding::ValueDiffers {
            key: "src_pod=app/orders-1".into(),
            baseline: 1.0,
            candidate: 100.0,
        });
        report.apply_known(&known);
        assert!(report.failed());
        assert!(report.findings.iter().all(Finding::fails));
    }
}
