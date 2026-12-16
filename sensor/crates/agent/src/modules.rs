//! Modules: the Go programs the agent runs beside it until phase 7 replaces
//! them (Tetragon for runtime security, the eBPF profiler, Beyla for APM).
//! Each runs as its own container with its own memory limit; the agent
//! configures and watches them:
//!
//! - it reads each module's own metrics, under today's `component` label,
//!   and reports `artemis_sensor_module_up{module}`;
//! - it gives the profiler its targets (this node's containers, named as
//!   logs and traces name them), so the profiler needs no Kubernetes access;
//! - it reads Tetragon's events itself (`logs.rs`), as today's log pipeline
//!   did.
//!
//! `ARTEMIS_MODULES` lists them as `name=host:port`, the address of the
//! module's metrics: `security=127.0.0.1:19112,profiling=127.0.0.1:19347`.

use crate::kube::Pod;
use crate::labels;
use crate::model::Out;
use crate::podtags::{service_name, Defaults};
use crate::scrape::{scrape_one, Target};
use std::path::{Path, PathBuf};

pub struct Module {
    pub name: String,
    target: Target,
}

/// Today's `component` label for each module's own metrics.
fn component(name: &str) -> &'static str {
    match name {
        "security" => "tetragon",
        "profiling" => "pyroscope-profiler",
        "apm" => "apm",
        _ => "module",
    }
}

pub fn parse(spec: &str) -> Vec<Module> {
    spec.split(',')
        .filter_map(|m| m.trim().split_once('='))
        .filter(|(n, a)| !n.is_empty() && !a.is_empty())
        .map(|(name, addr)| Module {
            name: name.to_string(),
            target: Target {
                url: format!("http://{addr}/metrics"),
                labels: labels!("component" => component(name)),
            },
        })
        .collect()
}

/// `runtime_free`: see `merge`.
pub fn collect(modules: &[Module], runtime_free: bool, out: &mut Out) {
    if modules.is_empty() {
        return;
    }
    let agent = crate::scrape::agent();
    for m in modules {
        let mut part = Out::default();
        let up = scrape_one(&agent, &m.target, &mut part);
        merge(part, runtime_free, out);
        out.gauge(
            "artemis_sensor_module_up",
            labels!("module" => m.name),
            if up { 1.0 } else { 0.0 },
        );
    }
}

/// Adds one module's samples to the cycle's. `runtime_free` leaves out what
/// today's VM package drops from its scrapes: Go runtime and process series,
/// and histogram buckets.
fn merge(part: Out, runtime_free: bool, out: &mut Out) {
    for (name, family) in part.families {
        if runtime_free
            && (name.starts_with("go_")
                || name.starts_with("process_")
                || name.starts_with("promhttp_"))
        {
            continue;
        }
        if runtime_free && !family.histograms.is_empty() {
            // Buckets dropped, `_count` and `_sum` kept.
            for (labels, h) in family.histograms {
                out.gauge(format!("{name}_count"), labels.clone(), h.count);
                out.gauge(format!("{name}_sum"), labels, h.sum);
            }
            continue;
        }
        let into = out.families.entry(name).or_default();
        into.kind = into.kind.or(family.kind);
        into.points.extend(family.points);
        into.histograms.extend(family.histograms);
        into.summaries.extend(family.summaries);
    }
}

/// The profiler's targets in file discovery's format: one per container of
/// this node's pods, by container ID, with the labels profiles carry today.
pub fn profile_targets(pods: &[Pod], defaults: &Defaults) -> String {
    let mut groups = Vec::new();
    for pod in pods
        .iter()
        .filter(|p| p.phase != "Succeeded" && p.phase != "Failed")
    {
        let label = |k: &str| pod.labels.get(k).cloned().unwrap_or_default();
        let or = |v: String, d: &str| if v.is_empty() { d.to_string() } else { v };
        for (id, container) in &pod.containers {
            groups.push(serde_json::json!({
                "targets": [id],
                "labels": {
                    "__container_id__": id,
                    "service_name": service_name(pod, container),
                    "namespace": pod.namespace,
                    "pod": pod.name,
                    "container": container,
                    "project": crate::projects::of_pod(pod, &defaults.project),
                    "env": or(label("artemis.example.com/env"), &defaults.env),
                    "version": label("artemis.example.com/version"),
                },
            }));
        }
    }
    serde_json::Value::Array(groups).to_string()
}

/// Writes the profiler's targets when they change, atomically.
pub struct TargetsFile {
    path: PathBuf,
    last: String,
}

impl TargetsFile {
    pub fn new(path: &Path) -> TargetsFile {
        TargetsFile {
            path: path.to_path_buf(),
            last: String::new(),
        }
    }

    pub fn write(&mut self, content: String) {
        if content == self.last {
            return;
        }
        let tmp = self.path.with_extension("tmp");
        match std::fs::write(&tmp, &content).and_then(|_| std::fs::rename(&tmp, &self.path)) {
            Ok(()) => self.last = content,
            Err(e) => crate::log::warn(
                "writing the profiler's targets failed",
                &[("err", &e.to_string())],
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vm_keeps_histogram_count_and_sum_only() {
        let mut out = Out::default();
        let h = crate::model::Hist {
            count: 3.0,
            sum: 1.5,
            buckets: vec![(1.0, 2.0)],
        };
        let mut part = Out::default();
        part.histogram("lat", labels!("op" => "1"), h);
        part.gauge("go_goroutines", labels!(), 9.0);
        merge(part, true, &mut out);
        let names: Vec<&String> = out.families.keys().collect();
        assert_eq!(names, ["lat_count", "lat_sum"]);
        let mut kept = Out::default();
        let mut part = Out::default();
        part.histogram(
            "lat",
            labels!(),
            crate::model::Hist {
                count: 1.0,
                sum: 1.0,
                buckets: vec![],
            },
        );
        merge(part, false, &mut kept);
        assert_eq!(kept.families["lat"].histograms.len(), 1);
    }

    #[test]
    fn modules_parse_with_todays_components() {
        let m = parse("security=127.0.0.1:29112, profiling=127.0.0.1:29347,bad,=x");
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].target.url, "http://127.0.0.1:29112/metrics");
        assert_eq!(m[0].target.labels, labels!("component" => "tetragon"));
        assert_eq!(m[1].name, "profiling");
        assert!(parse("").is_empty());
    }

    #[test]
    fn profile_targets_name_containers_like_logs() {
        let mut pod = Pod {
            namespace: "artemis-demo".into(),
            name: "orders-66676bcc6b-x2x9q".into(),
            phase: "Running".into(),
            owners: vec![("ReplicaSet".into(), "orders-66676bcc6b".into())],
            ..Default::default()
        };
        pod.containers.insert("abc123".into(), "app".into());
        pod.labels
            .insert("artemis.example.com/env".into(), "staging".into());
        let done = Pod {
            phase: "Succeeded".into(),
            ..pod.clone()
        };
        let d = Defaults {
            project: "lab-platform".into(),
            env: "lab".into(),
        };
        let v: serde_json::Value =
            serde_json::from_str(&profile_targets(&[pod, done], &d)).unwrap();
        assert_eq!(v.as_array().unwrap().len(), 1);
        let l = &v[0]["labels"];
        assert_eq!(l["__container_id__"], "abc123");
        assert_eq!(l["service_name"], "orders");
        assert_eq!(l["project"], "lab-platform");
        assert_eq!(l["env"], "staging");
        assert_eq!(l["version"], "");
    }
}
