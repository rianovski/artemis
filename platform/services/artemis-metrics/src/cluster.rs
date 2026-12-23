//! Sharding (`[cluster]`, docs/development/sharding-plan.md). One binary,
//! three roles:
//!
//! - `single` (default) and `ingester`: the store as it always was; an
//!   ingester also answers the queriers' `/internal/v1/*` reads (any role
//!   does, they need a read credential).
//! - `distributor`: splits each remote write by series over a consistent-hash
//!   ring of ingesters, `replication` owners per series, and queues each
//!   ingester's share in its own disk spool before acknowledging; one sender
//!   per ingester drains its spool in order, so an ingester that restarts
//!   delays its share but loses nothing.
//! - `querier`: evaluates PromQL over every ingester's samples (`Source`),
//!   merging the replicas of each series.

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use artemis_cluster::{
    hash64,
    holes::Holes,
    ring::Ring,
    spool::{Spool, SpoolError},
};
use artemis_protocol::remote_write::{self, Label, MetricMetadata, WriteRequest};
use prost::Message;
use serde::{Deserialize, Serialize};

use crate::{
    engine::{EngineError, Matcher, Series, Timestamp},
    query::{Dialect, QueryLimits, Source},
};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    #[default]
    Single,
    Ingester,
    Distributor,
    Querier,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ClusterConfig {
    pub role: Role,
    /// Ingester base URLs (`http://host:port`), the ring's members.
    pub ingesters: Vec<String>,
    pub replication: usize,
    /// The distributor's spools, one directory per ingester.
    pub spool_dir: Option<PathBuf>,
    /// Pending bytes one ingester's spool may hold.
    pub spool_max_bytes: u64,
    /// Lines of `tenant token`: the credential (read and write) this node
    /// presents to the ingesters for each tenant.
    pub tokens_file: Option<PathBuf>,
    pub timeout_ms: u64,
    /// Ordered queues (and senders) per ingester.
    pub queues_per_ingester: usize,
    /// Sends in flight to one ingester at once, over its queues: each holds
    /// the ingester's engine lock while it applies, so more starve its reads
    /// (2026-12-01).
    pub sends_per_ingester: usize,
    /// Largest decoded body a sender batches into one request. Each takes
    /// the ingester's lock once: an ingester that waits long for it (busy
    /// node, long reads) keeps up only with bigger ones (2026-12-01).
    pub send_bytes: usize,
    /// Every this many requests (0: never) a response asks its client to
    /// close the connection, so keep-alive senders behind a Service spread
    /// over distributors again instead of staying on whichever was ready
    /// first (one distributor took every vmagent queue, 2026-12-01).
    pub close_every: u64,
    /// A querier's store holding what came before the ring (the single-pod
    /// store it replaced): asked as well when a query starts before
    /// `history_until_ms`.
    pub history: Option<String>,
    pub history_until_ms: i64,
    /// `tenant token` lines for `history`.
    pub history_tokens_file: Option<PathBuf>,
    /// Querier: spans of time an ingester does not hold in full. A query
    /// that meets one needs the other ingesters, as if it were down; what it
    /// answers in the meantime is merged all the same.
    pub holes: Vec<artemis_cluster::holes::Hole>,
    /// What a querier's queries in flight may hold of selected series at
    /// once (the planner's estimate); 0 is no bound. One query's budget is
    /// `[query] max_input_bytes`, but many of them at once outgrew the pod
    /// (OOM, 2026-12-01).
    pub memory_bytes: usize,
    /// Ingester: selects read at once; the rest wait their turn. Unbounded,
    /// a morning of dashboards read blocks side by side until the pod was
    /// OOM-killed (2026-12-02). 0 is no bound.
    pub selects_at_once: usize,
    /// Let `last_over_time` ask the ingesters for the latest points only.
    /// Needs ingesters from 0.2.55 on (they keep the latest real samples
    /// past staleness markers).
    pub latest_pushdown: bool,
    /// Let `rate`/`increase` over a range of an hour or more ask the
    /// ingesters for the samples around window edges only (`crate::thin`).
    /// Needs ingesters from 0.2.86 on.
    pub counter_pushdown: bool,
    /// Ask ingesters for each window's largest and smallest samples only
    /// for `max_over_time`/`min_over_time` over an hour or more (ingesters
    /// >= 0.2.96; older ones answer in full and the querier cuts).
    #[serde(default)]
    pub extrema_pushdown: bool,
    /// Querier: bytes of outermost subqueries' answers kept across queries
    /// (`crate::query::SubqueryCache`); 0 keeps none.
    #[serde(default)]
    pub subquery_cache_bytes: usize,
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            role: Role::Single,
            ingesters: Vec::new(),
            replication: 2,
            spool_dir: None,
            spool_max_bytes: 8 << 30,
            tokens_file: None,
            timeout_ms: 30_000,
            queues_per_ingester: 8,
            sends_per_ingester: 2,
            send_bytes: 4 << 20,
            close_every: 0,
            history: None,
            history_until_ms: 0,
            history_tokens_file: None,
            holes: Vec::new(),
            memory_bytes: 0,
            selects_at_once: 4,
            latest_pushdown: false,
            counter_pushdown: false,
            extrema_pushdown: false,
            subquery_cache_bytes: 0,
        }
    }
}

impl ClusterConfig {
    pub fn validate(&self) -> Result<(), &'static str> {
        if matches!(self.role, Role::Single | Role::Ingester) {
            return Ok(());
        }
        if self.ingesters.is_empty() {
            return Err("cluster.ingesters is required for a distributor or querier");
        }
        if !self
            .ingesters
            .iter()
            .all(|url| url.starts_with("http://") || url.starts_with("https://"))
        {
            return Err("cluster.ingesters must be http(s) URLs");
        }
        if self.replication == 0 || self.replication > self.ingesters.len() {
            return Err("cluster.replication must be 1..=ingesters");
        }
        if self.tokens_file.is_none() {
            return Err("cluster.tokens_file is required for a distributor or querier");
        }
        if self.history.as_ref().is_some_and(|url| {
            !(url.starts_with("http://") || url.starts_with("https://"))
                || self.history_tokens_file.is_none()
                || self.history_until_ms <= 0
        }) {
            return Err(
                "cluster.history needs an http(s) URL, history_tokens_file and history_until_ms",
            );
        }
        if self.role == Role::Distributor && self.spool_dir.is_none() {
            return Err("cluster.spool_dir is required for a distributor");
        }
        if !((256 << 10)..=(32 << 20)).contains(&self.send_bytes) {
            return Err("cluster.send_bytes must be 256 KiB..=32 MiB");
        }
        if !(1..=64).contains(&self.sends_per_ingester) {
            return Err("cluster.sends_per_ingester must be 1..=64");
        }
        if !(1..=64).contains(&self.queues_per_ingester) {
            return Err("cluster.queues_per_ingester must be 1..=64");
        }
        if !(1_000..=300_000).contains(&self.timeout_ms) {
            return Err("cluster.timeout_ms must be 1000..=300000");
        }
        Ok(())
    }
}

fn read_tokens(config: &ClusterConfig) -> std::io::Result<HashMap<String, String>> {
    read_token_lines(config.tokens_file.as_deref())
}

fn read_token_lines(path: Option<&std::path::Path>) -> std::io::Result<HashMap<String, String>> {
    let Some(path) = path else {
        return Ok(HashMap::new());
    };
    Ok(std::fs::read_to_string(path)?
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            Some((parts.next()?.to_owned(), parts.next()?.to_owned()))
        })
        .collect())
}

/// The ring key of a series: its tenant and label set, whatever order the
/// sender listed the labels in.
pub fn series_key(tenant: &str, labels: &[Label]) -> u64 {
    let mut sorted: Vec<&Label> = labels.iter().collect();
    sorted.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    let mut bytes = Vec::with_capacity(128);
    bytes.extend_from_slice(tenant.as_bytes());
    for label in sorted {
        bytes.push(0);
        bytes.extend_from_slice(label.name.as_bytes());
        bytes.push(0xff);
        bytes.extend_from_slice(label.value.as_bytes());
    }
    hash64(&bytes)
}

