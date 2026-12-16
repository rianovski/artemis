//! Rule evaluator (`artemis-metrics --ruler`): reads Prometheus/vmalert rule
//! files, evaluates each group on its interval through a querier and writes
//! the results to the distributors with remote write 1.0. Alerts produce the
//! `ALERTS` and `ALERTS_FOR_STATE` series vmalert wrote; there is no notifier.
//! Annotations are accepted and ignored.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use artemis_protocol::remote_write::{Label, Sample, TimeSeries, WriteRequest};
use serde::Deserialize;

type Error = Box<dyn std::error::Error + Send + Sync>;
type Labels = BTreeMap<String, String>;

/// Series per remote-write request; the distributor refuses more than 100k.
const MAX_SERIES_PER_WRITE: usize = 20_000;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RulerConfig {
    pub listen: std::net::SocketAddr,
    /// Querier base URL; `/api/v1/query` is appended.
    pub query_url: String,
    /// Full remote-write URLs, tried in turn.
    pub write_urls: Vec<String>,
    pub read_token_file: Option<PathBuf>,
    pub write_token_file: Option<PathBuf>,
    /// Directories whose `*.yml`/`*.yaml` files hold rule groups.
    pub rule_dirs: Vec<PathBuf>,
    #[serde(default = "default_interval")]
    pub default_interval_secs: u64,
    #[serde(default = "default_timeout")]
    pub query_timeout_secs: u64,
    #[serde(default = "default_reload")]
    pub reload_secs: u64,
}

fn default_interval() -> u64 {
    30
}
fn default_timeout() -> u64 {
    30
}
fn default_reload() -> u64 {
    30
}

impl RulerConfig {
    pub fn load(path: &Path) -> Result<Self, Error> {
        let config: Self = toml::from_str(&std::fs::read_to_string(path)?)?;
        if config.write_urls.is_empty() {
            return Err("write_urls is empty".into());
        }
        if config.rule_dirs.is_empty() {
            return Err("rule_dirs is empty".into());
        }
        if config.default_interval_secs == 0 || config.query_timeout_secs == 0 {
            return Err("intervals must be positive".into());
        }
        Ok(config)
    }
}

#[derive(Debug, Deserialize)]
struct RuleFile {
    #[serde(default)]
    groups: Vec<GroupDef>,
}

#[derive(Clone, Debug, Deserialize)]
struct GroupDef {
    name: String,
    interval: Option<String>,
    #[serde(default)]
    labels: Labels,
    #[serde(default)]
    rules: Vec<RuleDef>,
}

#[derive(Clone, Debug, Deserialize)]
struct RuleDef {
    record: Option<String>,
    alert: Option<String>,
    expr: String,
    #[serde(rename = "for")]
    for_: Option<String>,
    #[serde(default)]
    labels: Labels,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    name: String,
    interval: Duration,
    rules: Vec<Rule>,
}

#[derive(Clone, Debug, PartialEq)]
struct Rule {
    kind: Kind,
    expr: String,
    labels: Labels,
}

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Record(String),
    Alert { name: String, hold: Duration },
}

pub fn parse_duration(source: &str) -> Result<Duration, Error> {
    let mut total = 0u64;
    let mut rest = source.trim();
    if rest.is_empty() {
        return Err("empty duration".into());
    }
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if digits == 0 {
            return Err(format!("invalid duration {source:?}").into());
        }
        let value: u64 = rest[..digits].parse()?;
        rest = &rest[digits..];
        let unit = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let millis = match &rest[..unit] {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => 86_400_000,
            "w" => 604_800_000,
            _ => return Err(format!("invalid duration {source:?}").into()),
        };
        rest = &rest[unit..];
        total = value
            .checked_mul(millis)
            .and_then(|v| total.checked_add(v))
            .ok_or("duration overflows")?;
    }
    Ok(Duration::from_millis(total))
}

