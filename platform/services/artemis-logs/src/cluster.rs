//! Sharding (`[cluster]`), as artemis-metrics and artemis-traces do it.
//! One binary, four roles:
//!
//! - `single` (default) and `ingester`: the store as it always was. An
//!   ingester holds the streams the ring gives it, and answers queriers'
//!   metric reads in halves (`x-artemis-partial`) besides.
//! - `distributor`: applies the Loki compatibility rules once, splits each
//!   push by stream over the ring and queues each ingester's share in its
//!   own disk spool before acknowledging; a sender per queue drains it to
//!   the ingester's `/artemis/v1/streams`.
//! - `querier`: asks every ingester (and the single store it replaced, for
//!   reads that start before `history_until_ms`) and merges: log lines by
//!   time under the limit, discovery as unions, and range aggregations from
//!   their halves (count-like series summed, unwrapped samples windowed
//!   here), with vector aggregations applied after. A stream lives on one
//!   ingester, so every merge is exact.
//!
//! One store on one node took every RUM, replay and log page (2026-12-03).

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use artemis_cluster::{
    hash64,
    holes::Holes,
    ring::Ring,
    spool::{Spool, SpoolError},
};
use prost::Message;
use serde::Deserialize;
use serde_json::{Value, json};
use tonic::Status;

use crate::{
    api::{self, Read},
    engine::{Labels, MetricParts, MetricSeries},
    model::{Label, Stream},
};

/// Records one send may join: each holds at most `RECORD_EVENTS` events
/// and `RECORD_STREAMS` streams, and a push takes 4096 and 256.
const RECORDS_PER_SEND: usize = 4;
const RECORD_EVENTS: usize = 1024;
const RECORD_STREAMS: usize = 64;
/// Header asking an ingester for a metric read's halves.
pub const PARTIAL_HEADER: &str = "x-artemis-partial";
/// Header naming, for a read with replication, the ring (`fingerprint`),
/// the ingester asked and the ingesters that are live:
/// `<fingerprint>;<self>;<live,...>`. The ingester then answers only the
/// streams it is the chosen live owner of (balanced: picked by key hash).
pub const LIVE_HEADER: &str = artemis_cluster::live::HEADER;
/// The ingesters' internal write route.
pub const STREAMS_PATH: &str = "/artemis/v1/streams";

/// Streams as the distributors send them; concatenated encodings are the
/// union of their streams.
#[derive(Clone, PartialEq, Message)]
pub struct StreamBatch {
    #[prost(message, repeated, tag = "1")]
    pub streams: Vec<Stream>,
}

#[derive(Clone, PartialEq, Message)]
pub struct PartialSeries {
    #[prost(message, repeated, tag = "1")]
    pub labels: Vec<Label>,
    #[prost(uint64, repeated, tag = "2")]
    pub times: Vec<u64>,
    #[prost(double, repeated, tag = "3")]
    pub values: Vec<f64>,
}

/// `MetricParts` on the wire: count-like series (times in ms) and
/// unwrapped samples (times in ns).
#[derive(Clone, PartialEq, Message)]
pub struct Partial {
    #[prost(message, repeated, tag = "1")]
    pub counts: Vec<PartialSeries>,
    #[prost(message, repeated, tag = "2")]
    pub samples: Vec<PartialSeries>,
}

impl Partial {
    pub(crate) fn from_parts(parts: MetricParts) -> Self {
        let series = |labels: &[Label], samples: Vec<(u64, f64)>| {
            let (times, values) = samples.into_iter().unzip();
            PartialSeries {
                labels: labels.to_vec(),
                times,
                values,
            }
        };
        Self {
            counts: parts
                .counts
                .into_iter()
                .map(|s| series(&s.labels, s.samples))
                .collect(),
            samples: parts
                .values
                .into_iter()
                .map(|(labels, samples)| series(&labels, samples))
                .collect(),
        }
    }
}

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
    /// Owners per stream. Above 1, queriers send `x-artemis-live` and
    /// ingesters (given the same `ingesters` and `replication`) answer each
    /// stream from one live owner only (picked by key hash).
    pub replication: usize,
    /// The distributor's spools, one directory per ingester queue.
    pub spool_dir: Option<PathBuf>,
    /// Pending bytes one ingester's spool may hold.
    pub spool_max_bytes: u64,
    /// Lines of `tenant token`: the credential (read and write) this node
    /// presents to the ingesters for each tenant.
    pub tokens_file: Option<PathBuf>,
    pub timeout_ms: u64,
    pub queues_per_ingester: usize,
    pub sends_per_ingester: usize,
    /// Largest protobuf body one send carries (below 16 MiB, a push's
    /// limit).
    pub send_bytes: usize,
    /// The single store the ring replaced: asked as well for reads that
    /// start before `history_until_ms`.
    pub history: Option<String>,
    pub history_until_ms: u64,
    pub history_tokens_file: Option<PathBuf>,
    /// Querier: spans of time an ingester does not hold in full. Reads that
    /// meet one leave it out: the other owners answer its streams.
    pub holes: Vec<artemis_cluster::holes::Hole>,
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            role: Role::Single,
            ingesters: Vec::new(),
            replication: 1,
            spool_dir: None,
            spool_max_bytes: 8 << 30,
            tokens_file: None,
            timeout_ms: 60_000,
            queues_per_ingester: 2,
            sends_per_ingester: 2,
            send_bytes: 4 << 20,
            history: None,
            history_until_ms: 0,
            history_tokens_file: None,
            holes: Vec::new(),
        }
    }
}

impl ClusterConfig {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self.role {
            Role::Single => return Ok(()),
            Role::Ingester => {
                // The ring is optional for an ingester: without it, it
                // answers every stream it holds.
                if !self.ingesters.is_empty()
                    && !(1..=self.ingesters.len()).contains(&self.replication)
                {
                    return Err("cluster.replication must be between 1 and the ingesters");
                }
                return Ok(());
            }
            Role::Distributor | Role::Querier => {}
        }
        if self.ingesters.is_empty() || self.ingesters.len() > 64 {
            return Err("cluster.ingesters needs 1 to 64 members");
        }
        if !(1..=self.ingesters.len()).contains(&self.replication) {
            return Err("cluster.replication must be between 1 and the ingesters");
        }
        if self.tokens_file.is_none() {
            return Err("cluster.tokens_file is required");
        }
        if self.role == Role::Distributor
            && (self.spool_dir.is_none()
                || !(1..=16).contains(&self.queues_per_ingester)
                || !(1..=16).contains(&self.sends_per_ingester)
                || !(1 << 16..=12 << 20).contains(&self.send_bytes))
        {
            return Err(
                "cluster distributor needs spool_dir, 1-16 queues and sends, 64 KiB-12 MiB sends",
            );
        }
        if self.history.is_some() && self.history_tokens_file.is_none() {
            return Err("cluster.history needs history_tokens_file");
        }
        if !(1_000..=600_000).contains(&self.timeout_ms) {
            return Err("cluster.timeout_ms must be 1 s to 10 min");
        }
        Ok(())
    }
}