/// How long a query waits for the replicas it does not need.
const QUORUM_GRACE: Duration = Duration::from_millis(300);
/// How long a querier waits to connect to an ingester.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// A spool record: the tenant, then the share as a snappy remote-write
/// body, sent as it is.
fn record(tenant: &str, request: &WriteRequest) -> Option<Vec<u8>> {
    let body = remote_write::encode(request).ok()?;
    let mut bytes = Vec::with_capacity(2 + tenant.len() + body.len());
    bytes.extend_from_slice(&(tenant.len() as u16).to_le_bytes());
    bytes.extend_from_slice(tenant.as_bytes());
    bytes.extend_from_slice(&body);
    Some(bytes)
}

fn split_record(record: &[u8]) -> Option<(&str, &[u8])> {
    let len = u16::from_le_bytes(record.get(..2)?.try_into().ok()?) as usize;
    let tenant = std::str::from_utf8(record.get(2..2 + len)?).ok()?;
    Some((tenant, &record[2 + len..]))
}

#[derive(Default)]
struct LaneStats {
    delivered: AtomicU64,
    dropped: AtomicU64,
    retries: AtomicU64,
    refused: AtomicU64,
}

/// One ordered queue to one ingester. Each ingester has
/// `queues_per_ingester` of them; a series always takes the same one, so
/// its samples arrive in order while the queues send in parallel.
struct Lane {
    url: String,
    /// Shared by the queues of one ingester.
    sends: Arc<tokio::sync::Semaphore>,
    spool: Mutex<Spool>,
    wake: tokio::sync::Notify,
    stats: LaneStats,
}

/// A metric family: name, type, value per ingester.
type Family = (&'static str, &'static str, Vec<(String, u64)>);

pub struct Distributor {
    ring: Ring,
    queues: usize,
    /// Ring member `m`, queue `q` is `lanes[m * queues + q]`.
    lanes: Vec<Arc<Lane>>,
    /// Spools of queues past `queues_per_ingester` (left by a run with more
    /// queues), still holding records: sent to their ingester, never fed.
    draining: Vec<Arc<Lane>>,
    tokens: HashMap<String, String>,
    timeout: Duration,
    send_bytes: usize,
}

impl Distributor {
    pub fn open(config: &ClusterConfig) -> Result<Self, String> {
        let ring = Ring::new(&config.ingesters, config.replication).map_err(|e| e.to_string())?;
        let dir = config
            .spool_dir
            .clone()
            .ok_or("cluster.spool_dir is required")?;
        let queues = config.queues_per_ingester;
        let mut lanes = Vec::new();
        let sends_per_ingester = config.sends_per_ingester;
        // In ring order (the ring sorts its members); directories by the
        // ingester's position in the configuration.
        for member in ring.members() {
            let index = config
                .ingesters
                .iter()
                .position(|url| url == member)
                .expect("member");
            let sends = Arc::new(tokio::sync::Semaphore::new(sends_per_ingester));
            for queue in 0..queues {
                let spool = Spool::open(
                    dir.join(format!("{index}-{queue}")),
                    64 << 20,
                    config.spool_max_bytes / queues as u64,
                )
                .map_err(|e| e.to_string())?;
                lanes.push(Arc::new(Lane {
                    url: member.trim_end_matches('/').to_owned(),
                    sends: sends.clone(),
                    spool: Mutex::new(spool),
                    wake: tokio::sync::Notify::new(),
                    stats: LaneStats::default(),
                }));
            }
        }
        let draining = leftover_lanes(&dir, config, &lanes, queues)?;
        let tokens = read_tokens(config).map_err(|e| format!("cluster.tokens_file: {e}"))?;
        Ok(Self {
            ring,
            queues,
            lanes,
            draining,
            tokens,
            timeout: Duration::from_millis(config.timeout_ms),
            send_bytes: config.send_bytes,
        })
    }

    /// Queues each series with its owners; returns the samples accepted.
    /// Refused only when no owner of any series could queue it.
    pub fn accept(&self, tenant: &str, request: WriteRequest) -> Result<usize, EngineError> {
        if !self.tokens.contains_key(tenant) {
            return Err(EngineError::Tenant);
        }
        let mut parts: Vec<WriteRequest> = vec![WriteRequest::default(); self.lanes.len()];
        let mut samples = 0;
        for series in request.timeseries {
            samples += series.samples.len();
            let key = series_key(tenant, &series.labels);
            let queue = (key >> 40) as usize % self.queues;
            let owners = self.ring.owners(key);
            for owner in &owners[1..] {
                parts[owner * self.queues + queue]
                    .timeseries
                    .push(series.clone());
            }
            parts[owners[0] * self.queues + queue]
                .timeseries
                .push(series);
        }
        // Append every share, then make them durable together: one fsync
        // per touched file, in parallel and outside the spool locks, so a
        // write waits about one fsync however many queues it touched.
        let mut queued = Vec::new();
        let mut failed = 0;
        for (index, mut part) in parts.into_iter().enumerate() {
            if part.timeseries.is_empty() {
                continue;
            }
            part.metadata.clone_from(&request.metadata);
            let lane = &self.lanes[index];
            let Some(bytes) = record(tenant, &part) else {
                failed += 1;
                continue;
            };
            let result = {
                let mut spool = lane.spool.lock().unwrap_or_else(|p| p.into_inner());
                spool.append(&bytes).and_then(|()| spool.sync_handle())
            };
            match result {
                Ok(file) => queued.push((index, file)),
                Err(error) => {
                    failed += 1;
                    lane.stats
                        .dropped
                        .fetch_add(part.timeseries.len() as u64, Ordering::Relaxed);
                    if !matches!(error, SpoolError::Full(_)) {
                        tracing::warn!(ingester = %lane.url, %error, "distributor spool append failed");
                    }
                }
            }
        }
        let synced = std::thread::scope(|scope| {
            let syncs: Vec<_> = queued
                .iter()
                .map(|(_, file)| scope.spawn(move || file.sync_data()))
                .collect();
            syncs
                .into_iter()
                .all(|sync| sync.join().is_ok_and(|result| result.is_ok()))
        });
        if !synced {
            return Err(EngineError::Unavailable("distributor spool sync failed"));
        }
        for (index, _) in &queued {
            self.lanes[*index].wake.notify_one();
        }
        let queued = queued.len();
        if queued == 0 && failed > 0 {
            return Err(EngineError::Unavailable("distributor spools are full"));
        }
        Ok(samples)
    }

    /// Starts one sender per queue; call inside the runtime.
    pub fn start(self: &Arc<Self>) {
        let client = reqwest::Client::new();
        for lane in self.lanes.iter().chain(&self.draining) {
            let lane = lane.clone();
            let this = self.clone();
            let client = client.clone();
            tokio::spawn(async move { this.send(lane, client).await });
        }
    }

