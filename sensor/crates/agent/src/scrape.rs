//! Prometheus scraping of this node's pods that opt in with the
//! `prometheus.io/scrape: "true"` annotation (`port`, `path`, `scheme`
//! annotations as usual), with today's agent's labels and limits.

use crate::kube::Pod;
use crate::labels;
use crate::model::{Hist, Labels, Out, Summ};
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// Labels the agent sets on every sample, beside each target's own. A
/// scraped label that collides with either is kept as `exported_<name>`, as
/// Prometheus does; any other scraped label (Kubescape's or Tetragon's
/// `namespace` on a target that sets none) stays as it is.
const AGENT_LABELS: [&str; 2] = ["cluster", "node"];
const SAMPLE_LIMIT: usize = 5000;

pub struct Target {
    pub url: String,
    pub labels: Labels,
}

pub fn targets(pods: &[Pod]) -> Vec<Target> {
    let mut out = Vec::new();
    for pod in pods
        .iter()
        .filter(|p| p.phase == "Running" && !p.ip.is_empty())
    {
        let a = |k: &str| pod.annotations.get(&format!("prometheus.io/{k}")).cloned();
        if a("scrape").as_deref() != Some("true") {
            continue;
        }
        let scheme = a("scheme")
            .filter(|s| s == "https")
            .unwrap_or_else(|| "http".into());
        let path = a("path")
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "/metrics".into());
        let ports: Vec<u16> = match a("port").and_then(|p| p.parse().ok()) {
            Some(p) => vec![p],
            None => pod.ports.clone(),
        };
        for port in ports {
            out.push(Target {
                url: format!("{scheme}://{}:{port}{path}", pod.ip),
                labels: labels!(
                    "namespace" => pod.namespace,
                    "pod" => pod.name,
                    "service" => crate::podtags::service_name(pod, ""),
                    "component" => "application-exporter",
                ),
            });
        }
    }
    out
}

/// One sample of the text exposition format: name, labels, value.
pub type Sample = (String, Vec<(String, String)>, f64);

pub fn parse_line(line: &str) -> Option<Sample> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let name_end = line.find(|c: char| c == '{' || c.is_whitespace())?;
    let name = line[..name_end].to_string();
    let mut rest = &line[name_end..];
    let mut labels = Vec::new();
    if rest.starts_with('{') {
        let mut chars = rest[1..].char_indices().peekable();
        let mut key = String::new();
        let mut end = None;
        while let Some((i, c)) = chars.next() {
            match c {
                '}' => {
                    end = Some(i + 2);
                    break;
                }
                ',' | ' ' => {}
                '=' => {
                    if chars.next().map(|(_, c)| c) != Some('"') {
                        return None;
                    }
                    let mut value = String::new();
                    loop {
                        match chars.next()?.1 {
                            '\\' => match chars.next()?.1 {
                                'n' => value.push('\n'),
                                other => value.push(other),
                            },
                            '"' => break,
                            other => value.push(other),
                        }
                    }
                    labels.push((std::mem::take(&mut key), value));
                }
                other => key.push(other),
            }
        }
        rest = &rest[end?..];
    }
    let value = rest.split_whitespace().next()?;
    let value = match value {
        "+Inf" => f64::INFINITY,
        "-Inf" => f64::NEG_INFINITY,
        v => v.parse().ok()?,
    };
    Some((name, labels, value))
}

/// Label names repeat across cycles; interning keeps them bounded.
pub fn intern(name: String) -> &'static str {
    leak(name)
}

fn leak(name: String) -> &'static str {
    // Label names repeat across cycles; interning keeps this bounded.
    use std::collections::HashSet;
    use std::sync::Mutex;
    static NAMES: Mutex<Option<HashSet<&'static str>>> = Mutex::new(None);
    let mut guard = NAMES.lock().expect("label names");
    let set = guard.get_or_insert_with(HashSet::new);
    if let Some(s) = set.get(name.as_str()) {
        return s;
    }
    let s: &'static str = Box::leak(name.into_boxed_str());
    set.insert(s);
    s
}

/// `# TYPE name kind` lines.
pub fn types(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|l| l.strip_prefix("# TYPE "))
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            Some((f.next()?.to_string(), f.next()?.to_string()))
        })
        .collect()
}

/// Sends histograms and summaries with their own type (the hub's exporter
/// rejects a name that arrives as two types), everything else as gauges.
pub fn emit_typed(
    types: &HashMap<String, String>,
    samples: Vec<Sample>,
    relabel: impl Fn(Vec<(String, String)>) -> Labels,
    out: &mut Out,
) {
    let family_of = |name: &str| -> Option<(String, &str)> {
        for suffix in ["_bucket", "_sum", "_count", ""] {
            if let Some(base) = name.strip_suffix(suffix) {
                if let Some(kind) = types
                    .get(base)
                    .filter(|k| *k == "histogram" || *k == "summary")
                {
                    return Some((base.to_string(), kind.as_str()));
                }
            }
        }
        None
    };
    let mut hists: BTreeMap<(String, Vec<(String, String)>), Hist> = BTreeMap::new();
    let mut summs: BTreeMap<(String, Vec<(String, String)>), Summ> = BTreeMap::new();
    for (name, labels, value) in samples {
        let Some((base, kind)) = family_of(&name) else {
            out.gauge(name, relabel(labels), value);
            continue;
        };
        let special = if kind == "histogram" {
            "le"
        } else {
            "quantile"
        };
        let at = labels
            .iter()
            .find(|(k, _)| k == special)
            .and_then(|(_, v)| {
                if v == "+Inf" {
                    Some(f64::INFINITY)
                } else {
                    v.parse().ok()
                }
            });
        let rest: Vec<(String, String)> =
            labels.into_iter().filter(|(k, _)| k != special).collect();
        let key = (base, rest);
        if kind == "histogram" {
            let h = hists.entry(key).or_default();
            match (name.rsplit('_').next(), at) {
                (Some("bucket"), Some(le)) if le.is_finite() => h.buckets.push((le, value)),
                (Some("sum"), _) => h.sum = value,
                (Some("count"), _) => h.count = value,
                _ => {}
            }
        } else {
            let sm = summs.entry(key).or_default();
            match (name.rsplit('_').next(), at) {
                (Some("sum"), None) => sm.sum = value,
                (Some("count"), None) => sm.count = value,
                (_, Some(q)) => sm.quantiles.push((q, value)),
                _ => {}
            }
        }
    }
    for ((name, labels), mut h) in hists {
        h.buckets.sort_by(|a, b| a.0.total_cmp(&b.0));
        out.histogram(name, relabel(labels), h);
    }
    for ((name, labels), s) in summs {
        out.summary(name, relabel(labels), s);
    }
}