/// Loads every rule group in the configured directories, sorted by file name.
pub fn load_groups(config: &RulerConfig) -> Result<Vec<Group>, Error> {
    let mut files = Vec::new();
    for dir in &config.rule_dirs {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            // Kubernetes mounts ConfigMap keys as symlinks next to `..data`.
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') {
                continue;
            }
            if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("yml" | "yaml")
            ) {
                files.push(path);
            }
        }
    }
    files.sort();
    let mut groups = Vec::new();
    let mut names = std::collections::HashSet::new();
    for path in files {
        let file: RuleFile = serde_yaml::from_str(&std::fs::read_to_string(&path)?)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        for def in file.groups {
            if !names.insert(def.name.clone()) {
                return Err(format!("{}: duplicate group {}", path.display(), def.name).into());
            }
            let interval = match &def.interval {
                Some(s) => parse_duration(s)?,
                None => Duration::from_secs(config.default_interval_secs),
            };
            if interval < Duration::from_secs(1) {
                return Err(format!("group {}: interval below 1s", def.name).into());
            }
            let mut rules = Vec::new();
            for rule in def.rules {
                crate::query::parse(&rule.expr)
                    .map_err(|e| format!("group {}: {:?}: {e}", def.name, rule.expr))?;
                let mut labels = def.labels.clone();
                labels.extend(rule.labels);
                let kind = match (rule.record, rule.alert) {
                    (Some(record), None) => Kind::Record(record),
                    (None, Some(name)) => Kind::Alert {
                        name,
                        hold: match &rule.for_ {
                            Some(s) => parse_duration(s)?,
                            None => Duration::ZERO,
                        },
                    },
                    _ => {
                        return Err(format!(
                            "group {}: a rule needs exactly one of record or alert",
                            def.name
                        )
                        .into());
                    }
                };
                rules.push(Rule {
                    kind,
                    expr: rule.expr,
                    labels,
                });
            }
            groups.push(Group {
                name: def.name,
                interval,
                rules,
            });
        }
    }
    Ok(groups)
}

#[derive(Default)]
struct Counters {
    evaluations: AtomicU64,
    evaluation_failures: AtomicU64,
    writes: AtomicU64,
    write_failures: AtomicU64,
    samples_written: AtomicU64,
    groups: AtomicU64,
    reloads: AtomicU64,
    reload_failures: AtomicU64,
}

/// Active alerts by (group, alert name) → labels → active-since (unix secs).
type AlertState = HashMap<(String, String), HashMap<Labels, i64>>;

struct Ruler {
    config: RulerConfig,
    http: reqwest::Client,
    read_token: Option<String>,
    write_token: Option<String>,
    counters: Counters,
    alerts: Mutex<AlertState>,
    next_write: AtomicU64,
}

fn read_token(path: &Option<PathBuf>) -> Result<Option<String>, Error> {
    match path {
        Some(path) => Ok(Some(std::fs::read_to_string(path)?.trim().to_owned())),
        None => Ok(None),
    }
}

pub fn check(path: &Path) -> Result<usize, Error> {
    let config = RulerConfig::load(path)?;
    Ok(load_groups(&config)?.len())
}

pub fn run(path: &Path) -> Result<(), Error> {
    let config = RulerConfig::load(path)?;
    tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::INFO)
        .try_init()
        .map_err(|_| "could not initialize logging")?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(serve(config))
}

async fn serve(config: RulerConfig) -> Result<(), Error> {
    let ruler = Arc::new(Ruler {
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(config.query_timeout_secs))
            .build()?,
        read_token: read_token(&config.read_token_file)?,
        write_token: read_token(&config.write_token_file)?,
        counters: Counters::default(),
        alerts: Mutex::new(HashMap::new()),
        next_write: AtomicU64::new(0),
        config,
    });
    let listener = tokio::net::TcpListener::bind(ruler.config.listen).await?;
    let router = {
        let ruler = ruler.clone();
        axum::Router::new()
            .route("/health", axum::routing::get(|| async { "ok" }))
            .route("/-/healthy", axum::routing::get(|| async { "ok" }))
            .route(
                "/metrics",
                axum::routing::get(move || {
                    let ruler = ruler.clone();
                    async move { ruler.exposition() }
                }),
            )
    };
    tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, router).await {
            tracing::error!(%error, "ruler http server stopped");
        }
    });
    let mut current: Vec<Group> = Vec::new();
    let mut tasks: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        match load_groups(&ruler.config) {
            Ok(groups) if groups != current => {
                ruler.counters.reloads.fetch_add(1, Ordering::Relaxed);
                for task in tasks.drain(..) {
                    task.abort();
                }
                // Forget alerts of rules that no longer exist.
                {
                    let keep: std::collections::HashSet<(String, String)> = groups
                        .iter()
                        .flat_map(|g| {
                            g.rules.iter().filter_map(|r| match &r.kind {
                                Kind::Alert { name, .. } => Some((g.name.clone(), name.clone())),
                                Kind::Record(_) => None,
                            })
                        })
                        .collect();
                    ruler
                        .alerts
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .retain(|k, _| keep.contains(k));
                }
                tracing::info!(
                    groups = groups.len(),
                    rules = groups.iter().map(|g| g.rules.len()).sum::<usize>(),
                    "rules loaded"
                );
                ruler
                    .counters
                    .groups
                    .store(groups.len() as u64, Ordering::Relaxed);
                for group in &groups {
                    let ruler = ruler.clone();
                    let group = group.clone();
                    tasks.push(tokio::spawn(async move { ruler.run_group(group).await }));
                }
                current = groups;
            }
            Ok(_) => (),
            Err(error) => {
                ruler
                    .counters
                    .reload_failures
                    .fetch_add(1, Ordering::Relaxed);
                tracing::error!(%error, "rule reload failed; keeping the loaded rules");
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(ruler.config.reload_secs)) => (),
            _ = terminate.recv() => break,
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    for task in tasks {
        task.abort();
    }
    Ok(())
}