    async fn send(&self, lane: Arc<Lane>, client: reqwest::Client) {
        let mut backoff = Duration::from_millis(200);
        loop {
            let head = {
                let lane = lane.clone();
                tokio::task::spawn_blocking(move || {
                    lane.spool
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .peek(256, 32 << 20)
                })
                .await
            };
            let records = match head {
                Ok(Ok(records)) => records,
                Ok(Err(error)) => {
                    tracing::error!(ingester = %lane.url, %error, "distributor spool read failed");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
                Err(_) => continue,
            };
            if records.is_empty() {
                tokio::select! {
                    () = lane.wake.notified() => {}
                    () = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
                continue;
            }
            // Consecutive records of one tenant go as one request (up to
            // 16 MiB decoded): encoded WriteRequests concatenate into their
            // union, and the ingester pays its lock and WAL sync per request,
            // not per record.
            let mut done = 0;
            let mut retry = false;
            while done < records.len() {
                let Some((tenant, _)) = split_record(&records[done]) else {
                    lane.stats.refused.fetch_add(1, Ordering::Relaxed);
                    done += 1;
                    continue;
                };
                let mut raw = Vec::new();
                let mut end = done;
                while end < records.len()
                    && let Some((other, body)) = split_record(&records[end])
                    && other == tenant
                {
                    let Ok(bytes) = snap::raw::Decoder::new().decompress_vec(body) else {
                        break;
                    };
                    if end > done && raw.len() + bytes.len() > self.send_bytes {
                        break;
                    }
                    raw.extend_from_slice(&bytes);
                    end += 1;
                }
                let delivery = if end == done {
                    end += 1;
                    Delivery::Refused
                } else {
                    match snap::raw::Encoder::new().compress_vec(&raw) {
                        Ok(body) => self.deliver(&client, &lane, tenant, body).await,
                        Err(_) => Delivery::Refused,
                    }
                };
                let count = (end - done) as u64;
                match delivery {
                    Delivery::Done => {
                        backoff = Duration::from_millis(200);
                        lane.stats.delivered.fetch_add(count, Ordering::Relaxed);
                        done = end;
                    }
                    Delivery::Refused => {
                        lane.stats.refused.fetch_add(count, Ordering::Relaxed);
                        done = end;
                    }
                    Delivery::Retry => {
                        lane.stats.retries.fetch_add(1, Ordering::Relaxed);
                        retry = true;
                        break;
                    }
                }
            }
            if done > 0 {
                self.ack(&lane, done).await;
            }
            if retry {
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(10));
            }
        }
    }

    async fn ack(&self, lane: &Arc<Lane>, count: usize) {
        let lane = lane.clone();
        let result = tokio::task::spawn_blocking(move || {
            lane.spool
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .ack(count)
        })
        .await;
        if let Ok(Err(error)) = result {
            tracing::error!(%error, "distributor spool ack failed");
        }
    }

    async fn deliver(
        &self,
        client: &reqwest::Client,
        lane: &Lane,
        tenant: &str,
        body: Vec<u8>,
    ) -> Delivery {
        let Some(token) = self.tokens.get(tenant) else {
            return Delivery::Refused;
        };
        let Ok(_permit) = lane.sends.acquire().await else {
            return Delivery::Retry;
        };
        let answer = client
            .post(format!("{}/api/v1/write", lane.url))
            .bearer_auth(token)
            .header("content-type", "application/x-protobuf")
            .header("content-encoding", "snappy")
            .header("x-prometheus-remote-write-version", "0.1.0")
            .timeout(self.timeout)
            .body(body)
            .send()
            .await;
        match answer {
            Ok(answer) if answer.status().is_success() => Delivery::Done,
            Ok(answer) if answer.status().as_u16() == 429 || answer.status().is_server_error() => {
                Delivery::Retry
            }
            Ok(answer) => {
                tracing::warn!(ingester = %lane.url, status = answer.status().as_u16(), "ingester refused a write");
                Delivery::Refused
            }
            Err(_) => Delivery::Retry,
        }
    }

    /// Per ingester, summed over its queues.
    pub fn stats(&self, text: &mut String) {
        let per_ingester = |value: &dyn Fn(&Lane) -> u64| {
            self.lanes
                .chunks(self.queues)
                .map(|lanes| {
                    let url = &lanes[0].url;
                    let draining = self.draining.iter().filter(|lane| &lane.url == url);
                    (
                        url.clone(),
                        lanes
                            .iter()
                            .chain(draining)
                            .map(|lane| value(lane))
                            .sum::<u64>(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut families: Vec<Family> = vec![(
            "spool_bytes",
            "gauge",
            per_ingester(&|lane| lane.spool.lock().map(|s| s.pending_bytes()).unwrap_or(0)),
        )];
        for (name, pick) in [
            (
                "delivered_records_total",
                (|s: &LaneStats| &s.delivered) as fn(&LaneStats) -> &AtomicU64,
            ),
            ("refused_records_total", |s| &s.refused),
            ("dropped_series_total", |s| &s.dropped),
            ("retries_total", |s| &s.retries),
        ] {
            families.push((
                name,
                "counter",
                per_ingester(&|lane| pick(&lane.stats).load(Ordering::Relaxed)),
            ));
        }
        for (name, kind, rows) in families {
            text.push_str(&format!("# TYPE artemis_distributor_{name} {kind}\n"));
            for (url, value) in rows {
                text.push_str(&format!(
                    "artemis_distributor_{name}{{ingester=\"{url}\"}} {value}\n"
                ));
            }
        }
    }
}

/// Spools `<ingester>-<queue>` with a queue at or past `queues` that still
/// hold records: a run with more queues per ingester left them. They get a
/// sender like any lane (ingesters take out-of-order samples within their
/// window, so their age is no problem) but no new records, so lowering
/// `queues_per_ingester` loses nothing that was acknowledged.
fn leftover_lanes(
    dir: &std::path::Path,
    config: &ClusterConfig,
    lanes: &[Arc<Lane>],
    queues: usize,
) -> Result<Vec<Arc<Lane>>, String> {
    let mut found = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(error) => return Err(format!("cluster.spool_dir: {error}")),
    };
    for entry in entries {
        let entry = entry.map_err(|e| format!("cluster.spool_dir: {e}"))?;
        let name = entry.file_name();
        let Some((index, queue)) = name.to_str().and_then(|name| {
            let (index, queue) = name.split_once('-')?;
            Some((index.parse::<usize>().ok()?, queue.parse::<usize>().ok()?))
        }) else {
            continue;
        };
        if queue < queues {
            continue;
        }
        let Some(url) = config.ingesters.get(index) else {
            tracing::warn!(dir = %entry.path().display(), "spool of an ingester no longer configured is left as is");
            continue;
        };
        let url = url.trim_end_matches('/');
        let Some(sends) = lanes
            .iter()
            .find(|lane| lane.url == url)
            .map(|lane| lane.sends.clone())
        else {
            continue;
        };
        let spool = Spool::open(entry.path(), 64 << 20, u64::MAX).map_err(|e| e.to_string())?;
        if spool.pending_bytes() == 0 {
            continue;
        }
        tracing::info!(dir = %entry.path().display(), pending_bytes = spool.pending_bytes(), "draining a spool past queues_per_ingester");
        found.push(Arc::new(Lane {
            url: url.to_owned(),
            sends,
            spool: Mutex::new(spool),
            wake: tokio::sync::Notify::new(),
            stats: LaneStats::default(),
        }));
    }
    Ok(found)
}

enum Delivery {
    Done,
    Refused,
    Retry,
}

// ---- reads -------------------------------------------------------------

#[derive(Debug, Deserialize, Serialize)]
pub struct WireMatcher {
    pub op: String,
    pub name: String,
    pub value: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct SelectRequest {
    pub matchers: Vec<WireMatcher>,
    pub start: (i64, u32),
    pub end: (i64, u32),
    /// The first evaluation of an instant window.
    pub first: Option<(i64, u32)>,
    pub max_series: usize,
    pub max_points: usize,
    /// Counter windows to cut each series to (`crate::thin`); ingesters
    /// before 0.2.86 ignore it and answer in full.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thin: Option<crate::thin::Windows>,
    /// Windows to cut each series to their largest and smallest samples
    /// (`crate::thin::cut_extrema`); ingesters before 0.2.96 ignore it and
    /// answer in full.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extrema: Option<crate::thin::Windows>,
    /// Steps a bare selector is evaluated at, to cut each series to what
    /// they read (`crate::thin::cut_latest`); ingesters before 0.2.155
    /// ignore it and answer in full.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<crate::thin::Windows>,
    /// Windows to cut each series to their first and last real samples
    /// (`crate::thin::cut_edges`); ingesters before 0.2.156 ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edges: Option<crate::thin::Windows>,
    /// Only which series match, with no points, from the store's index
    /// (`query::Source::series`); ingesters before 0.2.167 ignore it and
    /// answer with the latest samples of `first`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub labels_only: bool,
    /// With `labels_only`, what of each series' labels to send, each once
    /// (`query::Projection`); ingesters before 0.2.168 send every label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection: Option<crate::query::Projection>,
    /// For `group by (…) (last_over_time(…))` at one instant: the labels
    /// the group keeps. An ingester sends one series per value of them, cut
    /// to those labels, with the newest real samples of its members
    /// (`group_latest`); one before 0.2.203 ignores it and answers in full,
    /// which the querier groups alike.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<Vec<String>>,
}

impl SelectRequest {
    /// The cut it asks for.
    pub fn cut(&self) -> Option<crate::thin::Cut> {
        match (self.thin, self.extrema, self.latest, self.edges) {
            (Some(windows), ..) => Some(crate::thin::Cut::Counter(windows)),
            (None, Some(windows), ..) => Some(crate::thin::Cut::Extrema(windows)),
            (None, None, Some(windows), _) => Some(crate::thin::Cut::Latest(windows)),
            (None, None, None, Some(windows)) => Some(crate::thin::Cut::Edges(windows)),
            (None, None, None, None) => None,
        }
    }
}

#[derive(Clone, PartialEq, Message)]
pub struct Selected {
    #[prost(message, repeated, tag = "1")]
    pub series: Vec<Series>,
}

/// A `crate::thin::Cut` on a decoded series.
fn cut_series(series: &mut Series, windows: &crate::thin::Cut) {
    if series
        .points
        .iter()
        .any(|p| p.timestamp.is_none() || p.value.is_none())
    {
        return;
    }
    let mut samples: Vec<(i64, f64)> = series
        .points
        .iter()
        .map(|p| {
            (
                p.timestamp.expect("checked").millis,
                p.value.expect("checked").as_f64(),
            )
        })
        .collect();
    let before = samples.len();
    windows.apply(&mut samples);
    if samples.len() == before {
        return;
    }
    let mut kept = samples.iter().map(|s| s.0).peekable();
    series.points.retain(|p| {
        let t = p.timestamp.expect("checked").millis;
        if kept.peek() == Some(&t) {
            kept.next();
            true
        } else {
            false
        }
    });
}

fn wire_time(time: Timestamp) -> (i64, u32) {
    (time.millis, time.sub_millis_ns)
}

pub fn time_of((millis, sub_millis_ns): (i64, u32)) -> Timestamp {
    Timestamp {
        millis,
        sub_millis_ns,
    }
}

fn wire_matchers(matchers: &[Matcher]) -> Vec<WireMatcher> {
    matchers
        .iter()
        .map(|matcher| match matcher {
            Matcher::Equal(name, value) => WireMatcher {
                op: "=".into(),
                name: name.clone(),
                value: value.clone(),
            },
            Matcher::NotEqual(name, value) => WireMatcher {
                op: "!=".into(),
                name: name.clone(),
                value: value.clone(),
            },
            Matcher::Regex(name, regex, negated) => WireMatcher {
                op: if *negated { "!~" } else { "=~" }.into(),
                name: name.clone(),
                value: regex.as_str().to_owned(),
            },
        })
        .collect()
}

/// Rebuilds matchers sent by a querier (regexes arrive anchored).
pub fn matchers_of(wire: Vec<WireMatcher>) -> Result<Vec<Matcher>, &'static str> {
    wire.into_iter()
        .map(|m| match m.op.as_str() {
            "=" => Ok(Matcher::Equal(m.name, m.value)),
            "!=" => Ok(Matcher::NotEqual(m.name, m.value)),
            "=~" | "!~" => regex::RegexBuilder::new(&m.value)
                .size_limit(262_144)
                .dfa_size_limit(262_144)
                .dot_matches_new_line(true)
                .build()
                .map(|regex| Matcher::Regex(m.name, regex, m.op == "!~"))
                .map_err(|_| "regular expression budget exceeded"),
            _ => Err("unknown matcher"),
        })
        .collect()
}

/// Joins the ingesters' answers: one series per label set, points in time
/// order with replicas' duplicates dropped; with `first`, only the latest
/// `keep` points at or before it stay (as one store's instant window).
pub fn merge(parts: Vec<Vec<Series>>, first: Option<(Timestamp, usize)>) -> Vec<Series> {
    let mut rows: BTreeMap<Vec<(String, String)>, Series> = BTreeMap::new();
    for series in parts.into_iter().flatten() {
        let key = series
            .labels
            .iter()
            .map(|l| (l.name.clone(), l.value.clone()))
            .collect();
        match rows.get_mut(&key) {
            Some(row) => row.points.extend(series.points),
            None => {
                rows.insert(key, series);
            }
        }
    }
    rows.into_values()
        .map(|mut series| {
            series.points.sort_by_key(|point| point.timestamp);
            series.points.dedup_by_key(|point| point.timestamp);
            if let Some((first, keep)) = first {
                let before = series
                    .points
                    .partition_point(|point| point.timestamp.is_some_and(|t| t <= first));
                // The latest `keep` real samples, and any staleness markers
                // after them.
                let mut cut = before;
                let mut real = 0;
                while cut > 0 && real < keep {
                    cut -= 1;
                    if !series.points[cut]
                        .value
                        .is_some_and(|value| value.is_stale())
                    {
                        real += 1;
                    }
                }
                series.points.drain(..cut);
            }
            series
        })
        .collect()
}

const MEMORY_WAIT: Duration = Duration::from_secs(2);
/// Not an HTTP status: an answer dropped for want of querier memory.
const MEMORY_REFUSED: u16 = 0;

thread_local! {
    /// What the query on this (blocking) thread holds of `Querier::held`.
    static HELD_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// When the query on this thread must have its answer (`QueryDeadline`).
    static DEADLINE_HERE: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };
}

/// A query answers within this, or gets 503 from the querier itself: the
/// hub's query proxy gives up at 60 s with a bare 504, after a query of
/// several selections each waiting out a stuck ingester's 30 s timeout
/// (2026-12-05). `ARTEMIS_QUERY_DEADLINE_SECS` overrides it.
pub const QUERY_DEADLINE_SECS: u64 = 50;

fn query_deadline() -> Duration {
    static SECS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    Duration::from_secs(*SECS.get_or_init(|| {
        std::env::var("ARTEMIS_QUERY_DEADLINE_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|secs| (1..=3600).contains(secs))
            .unwrap_or(QUERY_DEADLINE_SECS)
    }))
}

/// Sets the deadline of the query on this thread while it lives; an outer
/// deadline already set is kept.
pub struct QueryDeadline(Option<std::time::Instant>);

impl QueryDeadline {
    pub fn start() -> Self {
        Self::within(query_deadline())
    }

    pub fn within(limit: Duration) -> Self {
        let before = DEADLINE_HERE.with(|here| here.get());
        if before.is_none() {
            DEADLINE_HERE.with(|here| here.set(Some(std::time::Instant::now() + limit)));
        }
        Self(before)
    }
}

impl Drop for QueryDeadline {
    fn drop(&mut self) {
        DEADLINE_HERE.with(|here| here.set(self.0));
    }
}

/// How long one request of the query on this thread may take: the
/// cluster timeout, cut to what is left of the query's deadline.
fn request_timeout(timeout: Duration) -> Result<Duration, EngineError> {
    match DEADLINE_HERE.with(|here| here.get()) {
        None => Ok(timeout),
        Some(at) => {
            let left = at.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                Err(EngineError::Unavailable(QUERY_DEADLINE))
            } else {
                Ok(left.min(timeout))
            }
        }
    }
}

/// The `Unavailable` reason of a query out of time.
pub const QUERY_DEADLINE: &str = "query deadline exceeded";

/// The planner's estimate (`query.rs`): 128 bytes a point and a label.
/// Memory a select holds while decoding, per byte of ingester answer: the
/// answer itself plus its decoded points and labels.
const DECODED_PER_ENCODED_BYTE: usize = 3;

fn held_size(rows: &[Series]) -> usize {
    rows.iter()
        .map(|series| {
            128 * series.points.len()
                + series
                    .labels
                    .iter()
                    .map(|label| 128 + label.name.len() + label.value.len())
                    .sum::<usize>()
        })
        .sum()
}

/// Bytes of one ingester answer taken from the querier's memory bound
/// while it downloads; given back when dropped unless kept.
struct Claim {
    held: Arc<AtomicUsize>,
    bound: usize,
    size: usize,
}

impl Claim {
    /// Takes `size` more, waiting up to `MEMORY_WAIT` for room.
    async fn take(&mut self, size: usize) -> bool {
        if self.bound == 0 {
            return true;
        }
        let deadline = tokio::time::Instant::now() + MEMORY_WAIT;
        loop {
            let held = self.held.load(Ordering::Acquire);
            if held + size <= self.bound {
                if self
                    .held
                    .compare_exchange(held, held + size, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    self.size += size;
                    return true;
                }
                continue;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Hands what it took to the caller, who gives it back.
    fn keep(mut self) -> usize {
        std::mem::take(&mut self.size)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if self.size > 0 {
            self.held.fetch_sub(self.size, Ordering::AcqRel);
        }
    }
}

pub struct QueryMemory<'a>(&'a Querier);

impl Drop for QueryMemory<'_> {
    fn drop(&mut self) {
        let size = HELD_HERE.with(|here| here.replace(0));
        self.0.held.fetch_sub(size, Ordering::AcqRel);
    }
}

struct History {
    url: String,
    until_ms: i64,
    tokens: HashMap<String, String>,
}
pub struct Querier {
    ingesters: Vec<String>,
    holes: Holes,
    history: Option<History>,
    tolerated: usize,
    memory_bytes: usize,
    held: Arc<AtomicUsize>,
    latest_pushdown: bool,
    counter_pushdown: bool,
    extrema_pushdown: bool,
    subquery_cache: Option<Arc<crate::query::SubqueryCache>>,
    tokens: HashMap<String, String>,
    client: reqwest::Client,
    timeout: Duration,
    limits: QueryLimits,
    dialect: Dialect,
}

impl Querier {
    /// The subquery answer cache, for `/metrics`.
    pub fn subquery_cache_handle(&self) -> Option<Arc<crate::query::SubqueryCache>> {
        self.subquery_cache.clone()
    }

    pub fn open(
        config: &ClusterConfig,
        limits: QueryLimits,
        dialect: Dialect,
    ) -> Result<Self, String> {
        let ring = Ring::new(&config.ingesters, config.replication).map_err(|e| e.to_string())?;
        Ok(Self {
            holes: Holes::new(&config.ingesters, &ring, &config.holes)?,
            ingesters: config
                .ingesters
                .iter()
                .map(|url| url.trim_end_matches('/').to_owned())
                .collect(),
            history: match &config.history {
                Some(url) => Some(History {
                    url: url.trim_end_matches('/').to_owned(),
                    until_ms: config.history_until_ms,
                    tokens: read_token_lines(config.history_tokens_file.as_deref())
                        .map_err(|e| format!("cluster.history_tokens_file: {e}"))?,
                }),
                None => None,
            },
            tolerated: config.replication - 1,
            memory_bytes: config.memory_bytes,
            held: Arc::new(AtomicUsize::new(0)),
            latest_pushdown: config.latest_pushdown,
            counter_pushdown: config.counter_pushdown,
            extrema_pushdown: config.extrema_pushdown,
            subquery_cache: (config.subquery_cache_bytes > 0).then(|| {
                Arc::new(crate::query::SubqueryCache::new(
                    config.subquery_cache_bytes,
                ))
            }),
            tokens: read_tokens(config).map_err(|e| format!("cluster.tokens_file: {e}"))?,
            // An ingester whose site is cut off drops packets: without a
            // connect timeout every query waited out its whole timeout
            // (30 s during the DRC outage, 2026-12-06).
            client: reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .build()
                .map_err(|e| format!("querier client: {e}"))?,
            timeout: Duration::from_millis(config.timeout_ms),
            limits,
            dialect,
        })
    }

    /// Takes `size` from the shared memory bound for the query running on
    /// this thread, waiting briefly for others to finish first.
    fn reserve(&self, size: usize) -> Result<(), EngineError> {
        if self.memory_bytes == 0 {
            return Ok(());
        }
        if size > self.memory_bytes {
            return Err(EngineError::Limit("querier memory"));
        }
        let deadline = Instant::now() + MEMORY_WAIT;
        loop {
            let held = self.held.load(Ordering::Acquire);
            if held + size <= self.memory_bytes {
                if self
                    .held
                    .compare_exchange(held, held + size, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    HELD_HERE.with(|here| here.set(here.get() + size));
                    return Ok(());
                }
                continue;
            }
            if Instant::now() >= deadline {
                return Err(EngineError::Limit("querier memory"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Returns part of what the query on this thread reserved.
    fn release(&self, size: usize) {
        if self.memory_bytes == 0 || size == 0 {
            return;
        }
        self.held.fetch_sub(size, Ordering::AcqRel);
        HELD_HERE.with(|here| here.set(here.get().saturating_sub(size)));
    }

    /// Gives back what the query on this thread reserved; it holds it
    /// until dropped.
    pub fn query_memory(&self) -> QueryMemory<'_> {
        QueryMemory(self)
    }

    /// Bytes the queries in flight hold.
    pub fn held_bytes(&self) -> usize {
        self.held.load(Ordering::Relaxed)
    }

    /// Where the ring becomes whole: range steps before it go to history.
    pub fn history_until_ms(&self) -> Option<i64> {
        self.history.as_ref().map(|h| h.until_ms)
    }

    /// The history store evaluates a range query itself (its `data`), so
    /// only results cross the wire, never raw samples (from a blocking
    /// thread of the runtime).
    pub fn history_range(
        &self,
        tenant: &str,
        query: &str,
        (start, end, step): (&str, &str, &str),
    ) -> Result<serde_json::Value, EngineError> {
        let history = self
            .history
            .as_ref()
            .ok_or(EngineError::Unavailable("history store"))?;
        let token = history.tokens.get(tenant).ok_or(EngineError::Tenant)?;
        let request = self
            .client
            .post(format!("{}/api/v1/query_range", history.url))
            .bearer_auth(token)
            .form(&[
                ("query", query),
                ("start", start),
                ("end", end),
                ("step", step),
            ])
            .timeout(request_timeout(self.timeout)?);
        tokio::runtime::Handle::current().block_on(async move {
            let unavailable = || EngineError::Unavailable("history store");
            let answer = request.send().await.map_err(|_| unavailable())?;
            if answer.status().as_u16() != 200 {
                return Err(unavailable());
            }
            let mut body: serde_json::Value =
                serde_json::from_slice(&answer.bytes().await.map_err(|_| unavailable())?)
                    .map_err(|_| unavailable())?;
            Ok(body["data"].take())
        })
    }

    /// Asks every ingester (from a blocking thread of the runtime) about
    /// `range`, or about no time in particular.
    fn fan_out(
        &self,
        tenant: &str,
        path: &'static str,
        range: Option<(Timestamp, Timestamp)>,
        body: Vec<u8>,
    ) -> Result<Vec<Vec<u8>>, EngineError> {
        // Ingesters that miss part of the range count as failed whatever
        // they answer: the series they share are whole on the others only.
        let partial = range.map_or_else(Vec::new, |(start, end)| {
            self.holes.during(start.millis, end.millis)
        });
        let token = self.tokens.get(tenant).ok_or(EngineError::Tenant)?.clone();
        let timeout = request_timeout(self.timeout)?;
        let handle = tokio::runtime::Handle::current();
        let (answers, good) = handle.block_on(async {
            let mut set = tokio::task::JoinSet::new();
            for (index, url) in self.ingesters.iter().enumerate() {
                let request = self
                    .client
                    .post(format!("{url}{path}"))
                    .bearer_auth(&token)
                    .header("content-type", "application/json")
                    .timeout(timeout)
                    .body(body.clone());
                let mut claim = Claim {
                    held: self.held.clone(),
                    bound: self.memory_bytes,
                    size: 0,
                };
                let answer = async move {
                    let mut answer = request.send().await.ok()?;
                    let status = answer.status().as_u16();
                    // Answers count against the memory bound as they
                    // arrive: 256 queries each downloading hundreds of MB
                    // before any check OOMed the 12Gi pod (2026-12-02).
                    let mut bytes = Vec::new();
                    while let Some(chunk) = answer.chunk().await.ok()? {
                        if !claim.take(chunk.len()).await {
                            return Some((MEMORY_REFUSED, Vec::new(), claim));
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    Some((status, bytes, claim))
                };
                let whole = !partial.contains(&index);
                set.spawn(async move { (whole, answer.await) });
            }
            // Every series lives on `replication` ingesters, so all but
            // `tolerated` answers cover the ring. Once they are in, the slow
            // rest (busy catching up, or restarting) get a short grace and
            // are dropped, instead of holding the query for the full timeout.
            let needed = self.ingesters.len().saturating_sub(self.tolerated);
            let mut answers = Vec::new();
            let mut good = 0;
            let mut bad = partial.len();
            let mut whole_left = self.ingesters.len() - bad;
            let mut deadline = None;
            // Once every ingester that holds the range in full has answered,
            // one with a hole has nothing to add worth waiting for.
            while whole_left > 0 {
                let next = match deadline {
                    None => set.join_next().await,
                    Some(at) => match tokio::time::timeout_at(at, set.join_next()).await {
                        Ok(next) => next,
                        Err(_) => break,
                    },
                };
                let Some(done) = next else { break };
                let (whole, answer) = done.unwrap_or((true, None));
                whole_left = whole_left.saturating_sub(usize::from(whole));
                match &answer {
                    Some((200, _, _)) => good += usize::from(whole),
                    Some((422 | MEMORY_REFUSED, _, _)) => {}
                    _ => bad += usize::from(whole),
                }
                answers.extend(answer);
                // More failed than the ring tolerates: the query cannot be
                // answered, so it fails now rather than after the others.
                if bad > self.tolerated {
                    break;
                }
                if good >= needed && deadline.is_none() {
                    deadline = Some(tokio::time::Instant::now() + QUORUM_GRACE);
                }
            }
            set.abort_all();
            (answers, good)
        });
        let mut parts = Vec::new();
        for (status, bytes, claim) in answers {
            match status {
                200 => {
                    // The query on this thread now holds what it downloaded.
                    let size = claim.keep();
                    HELD_HERE.with(|here| here.set(here.get() + size));
                    parts.push(bytes)
                }
                // A budget an ingester hit is the query's, not a failure.
                422 => return Err(EngineError::Limit("query points")),
                MEMORY_REFUSED => return Err(EngineError::Limit("querier memory")),
                _ => {}
            }
        }
        // Dropped stragglers and ingesters with a hole count as failed,
        // within `tolerated`.
        if self.ingesters.len() - good > self.tolerated {
            return Err(EngineError::Unavailable("too many ingesters unavailable"));
        }
        Ok(parts)
    }

    #[allow(clippy::too_many_arguments)]
    fn select_rows(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        (start, end): (Timestamp, Timestamp),
        first: Option<Timestamp>,
        (max_series, max_points): (usize, usize),
        thin: Option<crate::thin::Cut>,
        group_by: Option<&[String]>,
    ) -> Result<Vec<Series>, EngineError> {
        let request = SelectRequest {
            matchers: wire_matchers(matchers),
            start: wire_time(start),
            end: wire_time(end),
            first: first.map(wire_time),
            max_series,
            max_points,
            thin: match thin {
                Some(crate::thin::Cut::Counter(windows)) => Some(windows),
                _ => None,
            },
            extrema: match thin {
                Some(crate::thin::Cut::Extrema(windows)) => Some(windows),
                _ => None,
            },
            latest: match thin {
                Some(crate::thin::Cut::Latest(windows)) => Some(windows),
                _ => None,
            },
            edges: match thin {
                Some(crate::thin::Cut::Edges(windows)) => Some(windows),
                _ => None,
            },
            labels_only: false,
            projection: None,
            group_by: group_by.map(<[String]>::to_vec),
        };
        let body = serde_json::to_vec(&request).expect("serializable");
        let answers = self.fan_out(tenant, "/internal/v1/select", Some((start, end)), body)?;
        // Answers, decoded copies of every replica and the merge are all
        // alive at once: bound them before decoding, by their encoded size
        // (the answer plus its decoded points and labels, about three times it), rather
        // than after (8 GiB OOM with the merged rows under the bound,
        // 2026-12-01).
        // `fan_out` already holds the answers themselves.
        let encoded = answers.iter().map(|bytes| bytes.len()).sum::<usize>();
        let transient = (DECODED_PER_ENCODED_BYTE - 1) * encoded;
        self.reserve(transient)?;
        let rows = (|| {
            let parts = answers
                .into_iter()
                .map(|bytes| Selected::decode(bytes.as_slice()).map(|s| s.series))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| EngineError::Unavailable("malformed ingester answer"))?;
            let keep = if self.dialect == Dialect::VictoriaMetrics {
                2
            } else {
                1
            };
            let mut rows = merge(parts, first.map(|first| (first, keep)));
            // Replicas cut alike; cut their merge too, for an ingester that
            // answered in full.
            if let Some(windows) = &thin {
                for row in &mut rows {
                    cut_series(row, windows);
                }
            }
            if rows.len() > max_series {
                return Err(EngineError::Limit("query series"));
            }
            if rows.iter().map(|s| s.points.len()).sum::<usize>() > max_points {
                return Err(EngineError::Limit("query points"));
            }
            Ok(rows)
        })();
        self.release(transient + encoded);
        let rows = rows?;
        self.reserve(held_size(&rows))?;
        Ok(rows)
    }
}

/// Selections one query runs at once (`Source::select_many`).
const PARALLEL_SELECTS: usize = 4;

impl Source for Querier {
    fn subquery_cache(&self) -> Option<Arc<crate::query::SubqueryCache>> {
        self.subquery_cache.clone()
    }
    /// Ingesters answer from their indexes, with no points; one before
    /// 0.2.167 answers with the latest samples instead, alike but slower.
    fn series(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        range: (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Vec<artemis_protocol::remote_write::Label>>, EngineError> {
        self.label_index(
            tenant,
            matchers,
            range,
            &crate::query::Projection::All,
            (max_series, max_points),
        )
    }
    /// Each ingester projects and deduplicates before sending (one before
    /// 0.2.168 sends every label; the projection here cuts it alike).
    fn label_index(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        (start, end): (Timestamp, Timestamp),
        projection: &crate::query::Projection,
        (max_series, max_points): (usize, usize),
    ) -> Result<Vec<Vec<artemis_protocol::remote_write::Label>>, EngineError> {
        let request = SelectRequest {
            matchers: wire_matchers(matchers),
            start: wire_time(start),
            end: wire_time(end),
            first: Some(wire_time(end)),
            max_series,
            max_points,
            thin: None,
            extrema: None,
            latest: None,
            edges: None,
            labels_only: true,
            projection: Some(projection.clone()),
            group_by: None,
        };
        let body = serde_json::to_vec(&request).expect("serializable");
        let answers = self.fan_out(tenant, "/internal/v1/select", Some((start, end)), body)?;
        let encoded = answers.iter().map(|bytes| bytes.len()).sum::<usize>();
        let found = (|| {
            let mut found = std::collections::BTreeSet::new();
            for bytes in &answers {
                let part = Selected::decode(bytes.as_slice())
                    .map_err(|_| EngineError::Unavailable("malformed ingester answer"))?;
                let sets = projection.apply(part.series.into_iter().map(|s| s.labels).collect());
                for labels in sets {
                    found.insert(labels);
                    if found.len() > max_series {
                        return Err(EngineError::Limit("query series"));
                    }
                }
            }
            Ok(found.into_iter().collect())
        })();
        drop(answers);
        self.release(encoded);
        found
    }
    fn parallel_selects(&self) -> bool {
        true
    }

    /// Up to `PARALLEL_SELECTS` selections at a time, each on its own
    /// thread inside the runtime; what each holds of the memory bound moves
    /// to the query's thread, which gives it back when the query ends.
    fn select_many(
        &self,
        tenant: &str,
        calls: &[crate::query::Call],
    ) -> Vec<Result<Vec<Series>, EngineError>> {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return calls.iter().map(|call| call.run(self, tenant)).collect();
        };
        let deadline = DEADLINE_HERE.with(|here| here.get());
        let mut answers = Vec::with_capacity(calls.len());
        for batch in calls.chunks(PARALLEL_SELECTS) {
            let done: Vec<(Result<Vec<Series>, EngineError>, usize)> =
                std::thread::scope(|scope| {
                    let threads: Vec<_> = batch
                        .iter()
                        .map(|call| {
                            let handle = handle.clone();
                            scope.spawn(move || {
                                let _runtime = handle.enter();
                                DEADLINE_HERE.with(|here| here.set(deadline));
                                let answer = call.run(self, tenant);
                                (answer, HELD_HERE.with(|here| here.replace(0)))
                            })
                        })
                        .collect();
                    threads
                        .into_iter()
                        .map(|thread| {
                            thread.join().unwrap_or((
                                Err(EngineError::Unavailable("select thread failed")),
                                0,
                            ))
                        })
                        .collect()
                });
            for (answer, held) in done {
                HELD_HERE.with(|here| here.set(here.get() + held));
                answers.push(answer);
            }
        }
        answers
    }

    fn select(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        start: Timestamp,
        end: Timestamp,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        self.select_rows(
            tenant,
            matchers,
            (start, end),
            None,
            (max_series, max_points),
            None,
            None,
        )
    }

    fn select_cut(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        (start, end): (Timestamp, Timestamp),
        windows: crate::thin::Cut,
        (max_series, max_points): (usize, usize),
    ) -> Result<Vec<Series>, EngineError> {
        let enabled = match windows {
            crate::thin::Cut::Counter(_) => self.counter_pushdown,
            crate::thin::Cut::Extrema(_) => self.extrema_pushdown,
            crate::thin::Cut::Latest(_) => self.latest_pushdown,
            crate::thin::Cut::Edges(_) => self.extrema_pushdown,
        };
        if self.dialect != Dialect::VictoriaMetrics || !enabled {
            return Source::select(self, tenant, matchers, start, end, max_series, max_points);
        }
        self.select_rows(
            tenant,
            matchers,
            (start, end),
            None,
            (max_series, max_points),
            Some(windows),
            None,
        )
    }

    fn select_instant_window(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        (first, end): (Timestamp, Timestamp),
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        self.select_rows(
            tenant,
            matchers,
            (lookback_start, end),
            Some(first),
            (max_series, max_points),
            None,
            None,
        )
    }

    fn select_latest_grouped(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        (first, end): (Timestamp, Timestamp),
        by: &[String],
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        self.select_rows(
            tenant,
            matchers,
            (lookback_start, end),
            Some(first),
            (max_series, max_points),
            None,
            Some(by),
        )
    }

    fn select_instant_cut(
        &self,
        tenant: &str,
        matchers: &[Matcher],
        lookback_start: Timestamp,
        (first, end): (Timestamp, Timestamp),
        windows: crate::thin::Windows,
        max_series: usize,
        max_points: usize,
    ) -> Result<Vec<Series>, EngineError> {
        let cut = (self.dialect == Dialect::VictoriaMetrics && self.latest_pushdown)
            .then_some(crate::thin::Cut::Latest(windows));
        self.select_rows(
            tenant,
            matchers,
            (lookback_start, end),
            Some(first),
            (max_series, max_points),
            cut,
            None,
        )
    }

    fn query_limits(&self) -> QueryLimits {
        self.limits
    }

    fn dialect(&self) -> Dialect {
        self.dialect
    }
    fn latest_pushdown(&self) -> bool {
        self.latest_pushdown
    }

    fn metadata(&self, tenant: &str) -> Result<Vec<MetricMetadata>, EngineError> {
        let parts = self.fan_out(tenant, "/internal/v1/metadata", None, Vec::new())?;
        let encoded = parts.iter().map(Vec::len).sum::<usize>();
        let families = (|| -> Result<_, EngineError> {
            let mut families = BTreeMap::new();
            for bytes in parts {
                let answer = WriteRequest::decode(bytes.as_slice())
                    .map_err(|_| EngineError::Unavailable("malformed ingester answer"))?;
                for entry in answer.metadata {
                    families
                        .entry(entry.metric_family_name.clone())
                        .or_insert(entry);
                }
            }
            Ok(families)
        })();
        // No query holds metadata: give the answers back here.
        self.release(encoded);
        Ok(families?.into_values().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Point, Value};

    #[test]
    fn a_query_deadline_cuts_request_timeouts_and_ends_the_query() {
        let cluster = Duration::from_secs(30);
        // No query deadline: the cluster timeout.
        assert_eq!(request_timeout(cluster).unwrap(), cluster);
        {
            let _outer = QueryDeadline::within(Duration::from_secs(5));
            let left = request_timeout(cluster).unwrap();
            assert!(left <= Duration::from_secs(5) && left > Duration::from_secs(4));
            {
                // An inner deadline keeps the outer one.
                let _inner = QueryDeadline::within(Duration::from_secs(60));
                assert!(request_timeout(cluster).unwrap() <= Duration::from_secs(5));
            }
            assert!(request_timeout(cluster).unwrap() <= Duration::from_secs(5));
        }
        // Dropped: back to none.
        assert_eq!(request_timeout(cluster).unwrap(), cluster);
        let _spent = QueryDeadline::within(Duration::ZERO);
        assert!(matches!(
            request_timeout(cluster),
            Err(EngineError::Unavailable(QUERY_DEADLINE))
        ));
    }

    fn series(labels: &[(&str, &str)], points: &[i64]) -> Series {
        Series {
            labels: labels
                .iter()
                .map(|(n, v)| Label {
                    name: (*n).into(),
                    value: (*v).into(),
                })
                .collect(),
            points: points
                .iter()
                .map(|ms| Point::new(Timestamp::milliseconds(*ms), Value::float(*ms as f64)))
                .collect(),
        }
    }

    #[test]
    fn lowering_queues_keeps_leftover_spools_for_their_ingester() {
        use artemis_protocol::remote_write::{Sample, TimeSeries};
        let dir = tempfile::tempdir().unwrap();
        let tokens = dir.path().join("tokens");
        std::fs::write(&tokens, "t secret\n").unwrap();
        let mut config = ClusterConfig {
            role: Role::Distributor,
            ingesters: vec!["http://a:9009".into(), "http://b:9009/".into()],
            replication: 1,
            spool_dir: Some(dir.path().join("spool")),
            tokens_file: Some(tokens),
            queues_per_ingester: 4,
            ..Default::default()
        };
        let pending = |lanes: &[Arc<Lane>]| -> u64 {
            lanes
                .iter()
                .map(|lane| lane.spool.lock().unwrap().pending_bytes())
                .sum()
        };
        let wide = Distributor::open(&config).unwrap();
        let request = WriteRequest {
            timeseries: (0..256)
                .map(|i| TimeSeries {
                    labels: vec![Label {
                        name: "__name__".into(),
                        value: format!("m{i}"),
                    }],
                    samples: vec![Sample {
                        value: Some(1.0),
                        timestamp: 1,
                    }],
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        assert_eq!(wide.accept("t", request).unwrap(), 256);
        let total = pending(&wide.lanes);
        let past: Vec<Arc<Lane>> = wide
            .lanes
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 4 >= 1)
            .map(|(_, l)| l.clone())
            .collect();
        let past = pending(&past);
        assert!(past > 0 && past < total);
        drop(wide);

        // One queue per ingester now: queues 1..3 still go to their ingester.
        config.queues_per_ingester = 1;
        let narrow = Distributor::open(&config).unwrap();
        assert_eq!(narrow.lanes.len(), 2);
        assert_eq!(narrow.draining.len(), 6);
        assert_eq!(pending(&narrow.draining), past);
        assert_eq!(pending(&narrow.lanes) + pending(&narrow.draining), total);
        for lane in &narrow.draining {
            assert!(
                narrow
                    .lanes
                    .iter()
                    .any(|l| l.url == lane.url && Arc::ptr_eq(&l.sends, &lane.sends))
            );
        }
        let mut text = String::new();
        narrow.stats(&mut text);
        let reported: u64 = text
            .lines()
            .filter(|line| line.starts_with("artemis_distributor_spool_bytes{"))
            .map(|line| line.rsplit(' ').next().unwrap().parse::<u64>().unwrap())
            .sum();
        assert_eq!(reported, total);
        drop(narrow);

        // Back to four: nothing is past the count, nothing drains.
        config.queues_per_ingester = 4;
        assert!(Distributor::open(&config).unwrap().draining.is_empty());
    }

    /// A store that answers every select with `rows`, `after` a while.
    async fn answering(rows: Vec<Series>, after: Duration) -> String {
        let body = Selected { series: rows }.encode_to_vec();
        let app = axum::Router::new().fallback(move || {
            let body = body.clone();
            async move {
                tokio::time::sleep(after).await;
                body
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }

    /// Two owners hold `b`: one answers late, the other at once but only
    /// what came after its volume was replaced.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_ingester_with_a_hole_does_not_stand_in_for_a_slow_replica() {
        use artemis_cluster::holes::Hole;
        const SLOW: Duration = Duration::from_millis(1_500);
        let dir = tempfile::tempdir().unwrap();
        let tokens = dir.path().join("tokens");
        std::fs::write(&tokens, "t secret\n").unwrap();
        let b = |points: &[i64]| vec![series(&[("__name__", "b")], points)];
        let other = answering(vec![], Duration::ZERO).await;
        let slow = answering(b(&[1_000, 2_000, 3_000]), SLOW).await;
        let holed = answering(b(&[3_000]), Duration::ZERO).await;
        // Nothing listens here.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let down = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let hole = |until_ms| {
            vec![Hole {
                ingester: holed.clone(),
                from_ms: 0,
                until_ms,
            }]
        };
        let read = |ingesters: [&String; 3], holes: Vec<Hole>, start: i64| {
            let querier = Querier::open(
                &ClusterConfig {
                    role: Role::Querier,
                    ingesters: ingesters.map(Clone::clone).to_vec(),
                    replication: 2,
                    tokens_file: Some(tokens.clone()),
                    holes,
                    ..Default::default()
                },
                QueryLimits::default(),
                Dialect::default(),
            )
            .unwrap();
            tokio::task::spawn_blocking(move || {
                let began = Instant::now();
                let rows = querier.select_rows(
                    "t",
                    &[],
                    (
                        Timestamp::milliseconds(start),
                        Timestamp::milliseconds(4_000),
                    ),
                    None,
                    (100, 100),
                    None,
                    None,
                );
                let points = rows.map(|rows| {
                    rows.iter()
                        .flat_map(|row| &row.points)
                        .map(|point| point.timestamp.unwrap().millis)
                        .collect::<Vec<_>>()
                });
                (points, began.elapsed())
            })
        };
        // Not told of the hole, two answers seem to cover the ring.
        let (points, _) = read([&other, &slow, &holed], vec![], 0).await.unwrap();
        assert_eq!(points.unwrap(), [3_000]);
        // Told, the querier waits for the replica that has the samples.
        for until in [Some(3_000), None] {
            let (points, _) = read([&other, &slow, &holed], hole(until), 0).await.unwrap();
            assert_eq!(points.unwrap(), [1_000, 2_000, 3_000]);
        }
        // Past the hole the ingester counts again.
        let (points, took) = read([&other, &slow, &holed], hole(Some(3_000)), 3_000)
            .await
            .unwrap();
        assert_eq!(points.unwrap(), [3_000]);
        assert!(took < SLOW, "{took:?}");
        // With the other replica down, only the hole makes the read fail.
        let (points, _) = read([&other, &down, &holed], hole(Some(3_000)), 0)
            .await
            .unwrap();
        assert!(matches!(points, Err(EngineError::Unavailable(_))));
        let (points, _) = read([&other, &down, &holed], hole(Some(3_000)), 3_000)
            .await
            .unwrap();
        assert_eq!(points.unwrap(), [3_000]);
        // A hole's owner that is down or slow costs its reads nothing.
        let (points, _) = read(
            [&other, &holed, &down],
            vec![Hole {
                ingester: down.clone(),
                from_ms: 0,
                until_ms: None,
            }],
            0,
        )
        .await
        .unwrap();
        assert_eq!(points.unwrap(), [3_000]);
        let (points, took) = read(
            [&other, &holed, &slow],
            vec![Hole {
                ingester: slow.clone(),
                from_ms: 0,
                until_ms: None,
            }],
            0,
        )
        .await
        .unwrap();
        assert_eq!(points.unwrap(), [3_000]);
        assert!(took < QUORUM_GRACE, "{took:?}");
    }

    #[test]
    fn replicas_merge_into_one_series_without_duplicates() {
        let a = vec![
            series(&[("__name__", "up")], &[1, 2, 3]),
            series(&[("__name__", "x")], &[5]),
        ];
        let b = vec![series(&[("__name__", "up")], &[2, 3, 4])];
        let merged = merge(vec![a, b], None);
        assert_eq!(merged.len(), 2);
        let up = merged.iter().find(|s| s.labels[0].value == "up").unwrap();
        let times: Vec<i64> = up
            .points
            .iter()
            .map(|p| p.timestamp.unwrap().millis)
            .collect();
        assert_eq!(times, vec![1, 2, 3, 4]);
    }

    #[test]
    fn an_instant_window_keeps_only_the_latest_points_before_the_first_evaluation() {
        let a = vec![series(&[("__name__", "up")], &[1, 3, 10])];
        let b = vec![series(&[("__name__", "up")], &[2, 4, 11])];
        let merged = merge(vec![a, b], Some((Timestamp::milliseconds(5), 1)));
        let times: Vec<i64> = merged[0]
            .points
            .iter()
            .map(|p| p.timestamp.unwrap().millis)
            .collect();
        assert_eq!(times, vec![4, 10, 11]);
    }

    #[test]
    fn the_series_key_ignores_label_order_and_records_round_trip() {
        let l = |n: &str, v: &str| Label {
            name: n.into(),
            value: v.into(),
        };
        assert_eq!(
            series_key("t", &[l("a", "1"), l("b", "2")]),
            series_key("t", &[l("b", "2"), l("a", "1")])
        );
        assert_ne!(
            series_key("t", &[l("a", "1")]),
            series_key("u", &[l("a", "1")])
        );
        let request = WriteRequest {
            timeseries: vec![],
            metadata: vec![],
        };
        let bytes = record("artemis", &request).unwrap();
        assert_eq!(split_record(&bytes).unwrap().0, "artemis");
    }

    #[test]
    fn regex_matchers_survive_the_wire() {
        let regex = regex::Regex::new("^(?:a.*)$").unwrap();
        let wire = wire_matchers(&[
            Matcher::Regex("job".into(), regex, true),
            Matcher::Equal("x".into(), "y".into()),
        ]);
        let back = matchers_of(wire).unwrap();
        assert!(
            matches!(&back[0], Matcher::Regex(name, regex, true) if name == "job" && regex.is_match("abc") && !regex.is_match("ba"))
        );
    }
}