/// Scrapes one target into `out` and returns whether it was up.
pub fn scrape_one(agent: &ureq::Agent, t: &Target, out: &mut Out) -> bool {
    let started = Instant::now();
    let body = agent
        .get(&t.url)
        .set("Accept", "text/plain;version=0.0.4")
        .call()
        .map_err(|e| e.to_string())
        .and_then(|r| r.into_string().map_err(|e| e.to_string()));
    let mut up = 0.0;
    let mut scraped = 0usize;
    if let Ok(text) = body {
        let samples: Vec<_> = text.lines().filter_map(parse_line).collect();
        scraped = samples.len();
        if scraped <= SAMPLE_LIMIT {
            up = 1.0;
            let relabel = |scraped_labels: Vec<(String, String)>| -> Labels {
                let mut l = t.labels.clone();
                for (k, v) in scraped_labels {
                    let k = if AGENT_LABELS.contains(&k.as_str())
                        || t.labels.iter().any(|(n, _)| *n == k)
                    {
                        format!("exported_{k}")
                    } else {
                        k
                    };
                    l.push((leak(k), v));
                }
                l
            };
            emit_typed(&types(&text), samples, relabel, out);
        }
    }
    let kept = if up == 1.0 { scraped } else { 0 };
    out.gauge("up", t.labels.clone(), up);
    out.gauge(
        "scrape_duration_seconds",
        t.labels.clone(),
        started.elapsed().as_secs_f64(),
    );
    out.gauge("scrape_samples_scraped", t.labels.clone(), scraped as f64);
    out.gauge(
        "scrape_samples_post_metric_relabeling",
        t.labels.clone(),
        kept as f64,
    );
    out.gauge("scrape_series_added", t.labels.clone(), kept as f64);
    up == 1.0
}

pub fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .build()
}

pub fn collect(pods: &[Pod], out: &mut Out) {
    let agent = agent();
    for t in targets(pods) {
        scrape_one(&agent, &t, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposition_lines_parse_with_escapes() {
        let (n, l, v) =
            parse_line(r#"m_total{a="x",b="q\"uo\\te",c="",} 12.5 1700000000000"#).unwrap();
        assert_eq!((n.as_str(), v), ("m_total", 12.5));
        assert_eq!(
            l,
            vec![
                ("a".into(), "x".into()),
                ("b".into(), "q\"uo\\te".into()),
                ("c".into(), "".into())
            ]
        );
        assert_eq!(parse_line("up 1").unwrap().2, 1.0);
        assert_eq!(parse_line("x +Inf").unwrap().2, f64::INFINITY);
        assert!(parse_line("# HELP x y").is_none());
    }

    #[test]
    fn histograms_and_summaries_keep_their_type() {
        let text = "# TYPE h histogram\nh_bucket{le=\"1\",a=\"x\"} 2\nh_bucket{le=\"+Inf\",a=\"x\"} 5\nh_sum{a=\"x\"} 9\nh_count{a=\"x\"} 5\n# TYPE s summary\ns{quantile=\"0.5\"} 3\ns_sum 10\ns_count 4\ng 7\n";
        let samples: Vec<_> = text.lines().filter_map(parse_line).collect();
        let mut out = Out::default();
        emit_typed(
            &types(text),
            samples,
            |l| l.into_iter().map(|(k, v)| (leak(k), v)).collect(),
            &mut out,
        );
        let h = &out.families["h"].histograms[0].1;
        assert_eq!(
            (h.count, h.sum, h.buckets.clone()),
            (5.0, 9.0, vec![(1.0, 2.0)])
        );
        let s = &out.families["s"].summaries[0].1;
        assert_eq!(
            (s.count, s.sum, s.quantiles.clone()),
            (4.0, 10.0, vec![(0.5, 3.0)])
        );
        assert_eq!(out.families["g"].points[0].1, 7.0);
        assert!(!out.families.contains_key("h_bucket"));
    }

    #[test]
    fn only_running_annotated_pods_are_targets() {
        let mut p = Pod {
            namespace: "n".into(),
            name: "a".into(),
            ip: "10.0.0.2".into(),
            phase: "Running".into(),
            ports: vec![8080, 9090],
            ..Default::default()
        };
        assert!(targets(std::slice::from_ref(&p)).is_empty());
        p.annotations
            .insert("prometheus.io/scrape".into(), "true".into());
        assert_eq!(targets(std::slice::from_ref(&p)).len(), 2);
        p.annotations
            .insert("prometheus.io/port".into(), "18601".into());
        let t = targets(std::slice::from_ref(&p));
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].url, "http://10.0.0.2:18601/metrics");
    }
}