fn read_token_lines(path: Option<&std::path::Path>) -> Result<HashMap<String, String>, String> {
    let Some(path) = path else {
        return Ok(HashMap::new());
    };
    Ok(std::fs::read_to_string(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            Some((parts.next()?.to_owned(), parts.next()?.to_owned()))
        })
        .collect())
}

/// The ring key of a stream: its labels, as the engine normalizes them.
pub fn stream_key(labels: &[Label]) -> u64 {
    let mut sorted: Vec<&Label> = labels.iter().collect();
    sorted.sort();
    let mut bytes = Vec::new();
    for label in sorted {
        bytes.extend_from_slice(label.name.as_bytes());
        bytes.push(0);
        bytes.extend_from_slice(label.value.as_bytes());
        bytes.push(0);
    }
    hash64(&bytes)
}

/// The `x-artemis-live` value for ring member `me` with `live` members.
/// Balanced (`;b`): each stream is answered by the live owner its key's
/// hash picks, so both copies of a busy namespace share its reads.
pub fn live_header(ring: &Ring, me: usize, live: &[usize]) -> String {
    artemis_cluster::live::balanced_header(ring, me, live)
}

/// An ingester's filter for `x-artemis-live`: the streams whose first live
/// owner is the ingester asked. `Err` for a header of another ring.
pub fn owner_filter(
    ring: &Arc<Ring>,
    header: &str,
) -> Result<crate::engine::StreamFilter, &'static str> {
    let live = artemis_cluster::live::Live::parse(ring, header)?;
    let ring = ring.clone();
    Ok(Arc::new(move |labels: &[Label]| {
        live.answers(&ring, stream_key(labels))
    }))
}

// ---------------------------------------------------------------------------
// Distributor

fn record(tenant: &str, body: &[u8]) -> Option<Vec<u8>> {
    let tenant_len = u16::try_from(tenant.len()).ok()?;
    let compressed = zstd::bulk::compress(body, 1).ok()?;
    let mut out = Vec::with_capacity(2 + tenant.len() + compressed.len());
    out.extend_from_slice(&tenant_len.to_le_bytes());
    out.extend_from_slice(tenant.as_bytes());
    out.extend_from_slice(&compressed);
    Some(out)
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

struct Lane {
    url: String,
    sends: Arc<tokio::sync::Semaphore>,
    spool: Mutex<Spool>,
    wake: tokio::sync::Notify,
    stats: LaneStats,
}

enum Delivery {
    Done,
    Retry,
    Refused,
}

/// Whether the queues' disk takes writes. A volume that failed under a
/// running distributor left it ready and refusing every push, and the
/// buffers kept their connections to it: no log was stored for 58 hours
/// (2026-12-20). Not ready, it gets no new connection; ended, it drops the
/// old ones, and its volume is mounted again.
struct Disk {
    probe: PathBuf,
    began: std::time::Instant,
    /// Milliseconds after `began` of the last write that reached the disk.
    written: AtomicU64,
}

impl Disk {
    const PROBE_EVERY: Duration = Duration::from_secs(5);
    const READY_FOR: Duration = Duration::from_secs(20);
    const FAILED_AFTER: Duration = Duration::from_secs(120);

    fn new(dir: &std::path::Path) -> Self {
        Self {
            probe: dir.join("disk.probe"),
            began: std::time::Instant::now(),
            written: AtomicU64::new(0),
        }
    }

    fn write(&self) -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::File::create(&self.probe)?;
        file.write_all(b"artemis")?;
        file.sync_all()?;
        self.written
            .store(self.began.elapsed().as_millis() as u64, Ordering::Release);
        Ok(())
    }

    /// Since the last write; a write that hangs counts as none.
    fn silent(&self) -> Duration {
        self.began
            .elapsed()
            .saturating_sub(Duration::from_millis(self.written.load(Ordering::Acquire)))
    }
}

pub struct Distributor {
    disk: Arc<Disk>,
    ring: Ring,
    queues: usize,
    /// Ring member `m`, queue `q` is `lanes[m * queues + q]`.
    lanes: Vec<Arc<Lane>>,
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
        for (index, member) in ring.members().iter().enumerate() {
            let sends = Arc::new(tokio::sync::Semaphore::new(config.sends_per_ingester));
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
        Ok(Self {
            disk: Arc::new(Disk::new(&dir)),
            ring,
            queues,
            lanes,
            tokens: read_token_lines(config.tokens_file.as_deref())?,
            timeout: Duration::from_millis(config.timeout_ms),
            send_bytes: config.send_bytes,
        })
    }

