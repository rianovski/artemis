//! The cluster component: one replica per cluster, for what only needs
//! saying once: Kubernetes object state and events (phase 2).

pub mod cron;
pub mod dbtls;
pub mod events;
pub mod kstate;
pub mod managed;
pub mod mobile;
pub mod mssql;
pub mod mysql;
pub mod postgres;
pub mod posture;
pub mod quantity;
pub mod redis;
pub mod rum;
pub mod sessions;
pub mod synthetics;

use crate::kube::Kube;
use crate::labels;
use crate::model::Out;
use crate::remote_write::Batch;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// One cycle: every resource kind, then events, each encoded and dropped
/// before the next is listed. A kind that fails to list is skipped this
/// cycle and reported in `artemis_sensor_list_success`. Returns the series count.
pub fn collect(
    kube: &Kube,
    enc: &mut Batch,
    out: &mut Out,
    timings: &mut Vec<(&'static str, std::time::Duration)>,
) -> usize {
    let t = Instant::now();
    let mut series = 0;
    // Pods per namespace, every namespace, so Artemis Insight can offer the
    // ones the cluster's choice leaves out. Names and counts only.
    let mut per_namespace: std::collections::BTreeMap<String, usize> = Default::default();
    // Each namespace's own project label (`crate::projects`), for Artemis Insight.
    let mut ns_projects: std::collections::BTreeMap<String, String> = Default::default();
    for (path, handler) in kstate::RESOURCES {
        let pods = path.ends_with("/pods");
        let namespaces = *path == "/api/v1/namespaces";
        let ok = match kube.list(path) {
            Ok(items) => {
                // In slices, so a big list (pods) never has all its series
                // in memory at once.
                for chunk in items.chunks(50) {
                    let parsed: Vec<serde_json::Value> = chunk
                        .iter()
                        .filter_map(|r| serde_json::from_str(r.get()).ok())
                        .inspect(|v: &serde_json::Value| {
                            if pods {
                                if let Some(ns) = v["metadata"]["namespace"].as_str() {
                                    *per_namespace.entry(ns.to_string()).or_default() += 1;
                                }
                            }
                            if namespaces {
                                if let (Some(ns), Some(p)) = (
                                    v["metadata"]["name"].as_str(),
                                    v["metadata"]["labels"][crate::projects::LABEL].as_str(),
                                ) {
                                    ns_projects.insert(ns.to_string(), p.to_string());
                                }
                            }
                        })
                        .filter(|v| !in_system_namespace(v))
                        .collect();
                    let mut part = Out::default();
                    kstate::emit_all(&mut part, *handler, &parsed);
                    series += part.series();
                    enc.add(part);
                }
                true
            }
            Err(e) => {
                crate::log::warn("listing failed", &[("path", path), ("err", &e)]);
                false
            }
        };
        out.gauge(
            "artemis_sensor_list_success",
            labels!("resource" => path.rsplit('/').next().unwrap_or(path)),
            if ok { 1.0 } else { 0.0 },
        );
    }
    emit_namespaces(out, &per_namespace, &ns_projects);
    timings.push(("kube_state", t.elapsed()));
    let t = Instant::now();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    match kube.list("/api/v1/events") {
        Ok(raw) => {
            let items: Vec<serde_json::Value> = raw
                .iter()
                .filter_map(|r| serde_json::from_str(r.get()).ok())
                .filter(|v| !in_system_namespace(v))
                .collect();
            drop(raw);
            let rows = events::fold(&items, now);
            drop(items);
            events::emit(&rows, true, out);
        }
        Err(e) => {
            crate::log::warn("listing events failed", &[("err", &e)]);
            events::emit(&[], false, out);
        }
    }
    timings.push(("events", t.elapsed()));
    series + out.series()
}

/// `artemis_cluster_namespace_pods`: pods per namespace with whether the
/// namespace is a system one, whether its data is sent now, and the project
/// its own label names ("" for none).
fn emit_namespaces(
    out: &mut Out,
    per_namespace: &std::collections::BTreeMap<String, usize>,
    projects: &std::collections::BTreeMap<String, String>,
) {
    for (ns, pods) in per_namespace {
        let system = crate::system::is_system(ns);
        out.gauge(
            "artemis_cluster_namespace_pods",
            labels!(
                "namespace" => ns.as_str(),
                "system" => if system { "true" } else { "false" },
                "sent" => if crate::system::sent(ns) { "true" } else { "false" },
                "project" => projects.get(ns).map(String::as_str).unwrap_or(""),
            ),
            *pods as f64,
        );
    }
}

/// An object or event in a system namespace: none of it is sent
/// (`crate::system`). Cluster-scoped objects (nodes, namespaces) are kept.
fn in_system_namespace(v: &serde_json::Value) -> bool {
    v["metadata"]["namespace"]
        .as_str()
        .is_some_and(|ns| !crate::system::sent(ns))
}

/// A fixed scrape target (an exporter beside the agent, a service), with the
/// labels today's agent gives it.
#[derive(Debug, serde::Deserialize, Clone)]
pub struct StaticTarget {
    pub url: String,
    #[serde(default)]
    pub labels: std::collections::BTreeMap<String, String>,
}

/// The integrations file (`/etc/artemis/integrations.json`): synthetic checks,
/// Redis instances, fixed scrape targets and the series to drop.
#[derive(Debug, serde::Deserialize, Default)]
pub struct IntegrationsConfig {
    #[serde(default)]
    pub synthetics: Option<synthetics::Config>,
    #[serde(default)]
    pub redis: Vec<redis::Instance>,
    #[serde(default)]
    pub postgres: Vec<postgres::Instance>,
    /// MySQL 8 instances (same fields as PostgreSQL's: name, DSN variable,
    /// namespace).
    #[serde(default)]
    pub mysql: Vec<postgres::Instance>,
    /// SQL Server instances (DSN in ADO form).
    #[serde(default)]
    pub mssql: Vec<postgres::Instance>,
    #[serde(default)]
    pub scrape: Vec<StaticTarget>,
    /// Browser RUM intake (today's `faro.receiver`).
    #[serde(default)]
    pub rum: Option<rum::Config>,
    /// Mobile apps' OTLP intake.
    #[serde(default)]
    pub mobile: Option<mobile::Config>,
    /// Metric names never sent (today's `prometheus.relabel "common"`).
    #[serde(default)]
    pub drop: String,
}

pub struct Integrations {
    pub project: String,
    pub cfg: IntegrationsConfig,
    drop: Option<regex::Regex>,
    pg_state: std::sync::Mutex<Vec<postgres::State>>,
    my_state: std::sync::Mutex<Vec<mysql::State>>,
    ms_state: std::sync::Mutex<Vec<mssql::State>>,
    /// Databases added in Artemis Insight (managed.rs).
    pub managed: managed::Shared,
}

impl Integrations {
    pub fn load(project: &str, path: &str) -> Integrations {
        let cfg: IntegrationsConfig = match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                crate::log::warn(
                    "integrations config is invalid",
                    &[("path", path), ("err", &e.to_string())],
                );
                IntegrationsConfig::default()
            }),
            Err(e) => {
                crate::log::info(
                    "no integrations file; integrations are off",
                    &[("path", path), ("err", &e.to_string())],
                );
                IntegrationsConfig::default()
            }
        };
        let drop = (!cfg.drop.is_empty())
            .then(|| regex::Regex::new(&format!("^(?:{})$", cfg.drop)).ok())
            .flatten();
        crate::log::info(
            "integrations",
            &[
                (
                    "synthetics",
                    &cfg.synthetics
                        .as_ref()
                        .map_or(0, |s| s.targets.len())
                        .to_string(),
                ),
                ("redis", &cfg.redis.len().to_string()),
                ("postgres", &cfg.postgres.len().to_string()),
                ("mysql", &cfg.mysql.len().to_string()),
                ("mssql", &cfg.mssql.len().to_string()),
                ("scrape", &cfg.scrape.len().to_string()),
            ],
        );
        let pg_state = std::sync::Mutex::new(
            cfg.postgres
                .iter()
                .map(|_| postgres::State::default())
                .collect(),
        );
        let my_state =
            std::sync::Mutex::new(cfg.mysql.iter().map(|_| mysql::State::default()).collect());
        let ms_state =
            std::sync::Mutex::new(cfg.mssql.iter().map(|_| mssql::State::default()).collect());
        Integrations {
            project: project.to_string(),
            cfg,
            drop,
            pg_state,
            my_state,
            ms_state,
            managed: Default::default(),
        }
    }

    pub fn collect(&self, out: &mut Out, timings: &mut Vec<(&'static str, std::time::Duration)>) {
        let mut part = Out::default();
        if let Some(c) = &self.cfg.synthetics {
            let t = Instant::now();
            synthetics::collect(c, &self.project, &mut part);
            timings.push(("synthetics", t.elapsed()));
        }
        let t = Instant::now();
        for r in &self.cfg.redis {
            redis::collect(r, &self.project, &mut part);
        }
        if !self.cfg.redis.is_empty() {
            timings.push(("redis", t.elapsed()));
        }
        let t = Instant::now();
        if let Ok(mut states) = self.pg_state.lock() {
            for (inst, state) in self.cfg.postgres.iter().zip(states.iter_mut()) {
                postgres::collect(inst, &self.project, state, &mut part);
            }
        }
        if !self.cfg.postgres.is_empty() {
            timings.push(("postgres", t.elapsed()));
        }
        let t = Instant::now();
        if let Ok(mut states) = self.my_state.lock() {
            for (inst, state) in self.cfg.mysql.iter().zip(states.iter_mut()) {
                mysql::collect(inst, &self.project, state, &mut part);
            }
        }
        if !self.cfg.mysql.is_empty() {
            timings.push(("mysql", t.elapsed()));
        }
        let t = Instant::now();
        if let Ok(mut states) = self.ms_state.lock() {
            for (inst, state) in self.cfg.mssql.iter().zip(states.iter_mut()) {
                mssql::collect(inst, &self.project, state, &mut part);
            }
        }
        if !self.cfg.mssql.is_empty() {
            timings.push(("mssql", t.elapsed()));
        }
        let t = Instant::now();
        if let Ok(mut entries) = self.managed.lock() {
            if !entries.is_empty() {
                for e in entries.iter_mut() {
                    let Some(inst) = e.inst.as_ref() else {
                        continue;
                    };
                    match &mut e.state {
                        managed::EngineState::Pg(s) => {
                            postgres::collect(inst, &self.project, s, &mut part)
                        }
                        managed::EngineState::My(s) => {
                            mysql::collect(inst, &self.project, s, &mut part)
                        }
                        managed::EngineState::Ms(s) => {
                            mssql::collect(inst, &self.project, s, &mut part)
                        }
                    }
                }
                timings.push(("managed-dbs", t.elapsed()));
            }
        }
        let t = Instant::now();
        for s in &self.cfg.scrape {
            let mut labels: crate::model::Labels = s
                .labels
                .iter()
                .map(|(k, v)| (crate::scrape::intern(k.clone()), v.clone()))
                .collect();
            labels.push(("project", self.project.clone()));
            crate::scrape::scrape_one(
                &crate::scrape::agent(),
                &crate::scrape::Target {
                    url: s.url.clone(),
                    labels,
                },
                &mut part,
            );
        }
        if !self.cfg.scrape.is_empty() {
            timings.push(("scrape", t.elapsed()));
        }
        if let Some(drop) = &self.drop {
            part.families.retain(|name, _| !drop.is_match(name));
        }
        for (name, family) in part.families {
            let into = out.families.entry(name).or_default();
            into.kind = into.kind.or(family.kind);
            into.points.extend(family.points);
            into.histograms.extend(family.histograms);
            into.summaries.extend(family.summaries);
        }
    }
}