fn unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

impl Ruler {
    async fn run_group(&self, group: Group) {
        let step = group.interval.as_millis() as i64;
        loop {
            // Evaluate at interval-aligned times, like successive ticks of
            // one clock, so restarts do not shift the series' timestamps.
            let now = unix_millis();
            let next = (now / step + 1) * step;
            tokio::time::sleep(Duration::from_millis((next - now) as u64)).await;
            let started = std::time::Instant::now();
            let mut series = Vec::new();
            for rule in &group.rules {
                self.counters.evaluations.fetch_add(1, Ordering::Relaxed);
                match self.evaluate(&group.name, rule, next).await {
                    Ok(mut out) => series.append(&mut out),
                    Err(error) => {
                        self.counters
                            .evaluation_failures
                            .fetch_add(1, Ordering::Relaxed);
                        tracing::warn!(group = %group.name, expr = %rule.expr, %error, "rule evaluation failed");
                    }
                }
            }
            let samples = series.len();
            if let Err(error) = self.write(series).await {
                tracing::error!(group = %group.name, %error, samples, "rule results not written");
            }
            let elapsed = started.elapsed();
            if elapsed > group.interval {
                tracing::warn!(group = %group.name, elapsed_ms = elapsed.as_millis() as u64, "group evaluation took longer than its interval");
            }
        }
    }

    async fn query(&self, expr: &str, at_ms: i64) -> Result<Vec<(Labels, f64)>, Error> {
        let url = format!(
            "{}/api/v1/query",
            self.config.query_url.trim_end_matches('/')
        );
        let time = format!("{}.{:03}", at_ms / 1000, at_ms % 1000);
        let mut request = self
            .http
            .get(url)
            .query(&[("query", expr), ("time", &time)]);
        if let Some(token) = &self.read_token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await?;
        let status = response.status();
        let body = response.bytes().await?;
        if !status.is_success() {
            let text = String::from_utf8_lossy(&body[..body.len().min(300)]).into_owned();
            return Err(format!("querier answered {status}: {text}").into());
        }
        parse_query_response(&body)
    }

    async fn evaluate(
        &self,
        group: &str,
        rule: &Rule,
        at_ms: i64,
    ) -> Result<Vec<TimeSeries>, Error> {
        let result = self.query(&rule.expr, at_ms).await?;
        match &rule.kind {
            Kind::Record(name) => {
                let mut seen = std::collections::HashSet::new();
                let mut out = Vec::with_capacity(result.len());
                for (mut labels, value) in result {
                    labels.insert("__name__".into(), name.clone());
                    labels.extend(rule.labels.iter().map(|(k, v)| (k.clone(), v.clone())));
                    if !seen.insert(labels.clone()) {
                        return Err("result has duplicate series after applying rule labels".into());
                    }
                    out.push(series(&labels, value, at_ms));
                }
                Ok(out)
            }
            Kind::Alert { name, hold } => {
                let key = (group.to_owned(), name.clone());
                let at_secs = at_ms.div_euclid(1000);
                let mut active = Vec::new();
                for (mut labels, _) in result {
                    labels.remove("__name__");
                    labels.extend(rule.labels.iter().map(|(k, v)| (k.clone(), v.clone())));
                    labels.insert("alertname".into(), name.clone());
                    labels.insert("alertgroup".into(), group.to_owned());
                    active.push(labels);
                }
                let restore = !self
                    .alerts
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .contains_key(&key);
                // After a restart, alerts that were pending or firing keep
                // their start time from the ALERTS_FOR_STATE series written
                // within the querier's lookback.
                let restored: HashMap<Labels, i64> = if restore && !hold.is_zero() {
                    let selector = format!(
                        "ALERTS_FOR_STATE{{alertname={},alertgroup={}}}",
                        quote(name),
                        quote(group)
                    );
                    match self.query(&selector, at_ms).await {
                        Ok(rows) => rows
                            .into_iter()
                            .filter(|(_, v)| v.is_finite())
                            .map(|(mut l, v)| {
                                l.remove("__name__");
                                (l, v as i64)
                            })
                            .collect(),
                        Err(error) => {
                            tracing::warn!(alert = %name, %error, "alert state not restored");
                            HashMap::new()
                        }
                    }
                } else {
                    HashMap::new()
                };
                let mut alerts = self.alerts.lock().unwrap_or_else(|p| p.into_inner());
                let state = alerts.entry(key).or_default();
                let mut next = HashMap::with_capacity(active.len());
                let mut out = Vec::with_capacity(active.len() * 2);
                for labels in active {
                    let since = state
                        .get(&labels)
                        .or_else(|| restored.get(&labels))
                        .copied()
                        .filter(|s| *s <= at_secs)
                        .unwrap_or(at_secs);
                    let firing = at_secs - since >= hold.as_secs() as i64;
                    let mut alert = labels.clone();
                    alert.insert("__name__".into(), "ALERTS".into());
                    alert.insert(
                        "alertstate".into(),
                        if firing { "firing" } else { "pending" }.into(),
                    );
                    out.push(series(&alert, 1.0, at_ms));
                    let mut for_state = labels.clone();
                    for_state.insert("__name__".into(), "ALERTS_FOR_STATE".into());
                    out.push(series(&for_state, since as f64, at_ms));
                    next.insert(labels, since);
                }
                *state = next;
                Ok(out)
            }
        }
    }