    /// Queues each stream with its owners; returns the events queued.
    /// Refused only when no owner could queue its share.
    pub fn accept(&self, tenant: &str, streams: Vec<Stream>) -> Result<usize, Status> {
        if !self.tokens.contains_key(tenant) {
            return Err(Status::permission_denied(
                "tenant has no cluster credential",
            ));
        }
        let mut parts: Vec<Vec<Stream>> = vec![Vec::new(); self.lanes.len()];
        let mut events = 0;
        for stream in streams {
            events += stream.events.len();
            let key = stream_key(&stream.labels);
            let queue = (key >> 40) as usize % self.queues;
            let owners = self.ring.owners(key);
            for owner in &owners {
                parts[owner * self.queues + queue].push(stream.clone());
            }
        }
        let mut queued = Vec::new();
        let mut failed = 0;
        for (index, part) in parts.into_iter().enumerate() {
            if part.is_empty() {
                continue;
            }
            let lane = &self.lanes[index];
            let chunks = chunk_streams(part, self.send_bytes);
            let mut appended = true;
            let result = {
                let mut spool = lane.spool.lock().unwrap_or_else(|p| p.into_inner());
                let mut result = Ok(());
                for chunk in &chunks {
                    let Some(bytes) = record(tenant, &chunk.encode_to_vec()) else {
                        appended = false;
                        continue;
                    };
                    result = spool.append(&bytes);
                    if result.is_err() {
                        break;
                    }
                }
                result.and_then(|()| spool.sync_handle())
            };
            match result {
                Ok(file) if appended => queued.push((index, file)),
                Ok(_) => failed += 1,
                Err(error) => {
                    failed += 1;
                    lane.stats.dropped.fetch_add(1, Ordering::Relaxed);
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
            return Err(Status::unavailable("distributor spool sync failed"));
        }
        for (index, _) in &queued {
            self.lanes[*index].wake.notify_one();
        }
        if queued.is_empty() && failed > 0 {
            return Err(Status::resource_exhausted("distributor spools are full"));
        }
        Ok(events)
    }

    /// Starts one sender per queue; call inside the runtime.
    pub fn start(self: &Arc<Self>) {
        let client = reqwest::Client::new();
        for lane in &self.lanes {
            let lane = lane.clone();
            let this = self.clone();
            let client = client.clone();
            tokio::spawn(async move { this.send(lane, client).await });
        }
        // Its own thread: a write to a failed volume may never return.
        let disk = self.disk.clone();
        std::thread::spawn(move || {
            loop {
                if let Err(error) = disk.write() {
                    tracing::error!(%error, "distributor spool disk takes no writes");
                }
                std::thread::sleep(Disk::PROBE_EVERY);
            }
        });
    }

    /// Whether the queues can take a push now.
    pub fn ready(&self) -> bool {
        self.disk.silent() < Disk::READY_FOR
    }

    /// Returns when the queues' disk has taken no write for two minutes.
    pub async fn disk_failed(&self) {
        while self.disk.silent() < Disk::FAILED_AFTER {
            tokio::time::sleep(Disk::PROBE_EVERY).await;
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
                        .peek(256, 64 << 20)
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
            // Consecutive records of one tenant go as one request: encoded
            // export requests concatenate into their union.
            let mut done = 0;
            let mut retry = false;
            while done < records.len() {
                let Some((tenant, _)) = split_record(&records[done]) else {
                    lane.stats.refused.fetch_add(1, Ordering::Relaxed);
                    done += 1;
                    continue;
                };
                let mut body = Vec::new();
                let mut end = done;
                while end < records.len()
                    && end - done < RECORDS_PER_SEND
                    && let Some((other, compressed)) = split_record(&records[end])
                    && other == tenant
                {
                    let Ok(bytes) = zstd::bulk::decompress(compressed, 64 << 20) else {
                        break;
                    };
                    if end > done && body.len() + bytes.len() > self.send_bytes {
                        break;
                    }
                    body.extend_from_slice(&bytes);
                    end += 1;
                }
                let delivery = if end == done {
                    end += 1;
                    Delivery::Refused
                } else {
                    self.deliver(&client, &lane, tenant, body).await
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
                let ack_lane = lane.clone();
                let result = tokio::task::spawn_blocking(move || {
                    ack_lane
                        .spool
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .ack(done)
                })
                .await;
                if let Ok(Err(error)) = result {
                    tracing::error!(%error, "distributor spool ack failed");
                }
            }
            if retry {
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(10));
            }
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
            .post(format!("{}{STREAMS_PATH}", lane.url))
            .bearer_auth(token)
            .header("content-type", artemis_protocol::PROTOBUF)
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
                let status = answer.status().as_u16();
                let reason: String = answer
                    .text()
                    .await
                    .unwrap_or_default()
                    .chars()
                    .take(200)
                    .collect();
                tracing::warn!(ingester = %lane.url, status, %reason, "ingester refused a log write");
                Delivery::Refused
            }
            Err(_) => Delivery::Retry,
        }
    }

    /// Per ingester, summed over its queues, in Prometheus text.
    pub fn stats(&self, text: &mut String) {
        use std::fmt::Write;
        #[allow(clippy::type_complexity)]
        let families: [(&str, &str, &dyn Fn(&Lane) -> u64); 5] = [
            (
                "artemis_logs_distributor_delivered_records_total",
                "counter",
                &|l| l.stats.delivered.load(Ordering::Relaxed),
            ),
            ("artemis_logs_distributor_dropped_total", "counter", &|l| {
                l.stats.dropped.load(Ordering::Relaxed)
            }),
            ("artemis_logs_distributor_retries_total", "counter", &|l| {
                l.stats.retries.load(Ordering::Relaxed)
            }),
            (
                "artemis_logs_distributor_refused_records_total",
                "counter",
                &|l| l.stats.refused.load(Ordering::Relaxed),
            ),
            ("artemis_logs_distributor_spool_bytes", "gauge", &|l| {
                l.spool
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .pending_bytes()
            }),
        ];
        for (name, kind, value) in families {
            let _ = writeln!(text, "# TYPE {name} {kind}");
            for lanes in self.lanes.chunks(self.queues) {
                let total: u64 = lanes.iter().map(|lane| value(lane)).sum();
                let _ = writeln!(text, "{name}{{ingester=\"{}\"}} {total}", lanes[0].url);
            }
        }
    }
}

/// Streams in records small enough for `RECORDS_PER_SEND` of them to make
/// one push; a stream with more events than a record is split.
fn chunk_streams(streams: Vec<Stream>, send_bytes: usize) -> Vec<StreamBatch> {
    let limit = (send_bytes / RECORDS_PER_SEND).max(1);
    let mut chunks = Vec::new();
    let mut chunk = StreamBatch::default();
    let (mut events, mut bytes) = (0, 0);
    for stream in streams {
        let mut current: Option<Stream> = None;
        for event in stream.events {
            let size = event.encoded_len() + 8;
            let full = events >= RECORD_EVENTS
                || (events > 0 && bytes + size > limit)
                || (current.is_none() && chunk.streams.len() >= RECORD_STREAMS);
            if full {
                chunk.streams.extend(current.take());
                chunks.push(std::mem::take(&mut chunk));
                (events, bytes) = (0, 0);
            }
            current
                .get_or_insert_with(|| Stream {
                    labels: stream.labels.clone(),
                    events: Vec::new(),
                })
                .events
                .push(event);
            events += 1;
            bytes += size;
        }
        chunk.streams.extend(current);
    }
    if !chunk.streams.is_empty() {
        chunks.push(chunk);
    }
    chunks
}

// ---------------------------------------------------------------------------
// Querier

struct Member {
    url: String,
    tokens: HashMap<String, String>,
}

pub struct Querier {
    ring: Arc<Ring>,
    ingesters: Vec<Member>,
    holes: Holes,
    history: Option<Member>,
    history_until_ns: u64,
    client: reqwest::Client,
    timeout: Duration,
}

impl Querier {
    pub fn open(config: &ClusterConfig) -> Result<Self, String> {
        let ring = Ring::new(&config.ingesters, config.replication).map_err(|e| e.to_string())?;
        let tokens = read_token_lines(config.tokens_file.as_deref())?;
        let ingesters = ring
            .members()
            .iter()
            .map(|url| Member {
                url: url.trim_end_matches('/').to_owned(),
                tokens: tokens.clone(),
            })
            .collect();
        let history = match &config.history {
            Some(url) => Some(Member {
                url: url.trim_end_matches('/').to_owned(),
                tokens: read_token_lines(config.history_tokens_file.as_deref())?,
            }),
            None => None,
        };
        Ok(Self {
            holes: Holes::new(ring.members(), &ring, &config.holes)?,
            ring: Arc::new(ring),
            ingesters,
            history,
            history_until_ns: config.history_until_ms.saturating_mul(1_000_000),
            // An ingester whose site is cut off drops packets: without a
            // connect timeout reads waited out their whole timeout (the
            // DRC outage, 2026-12-06).
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(2))
                .build()
                .map_err(|e| e.to_string())?,
            timeout: Duration::from_millis(config.timeout_ms),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn ask(
        &self,
        member: &Member,
        tenant: &str,
        path: &str,
        form: &str,
        categorized: bool,
        partial: bool,
        live: Option<String>,
    ) -> Result<bytes::Bytes, Status> {
        let token = member
            .tokens
            .get(tenant)
            .ok_or_else(|| Status::permission_denied("tenant has no cluster credential"))?;
        let mut request = self
            .client
            .post(format!("{}{path}", member.url))
            .bearer_auth(token)
            .header("content-type", "application/x-www-form-urlencoded")
            .timeout(self.timeout)
            .body(form.to_owned());
        if categorized {
            request = request.header("x-loki-response-encoding-flags", "categorize-labels");
        }
        if partial {
            request = request.header(PARTIAL_HEADER, "1");
        }
        if let Some(live) = live {
            request = request.header(LIVE_HEADER, live);
        }
        let answer = request.send().await.map_err(|error| {
            if error.is_timeout() {
                Status::deadline_exceeded("ingester read timed out")
            } else {
                Status::unavailable("ingester read failed")
            }
        })?;
        let status = answer.status().as_u16();
        let body = answer
            .bytes()
            .await
            .map_err(|_| Status::unavailable("ingester answer was cut"))?;
        match status {
            200 => Ok(body),
            400 | 413 => Err(Status::invalid_argument(
                ingester_message(&body).unwrap_or_else(|| "ingester refused the query".into()),
            )),
            // The ingester's own reason (a query budget or its request
            // slots) reaches the caller: both are 429 at the querier.
            429 => Err(Status::resource_exhausted(
                ingester_message(&body)
                    .filter(|message| !message.is_empty())
                    .map(|message| format!("an ingester is at capacity: {message}"))
                    .unwrap_or_else(|| "an ingester is at capacity".into()),
            )),
            _ => Err(Status::unavailable(format!(
                "an ingester answered {status}"
            ))),
        }
    }

    /// Every ingester, and the history store when the read (`span`, in ns)
    /// starts before its end; an error when any of them failed. With
    /// replication, an ingester with a hole in the span is not asked, each
    /// ingester answers the streams it is the chosen live owner of; an
    /// ingester that cannot be reached is left out and the others asked
    /// again, while every stream still has a live owner.
    async fn fan_out(
        &self,
        tenant: &str,
        path: &str,
        form: &str,
        span: (u64, u64),
        categorized: bool,
        partial: bool,
    ) -> Result<Vec<bytes::Bytes>, Status> {
        let history = self
            .history
            .as_ref()
            .filter(|_| span.0 < self.history_until_ns);
        let replicated = self.ring.replication() > 1;
        let all: Vec<usize> = (0..self.ingesters.len()).collect();
        let millis = |ns: u64| i64::try_from(ns / 1_000_000).unwrap_or(i64::MAX);
        let holes = self.holes.during(millis(span.0), millis(span.1));
        let mut live = artemis_cluster::live::without(&self.ring, &all, &holes).unwrap_or(all);
        let mut history_body = None;
        loop {
            let asks = live.iter().map(|&member| {
                let header = replicated.then(|| live_header(&self.ring, member, &live));
                self.ask(
                    &self.ingesters[member],
                    tenant,
                    path,
                    form,
                    categorized,
                    partial,
                    header,
                )
            });
            let (answers, history_answer) = match (history, history_body.is_none()) {
                (Some(history), true) => {
                    let (answers, history_answer) = tokio::join!(
                        futures_join_all(asks),
                        self.ask(history, tenant, path, form, categorized, partial, None)
                    );
                    (answers, Some(history_answer))
                }
                _ => (futures_join_all(asks).await, None),
            };
            if let Some(answer) = history_answer {
                history_body = Some(answer?);
            }
            let mut bodies = Vec::with_capacity(answers.len() + 1);
            let mut down = Vec::new();
            let mut first_error = None;
            for (member, answer) in live.iter().zip(answers) {
                match answer {
                    Ok(body) => bodies.push(body),
                    Err(status)
                        if replicated
                            && matches!(
                                status.code(),
                                tonic::Code::Unavailable | tonic::Code::DeadlineExceeded
                            ) =>
                    {
                        down.push(*member);
                        first_error.get_or_insert(status);
                    }
                    Err(status) => return Err(status),
                }
            }
            if let Some(status) = first_error {
                let Some(rest) = artemis_cluster::live::without(&self.ring, &live, &down) else {
                    return Err(status);
                };
                live = rest;
                tracing::warn!(down = ?down, "logs read retried without unreachable ingesters");
                continue;
            }
            bodies.extend(history_body);
            return Ok(bodies);
        }
    }

    /// A read (not a constant) answered from the ingesters, as the single
    /// store would answer it.
    pub(crate) async fn read(
        &self,
        tenant: &str,
        path: &str,
        form: &str,
        read: Read,
        categorized: bool,
    ) -> Result<Value, Status> {
        let span = read.span().unwrap_or((0, u64::MAX));
        let data = match read {
            Read::Range {
                direction, limit, ..
            } => {
                let bodies = self
                    .fan_out(tenant, path, form, span, categorized, false)
                    .await?;
                merge_streams(
                    &bodies,
                    direction == crate::query::Direction::Backward,
                    limit,
                    categorized,
                )?
            }
            Read::Series { .. } => {
                let bodies = self.fan_out(tenant, path, form, span, false, false).await?;
                let mut union: Vec<Value> = Vec::new();
                let mut seen = std::collections::BTreeSet::new();
                for body in &bodies {
                    let data = parse_data(body)?;
                    for item in data.as_array().into_iter().flatten() {
                        if seen.insert(item.to_string()) {
                            union.push(item.clone());
                        }
                    }
                }
                if union.iter().all(Value::is_string) {
                    union.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
                }
                Value::Array(union)
            }
            Read::Metric {
                query,
                start,
                end,
                step,
            } => {
                let bodies = self.fan_out(tenant, path, form, span, false, true).await?;
                let mut partials = Vec::with_capacity(bodies.len());
                for body in &bodies {
                    partials.push(
                        Partial::decode(body.as_ref())
                            .map_err(|_| Status::unavailable("an ingester sent a bad partial"))?,
                    );
                }
                let leaf = merge_partials(
                    partials,
                    query.range(),
                    start,
                    end,
                    step.unwrap_or(1_000_000),
                )?;
                api::metric_data(api::evaluate_vectors(&query, leaf), step.is_some())
            }
            Read::Constant { .. } => {
                return Err(Status::internal("constant reads are answered locally"));
            }
            Read::Index { kind, end, .. } => {
                return self.read_index(tenant, path, form, span, kind, end).await;
            }
        };
        Ok(json!({"status": "success", "data": data}))
    }
}

impl Querier {
    /// `/index/stats` and `/index/volume` from every ingester: each counts
    /// the streams it owns, so the sums are the single store's answer.
    async fn read_index(
        &self,
        tenant: &str,
        path: &str,
        form: &str,
        span: (u64, u64),
        kind: api::IndexRead,
        end: u64,
    ) -> Result<Value, Status> {
        let parse = |body: &bytes::Bytes| -> Result<Value, Status> {
            serde_json::from_slice(body)
                .map_err(|_| Status::unavailable("an ingester sent bad JSON"))
        };
        match kind {
            api::IndexRead::Stats => {
                let bodies = self.fan_out(tenant, path, form, span, false, false).await?;
                let mut parts = Vec::with_capacity(bodies.len());
                for body in &bodies {
                    parts.push(api::parse_stats(&parse(body)?));
                }
                Ok(api::stats_value(parts))
            }
            api::IndexRead::Volume { limit, step, .. } => {
                // Every member's groups, not its own largest few.
                let form: String = url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(
                        url::form_urlencoded::parse(form.as_bytes())
                            .filter(|(key, _)| key != "limit"),
                    )
                    .append_pair("limit", &api::MAX_VOLUME_LIMIT.to_string())
                    .finish();
                let bodies = self
                    .fan_out(tenant, path, &form, span, false, false)
                    .await?;
                if step.is_some() {
                    let mut groups: BTreeMap<Labels, BTreeMap<u64, u64>> = BTreeMap::new();
                    for body in &bodies {
                        for (labels, steps) in api::parse_volume_range(&parse(body)?) {
                            let group = groups.entry(labels).or_default();
                            for (at, bytes) in steps {
                                *group.entry(at).or_default() += bytes;
                            }
                        }
                    }
                    return Ok(api::volume_range_value(groups, limit));
                }
                let mut groups: BTreeMap<Labels, u64> = BTreeMap::new();
                for body in &bodies {
                    for (labels, bytes) in api::parse_volume(&parse(body)?) {
                        *groups.entry(labels).or_default() += bytes;
                    }
                }
                Ok(api::volume_value(groups, limit, end))
            }
        }
    }
}

fn ingester_message(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?.trim();
    let message = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| {
            value
                .get("message")
                .or(value.get("error"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| text.to_owned());
    Some(message.chars().take(300).collect())
}

fn parse_data(body: &[u8]) -> Result<Value, Status> {
    let mut value: Value = serde_json::from_slice(body)
        .map_err(|_| Status::unavailable("an ingester sent bad JSON"))?;
    Ok(value
        .get_mut("data")
        .map(Value::take)
        .unwrap_or(Value::Null))
}

/// Log lines from every member: the `limit` newest (backward) or oldest
/// (forward) across all, grouped by stream again.
fn merge_streams(
    bodies: &[bytes::Bytes],
    backward: bool,
    limit: usize,
    categorized: bool,
) -> Result<Value, Status> {
    let mut entries: Vec<(u64, usize, Value)> = Vec::new();
    let mut streams: Vec<Value> = Vec::new();
    let mut index: BTreeMap<String, usize> = BTreeMap::new();
    for body in bodies {
        let data = parse_data(body)?;
        for result in data
            .get("result")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let stream = result.get("stream").cloned().unwrap_or(Value::Null);
            let key = stream.to_string();
            let id = *index.entry(key).or_insert_with(|| {
                streams.push(stream);
                streams.len() - 1
            });
            for value in result
                .get("values")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let time = value
                    .get(0)
                    .and_then(Value::as_str)
                    .and_then(|t| t.parse::<u64>().ok())
                    .unwrap_or(0);
                entries.push((time, id, value.clone()));
            }
        }
    }
    if backward {
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    } else {
        entries.sort_by_key(|entry| entry.0);
    }
    entries.truncate(limit);
    let count = entries.len();
    let mut grouped: BTreeMap<usize, Vec<Value>> = BTreeMap::new();
    for (_, id, value) in entries {
        grouped.entry(id).or_default().push(value);
    }
    let mut result: Vec<(String, Value)> = grouped
        .into_iter()
        .map(|(id, values)| {
            let stream = streams[id].clone();
            (
                stream.to_string(),
                json!({"stream": stream, "values": values}),
            )
        })
        .collect();
    result.sort_by(|a, b| a.0.cmp(&b.0));
    let mut data = json!({"resultType": "streams", "result": result.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
                          "stats": {"summary": {"totalEntriesReturned": count}}});
    if categorized {
        data["encodingFlags"] = json!(["categorize-labels"]);
    }
    Ok(data)
}

/// The range leaf's series from every member's halves.
fn merge_partials(
    partials: Vec<Partial>,
    query: &crate::query::MetricQuery,
    start: u64,
    end: u64,
    step: u64,
) -> Result<Vec<MetricSeries>, Status> {
    let mut counts: BTreeMap<Vec<Label>, BTreeMap<u64, f64>> = BTreeMap::new();
    let mut samples: BTreeMap<Vec<Label>, Vec<(u64, f64)>> = BTreeMap::new();
    for partial in partials {
        for series in partial.counts {
            let cells = counts.entry(series.labels).or_default();
            for (time, value) in series.times.into_iter().zip(series.values) {
                *cells.entry(time).or_default() += value;
            }
        }
        for series in partial.samples {
            samples
                .entry(series.labels)
                .or_default()
                .extend(series.times.into_iter().zip(series.values));
        }
    }
    let values: Vec<(Labels, Vec<(u64, f64)>)> = samples
        .into_iter()
        .map(|(labels, samples)| (Labels::from(labels), samples))
        .collect();
    let mut output = crate::engine::finish_values(query, start, end, step, values)
        .map_err(|error| Status::resource_exhausted(error.to_string()))?;
    output.extend(counts.into_iter().map(|(labels, cells)| MetricSeries {
        labels: Labels::from(labels),
        samples: cells.into_iter().collect(),
    }));
    Ok(output)
}

async fn futures_join_all<F, T>(futures: impl IntoIterator<Item = F>) -> Vec<T>
where
    F: std::future::Future<Output = T>,
{
    let mut pending: Vec<_> = futures.into_iter().map(|f| Some(Box::pin(f))).collect();
    let mut out: Vec<Option<T>> = (0..pending.len()).map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut all = true;
        for (index, slot) in pending.iter_mut().enumerate() {
            if let Some(future) = slot {
                match future.as_mut().poll(cx) {
                    std::task::Poll::Ready(value) => {
                        out[index] = Some(value);
                        *slot = None;
                    }
                    std::task::Poll::Pending => all = false,
                }
            }
        }
        if all {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
    out.into_iter().map(|value| value.expect("ready")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_distributor_whose_disk_takes_no_writes_is_not_ready() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool");
        std::fs::create_dir(&spool).unwrap();
        let mut disk = Disk::new(&spool);
        disk.write().unwrap();
        assert!(disk.silent() < Disk::READY_FOR);
        // The volume is gone: the last write stays the one before.
        std::fs::remove_dir_all(&spool).unwrap();
        assert!(disk.write().is_err());
        disk.began -= Disk::FAILED_AFTER + Duration::from_secs(1);
        assert!(disk.silent() >= Disk::FAILED_AFTER);
        // Back again, so is the distributor.
        std::fs::create_dir(&spool).unwrap();
        disk.write().unwrap();
        assert!(disk.silent() < Disk::READY_FOR);
    }
    use crate::model::Event;

    fn stream(name: &str, events: usize, line: usize) -> Stream {
        Stream {
            labels: vec![Label {
                name: "app".into(),
                value: name.into(),
            }],
            events: (0..events)
                .map(|i| Event {
                    timestamp_ns: i as u64 + 1,
                    line: "x".repeat(line),
                    metadata: vec![],
                })
                .collect(),
        }
    }

    #[test]
    fn chunks_respect_push_limits() {
        let streams: Vec<_> = (0..300).map(|i| stream(&i.to_string(), 30, 10)).collect();
        let chunks = chunk_streams(streams, 4 << 20);
        let total: usize = chunks
            .iter()
            .flat_map(|c| &c.streams)
            .map(|s| s.events.len())
            .sum();
        assert_eq!(total, 9000);
        for chunk in &chunks {
            assert!(chunk.streams.len() <= RECORD_STREAMS);
            assert!(chunk.streams.iter().map(|s| s.events.len()).sum::<usize>() <= RECORD_EVENTS);
        }
        let big = chunk_streams(vec![stream("a", 50, 100_000)], 4 << 20);
        assert!(big.len() >= 5 && big.iter().all(|c| c.encoded_len() <= (1 << 20) + 200_000));
        // Joined records decode as their union.
        let mut joined = chunks[0].encode_to_vec();
        joined.extend(chunks[1].encode_to_vec());
        assert_eq!(
            StreamBatch::decode(joined.as_slice())
                .unwrap()
                .streams
                .len(),
            chunks[0].streams.len() + chunks[1].streams.len()
        );
    }

    const BASE: u64 = 1_796_000_000_000_000_000;

    fn test_streams() -> Vec<Stream> {
        let base = BASE;
        let mut streams = Vec::new();
        for app in 0..12 {
            for pod in 0..2 {
                let labels = vec![
                    Label {
                        name: "app".into(),
                        value: format!("a{}", app % 4),
                    },
                    Label {
                        name: "pod".into(),
                        value: format!("p{app}-{pod}"),
                    },
                ];
                let events = (0..40)
                    .map(|i| Event {
                        timestamp_ns: base
                            + (i * 7 + app * 3 + pod) as u64 * 1_000_000_000
                            + (app * 2 + pod) as u64,
                        line: format!(
                            "level={} d={} kind=m",
                            if i % 3 == 0 { "error" } else { "info" },
                            (i * 13 + app) % 50
                        ),
                        metadata: vec![],
                    })
                    .collect();
                streams.push(Stream { labels, events });
            }
        }
        streams
    }

    /// One store against three shards merged as a querier merges them.
    #[test]
    fn shards_merge_to_the_single_store_answer() {
        use crate::engine::{Engine, Limits};
        let dir = tempfile::tempdir().unwrap();
        let tenants = ["alpha".to_owned()];
        let open =
            |name: &str| Engine::open(&dir.path().join(name), &tenants, Limits::default()).unwrap();
        let mut single = open("single");
        let mut shards: Vec<Engine> = (0..3).map(|i| open(&format!("shard{i}"))).collect();
        let streams = test_streams();
        single.ingest("alpha", streams.clone()).unwrap();
        for stream in streams {
            let owner = (stream_key(&stream.labels) % 3) as usize;
            shards[owner].ingest("alpha", vec![stream]).unwrap();
        }
        let asked: Vec<(&Engine, Option<crate::engine::StreamFilter>)> =
            shards.iter().map(|shard| (shard, None)).collect();
        assert_merges_like_single(&single, &asked);
    }

    /// RF=2 over three ingesters, part sealed: with every ingester and with
    /// each one down, the owner rule answers each stream exactly once.
    #[test]
    fn replicated_shards_answer_each_stream_once() {
        use crate::engine::{Engine, Limits};
        let dir = tempfile::tempdir().unwrap();
        let tenants = ["alpha".to_owned()];
        let open =
            |name: &str| Engine::open(&dir.path().join(name), &tenants, Limits::default()).unwrap();
        let members: Vec<String> = (0..3)
            .map(|i| format!("http://artemis-logs-ingester-{i}.artemis-logs-ingester:9014"))
            .collect();
        let ring = Arc::new(Ring::new(&members, 2).unwrap());
        let mut single = open("single");
        let mut shards: Vec<Engine> = (0..3).map(|i| open(&format!("shard{i}"))).collect();
        let streams = test_streams();
        single.ingest("alpha", streams.clone()).unwrap();
        for stream in streams {
            for owner in ring.owners(stream_key(&stream.labels)) {
                shards[owner].ingest("alpha", vec![stream.clone()]).unwrap();
            }
        }
        // Half of every store in sealed blocks, half in the head.
        let middle = BASE + 150_000_000_000;
        single.seal(middle).unwrap();
        for shard in &mut shards {
            shard.seal(middle).unwrap();
        }
        for live in [vec![0, 1, 2], vec![1, 2], vec![0, 2], vec![0, 1]] {
            let asked: Vec<(&Engine, Option<crate::engine::StreamFilter>)> = live
                .iter()
                .map(|&me| {
                    let header = live_header(&ring, me, &live);
                    (&shards[me], Some(owner_filter(&ring, &header).unwrap()))
                })
                .collect();
            assert_merges_like_single(&single, &asked);
        }
        // Without the owner rule RF=2 counts twice: the test would see it.
        let all: Vec<(&Engine, Option<crate::engine::StreamFilter>)> =
            shards.iter().map(|shard| (shard, None)).collect();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                assert_merges_like_single(&single, &all)
            }))
            .is_err()
        );
        // A header of another ring, or naming a member that is not live.
        let other = Ring::new(&members[..2], 2).unwrap();
        assert!(owner_filter(&ring, &live_header(&other, 0, &[0, 1])).is_err());
        assert!(owner_filter(&ring, &live_header(&ring, 2, &[0, 1])).is_err());
        assert!(owner_filter(&ring, "nonsense").is_err());
    }

