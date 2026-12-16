//! Sharding (`[cluster]`), as artemis-metrics, -traces and -logs do it.
//! One binary, four roles:
//!
//! - `single` (default) and `ingester`: the store as it always was. An
//!   ingester holds the series the ring gives it, and answers queriers'
//!   merges and time series in halves (`x-artemis-partial`) besides.
//! - `distributor`: splits each push's profiles by series (after sample
//!   labels become series labels) over the ring and queues each ingester's
//!   share in its own disk spool before acknowledging; a sender per queue
//!   pushes it on.
//! - `querier`: asks every ingester (and the single store it replaced, for
//!   reads that start before `history_until_ms`) and merges: discovery as
//!   unions, flame graphs from the merged stacks (cut to `maxNodes` after
//!   the merge) and time series from summed values and counts. A series
//!   lives on one ingester, so every merge is exact.
//!
//! One store on one node took every agent's profile pushes (2026-12-03).

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use artemis_cluster::{
    hash64,
    ring::Ring,
    spool::{Spool, SpoolError},
};
use axum::{http::StatusCode, response::Response};
use prost::Message;
use serde::Deserialize;

use crate::{
    engine::{Label, ProfileData},
    rpc::{self, Method},
    server::{Error, Result},
    stacks::{Frame, Stacks},
    wire::{self, Encoding},
};

/// Records one send may join: each holds at most `RECORD_PROFILES`
/// profiles, and a push takes 1024.
const RECORDS_PER_SEND: usize = 4;
const RECORD_PROFILES: usize = 256;
/// Header asking an ingester for a read's halves.
pub const PARTIAL_HEADER: &str = "x-artemis-partial";
const PUSH_PATH: &str = "/push.v1.PusherService/Push";

#[derive(Clone, PartialEq, Message)]
pub struct FrameMessage {
    #[prost(bool, tag = "1")]
    pub address: bool,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, tag = "3")]
    pub system_name: String,
    #[prost(string, tag = "4")]
    pub file: String,
    #[prost(int64, tag = "5")]
    pub line: i64,
    #[prost(int64, tag = "6")]
    pub column: i64,
    #[prost(bool, tag = "7")]
    pub relative: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct StackMessage {
    #[prost(uint32, repeated, tag = "1")]
    pub frames: Vec<u32>,
    #[prost(int64, tag = "2")]
    pub value: i64,
}

/// A merge's stacks, frames interned.
#[derive(Clone, PartialEq, Message)]
pub struct StacksPartial {
    #[prost(message, repeated, tag = "1")]
    pub frames: Vec<FrameMessage>,
    #[prost(message, repeated, tag = "2")]
    pub stacks: Vec<StackMessage>,
    #[prost(uint64, tag = "3")]
    pub profiles: u64,
}

#[derive(Clone, PartialEq, Message)]
pub struct DiffPartial {
    #[prost(message, optional, tag = "1")]
    pub left: Option<StacksPartial>,
    #[prost(message, optional, tag = "2")]
    pub right: Option<StacksPartial>,
}

#[derive(Clone, PartialEq, Message)]
pub struct GroupMessage {
    #[prost(message, repeated, tag = "1")]
    pub labels: Vec<Label>,
    #[prost(int64, repeated, tag = "2")]
    pub times: Vec<i64>,
    #[prost(int64, repeated, tag = "3")]
    pub sums: Vec<i64>,
    #[prost(uint32, repeated, tag = "4")]
    pub counts: Vec<u32>,
}

#[derive(Clone, PartialEq, Message)]
pub struct SeriesPartial {
    #[prost(message, repeated, tag = "1")]
    pub groups: Vec<GroupMessage>,
}

fn frame_message(frame: &Frame) -> FrameMessage {
    match frame {
        Frame::Symbol {
            name,
            system_name,
            file,
            line,
            column,
        } => FrameMessage {
            address: false,
            name: name.to_string(),
            system_name: system_name.to_string(),
            file: file.to_string(),
            line: *line,
            column: *column,
            relative: false,
        },
        Frame::Address {
            module,
            build_id,
            address,
            relative,
        } => FrameMessage {
            address: true,
            name: module.to_string(),
            system_name: build_id.to_string(),
            file: address.clone(),
            line: 0,
            column: 0,
            relative: *relative,
        },
    }
}