    async fn write(&self, series: Vec<TimeSeries>) -> Result<(), Error> {
        for chunk in series.chunks(MAX_SERIES_PER_WRITE) {
            let body = write_body(chunk)?;
            let mut last = None;
            let urls = &self.config.write_urls;
            for attempt in 0..urls.len().max(3) {
                let index = self.next_write.fetch_add(1, Ordering::Relaxed) as usize % urls.len();
                let mut request = self
                    .http
                    .post(&urls[index])
                    .header("Content-Encoding", "snappy")
                    .header("Content-Type", "application/x-protobuf")
                    .header("X-Prometheus-Remote-Write-Version", "0.1.0")
                    .body(body.clone());
                if let Some(token) = &self.write_token {
                    request = request.bearer_auth(token);
                }
                match request.send().await {
                    Ok(response) if response.status().is_success() => {
                        last = None;
                        break;
                    }
                    Ok(response) => {
                        let status = response.status();
                        let text = response.text().await.unwrap_or_default();
                        last = Some(format!(
                            "{} answered {status}: {}",
                            urls[index],
                            &text[..text.len().min(300)]
                        ));
                        if status.is_client_error() && status.as_u16() != 429 {
                            break;
                        }
                    }
                    Err(error) => last = Some(format!("{}: {error}", urls[index])),
                }
                tokio::time::sleep(Duration::from_millis(500 * (attempt as u64 + 1))).await;
            }
            self.counters.writes.fetch_add(1, Ordering::Relaxed);
            if let Some(error) = last {
                self.counters.write_failures.fetch_add(1, Ordering::Relaxed);
                return Err(error.into());
            }
            self.counters
                .samples_written
                .fetch_add(chunk.len() as u64, Ordering::Relaxed);
        }
        Ok(())
    }

    fn exposition(&self) -> String {
        let c = &self.counters;
        let mut out = String::new();
        for (name, kind, value) in [
            ("artemis_ruler_evaluations_total", "counter", &c.evaluations),
            (
                "artemis_ruler_evaluation_failures_total",
                "counter",
                &c.evaluation_failures,
            ),
            ("artemis_ruler_writes_total", "counter", &c.writes),
            (
                "artemis_ruler_write_failures_total",
                "counter",
                &c.write_failures,
            ),
            (
                "artemis_ruler_samples_written_total",
                "counter",
                &c.samples_written,
            ),
            ("artemis_ruler_reloads_total", "counter", &c.reloads),
            (
                "artemis_ruler_reload_failures_total",
                "counter",
                &c.reload_failures,
            ),
            ("artemis_ruler_groups", "gauge", &c.groups),
        ] {
            out.push_str(&format!(
                "# TYPE {name} {kind}\n{name} {}\n",
                value.load(Ordering::Relaxed)
            ));
        }
        out
    }
}

/// Snappy-compressed remote write 1.0 body (`encode` compresses).
fn write_body(chunk: &[TimeSeries]) -> Result<Vec<u8>, Error> {
    Ok(artemis_protocol::remote_write::encode(&WriteRequest {
        timeseries: chunk.to_vec(),
        metadata: Vec::new(),
    })?)
}