    /// A querier with RF=2 leaves out an ingester it cannot reach and asks
    /// the others again with the smaller live set; with RF=1 it fails.
    #[tokio::test]
    async fn querier_asks_again_without_an_unreachable_ingester() {
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let mut members = Vec::new();
        for _ in 0..2 {
            let seen = seen.clone();
            let app = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
                let seen = seen.clone();
                async move {
                    let live = headers
                        .get(LIVE_HEADER)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("-")
                        .to_owned();
                    seen.lock().unwrap().push(live);
                    "{}"
                }
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            members.push(format!("http://{}", listener.local_addr().unwrap()));
            tokio::spawn(async move { axum::serve(listener, app).await });
        }
        // Nothing listens here.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        members.push(format!("http://{}", closed.local_addr().unwrap()));
        drop(closed);
        let tokens = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tokens.path(), "alpha secret\n").unwrap();
        let config = |replication| ClusterConfig {
            role: Role::Querier,
            ingesters: members.clone(),
            replication,
            tokens_file: Some(tokens.path().to_owned()),
            timeout_ms: 5_000,
            ..ClusterConfig::default()
        };
        let querier = Querier::open(&config(2)).unwrap();
        let down = querier
            .ring
            .members()
            .iter()
            .position(|m| m == members.last().unwrap())
            .unwrap();
        let bodies = querier
            .fan_out("alpha", "/loki/api/v1/series", "", (0, 1), false, false)
            .await
            .unwrap();
        assert_eq!(bodies.len(), 2);
        let asks = seen.clone();
        let seen = std::mem::take(&mut *seen.lock().unwrap());
        assert_eq!(seen.len(), 4, "{seen:?}");
        let live: Vec<usize> = (0..3).filter(|m| *m != down).collect();
        let again: Vec<String> = live
            .iter()
            .map(|&m| live_header(&querier.ring, m, &live))
            .collect();
        for header in &again {
            assert!(seen[2..].contains(header), "{seen:?}");
        }
        assert!(seen[..2].iter().all(|h| h.ends_with(";0,1,2;b")));