fn frame_of(message: FrameMessage) -> Frame {
    if message.address {
        Frame::Address {
            module: message.name.into(),
            build_id: message.system_name.into(),
            address: message.file,
            relative: message.relative,
        }
    } else {
        Frame::Symbol {
            name: message.name.into(),
            system_name: message.system_name.into(),
            file: message.file.into(),
            line: message.line,
            column: message.column,
        }
    }
}

impl StacksPartial {
    pub(crate) fn from_stacks(stacks: &Stacks, profiles: usize) -> Self {
        let mut index: HashMap<&Frame, u32> = HashMap::new();
        let mut frames = Vec::new();
        let mut out = Vec::with_capacity(stacks.values.len());
        for (stack, value) in &stacks.values {
            let ids = stack
                .iter()
                .map(|frame| {
                    *index.entry(frame.as_ref()).or_insert_with(|| {
                        frames.push(frame_message(frame));
                        (frames.len() - 1) as u32
                    })
                })
                .collect();
            out.push(StackMessage {
                frames: ids,
                value: *value,
            });
        }
        Self {
            frames,
            stacks: out,
            profiles: profiles as u64,
        }
    }
}

/// Every member's stacks added into one; the profiles they merged.
pub(crate) fn merge_stacks(parts: Vec<StacksPartial>) -> Result<(Stacks, usize)> {
    let mut stacks = Stacks::default();
    let mut profiles = 0;
    let mut frames: HashMap<Frame, Arc<Frame>> = HashMap::new();
    for part in parts {
        profiles += part.profiles as usize;
        let table: Vec<Arc<Frame>> = part
            .frames
            .into_iter()
            .map(|message| {
                let frame = frame_of(message);
                frames
                    .entry(frame.clone())
                    .or_insert_with(|| Arc::new(frame))
                    .clone()
            })
            .collect();
        for entry in part.stacks {
            let stack: Vec<Arc<Frame>> = entry
                .frames
                .iter()
                .map(|id| {
                    table
                        .get(*id as usize)
                        .cloned()
                        .ok_or(Error::invalid("an ingester sent a bad stack"))
                })
                .collect::<Result<_>>()?;
            stacks
                .add_stack(&stack, entry.value)
                .map_err(Error::invalid)?;
        }
    }
    Ok((stacks, profiles))
}

impl SeriesPartial {
    pub(crate) fn from_groups(groups: rpc::SeriesGroups) -> Self {
        Self {
            groups: groups
                .into_iter()
                .map(|(labels, points)| {
                    let mut message = GroupMessage {
                        labels,
                        ..Default::default()
                    };
                    for (time, (sum, count)) in points {
                        message.times.push(time);
                        message
                            .sums
                            .push(sum.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64);
                        message.counts.push(count);
                    }
                    message
                })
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
    /// Owners per series. Above 1, every role needs the same `ingesters`
    /// and `replication`, and distributors and ingesters
    /// `replicated_since_ms`.
    pub replication: usize,
    /// Profiles with a time from here on are written to every owner of
    /// their stored labels' key and answered by the first live owner;
    /// older ones keep one owner (the key of their raw labels) and are
    /// answered wherever they are. Pick a time a few minutes ahead when
    /// raising `replication`: the profile's time decides, so a late profile
    /// is placed and answered by the same rule.
    pub replicated_since_ms: u64,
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
            replicated_since_ms: 0,
        }
    }
}