/// The DSN without credentials or options: Alloy's `instance` label on DBM logs.
pub fn dsn_instance(dsn: &str) -> String {
    let Ok(cfg) = postgres::parse(dsn) else {
        return String::new();
    };
    let host = match cfg.get_hosts().first() {
        Some(::postgres::config::Host::Tcp(h)) => h.clone(),
        _ => String::new(),
    };
    let port = cfg.get_ports().first().copied().unwrap_or(5432);
    format!(
        "postgresql://{host}:{port}/{}",
        cfg.get_dbname().unwrap_or_default()
    )
}

type Pass<D> = fn(&postgres::Instance, &mut D) -> Result<(String, Vec<postgres::LogLine>), String>;

/// One thread per database instance for database monitoring logs: query
/// samples every 10 s, the rest on their own slower cadence. PostgreSQL and
/// MySQL write the same ops, shipped the same way.
pub fn start_dbm(
    pg: Vec<postgres::Instance>,
    my: Vec<postgres::Instance>,
    ms: Vec<postgres::Instance>,
    ids: (String, String, String),
    exporter: &DbmExporter,
) {
    for inst in pg {
        spawn_engine("postgres", inst, ids.clone(), exporter, None);
    }
    for inst in my {
        spawn_engine("mysql", inst, ids.clone(), exporter, None);
    }
    for inst in ms {
        spawn_engine("mssql", inst, ids.clone(), exporter, None);
    }
}