        // Told that it misses 1-2 s, the querier does not ask it for a read
        // of that time, and asks all three past it.
        let mut holed = config(2);
        holed.holes = vec![artemis_cluster::holes::Hole {
            ingester: members.last().unwrap().clone(),
            from_ms: 1_000,
            until_ms: Some(2_000),
        }];
        let holed = Querier::open(&holed).unwrap();
        for (span, asked) in [
            ((0, 1_000_000_000), 2),
            ((1_999_999_999, u64::MAX), 2),
            ((0, 999_999_999), 4),
            ((2_000_000_000, u64::MAX), 4),
        ] {
            asks.lock().unwrap().clear();
            let bodies = holed
                .fan_out("alpha", "/loki/api/v1/series", "", span, false, false)
                .await
                .unwrap();
            assert_eq!(bodies.len(), 2);
            let seen = asks.lock().unwrap().clone();
            assert_eq!(seen.len(), asked, "{span:?} {seen:?}");
            for header in &again {
                assert!(seen.contains(header), "{span:?} {seen:?}");
            }
        }
        let single = Querier::open(&config(1)).unwrap();
        assert!(
            single
                .fan_out("alpha", "/loki/api/v1/series", "", (0, 1), false, false)
                .await
                .is_err()
        );
    }

    fn assert_merges_like_single(
        single: &crate::engine::Engine,
        shards: &[(&crate::engine::Engine, Option<crate::engine::StreamFilter>)],
    ) {
        use crate::engine::Engine;
        let base = BASE;
        let (start, end) = (base / 1_000_000_000, base / 1_000_000_000 + 400);
        let form = |q: &str, extra: &str| {
            format!(
                "query={}&start={start}&end={end}{extra}",
                url::form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>()
            )
        };
        let snap = |engine: &Engine, keep: &Option<crate::engine::StreamFilter>, read: &Read| {
            let snapshot = read.snapshot(engine, "alpha").unwrap();
            match keep {
                Some(keep) => snapshot.only(keep.clone()),
                None => snapshot,
            }
        };
        let run = |engine: &Engine,
                   keep: &Option<crate::engine::StreamFilter>,
                   path: &str,
                   query: &str| {
            let read = api::parse(path, Some(query), base + 10_000_000_000_000).unwrap();
            let snapshot = snap(engine, keep, &read);
            read.run(&snapshot, "alpha", false).unwrap()
        };
        let range = "/loki/api/v1/query_range";
        for (q, extra) in [
            (r#"{app="a1"} |= "error""#, "&limit=17"),
            (r#"{app=~"a.*"}"#, "&limit=50&direction=forward"),
            (
                r#"sum by (app) (count_over_time({app=~"a.*"} |= "error" [1m]))"#,
                "&step=30",
            ),
            (r#"count_over_time({app=~"a.*"} [1m])"#, "&step=60"),
            (
                r#"topk(3, sum by (pod) (rate({app=~"a.*"} [2m])))"#,
                "&step=60",
            ),
            (
                r#"quantile_over_time(0.75, {app=~"a.*"} | logfmt | unwrap d | __error__="" [2m]) by (app)"#,
                "&step=60",
            ),
            (
                r#"quantile_over_time(0.75, {app=~"a.*"} | logfmt | unwrap d | __error__="" [5m]) by ()"#,
                "&step=60",
            ),
            (
                r#"avg_over_time({app="a2"} | logfmt | unwrap d [2m]) by (level)"#,
                "&step=60",
            ),
            (
                r#"max by (app) (sum_over_time({app=~"a.*"} | logfmt | unwrap d [1m]))"#,
                "&step=60",
            ),
            (
                r#"count(sum by (pod) (count_over_time({app=~"a.*"} [5m])))"#,
                "&step=120",
            ),
            (
                r#"avg(sum by (pod) (count_over_time({app=~"a.*"} [5m])))"#,
                "&step=120",
            ),
            (
                r#"max(sum by (app) (count_over_time({app=~"a.*"} |= "error" [5m])))"#,
                "&step=120",
            ),
        ] {
            let query = form(q, extra);
            let want = run(single, &None, range, &query);
            let read = api::parse(range, Some(&query), base).unwrap();
            let got = match read {
                Read::Range {
                    direction, limit, ..
                } => {
                    let bodies: Vec<bytes::Bytes> = shards
                        .iter()
                        .map(|(shard, keep)| {
                            serde_json::to_vec(&run(shard, keep, range, &query))
                                .unwrap()
                                .into()
                        })
                        .collect();
                    json!({"status": "success", "data": merge_streams(&bodies, direction == crate::query::Direction::Backward, limit, false).unwrap()})
                }
                Read::Metric {
                    query: expression,
                    start,
                    end,
                    step,
                } => {
                    let partials = shards
                        .iter()
                        .map(|(shard, keep)| {
                            let read = api::parse(range, Some(&query), base).unwrap();
                            let snapshot = snap(shard, keep, &read);
                            Partial::from_parts(read.partial(&snapshot, "alpha").unwrap().unwrap())
                        })
                        .collect();
                    let leaf =
                        merge_partials(partials, expression.range(), start, end, step.unwrap())
                            .unwrap();
                    json!({"status": "success", "data": api::metric_data(api::evaluate_vectors(&expression, leaf), true)})
                }
                _ => unreachable!(),
            };
            assert!(
                !want["data"]["result"].as_array().unwrap().is_empty(),
                "{q}: empty"
            );
            assert_eq!(normalize(got), normalize(want), "{q}");
        }

        // Index reads: each member counts the streams it answers for.
        for (path, q, extra) in [
            ("/loki/api/v1/index/stats", r#"{app=~"a.*"}"#, ""),
            ("/loki/api/v1/index/stats", r#"{app="a1"}"#, ""),
            ("/loki/api/v1/index/volume", r#"{app=~"a.*"}"#, "&limit=3"),
            (
                "/loki/api/v1/index/volume",
                r#"{app=~"a.*"}"#,
                "&targetLabels=pod&limit=5",
            ),
            (
                "/loki/api/v1/index/volume",
                r#"{app=~"a[12]"}"#,
                "&aggregateBy=labels",
            ),
            (
                "/loki/api/v1/index/volume_range",
                r#"{app=~"a.*"}"#,
                "&step=60&limit=3",
            ),
            (
                "/loki/api/v1/index/volume_range",
                r#"{app=~"a.*"}"#,
                "&step=7&targetLabels=pod&limit=5",
            ),
        ] {
            let query = form(q, extra);
            let want = run(single, &None, path, &query);
            let got = match api::parse(path, Some(&query), base).unwrap() {
                Read::Index {
                    kind: api::IndexRead::Stats,
                    ..
                } => api::stats_value(
                    shards
                        .iter()
                        .map(|(shard, keep)| api::parse_stats(&run(shard, keep, path, &query))),
                ),
                Read::Index {
                    kind:
                        api::IndexRead::Volume {
                            limit,
                            step: Some(_),
                            ..
                        },
                    ..
                } => {
                    let every = format!(
                        "{}&limit={}",
                        query.replace(&format!("&limit={limit}"), ""),
                        api::MAX_VOLUME_LIMIT
                    );
                    let mut groups: BTreeMap<Labels, BTreeMap<u64, u64>> = BTreeMap::new();
                    for (shard, keep) in shards {
                        for (labels, steps) in
                            api::parse_volume_range(&run(shard, keep, path, &every))
                        {
                            let group = groups.entry(labels).or_default();
                            for (at, bytes) in steps {
                                *group.entry(at).or_default() += bytes;
                            }
                        }
                    }
                    api::volume_range_value(groups, limit)
                }
                Read::Index {
                    kind: api::IndexRead::Volume { limit, .. },
                    end,
                    ..
                } => {
                    let every = format!(
                        "{}&limit={}",
                        query.replace(&format!("&limit={limit}"), ""),
                        api::MAX_VOLUME_LIMIT
                    );
                    let mut groups: BTreeMap<Labels, u64> = BTreeMap::new();
                    for (shard, keep) in shards {
                        for (labels, bytes) in api::parse_volume(&run(shard, keep, path, &every)) {
                            *groups.entry(labels).or_default() += bytes;
                        }
                    }
                    api::volume_value(groups, limit, end)
                }
                _ => unreachable!(),
            };
            if path.ends_with("/stats") {
                assert!(want["entries"].as_u64().unwrap() > 0, "{q}: empty");
                assert!(want["bytes"].as_u64().unwrap() > 0, "{q}: no bytes");
                assert_eq!(got["streams"], want["streams"], "{q}");
                assert_eq!(got["entries"], want["entries"], "{q}");
                assert_eq!(got["bytes"], want["bytes"], "{q}");
            } else {
                assert!(
                    !want["data"]["result"].as_array().unwrap().is_empty(),
                    "{q}: empty"
                );
                if path.ends_with("/volume_range") {
                    let steps = want["data"]["result"][0]["values"]
                        .as_array()
                        .unwrap()
                        .len();
                    assert!(steps > 1, "{q} {extra}: one step only");
                }
                assert_eq!(got, want, "{q} {extra}");
            }
        }
    }

    /// Series in a stable order (the single store orders by labels).
    fn normalize(mut value: Value) -> Value {
        if let Some(result) = value["data"]["result"].as_array_mut() {
            result.sort_by_key(|item| {
                item.get("metric")
                    .or(item.get("stream"))
                    .map(Value::to_string)
                    .unwrap_or_default()
            });
        }
        value
    }

    #[test]
    fn stream_key_ignores_label_order() {
        let a = vec![
            Label {
                name: "a".into(),
                value: "1".into(),
            },
            Label {
                name: "b".into(),
                value: "2".into(),
            },
        ];
        let b = vec![a[1].clone(), a[0].clone()];
        assert_eq!(stream_key(&a), stream_key(&b));
    }

    #[test]
    fn merged_lines_keep_the_newest_across_members() {
        let one = bytes::Bytes::from(
            r#"{"status":"success","data":{"resultType":"streams","result":[{"stream":{"a":"1"},"values":[["30","c"],["10","a"]]}]}}"#,
        );
        let two = bytes::Bytes::from(
            r#"{"status":"success","data":{"resultType":"streams","result":[{"stream":{"a":"2"},"values":[["20","b"]]}]}}"#,
        );
        let data = merge_streams(&[one, two], true, 2, false).unwrap();
        assert_eq!(data["stats"]["summary"]["totalEntriesReturned"], 2);
        let lines: Vec<_> = data["result"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|r| {
                r["values"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v[1].as_str().unwrap().to_owned())
            })
            .collect();
        assert_eq!(lines, ["c", "b"]);
    }

    #[test]
    fn partials_sum_counts_and_window_samples_together() {
        let query = crate::query::MetricExpr::parse(
            r#"quantile_over_time(0.5, {app="x"} | logfmt | unwrap d [10s]) by ()"#,
        )
        .unwrap();
        let range = query.range();
        let series = |times: Vec<u64>, values: Vec<f64>| PartialSeries {
            labels: vec![],
            times,
            values,
        };
        // Two ingesters' samples: the median needs both.
        let a = Partial {
            counts: vec![],
            samples: vec![series(vec![1_000_000_000, 2_000_000_000], vec![1.0, 2.0])],
        };
        let b = Partial {
            counts: vec![],
            samples: vec![series(vec![3_000_000_000], vec![9.0])],
        };
        let out =
            merge_partials(vec![a, b], range, 5_000_000_000, 5_000_000_000, 1_000_000).unwrap();
        assert_eq!(out[0].samples, vec![(5000, 2.0)]);
        let c = Partial {
            counts: vec![series(vec![5000], vec![3.0])],
            samples: vec![],
        };
        let d = Partial {
            counts: vec![series(vec![5000, 6000], vec![4.0, 1.0])],
            samples: vec![],
        };
        let out = merge_partials(
            vec![c, d],
            range,
            5_000_000_000,
            6_000_000_000,
            1_000_000_000,
        )
        .unwrap();
        assert_eq!(out[0].samples, vec![(5000, 7.0), (6000, 1.0)]);
    }
}