fn quote(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn series(labels: &Labels, value: f64, at_ms: i64) -> TimeSeries {
    TimeSeries {
        labels: labels
            .iter()
            .map(|(name, value)| Label {
                name: name.clone(),
                value: value.clone(),
            })
            .collect(),
        samples: vec![Sample {
            value: Some(value),
            timestamp: at_ms,
        }],
        exemplars: Vec::new(),
        histograms: Vec::new(),
    }
}

fn parse_value(value: &serde_json::Value) -> Result<f64, Error> {
    let text = value
        .get(1)
        .and_then(|v| v.as_str())
        .ok_or("sample value is not a string")?;
    Ok(match text {
        "NaN" => f64::NAN,
        "+Inf" | "Inf" => f64::INFINITY,
        "-Inf" => f64::NEG_INFINITY,
        other => other.parse()?,
    })
}

fn parse_query_response(body: &[u8]) -> Result<Vec<(Labels, f64)>, Error> {
    let doc: serde_json::Value = serde_json::from_slice(body)?;
    if doc.get("status").and_then(|s| s.as_str()) != Some("success") {
        return Err(format!(
            "query failed: {}",
            doc.get("error").unwrap_or(&serde_json::Value::Null)
        )
        .into());
    }
    let data = doc.get("data").ok_or("response has no data")?;
    let result = data.get("result").ok_or("response has no result")?;
    match data.get("resultType").and_then(|t| t.as_str()) {
        Some("vector") => result
            .as_array()
            .ok_or("vector result is not an array")?
            .iter()
            .map(|row| {
                let labels = row
                    .get("metric")
                    .and_then(|m| m.as_object())
                    .map(|m| {
                        m.iter()
                            .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
                            .collect()
                    })
                    .unwrap_or_default();
                Ok((
                    labels,
                    parse_value(row.get("value").ok_or("row has no value")?)?,
                ))
            })
            .collect(),
        Some("scalar") => Ok(vec![(Labels::new(), parse_value(result)?)]),
        other => Err(format!("rule expression returned {other:?}, not a vector or scalar").into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_bodies_decode_as_remote_write() {
        let mut labels = Labels::new();
        labels.insert("__name__".into(), "x".into());
        let body = write_body(&[series(&labels, 2.0, 1000)]).unwrap();
        let request = artemis_protocol::remote_write::decode(&body, 1 << 20).unwrap();
        assert_eq!(request.timeseries.len(), 1);
        assert_eq!(request.timeseries[0].samples[0].value, Some(2.0));
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("1m").unwrap(), Duration::from_secs(60));
        assert_eq!(parse_duration("1h30m").unwrap(), Duration::from_secs(5400));
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert!(parse_duration("5x").is_err());
        assert!(parse_duration("").is_err());
    }

    #[test]
    fn query_responses() {
        let rows = parse_query_response(
            br#"{"status":"success","data":{"resultType":"vector","result":[{"metric":{"__name__":"up","job":"a"},"value":[1,"1"]},{"metric":{},"value":[1,"NaN"]}]}}"#,
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0["job"], "a");
        assert!(rows[1].1.is_nan());
        let scalar = parse_query_response(
            br#"{"status":"success","data":{"resultType":"scalar","result":[1,"2.5"]}}"#,
        )
        .unwrap();
        assert_eq!(scalar[0].1, 2.5);
    }

    #[test]
    fn loads_vmalert_rule_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.yml"),
            "groups:\n- name: g\n  interval: 1m\n  rules:\n  - record: x:y\n    expr: sum(up)\n  - alert: A\n    expr: up == 0\n    for: 5m\n    labels: {severity: warning, threshold_percent: \"80\"}\n    annotations:\n      summary: '{{ $labels.job }} down'\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("..data"), "ignored").unwrap();
        let config = RulerConfig {
            listen: "127.0.0.1:0".parse().unwrap(),
            query_url: "http://q".into(),
            write_urls: vec!["http://w".into()],
            read_token_file: None,
            write_token_file: None,
            rule_dirs: vec![dir.path().to_owned()],
            default_interval_secs: 30,
            query_timeout_secs: 30,
            reload_secs: 30,
        };
        let groups = load_groups(&config).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].interval, Duration::from_secs(60));
        assert_eq!(groups[0].rules.len(), 2);
        assert_eq!(
            groups[0].rules[1].kind,
            Kind::Alert {
                name: "A".into(),
                hold: Duration::from_secs(300)
            }
        );
    }
}