/// The DBM log exporter the instance threads share.
pub type DbmExporter = std::sync::Arc<std::sync::Mutex<crate::export::Exporter>>;

/// One DBM thread for an instance of `engine`; it ends once `stop` is set.
pub fn spawn_engine(
    engine: &str,
    inst: postgres::Instance,
    ids: (String, String, String),
    exporter: &DbmExporter,
    stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) {
    let dsn = inst.dsn();
    match engine {
        "postgres" => spawn_dbm(
            inst,
            dsn_instance(&dsn),
            ids,
            exporter,
            postgres::dbm_pass as Pass<postgres::Dbm>,
            stop,
        ),
        "mysql" => spawn_dbm(
            inst,
            mysql::dsn_instance(&dsn),
            ids,
            exporter,
            mysql::dbm_pass as Pass<mysql::Dbm>,
            stop,
        ),
        "mssql" => spawn_dbm(
            inst,
            mssql::dsn_instance(&dsn),
            ids,
            exporter,
            mssql::dbm_pass as Pass<mssql::Dbm>,
            stop,
        ),
        _ => {}
    }
}

/// How many lines one request carries: the log store refuses a request of more
/// than 4096 records whole, and a pass can send a thousand statements with
/// their tables.
const LINES_PER_REQUEST: usize = 1000;