impl ClusterConfig {
    pub fn validate(&self) -> std::result::Result<(), &'static str> {
        match self.role {
            Role::Single => return Ok(()),
            Role::Ingester => {
                if !self.ingesters.is_empty()
                    && (!(1..=self.ingesters.len()).contains(&self.replication)
                        || (self.replication > 1 && self.replicated_since_ms == 0))
                {
                    return Err(
                        "cluster ingester ring needs replication 1..=ingesters, and replicated_since_ms above 1",
                    );
                }
                return Ok(());
            }
            Role::Distributor | Role::Querier => {}
        }
        if self.role == Role::Distributor && self.replication > 1 && self.replicated_since_ms == 0 {
            return Err("cluster.replication above 1 needs replicated_since_ms");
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

fn read_token_lines(
    path: Option<&std::path::Path>,
) -> std::result::Result<HashMap<String, String>, String> {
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

/// The ring key of a series: its labels, sorted.
pub fn series_key(labels: &[Label]) -> u64 {
    let mut sorted: Vec<&Label> = labels.iter().collect();
    sorted.sort_by(|a, b| (&a.name, &a.value).cmp(&(&b.name, &b.value)));
    let mut bytes = Vec::new();
    for label in sorted {
        bytes.extend_from_slice(label.name.as_bytes());
        bytes.push(0);
        bytes.extend_from_slice(label.value.as_bytes());
        bytes.push(0);
    }
    hash64(&bytes)
}

/// The ring key of a replicated series: its labels as the ingester stores
/// them (empty values and `__delta__` dropped), so an ingester can tell
/// which series it first-owns. `None` for labels the ingester refuses.
pub fn stored_key(labels: &[Label]) -> Option<u64> {
    let mut labels = crate::engine::normalize_labels(labels.to_vec()).ok()?;
    labels.retain(|label| label.name != "__delta__");
    Some(series_key(&labels))
}

/// Where a distributor puts a profile (`Distributor::place`).
pub(crate) fn place(ring: &Ring, since_nanos: i64, row: &ProfileData) -> (u64, Vec<usize>) {
    if ring.replication() > 1
        && crate::pprof::time_nanos(&row.pprof).is_some_and(|time| time >= since_nanos)
        && let Some(key) = stored_key(&row.labels)
    {
        return (key, ring.owners(key));
    }
    let key = series_key(&row.labels);
    (key, ring.owners(key)[..1].to_vec())
}

/// An ingester's share for `x-artemis-live` (`engine::Owned`).
pub fn owned(
    ring: &Arc<Ring>,
    since_ms: u64,
    header: &str,
) -> std::result::Result<crate::engine::Owned, &'static str> {
    let live = artemis_cluster::live::Live::parse(ring, header)?;
    let ring = ring.clone();
    Ok(crate::engine::Owned {
        since_nanos: i64::try_from(since_ms.saturating_mul(1_000_000)).unwrap_or(i64::MAX),
        answers: Arc::new(move |key: &crate::engine::SeriesKey| {
            live.answers(&ring, series_key(&key.labels))
        }),
    })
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

pub struct Distributor {
    ring: Ring,
    since_nanos: i64,
    queues: usize,
    /// Ring member `m`, queue `q` is `lanes[m * queues + q]`.
    lanes: Vec<Arc<Lane>>,
    tokens: HashMap<String, String>,
    timeout: Duration,
    send_bytes: usize,
}

impl Distributor {
    pub fn open(config: &ClusterConfig) -> std::result::Result<Self, String> {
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
            ring,
            since_nanos: i64::try_from(config.replicated_since_ms.saturating_mul(1_000_000))
                .unwrap_or(i64::MAX),
            queues,
            lanes,
            tokens: read_token_lines(config.tokens_file.as_deref())?,
            timeout: Duration::from_millis(config.timeout_ms),
            send_bytes: config.send_bytes,
        })
    }

    /// A profile's ring key and owners: with replication, every owner of
    /// its stored labels' key from `replicated_since_ms` on (by the
    /// profile's own time), the one owner it had before otherwise.
    fn place(&self, row: &ProfileData) -> (u64, Vec<usize>) {
        place(&self.ring, self.since_nanos, row)
    }

    /// Queues each profile with its series' owners; returns the profiles
    /// queued. Refused only when no owner could queue its share.
    pub(crate) fn accept(&self, tenant: &str, rows: Vec<ProfileData>) -> Result<usize> {
        if !self.tokens.contains_key(tenant) {
            return Err(Error::invalid("tenant has no cluster credential"));
        }
        let mut parts: Vec<Vec<ProfileData>> = vec![Vec::new(); self.lanes.len()];
        let count = rows.len();
        for row in rows {
            let (key, owners) = self.place(&row);
            let queue = (key >> 40) as usize % self.queues;
            for owner in owners {
                parts[owner * self.queues + queue].push(row.clone());
            }
        }
        let limit_bytes = (self.send_bytes / RECORDS_PER_SEND).max(1);
        let mut queued = Vec::new();
        let mut failed = 0;
        for (index, part) in parts.into_iter().enumerate() {
            if part.is_empty() {
                continue;
            }
            let lane = &self.lanes[index];
            let mut chunks = Vec::new();
            let mut chunk = wire::Push::default();
            let mut bytes = 0;
            for row in part {
                let size = row.pprof.len() + 256;
                if !chunk.series.is_empty()
                    && (chunk.series.len() >= RECORD_PROFILES || bytes + size > limit_bytes)
                {
                    chunks.push(std::mem::take(&mut chunk));
                    bytes = 0;
                }
                bytes += size;
                chunk.series.push(wire::RawSeries {
                    labels: row.labels,
                    samples: vec![wire::RawSample {
                        raw_profile: row.pprof,
                        id: String::new(),
                    }],
                });
            }
            chunks.push(chunk);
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
            return Err(Error::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "distributor spool sync failed",
            ));
        }
        for (index, _) in &queued {
            self.lanes[*index].wake.notify_one();
        }
        if queued.is_empty() && failed > 0 {
            return Err(Error::limit("distributor spools are full"));
        }
        Ok(count)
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
            .post(format!("{}{PUSH_PATH}", lane.url))
            .bearer_auth(token)
            .header("content-type", "application/proto")
            .header("connect-protocol-version", "1")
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
                tracing::warn!(ingester = %lane.url, status, %reason, "ingester refused a profile push");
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
                "artemis_profiles_distributor_delivered_records_total",
                "counter",
                &|l| l.stats.delivered.load(Ordering::Relaxed),
            ),
            (
                "artemis_profiles_distributor_dropped_total",
                "counter",
                &|l| l.stats.dropped.load(Ordering::Relaxed),
            ),
            (
                "artemis_profiles_distributor_retries_total",
                "counter",
                &|l| l.stats.retries.load(Ordering::Relaxed),
            ),
            (
                "artemis_profiles_distributor_refused_records_total",
                "counter",
                &|l| l.stats.refused.load(Ordering::Relaxed),
            ),
            ("artemis_profiles_distributor_spool_bytes", "gauge", &|l| {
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

// ---------------------------------------------------------------------------
// Querier

struct Member {
    url: String,
    tokens: HashMap<String, String>,
}

pub struct Querier {
    ring: Arc<Ring>,
    ingesters: Vec<Member>,
    history: Option<Member>,
    /// Unix ms.
    history_until: i64,
    client: reqwest::Client,
    timeout: Duration,
}

fn unavailable(message: &'static str) -> Error {
    Error::new(StatusCode::SERVICE_UNAVAILABLE, "unavailable", message)
}

impl Querier {
    pub fn open(config: &ClusterConfig) -> std::result::Result<Self, String> {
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
            ring: Arc::new(ring),
            ingesters,
            history,
            history_until: i64::try_from(config.history_until_ms).unwrap_or(i64::MAX),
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
        content_type: &str,
        body: &bytes::Bytes,
        partial: bool,
        live: Option<String>,
    ) -> Result<bytes::Bytes> {
        let token = member
            .tokens
            .get(tenant)
            .ok_or(Error::invalid("tenant has no cluster credential"))?;
        let mut request = self
            .client
            .post(format!("{}{path}", member.url))
            .bearer_auth(token)
            .header("content-type", content_type)
            .header("connect-protocol-version", "1")
            .timeout(self.timeout)
            .body(body.clone());
        if partial {
            request = request.header(PARTIAL_HEADER, "1");
        }
        if let Some(live) = live {
            request = request.header(artemis_cluster::live::HEADER, live);
        }
        let answer = request.send().await.map_err(|error| {
            if error.is_timeout() {
                Error::new(
                    StatusCode::GATEWAY_TIMEOUT,
                    "deadline_exceeded",
                    "ingester read timed out",
                )
            } else {
                unavailable("ingester read failed")
            }
        })?;
        let status = answer.status().as_u16();
        let body = answer
            .bytes()
            .await
            .map_err(|_| unavailable("ingester answer was cut"))?;
        match status {
            200 => Ok(body),
            400 => {
                tracing::warn!(reason = %String::from_utf8_lossy(&body[..body.len().min(300)]), "an ingester refused a profile read");
                Err(Error::invalid("an ingester refused the request"))
            }
            429 => Err(Error::limit("an ingester is at capacity")),
            _ => Err(unavailable("an ingester failed the read")),
        }
    }

    /// Every ingester and `history`. With replication, each ingester answers
    /// the series it is the first live owner of; an ingester that cannot be
    /// reached is left out and the others asked again, while every series
    /// still has a live owner.
    async fn fan_out(
        &self,
        tenant: &str,
        path: &str,
        content_type: &str,
        body: &bytes::Bytes,
        partial: bool,
        history: Option<&Member>,
    ) -> Result<Vec<bytes::Bytes>> {
        let replicated = self.ring.replication() > 1;
        let mut live: Vec<usize> = (0..self.ingesters.len()).collect();
        let mut history_body = None;
        loop {
            let asks = live.iter().map(|&member| {
                let header =
                    replicated.then(|| artemis_cluster::live::header(&self.ring, member, &live));
                self.ask(
                    &self.ingesters[member],
                    tenant,
                    path,
                    content_type,
                    body,
                    partial,
                    header,
                )
            });
            let answers = match (history, history_body.is_none()) {
                (Some(history), true) => {
                    let (answers, history_answer) = tokio::join!(
                        futures_join_all(asks),
                        self.ask(history, tenant, path, content_type, body, partial, None)
                    );
                    history_body = Some(history_answer?);
                    answers
                }
                _ => futures_join_all(asks).await,
            };
            let mut bodies = Vec::with_capacity(answers.len() + 1);
            let mut down = Vec::new();
            let mut first_error = None;
            for (member, answer) in live.iter().zip(answers) {
                match answer {
                    Ok(body) => bodies.push(body),
                    Err(error)
                        if replicated
                            && matches!(
                                error.status,
                                StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT
                            ) =>
                    {
                        down.push(*member);
                        first_error.get_or_insert(error);
                    }
                    Err(error) => return Err(error),
                }
            }
            if let Some(error) = first_error {
                let Some(rest) = artemis_cluster::live::without(&self.ring, &live, &down) else {
                    return Err(error);
                };
                tracing::warn!(down = ?down, "profile read retried without unreachable ingesters");
                live = rest;
                continue;
            }
            bodies.extend(history_body);
            return Ok(bodies);
        }
    }

    /// A querier RPC (not a push) answered from the ingesters, as the single
    /// store would answer it.
    pub(crate) async fn read(
        &self,
        tenant: &str,
        method: Method,
        path: &str,
        content_type: &str,
        body: bytes::Bytes,
    ) -> Result<Response> {
        let encoding = Encoding::parse(content_type)?;
        let start = rpc::request_start(method, content_type, &body)
            .ok_or(Error::invalid("invalid profile query request"))?;
        let partial = matches!(method, Method::Merge | Method::Diff | Method::SelectSeries);
        let history = self.history.as_ref().filter(|_| start < self.history_until);
        let answers = self
            .fan_out(tenant, path, content_type, &body, partial, history)
            .await?;
        // Discovery answers come in the request's encoding; halves in protobuf.
        let decode_all = |answers: &[bytes::Bytes]| -> Result<Vec<serde_json::Value>> {
            answers
                .iter()
                .map(|bytes| {
                    serde_json::from_slice(bytes)
                        .map_err(|_| unavailable("an ingester sent bad JSON"))
                })
                .collect()
        };
        let bad = || unavailable("an ingester sent a bad answer");
        match method {
            Method::Push => Err(Error::invalid("pushes go to distributors")),
            Method::ProfileTypes => {
                let mut types = BTreeSet::new();
                match encoding {
                    Encoding::Proto => {
                        for bytes in &answers {
                            types.extend(
                                wire::Types::decode(bytes.as_ref())
                                    .map_err(|_| bad())?
                                    .profile_types,
                            );
                        }
                        encoding.encode(wire::Types {
                            profile_types: types.into_iter().collect(),
                        })
                    }
                    Encoding::Json => json_union(decode_all(&answers)?, "profileTypes"),
                }
            }
            Method::LabelNames | Method::LabelValues => match encoding {
                Encoding::Proto => {
                    let mut names = BTreeSet::new();
                    for bytes in &answers {
                        names.extend(
                            wire::Names::decode(bytes.as_ref())
                                .map_err(|_| bad())?
                                .names,
                        );
                    }
                    encoding.encode(wire::Names {
                        names: names.into_iter().collect(),
                    })
                }
                Encoding::Json => json_union(decode_all(&answers)?, "names"),
            },
            Method::Series => match encoding {
                Encoding::Proto => {
                    let mut sets = BTreeSet::new();
                    for bytes in &answers {
                        for labels in wire::SeriesResponse::decode(bytes.as_ref())
                            .map_err(|_| bad())?
                            .labels_set
                        {
                            sets.insert(labels.labels);
                        }
                    }
                    encoding.encode(wire::SeriesResponse {
                        labels_set: sets
                            .into_iter()
                            .map(|labels| wire::Labels { labels })
                            .collect(),
                    })
                }
                Encoding::Json => json_union(decode_all(&answers)?, "labelsSet"),
            },
            Method::Merge => {
                let req: wire::Merge = encoding.decode(&body)?;
                let (_, max_nodes) = rpc::merge_selection(req)?;
                let parts = answers
                    .iter()
                    .map(|bytes| StacksPartial::decode(bytes.as_ref()).map_err(|_| bad()))
                    .collect::<Result<Vec<_>>>()?;
                let (stacks, count) = merge_stacks(parts)?;
                encoding.encode(rpc::graph_response(stacks, count, max_nodes)?)
            }
            Method::Diff => {
                let req: wire::Diff = encoding.decode(&body)?;
                let nodes = |side: Option<wire::Merge>| -> Result<usize> {
                    Ok(rpc::merge_selection(side.ok_or(Error::invalid("diff side required"))?)?.1)
                };
                let max_nodes = nodes(req.left)?.min(nodes(req.right)?);
                let mut lefts = Vec::new();
                let mut rights = Vec::new();
                for bytes in &answers {
                    let part = DiffPartial::decode(bytes.as_ref()).map_err(|_| bad())?;
                    lefts.push(part.left.unwrap_or_default());
                    rights.push(part.right.unwrap_or_default());
                }
                let (left, _) = merge_stacks(lefts)?;
                let (right, _) = merge_stacks(rights)?;
                encoding.encode(wire::GraphResponse {
                    flamegraph: Some(crate::graph::flamegraph(left, Some(right), max_nodes)?),
                })
            }
            Method::SelectSeries => {
                let req: wire::SelectSeries = encoding.decode(&body)?;
                let limit = rpc::series_limit(&req)?;
                let mut groups = rpc::SeriesGroups::new();
                for bytes in &answers {
                    for group in SeriesPartial::decode(bytes.as_ref())
                        .map_err(|_| bad())?
                        .groups
                    {
                        let points = groups.entry(group.labels).or_default();
                        for ((time, sum), count) in
                            group.times.into_iter().zip(group.sums).zip(group.counts)
                        {
                            let point = points.entry(time).or_default();
                            point.0 += i128::from(sum);
                            point.1 += count;
                        }
                    }
                }
                encoding.encode(rpc::finish_series(groups, req.aggregation, limit))
            }
        }
    }
}

/// JSON discovery answers: the union of each answer's `field` array.
fn json_union(answers: Vec<serde_json::Value>, field: &str) -> Result<Response> {
    let mut seen = BTreeSet::new();
    let mut items = Vec::new();
    for answer in answers {
        for item in answer
            .get(field)
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            if seen.insert(item.to_string()) {
                items.push(item.clone());
            }
        }
    }
    if items.iter().all(|item| item.is_string()) {
        items.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    }
    crate::server::json_response(&serde_json::json!({ field: items }))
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