fn requests(mut lines: Vec<postgres::LogLine>) -> Vec<Vec<postgres::LogLine>> {
    let mut out = Vec::new();
    while lines.len() > LINES_PER_REQUEST {
        let rest = lines.split_off(LINES_PER_REQUEST);
        out.push(std::mem::replace(&mut lines, rest));
    }
    if !lines.is_empty() {
        out.push(lines);
    }
    out
}

fn spawn_dbm<D: Default + 'static>(
    inst: postgres::Instance,
    instance_label: String,
    ids: (String, String, String),
    exporter: &DbmExporter,
    pass: Pass<D>,
    stop: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) {
    let exporter = std::sync::Arc::clone(exporter);
    let stopped = move || {
        stop.as_ref()
            .is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed))
    };
    let spawned = std::thread::Builder::new()
        .name(format!("dbm-{}", inst.instance))
        .spawn(move || {
            let mut d = D::default();
            while !stopped() {
                let t = Instant::now();
                match pass(&inst, &mut d) {
                    Ok((server_id, lines)) => {
                        for lines in requests(lines) {
                            let batch = postgres::streams(
                                &inst,
                                (&ids.0, &ids.1, &ids.2),
                                &server_id,
                                &instance_label,
                                lines,
                            );
                            let body = crate::export::gzip(&crate::otlp::encode_log_batch(
                                &batch,
                                crate::logs::now_ns(),
                            ));
                            if let Ok(mut e) = exporter.lock() {
                                if let Err(err) = e.post(&body) {
                                    crate::log::warn("sending DBM logs failed", &[("err", &err)]);
                                }
                            }
                        }
                    }
                    Err(err) => crate::log::warn(
                        "DBM pass failed",
                        &[("instance", &inst.instance), ("err", &err)],
                    ),
                }
                std::thread::sleep(std::time::Duration::from_secs(10).saturating_sub(t.elapsed()));
            }
        });
    if let Err(e) = spawned {
        crate::log::warn("starting DBM failed", &[("err", &e.to_string())]);
    }
}

#[cfg(test)]
mod dbm_tests {
    use super::{dsn_instance, postgres::LogLine, requests, LINES_PER_REQUEST};

    #[test]
    fn a_big_pass_goes_out_in_several_requests() {
        let lines = |n: usize| {
            (0..n)
                .map(|i| LogLine {
                    op: "query_association",
                    time_ns: i as u64,
                    line: String::new(),
                })
                .collect::<Vec<_>>()
        };
        assert!(requests(lines(0)).is_empty());
        assert_eq!(requests(lines(LINES_PER_REQUEST)).len(), 1);
        let sent = requests(lines(2 * LINES_PER_REQUEST + 1));
        assert_eq!(
            sent.iter().map(Vec::len).collect::<Vec<_>>(),
            [LINES_PER_REQUEST, LINES_PER_REQUEST, 1]
        );
        let order: Vec<u64> = sent.iter().flatten().map(|l| l.time_ns).collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn a_verified_dsn_names_its_instance() {
        for mode in ["verify-full", "verify-ca", "require"] {
            assert_eq!(
                dsn_instance(&format!(
                    "postgresql://u:p@db.example:5433/app?sslmode={mode}"
                )),
                "postgresql://db.example:5433/app",
                "{mode}"
            );
        }
    }
}

#[cfg(test)]
mod system_tests {
    use super::in_system_namespace;
    use serde_json::json;

    #[test]
    fn system_objects_and_events_are_left_out() {
        assert!(in_system_namespace(
            &json!({"metadata": {"namespace": "kube-system", "name": "coredns"}})
        ));
        assert!(in_system_namespace(
            &json!({"metadata": {"namespace": "cortex-xdr", "name": "x"}})
        ));
        assert!(!in_system_namespace(
            &json!({"metadata": {"namespace": "shop", "name": "api"}})
        ));
        // A node has no namespace and is kept.
        assert!(!in_system_namespace(
            &json!({"kind": "Node", "metadata": {"name": "n1"}})
        ));
    }
}
