//! Sharding (`[cluster]`), as artemis-metrics does it. One binary, four
//! roles:
//!
//! - `single` (default) and `ingester`: the store as it always was. An
//!   ingester holds the traces the ring gives it.
//! - `distributor`: splits each OTLP export by trace ID over a ring of
//!   ingesters and queues each ingester's share in its own disk spool
//!   before acknowledging. A sender per queue drains it, so an ingester that
//!   restarts delays its share but loses nothing. A trace's spans always go
//!   to the same ingester, so its service graph and lookups stay whole.
//! - `querier`: asks every ingester (and the single store it replaced, for
//!   windows before `history_until_ms`) and merges the answers.
//!
//! One store took every Traces page's scans on one node, behind one query
//! slot, and its pages passed Artemis Insight' 30 s (499, 2026-12-03); each
//! ingester now scans its share on its own node.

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
    ring::Ring,
    spool::{Spool, SpoolError},
};
use opentelemetry_proto::tonic::{
    collector::trace::v1::ExportTraceServiceRequest,
    trace::v1::{ResourceSpans, ScopeSpans},
};
use prost::Message;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tonic::Status;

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
    /// Owners per trace. Above 1, every role needs the same `ingesters` and
    /// `replication`: an ingester counts span metrics and the service graph
    /// only for the traces it first-owns, and answers a querier's
    /// `x-artemis-live` read for those whose first live owner it is.
    pub replication: usize,
    /// An ingester's own ring member; empty: the member whose host begins
    /// with `$HOSTNAME.` (a StatefulSet pod).
    pub me: String,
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
    /// Largest protobuf body one send carries; at most the ingesters'
    /// `limits.max_batch_bytes`.
    pub send_bytes: usize,
    /// The single store the ring replaced: asked as well for windows that
    /// start before `history_until_ms`, and for every trace lookup.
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
            me: String::new(),
            spool_dir: None,
            spool_max_bytes: 8 << 30,
            tokens_file: None,
            timeout_ms: 60_000,
            queues_per_ingester: 2,
            sends_per_ingester: 2,
            send_bytes: 8 << 20,
            history: None,
            history_until_ms: 0,
            history_tokens_file: None,
        }
    }
}

impl ClusterConfig {
    pub fn validate(&self) -> Result<(), &'static str> {
        match self.role {
            Role::Single => return Ok(()),
            Role::Ingester => {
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
                || !(1 << 16..=64 << 20).contains(&self.send_bytes))
        {
            return Err(
                "cluster distributor needs spool_dir, 1-16 queues and sends, 64 KiB-64 MiB sends",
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

/// The ring key of a trace.
pub fn trace_key(trace_id: &[u8]) -> u64 {
    hash64(trace_id)
}

/// The traces one replicated read is answered for here: those whose first
/// live owner this ingester is.
pub struct Share {
    live: artemis_cluster::live::Live,
    ring: Arc<Ring>,
    /// The header it came from: part of a cached answer's key.
    pub header: String,
}

impl Share {
    pub fn answers(&self, trace_id: &[u8]) -> bool {
        self.live.answers(&self.ring, trace_key(trace_id))
    }

    pub fn answers_owners(&self, owners: impl IntoIterator<Item = usize>) -> bool {
        self.live.answers_owners(owners)
    }
}

/// An ingester's place in a replicated ring.
pub struct Membership {
    pub ring: Arc<Ring>,
    pub me: usize,
}

impl Membership {
    /// `None` without replication (an ingester then counts and answers
    /// everything it holds).
    pub fn open(config: &ClusterConfig) -> Result<Option<Self>, String> {
        if config.role != Role::Ingester || config.ingesters.is_empty() || config.replication < 2 {
            return Ok(None);
        }
        let ring = Ring::new(&config.ingesters, config.replication).map_err(|e| e.to_string())?;
        let me = if config.me.is_empty() {
            std::env::var("HOSTNAME").map_err(|_| "cluster.me or HOSTNAME is needed")?
        } else {
            config.me.clone()
        };
        let index = ring
            .members()
            .iter()
            .position(|member| {
                member.trim_end_matches('/') == me.trim_end_matches('/')
                    || member
                        .split_once("://")
                        .map_or(member.as_str(), |(_, rest)| rest)
                        .starts_with(&format!("{me}."))
            })
            .ok_or_else(|| format!("{me} is not a member of the ring"))?;
        Ok(Some(Self {
            ring: Arc::new(ring),
            me: index,
        }))
    }

    /// Whether this ingester is a trace's first owner (live or not): it
    /// alone counts the trace's span metrics and service graph edges.
    pub fn first_owns(&self, trace_id: &[u8]) -> bool {
        self.ring.owners(trace_key(trace_id)).first() == Some(&self.me)
    }

    pub fn first_owner_filter(self: &Arc<Self>) -> crate::service_graph::TraceFilter {
        let this = self.clone();
        Arc::new(move |id: &[u8; 16]| this.first_owns(id))
    }

    /// The share of a read this ingester answers for a querier's
    /// `x-artemis-live`.
    pub fn share(&self, header: &str) -> Result<Share, &'static str> {
        Ok(Share {
            live: artemis_cluster::live::Live::parse(&self.ring, header)?,
            ring: self.ring.clone(),
            header: header.to_owned(),
        })
    }

    /// The spans of `request` whose trace this ingester first-owns.
    /// Copies only the spans kept.
    pub fn first_share(&self, request: &ExportTraceServiceRequest) -> ExportTraceServiceRequest {
        let resource_spans = request
            .resource_spans
            .iter()
            .filter_map(|resource| {
                let scope_spans: Vec<ScopeSpans> = resource
                    .scope_spans
                    .iter()
                    .filter_map(|scope| {
                        let spans: Vec<_> = scope
                            .spans
                            .iter()
                            .filter(|span| self.first_owns(&span.trace_id))
                            .cloned()
                            .collect();
                        (!spans.is_empty()).then(|| ScopeSpans {
                            scope: scope.scope.clone(),
                            spans,
                            schema_url: scope.schema_url.clone(),
                        })
                    })
                    .collect();
                (!scope_spans.is_empty()).then(|| ResourceSpans {
                    resource: resource.resource.clone(),
                    scope_spans,
                    schema_url: resource.schema_url.clone(),
                })
            })
            .collect();
        ExportTraceServiceRequest { resource_spans }
    }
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

/// The most resources, and scopes, an ingester takes in one request
/// (`artemis_protocol::otlp_traces`).
const MAX_REQUEST_CONTEXTS: usize = 256;

/// The resources and scopes in an encoded export request, read from the
/// wire format without decoding the spans. None when it does not parse.
fn contexts(body: &[u8]) -> Option<(usize, usize)> {
    fn fields(mut bytes: &[u8], mut each: impl FnMut(u32, &[u8]) -> Option<()>) -> Option<()> {
        while !bytes.is_empty() {
            let key = prost::encoding::decode_varint(&mut bytes).ok()?;
            let (field, wire) = ((key >> 3) as u32, key & 7);
            match wire {
                0 => {
                    prost::encoding::decode_varint(&mut bytes).ok()?;
                }
                1 => bytes = bytes.get(8..)?,
                5 => bytes = bytes.get(4..)?,
                2 => {
                    let len =
                        usize::try_from(prost::encoding::decode_varint(&mut bytes).ok()?).ok()?;
                    let (value, rest) = (bytes.get(..len)?, bytes.get(len..)?);
                    each(field, value)?;
                    bytes = rest;
                }
                _ => return None,
            }
        }
        Some(())
    }
    let (mut resources, mut scopes) = (0, 0);
    fields(body, |field, resource| {
        if field == 1 {
            resources += 1;
            fields(resource, |field, _| {
                scopes += usize::from(field == 2);
                Some(())
            })?;
        }
        Some(())
    })?;
    Some((resources, scopes))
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
    queues: usize,
    /// Ring member `m`, queue `q` is `lanes[m * queues + q]`.
    lanes: Vec<Arc<Lane>>,
    tokens: HashMap<String, String>,
    timeout: Duration,
    send_bytes: usize,
    max_record_body: usize,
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
        for member in ring.members() {
            let index = config
                .ingesters
                .iter()
                .position(|url| url == member)
                .expect("member");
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
            queues,
            lanes,
            tokens: read_token_lines(config.tokens_file.as_deref())?,
            timeout: Duration::from_millis(config.timeout_ms),
            send_bytes: config.send_bytes,
            max_record_body: config.send_bytes,
        })
    }

    /// Queues each span with its trace's owners; returns the spans queued.
    /// Refused only when no owner could queue its share.
    pub fn accept(
        &self,
        tenant: &str,
        request: ExportTraceServiceRequest,
    ) -> Result<usize, Status> {
        if !self.tokens.contains_key(tenant) {
            return Err(Status::permission_denied(
                "tenant has no cluster credential",
            ));
        }
        let mut parts: Vec<Vec<ResourceSpans>> = vec![Vec::new(); self.lanes.len()];
        let mut spans = 0;
        for resource_spans in request.resource_spans {
            // Per lane, this resource's scopes (each with its own spans).
            let mut scoped: BTreeMap<usize, Vec<ScopeSpans>> = BTreeMap::new();
            for scope_spans in resource_spans.scope_spans {
                let mut split: BTreeMap<usize, ScopeSpans> = BTreeMap::new();
                for span in scope_spans.spans {
                    spans += 1;
                    let key = trace_key(&span.trace_id);
                    let queue = (key >> 40) as usize % self.queues;
                    let owners = self.ring.owners(key);
                    for owner in &owners {
                        split
                            .entry(owner * self.queues + queue)
                            .or_insert_with(|| ScopeSpans {
                                scope: scope_spans.scope.clone(),
                                schema_url: scope_spans.schema_url.clone(),
                                spans: Vec::new(),
                            })
                            .spans
                            .push(span.clone());
                    }
                }
                for (lane, part) in split {
                    scoped.entry(lane).or_default().push(part);
                }
            }
            for (lane, scope_spans) in scoped {
                parts[lane].push(ResourceSpans {
                    resource: resource_spans.resource.clone(),
                    scope_spans,
                    schema_url: resource_spans.schema_url.clone(),
                });
            }
        }
        let mut queued = Vec::new();
        let mut failed = 0;
        for (index, part) in parts.into_iter().enumerate() {
            if part.is_empty() {
                continue;
            }
            let lane = &self.lanes[index];
            // Records stay below one send, so a sender can always ship one.
            // and within an ingester's resource and scope counts.
            let mut chunks = Vec::new();
            let mut chunk = ExportTraceServiceRequest::default();
            let mut chunk_scopes = 0;
            for mut resource in part {
                // A resource with more scopes than a request may carry
                // goes as several, each with some of its scopes.
                while resource.scope_spans.len() > MAX_REQUEST_CONTEXTS {
                    let rest = resource.scope_spans.split_off(MAX_REQUEST_CONTEXTS);
                    let head = ResourceSpans {
                        resource: resource.resource.clone(),
                        scope_spans: std::mem::replace(&mut resource.scope_spans, rest),
                        schema_url: resource.schema_url.clone(),
                    };
                    if !chunk.resource_spans.is_empty() {
                        chunks.push(std::mem::take(&mut chunk));
                    }
                    chunks.push(ExportTraceServiceRequest {
                        resource_spans: vec![head],
                    });
                    chunk_scopes = 0;
                }
                let size = resource.encoded_len();
                let scopes = resource.scope_spans.len();
                if !chunk.resource_spans.is_empty()
                    && (chunk.encoded_len() + size > self.max_record_body
                        || chunk.resource_spans.len() >= MAX_REQUEST_CONTEXTS
                        || chunk_scopes + scopes > MAX_REQUEST_CONTEXTS)
                {
                    chunks.push(std::mem::take(&mut chunk));
                    chunk_scopes = 0;
                }
                chunk_scopes += scopes;
                chunk.resource_spans.push(resource);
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
            return Err(Status::unavailable("distributor spool sync failed"));
        }
        for (index, _) in &queued {
            self.lanes[*index].wake.notify_one();
        }
        if queued.is_empty() && failed > 0 {
            return Err(Status::resource_exhausted("distributor spools are full"));
        }
        Ok(spans)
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
                let (mut resources, mut scopes) = (0, 0);
                while end < records.len()
                    && let Some((other, compressed)) = split_record(&records[end])
                    && other == tenant
                {
                    let Ok(bytes) = zstd::bulk::decompress(compressed, 64 << 20) else {
                        break;
                    };
                    // Joined, records must stay inside what one request may
                    // carry, or the ingester refuses them all (and they go
                    // again one by one).
                    let (more_resources, more_scopes) = contexts(&bytes).unwrap_or((0, 0));
                    if end > done
                        && (body.len() + bytes.len() > self.send_bytes
                            || resources + more_resources > MAX_REQUEST_CONTEXTS
                            || scopes + more_scopes > MAX_REQUEST_CONTEXTS)
                    {
                        break;
                    }
                    resources += more_resources;
                    scopes += more_scopes;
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
                    // Records joined can pass a per-request limit that each
                    // alone keeps (256 resources or scopes): refused whole,
                    // they were dropped (1426 records a day on the hub,
                    // 2026-12-05). Each goes again on its own.
                    Delivery::Refused if count > 1 => {
                        while done < end {
                            let Some(body) =
                                split_record(&records[done]).and_then(|(_, compressed)| {
                                    zstd::bulk::decompress(compressed, 64 << 20).ok()
                                })
                            else {
                                lane.stats.refused.fetch_add(1, Ordering::Relaxed);
                                done += 1;
                                continue;
                            };
                            match self.deliver(&client, &lane, tenant, body).await {
                                Delivery::Done => {
                                    lane.stats.delivered.fetch_add(1, Ordering::Relaxed);
                                    done += 1;
                                }
                                Delivery::Refused => {
                                    lane.stats.refused.fetch_add(1, Ordering::Relaxed);
                                    done += 1;
                                }
                                Delivery::Retry => {
                                    lane.stats.retries.fetch_add(1, Ordering::Relaxed);
                                    retry = true;
                                    break;
                                }
                            }
                        }
                        if retry {
                            break;
                        }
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
            .post(format!("{}/v1/traces", lane.url))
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
                tracing::warn!(ingester = %lane.url, status = answer.status().as_u16(), "ingester refused a trace write");
                Delivery::Refused
            }
            Err(_) => Delivery::Retry,
        }
    }

    /// Per ingester, summed over its queues, in Prometheus text.
    pub fn stats(&self, text: &mut String) {
        use std::fmt::Write;
        type Family<'a> = (&'a str, &'a str, &'a dyn Fn(&Lane) -> u64);
        let families: [Family<'_>; 5] = [
            (
                "artemis_traces_distributor_delivered_records_total",
                "counter",
                &|l| l.stats.delivered.load(Ordering::Relaxed),
            ),
            (
                "artemis_traces_distributor_dropped_total",
                "counter",
                &|l| l.stats.dropped.load(Ordering::Relaxed),
            ),
            (
                "artemis_traces_distributor_retries_total",
                "counter",
                &|l| l.stats.retries.load(Ordering::Relaxed),
            ),
            (
                "artemis_traces_distributor_refused_records_total",
                "counter",
                &|l| l.stats.refused.load(Ordering::Relaxed),
            ),
            ("artemis_traces_distributor_spool_bytes", "gauge", &|l| {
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
    history_until_ns: u64,
    client: reqwest::Client,
    timeout: Duration,
}

/// One member's answer: status and body.
type Part = (u16, bytes::Bytes);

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

    async fn ask(
        &self,
        member: &Member,
        tenant: &str,
        path_query: &str,
        accept: &str,
        live: Option<String>,
    ) -> Result<Part, Status> {
        let token = member
            .tokens
            .get(tenant)
            .ok_or_else(|| Status::permission_denied("tenant has no cluster credential"))?;
        let mut request = self
            .client
            .get(format!("{}{path_query}", member.url))
            .bearer_auth(token)
            .header("accept", accept)
            .timeout(self.timeout);
        if let Some(live) = live {
            request = request.header(artemis_cluster::live::HEADER, live);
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
        Ok((status, body))
    }

    /// Every ingester, and the history store when `start_ns` (None: any
    /// time) is before it ends; an error when any of them failed.
    async fn fan_out(
        &self,
        tenant: &str,
        path: &str,
        query: &str,
        accept: &str,
        start_ns: Option<u64>,
    ) -> Result<Vec<Part>, Status> {
        let path_query = if query.is_empty() {
            path.to_owned()
        } else {
            format!("{path}?{query}")
        };
        let history = self
            .history
            .as_ref()
            .filter(|_| start_ns.is_none_or(|start| start < self.history_until_ns));
        let replicated = self.ring.replication() > 1;
        let mut live: Vec<usize> = (0..self.ingesters.len()).collect();
        let mut history_part = None;
        loop {
            let asks = live.iter().map(|&member| {
                let header =
                    replicated.then(|| artemis_cluster::live::header(&self.ring, member, &live));
                self.ask(&self.ingesters[member], tenant, &path_query, accept, header)
            });
            let parts = match (history, history_part.is_none()) {
                (Some(history), true) => {
                    let (parts, history_answer) = tokio::join!(
                        futures_join_all(asks),
                        self.ask(history, tenant, &path_query, accept, None)
                    );
                    history_part = Some(checked(history_answer?)?);
                    parts
                }
                _ => futures_join_all(asks).await,
            };
            let mut out = Vec::with_capacity(parts.len() + 1);
            let mut down = Vec::new();
            let mut first_error = None;
            for (member, part) in live.iter().zip(parts) {
                match part.and_then(checked) {
                    Ok(part) => out.push(part),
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
                tracing::warn!(down = ?down, "trace read retried without unreachable ingesters");
                live = rest;
                continue;
            }
            out.extend(history_part);
            return Ok(out);
        }
    }

    /// The trace from its owners and the history store, merged; None when
    /// none holds it.
    pub async fn trace(
        &self,
        tenant: &str,
        id: &[u8; 16],
        query: &str,
    ) -> Result<Option<ExportTraceServiceRequest>, Status> {
        let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let mut path = format!("/api/v2/traces/{hex}");
        if !query.is_empty() {
            path.push('?');
            path.push_str(query);
        }
        let mut members: Vec<&Member> = self
            .ring
            .owners(trace_key(id))
            .into_iter()
            .map(|owner| &self.ingesters[owner])
            .collect();
        if let Some(history) = &self.history {
            members.push(history);
        }
        let owners = members.len() - usize::from(self.history.is_some());
        let asks = members
            .into_iter()
            .map(|member| self.ask(member, tenant, &path, "application/protobuf", None));
        let parts = futures_join_all(asks).await;
        // With replication one owner that answers is enough: the trace's
        // spans are on each of them.
        let answered = parts[..owners]
            .iter()
            .filter(|part| {
                part.as_ref()
                    .is_ok_and(|(status, _)| matches!(status, 200 | 404))
            })
            .count();
        let mut merged: Option<ExportTraceServiceRequest> = None;
        let mut seen = std::collections::HashSet::new();
        for (index, part) in parts.into_iter().enumerate() {
            if index < owners
                && answered > 0
                && part
                    .as_ref()
                    .is_ok_and(|(status, _)| !matches!(status, 200 | 404))
            {
                continue;
            }
            if index < owners && answered > 0 && part.is_err() {
                continue;
            }
            let (status, body) = part?;
            match status {
                200 => {}
                404 => continue,
                429 => return Err(Status::resource_exhausted("an ingester is at capacity")),
                422 => return Err(Status::failed_precondition(error_message(&body))),
                _ => {
                    return Err(Status::unavailable(format!(
                        "an ingester answered {status}"
                    )));
                }
            }
            let response = crate::server::TraceByIdResponse::decode(body)
                .map_err(|_| Status::internal("ingester trace was not protobuf"))?;
            let Some(trace) = response.trace else {
                continue;
            };
            let into = merged.get_or_insert_with(Default::default);
            for mut resource in trace.resource_spans {
                // Replicas (and the history) may hold the same spans.
                for scope in &mut resource.scope_spans {
                    scope.spans.retain(|span| seen.insert(span.span_id.clone()));
                }
                resource.scope_spans.retain(|scope| !scope.spans.is_empty());
                if !resource.scope_spans.is_empty() {
                    into.resource_spans.push(resource);
                }
            }
        }
        Ok(merged.filter(|trace| !trace.resource_spans.is_empty()))
    }

    /// A windowed or discovery read (search, tags, TraceQL metrics, the
    /// service graph), merged.
    pub async fn read(
        &self,
        tenant: &str,
        path: &str,
        query: &str,
        accept: &str,
        start_ns: Option<u64>,
    ) -> Result<axum::response::Response, Status> {
        use axum::response::IntoResponse;
        let json_body = |value: Value| {
            (
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                serde_json::to_vec(&value).unwrap_or_default(),
            )
                .into_response()
        };
        if path.starts_with("/api/service-graph/") {
            let parts = self.fan_out(tenant, path, query, accept, None).await?;
            let mut text = Vec::new();
            for (status, body) in parts {
                if status == 200 {
                    text.extend_from_slice(&body);
                }
            }
            return Ok((
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/plain; version=0.0.4",
                )],
                text,
            )
                .into_response());
        }
        if path == "/api/search" {
            let parts = self.fan_out(tenant, path, query, accept, start_ns).await?;
            let limit = param(query, "limit")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(20);
            return Ok(json_body(merge_search(&parts, limit)?));
        }
        if path == "/api/metrics/query_range" || path == "/api/metrics/query" {
            return Ok(json_body(
                self.metrics(tenant, path, query, accept, start_ns).await?,
            ));
        }
        let tags = path
            .strip_prefix("/api/v2/search/")
            .map(|rest| (true, rest))
            .or_else(|| path.strip_prefix("/api/search/").map(|rest| (false, rest)));
        if let Some((v2, rest)) = tags {
            let parts = self.fan_out(tenant, path, query, accept, start_ns).await?;
            let values = parse_parts(&parts)?;
            return Ok(json_body(if rest == "tags" {
                merge_tag_names(&values, v2)
            } else {
                merge_tag_values(&values, v2)
            }));
        }
        Err(Status::unimplemented("endpoint is not implemented"))
    }

    async fn metrics(
        &self,
        tenant: &str,
        path: &str,
        query: &str,
        accept: &str,
        start_ns: Option<u64>,
    ) -> Result<Value, Status> {
        let expression = param(query, "q").unwrap_or_default();
        let plan = MetricsPlan::of(&expression)?;
        let sent = match &plan {
            MetricsPlan::Quantile { histogram, .. } => replace_param(query, "q", histogram),
            _ => query.to_owned(),
        };
        let parts = self.fan_out(tenant, path, &sent, accept, start_ns).await?;
        let values = parse_parts(&parts)?;
        let exemplars = param(query, "exemplars")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(100);
        Ok(merge_metrics(
            &values,
            &plan,
            exemplars,
            path == "/api/metrics/query",
        ))
    }
}

/// How a querier merges ingesters' TraceQL metrics answers, for tests.
#[cfg(test)]
pub(crate) fn merge_metrics_answers(expression: &str, values: &[Value], instant: bool) -> Value {
    merge_metrics(values, &MetricsPlan::of(expression).unwrap(), 0, instant)
}

/// The `error` of an ingester's JSON failure, else a generic text.
fn error_message(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|value| {
            value["error"]
                .as_str()
                .map(|text| text.chars().take(300).collect())
        })
        .unwrap_or_else(|| "query exceeds limit".to_owned())
}

/// A member's answer as `fan_out` keeps it: 200 and 404 pass, the rest
/// are errors (5xx and other codes as unavailable, so a replicated read
/// asks the others again).
fn checked((status, body): Part) -> Result<Part, Status> {
    match status {
        200 | 404 => Ok((status, body)),
        429 => Err(Status::resource_exhausted("an ingester is at capacity")),
        422 => Err(Status::failed_precondition(error_message(&body))),
        400 => Err(Status::invalid_argument(
            String::from_utf8_lossy(&body)
                .chars()
                .take(300)
                .collect::<String>(),
        )),
        _ => Err(Status::unavailable(format!(
            "an ingester answered {status}"
        ))),
    }
}

/// Runs `futures` together on this task and returns their outputs in
/// order (`futures::future::join_all`, without the dependency).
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

fn param(query: &str, name: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

fn replace_param(query: &str, name: &str, value: &str) -> String {
    let mut out = url::form_urlencoded::Serializer::new(String::new());
    for (key, current) in url::form_urlencoded::parse(query.as_bytes()) {
        if key == name {
            out.append_pair(&key, value);
        } else {
            out.append_pair(&key, &current);
        }
    }
    out.finish()
}

fn parse_parts(parts: &[Part]) -> Result<Vec<Value>, Status> {
    parts
        .iter()
        .filter(|(status, _)| *status == 200)
        .map(|(_, body)| {
            serde_json::from_slice(body)
                .map_err(|_| Status::internal("ingester answer was not JSON"))
        })
        .collect()
}

fn start_of(trace: &Value) -> u64 {
    match &trace["startTimeUnixNano"] {
        Value::String(text) => text.parse().unwrap_or(0),
        Value::Number(number) => number.as_u64().unwrap_or(0),
        _ => 0,
    }
}

fn merge_search(parts: &[Part], limit: usize) -> Result<Value, Status> {
    let mut seen = std::collections::HashMap::new();
    let mut traces = Vec::new();
    for value in parse_parts(parts)? {
        if let Value::Array(list) = &value["traces"] {
            for trace in list {
                let id = trace["traceID"].as_str().unwrap_or_default().to_owned();
                match seen.get(&id) {
                    None => {
                        seen.insert(id, traces.len());
                        traces.push(trace.clone());
                    }
                    // A part that names the root (another store held the
                    // root span) wins over one that does not.
                    Some(&at) => {
                        let named = |trace: &Value| {
                            trace["rootServiceName"]
                                .as_str()
                                .is_some_and(|name| !name.is_empty())
                        };
                        if !named(&traces[at]) && named(trace) {
                            traces[at] = trace.clone();
                        }
                    }
                }
            }
        }
    }
    traces.sort_by_key(|trace| std::cmp::Reverse(start_of(trace)));
    if limit > 0 {
        traces.truncate(limit);
    }
    Ok(json!({ "traces": traces }))
}

fn merge_tag_names(values: &[Value], v2: bool) -> Value {
    if v2 {
        let mut scopes: BTreeMap<String, std::collections::BTreeSet<String>> = BTreeMap::new();
        for value in values {
            for scope in value["scopes"].as_array().into_iter().flatten() {
                let name = scope["name"].as_str().unwrap_or_default().to_owned();
                let tags = scopes.entry(name).or_default();
                for tag in scope["tags"].as_array().into_iter().flatten() {
                    if let Some(tag) = tag.as_str() {
                        tags.insert(tag.to_owned());
                    }
                }
            }
        }
        let scopes: Vec<Value> = scopes
            .into_iter()
            .map(|(name, tags)| json!({"name": name, "tags": tags}))
            .collect();
        return json!({ "scopes": scopes });
    }
    let names: std::collections::BTreeSet<String> = values
        .iter()
        .flat_map(|value| value["tagNames"].as_array().cloned().unwrap_or_default())
        .filter_map(|name| name.as_str().map(str::to_owned))
        .collect();
    json!({ "tagNames": names })
}

fn merge_tag_values(values: &[Value], v2: bool) -> Value {
    let mut seen = std::collections::HashSet::new();
    let mut merged = Vec::new();
    for value in values {
        for tag in value["tagValues"].as_array().into_iter().flatten() {
            if seen.insert(tag.to_string()) {
                merged.push(tag.clone());
            }
        }
    }
    if !v2 {
        merged.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    }
    json!({ "tagValues": merged })
}

// --- TraceQL metrics -------------------------------------------------------

#[derive(Debug, PartialEq)]
enum MetricsPlan {
    /// Values for the same series and time add up.
    Sum,
    Min,
    Max,
    /// Asked as `histogram_over_time(field)`, answered with quantiles of
    /// the merged buckets: quantiles of each ingester's share do not merge.
    Quantile {
        histogram: String,
        quantiles: Vec<f64>,
        /// Bucket bounds are in seconds for durations (raw nanoseconds).
        unit: f64,
    },
}

impl MetricsPlan {
    fn of(expression: &str) -> Result<Self, Status> {
        // The metrics stage follows the last top-level `|`.
        let stage = last_stage(expression).trim();
        let (name, rest) = stage
            .split_once('(')
            .ok_or_else(|| Status::invalid_argument("TraceQL metrics query needs a function"))?;
        Ok(match name.trim() {
            "count_over_time" | "rate" | "sum_over_time" | "histogram_over_time" => Self::Sum,
            "min_over_time" => Self::Min,
            "max_over_time" => Self::Max,
            "quantile_over_time" => {
                let close = matching_paren(rest)
                    .ok_or_else(|| Status::invalid_argument("unbalanced quantile_over_time"))?;
                let arguments: Vec<&str> = rest[..close].split(',').map(str::trim).collect();
                let field = arguments.first().copied().unwrap_or_default();
                let quantiles = arguments[1..]
                    .iter()
                    .map(|q| q.parse::<f64>())
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| Status::invalid_argument("invalid quantile"))?;
                if field.is_empty() || quantiles.is_empty() {
                    return Err(Status::invalid_argument(
                        "quantile_over_time needs a field and quantiles",
                    ));
                }
                let tail = last_stage(expression);
                let prefix = &expression[..expression.len() - tail.len()];
                let space = &tail[..tail.len() - tail.trim_start().len()];
                let suffix = &rest[close + 1..];
                let histogram = format!("{prefix}{space}histogram_over_time({field}){suffix}");
                let unit = if field == "duration" { 1e9 } else { 1.0 };
                Self::Quantile {
                    histogram,
                    quantiles,
                    unit,
                }
            }
            "avg_over_time" => {
                return Err(Status::unimplemented(
                    "avg_over_time is not merged across ingesters; use sum_over_time / count_over_time",
                ));
            }
            _ => {
                return Err(Status::invalid_argument(
                    "unsupported TraceQL metrics function",
                ));
            }
        })
    }
}

/// The text after the last `|` outside quotes, braces and parentheses.
fn last_stage(expression: &str) -> &str {
    let mut depth = 0i32;
    let mut quote = None;
    let mut last = None;
    let mut escaped = false;
    for (index, ch) in expression.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '`' => quote = Some(ch),
            '{' | '(' => depth += 1,
            '}' | ')' => depth -= 1,
            '|' if depth == 0 => last = Some(index),
            _ => {}
        }
    }
    match last {
        Some(index) => &expression[index + 1..],
        None => expression,
    }
}

/// The index in `text` of the `)` closing an already opened `(`.
fn matching_paren(text: &str) -> Option<usize> {
    let mut depth = 1;
    for (index, ch) in text.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn number(value: &Value) -> f64 {
    match value {
        Value::Number(number) => number.as_f64().unwrap_or(f64::NAN),
        Value::String(text) => match text.as_str() {
            "NaN" => f64::NAN,
            "Infinity" | "+Inf" => f64::INFINITY,
            "-Infinity" | "-Inf" => f64::NEG_INFINITY,
            other => other.parse().unwrap_or(f64::NAN),
        },
        _ => f64::NAN,
    }
}

fn wire(value: f64) -> Value {
    if value.is_finite() {
        json!(value)
    } else if value.is_nan() {
        json!("NaN")
    } else if value > 0.0 {
        json!("Infinity")
    } else {
        json!("-Infinity")
    }
}

fn timestamp(sample: &Value) -> u64 {
    match &sample["timestampMs"] {
        Value::String(text) => text.parse().unwrap_or(0),
        Value::Number(number) => number.as_u64().unwrap_or(0),
        _ => 0,
    }
}

#[derive(Default)]
struct Merged {
    labels: Value,
    instant: Option<f64>,
    samples: BTreeMap<u64, f64>,
    exemplars: Vec<Value>,
}

fn combine(plan: &MetricsPlan, into: &mut f64, value: f64) {
    match plan {
        MetricsPlan::Min => *into = into.min(value),
        MetricsPlan::Max => *into = into.max(value),
        _ => *into += value,
    }
}

fn merge_metrics(
    values: &[Value],
    plan: &MetricsPlan,
    max_exemplars: usize,
    instant: bool,
) -> Value {
    let mut series: BTreeMap<String, Merged> = BTreeMap::new();
    let mut step = Value::Null;
    for value in values {
        if step.is_null() && !value["step"].is_null() {
            step = value["step"].clone();
        }
        for one in value["series"].as_array().into_iter().flatten() {
            let labels = one["labels"].clone();
            let entry = series.entry(labels.to_string()).or_insert_with(|| Merged {
                labels: labels.clone(),
                ..Merged::default()
            });
            if let Some(v) = one.get("value") {
                let v = number(v);
                match &mut entry.instant {
                    Some(into) => combine(plan, into, v),
                    None => entry.instant = Some(v),
                }
            }
            for sample in one["samples"].as_array().into_iter().flatten() {
                let v = number(&sample["value"]);
                entry
                    .samples
                    .entry(timestamp(sample))
                    .and_modify(|into| combine(plan, into, v))
                    .or_insert(v);
            }
            for exemplar in one["exemplars"].as_array().into_iter().flatten() {
                if entry.exemplars.len() < max_exemplars {
                    entry.exemplars.push(exemplar.clone());
                }
            }
        }
    }
    let series = match plan {
        MetricsPlan::Quantile {
            quantiles, unit, ..
        } => quantile_series(series, quantiles, *unit, instant),
        _ => series
            .into_values()
            .map(|merged| render(merged, instant))
            .collect(),
    };
    let jobs = values.len().max(1);
    let mut out = Map::new();
    out.insert("series".into(), Value::Array(series));
    out.insert(
        "metrics".into(),
        json!({"completedJobs": jobs, "totalJobs": jobs}),
    );
    if !step.is_null() {
        out.insert("step".into(), step);
    }
    Value::Object(out)
}

fn render(merged: Merged, instant: bool) -> Value {
    let mut out = Map::new();
    out.insert("labels".into(), merged.labels);
    if instant {
        out.insert("value".into(), wire(merged.instant.unwrap_or(0.0)));
    } else {
        let samples: Vec<Value> = merged
            .samples
            .into_iter()
            .map(|(time, value)| json!({"timestampMs": time.to_string(), "value": wire(value)}))
            .collect();
        out.insert("samples".into(), Value::Array(samples));
    }
    if !merged.exemplars.is_empty() {
        out.insert("exemplars".into(), Value::Array(merged.exemplars));
    }
    Value::Object(out)
}

/// Turns merged `histogram_over_time` buckets (label `__bucket`, the upper
/// bound 2^(power+1) in `unit`s) into the quantile series an ingester
/// would answer (label `p`), with the same log2 interpolation.
fn quantile_series(
    series: BTreeMap<String, Merged>,
    quantiles: &[f64],
    unit: f64,
    instant: bool,
) -> Vec<Value> {
    // Per group (labels without __bucket): power -> merged bucket.
    let mut groups: BTreeMap<String, (Vec<Value>, BTreeMap<u8, Merged>)> = BTreeMap::new();
    for merged in series.into_values() {
        let labels = merged.labels.as_array().cloned().unwrap_or_default();
        let mut bound = None;
        let rest: Vec<Value> = labels
            .into_iter()
            .filter(|label| {
                if label["key"] == "__bucket" {
                    bound = Some(number(&label["value"]["doubleValue"]));
                    false
                } else {
                    true
                }
            })
            .collect();
        let Some(bound) = bound else { continue };
        let raw = bound * unit;
        // NaN as well as anything under 2.
        if raw.is_nan() || raw < 2.0 {
            continue;
        }
        let power = (raw.log2().round() as i64 - 1).clamp(0, 63) as u8;
        let key = Value::Array(rest.clone()).to_string();
        groups
            .entry(key)
            .or_insert_with(|| (rest, BTreeMap::new()))
            .1
            .insert(power, merged);
    }
    let mut out = Vec::new();
    for (_, (labels, buckets)) in groups {
        let times: std::collections::BTreeSet<u64> = buckets
            .values()
            .flat_map(|bucket| bucket.samples.keys().copied())
            .collect();
        let mut per_q: Vec<Merged> = quantiles
            .iter()
            .map(|q| {
                let mut labels = labels.clone();
                labels.push(json!({"key": "p", "value": {"doubleValue": q}}));
                Merged {
                    labels: Value::Array(labels),
                    ..Merged::default()
                }
            })
            .collect();
        let at = |counts: Vec<(u8, u32)>| -> Vec<f64> {
            if counts.iter().all(|(_, count)| *count == 0) {
                return vec![0.0; quantiles.len()];
            }
            let counts: Vec<(u8, u32)> = counts.into_iter().filter(|(_, c)| *c > 0).collect();
            crate::metrics::quantile_values(&counts, quantiles)
                .map(|value| value / unit)
                .collect()
        };
        if instant {
            let counts = buckets
                .iter()
                .map(|(power, bucket)| (*power, bucket.instant.unwrap_or(0.0) as u32))
                .collect();
            for (series, value) in per_q.iter_mut().zip(at(counts)) {
                series.instant = Some(value);
            }
        } else {
            for time in times {
                let counts = buckets
                    .iter()
                    .map(|(power, bucket)| {
                        (
                            *power,
                            bucket.samples.get(&time).copied().unwrap_or(0.0) as u32,
                        )
                    })
                    .collect::<Vec<(u8, u32)>>();
                // A step without spans has no quantile; as zeros they were
                // 95% of a 6 h service-noise answer (17 MB, 2026-12-06) and
                // pulled averages of the steps down.
                if counts.iter().all(|(_, count)| *count == 0) {
                    continue;
                }
                for (series, value) in per_q.iter_mut().zip(at(counts)) {
                    series.samples.insert(time, value);
                }
            }
        }
        // Exemplars go to the highest quantile, as the slowest examples.
        if let Some(last) = per_q.last_mut() {
            for bucket in buckets.values() {
                last.exemplars.extend(bucket.exemplars.iter().cloned());
            }
        }
        out.extend(per_q.into_iter().map(|merged| render(merged, instant)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contexts_counts_resources_and_scopes_on_the_wire() {
        let scope = |n: usize| ScopeSpans {
            spans: vec![opentelemetry_proto::tonic::trace::v1::Span {
                trace_id: vec![n as u8; 16],
                span_id: vec![1; 8],
                name: "s".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let request = ExportTraceServiceRequest {
            resource_spans: vec![
                ResourceSpans {
                    scope_spans: vec![scope(1), scope(2), scope(3)],
                    ..Default::default()
                },
                ResourceSpans {
                    scope_spans: vec![scope(4)],
                    ..Default::default()
                },
            ],
        };
        let body = request.encode_to_vec();
        assert_eq!(contexts(&body), Some((2, 4)));
        let mut joined = body.clone();
        joined.extend_from_slice(&body);
        assert_eq!(contexts(&joined), Some((4, 8)));
        assert_eq!(contexts(&[]), Some((0, 0)));
        assert_eq!(contexts(&body[..body.len() - 1]), None);
    }

    /// Two pushes joined into one send pass an ingester's per-request
    /// limit that each keeps alone: the distributor sends them again one
    /// by one instead of dropping both.
    #[tokio::test]
    async fn joined_records_refused_whole_go_again_alone() {
        let app = axum::Router::new().fallback(|body: axum::body::Bytes| async move {
            let request = ExportTraceServiceRequest::decode(body.as_ref()).unwrap();
            if request.resource_spans.len() > 1 {
                (axum::http::StatusCode::PAYLOAD_TOO_LARGE, Vec::new())
            } else {
                (
                    axum::http::StatusCode::OK,
                    opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceResponse::default()
                        .encode_to_vec(),
                )
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let dir = tempfile::tempdir().unwrap();
        let tokens = dir.path().join("tokens");
        std::fs::write(&tokens, "alpha secret\n").unwrap();
        let distributor = Arc::new(
            Distributor::open(&ClusterConfig {
                role: Role::Distributor,
                ingesters: vec![url],
                spool_dir: Some(dir.path().join("spool")),
                tokens_file: Some(tokens),
                queues_per_ingester: 1,
                timeout_ms: 5_000,
                ..ClusterConfig::default()
            })
            .unwrap(),
        );
        let push = |service: &str| {
            ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                resource: Some(opentelemetry_proto::tonic::resource::v1::Resource {
                    attributes: vec![opentelemetry_proto::tonic::common::v1::KeyValue {
                        key: "service.name".into(),
                        value: Some(opentelemetry_proto::tonic::common::v1::AnyValue {
                            value: Some(
                                opentelemetry_proto::tonic::common::v1::any_value::Value::StringValue(
                                    service.into(),
                                ),
                            ),
                        }),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                scope_spans: vec![ScopeSpans {
                    spans: vec![opentelemetry_proto::tonic::trace::v1::Span {
                        trace_id: vec![7; 16],
                        span_id: vec![1; 8],
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }
        };
        // Both queued before the sender starts, so its first send joins them.
        distributor.accept("alpha", push("a")).unwrap();
        distributor.accept("alpha", push("b")).unwrap();
        distributor.start();
        let stat = |name: &str| {
            let mut text = String::new();
            distributor.stats(&mut text);
            text.lines()
                .filter(|line| line.starts_with(name))
                .filter_map(|line| line.rsplit(' ').next()?.parse::<u64>().ok())
                .sum::<u64>()
        };
        for _ in 0..100 {
            if stat("artemis_traces_distributor_delivered_records_total") == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(
            stat("artemis_traces_distributor_delivered_records_total"),
            2
        );
        assert_eq!(stat("artemis_traces_distributor_refused_records_total"), 0);
    }

    /// An ingester finds itself in the ring by name, and counts span
    /// metrics only for the traces it first-owns: across the ring, each
    /// span exactly once.
    #[test]
    fn first_owners_split_span_metrics_once() {
        let members: Vec<String> = (0..3)
            .map(|i| format!("http://artemis-traces-ingester-{i}.artemis-traces-ingester:9011"))
            .collect();
        let config = |me: &str| ClusterConfig {
            role: Role::Ingester,
            ingesters: members.clone(),
            replication: 2,
            me: me.into(),
            ..ClusterConfig::default()
        };
        let all: Vec<Membership> = (0..3)
            .map(|i| {
                Membership::open(&config(&format!("artemis-traces-ingester-{i}")))
                    .unwrap()
                    .unwrap()
            })
            .collect();
        assert_eq!(all.iter().map(|m| m.me).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert!(Membership::open(&config("artemis-traces-ingester-9")).is_err());
        assert!(
            Membership::open(&ClusterConfig {
                replication: 1,
                ..config("x")
            })
            .unwrap()
            .is_none()
        );
        let spans: Vec<opentelemetry_proto::tonic::trace::v1::Span> = (0..300u32)
            .map(|n| opentelemetry_proto::tonic::trace::v1::Span {
                trace_id: [n.to_be_bytes(), [1; 4], [2; 4], [3; 4]].concat(),
                span_id: vec![1; 8],
                ..Default::default()
            })
            .collect();
        let request = ExportTraceServiceRequest {
            resource_spans: vec![ResourceSpans {
                scope_spans: vec![ScopeSpans {
                    spans,
                    ..Default::default()
                }],
                ..Default::default()
            }],
        };
        let counted: Vec<usize> = all
            .iter()
            .map(|m| {
                m.first_share(&request)
                    .resource_spans
                    .iter()
                    .flat_map(|r| &r.scope_spans)
                    .map(|s| s.spans.len())
                    .sum()
            })
            .collect();
        assert_eq!(counted.iter().sum::<usize>(), 300, "{counted:?}");
        assert!(counted.iter().all(|c| *c > 50), "{counted:?}");
    }

    #[test]
    fn plans_follow_the_last_stage() {
        assert_eq!(
            MetricsPlan::of("{ a = 1 } | rate()").unwrap(),
            MetricsPlan::Sum
        );
        assert_eq!(
            MetricsPlan::of(r#"{ name = "a|b" } | max_over_time(duration) by (x)"#).unwrap(),
            MetricsPlan::Max
        );
        let MetricsPlan::Quantile {
            histogram,
            quantiles,
            unit,
        } = MetricsPlan::of(
            "{ x = 1 } | quantile_over_time(duration, .5, 0.95) by (resource.service.name)",
        )
        .unwrap()
        else {
            panic!("quantile")
        };
        assert_eq!(
            histogram,
            "{ x = 1 } | histogram_over_time(duration) by (resource.service.name)"
        );
        assert_eq!(quantiles, vec![0.5, 0.95]);
        assert_eq!(unit, 1e9);
    }

    #[test]
    fn metrics_add_up_and_quantiles_come_from_merged_buckets() {
        let a = json!({"series":[{"labels":[{"key":"s","value":{"stringValue":"x"}}],"samples":[{"timestampMs":"1000","value":2.0},{"timestampMs":"2000","value":1.0}]}],"metrics":{"completedJobs":1,"totalJobs":1},"step":"60000000000"});
        let b = json!({"series":[{"labels":[{"key":"s","value":{"stringValue":"x"}}],"samples":[{"timestampMs":"1000","value":3.0}]}],"metrics":{"completedJobs":1,"totalJobs":1}});
        let merged = merge_metrics(&[a, b], &MetricsPlan::Sum, 10, false);
        assert_eq!(merged["series"][0]["samples"][0]["value"], json!(5.0));
        assert_eq!(merged["series"][0]["samples"][1]["value"], json!(1.0));
        assert_eq!(merged["step"], json!("60000000000"));
        // Two ingesters, buckets of 2^20 ns and 2^21 ns (upper bounds in s).
        let bucket = |bound: f64, count: f64| json!({"labels":[{"key":"__bucket","value":{"doubleValue":bound}}],"samples":[{"timestampMs":"1000","value":count}]});
        let one = json!({"series":[bucket(2f64.powi(21) / 1e9, 3.0)]});
        let two =
            json!({"series":[bucket(2f64.powi(21) / 1e9, 1.0), bucket(2f64.powi(22) / 1e9, 4.0)]});
        let plan = MetricsPlan::Quantile {
            histogram: String::new(),
            quantiles: vec![0.5, 1.0],
            unit: 1e9,
        };
        let merged = merge_metrics(&[one, two], &plan, 10, false);
        let series = merged["series"].as_array().unwrap();
        assert_eq!(series.len(), 2);
        // p100 is the top bucket's bound.
        assert_eq!(series[1]["samples"][0]["value"], json!(2f64.powi(22) / 1e9));
        let p50 = number(&series[0]["samples"][0]["value"]);
        assert!(
            p50 > 2f64.powi(20) / 1e9 && p50 <= 2f64.powi(22) / 1e9,
            "{p50}"
        );
        // A step whose buckets are all zero (dense ingester answers) has no
        // quantile sample.
        let dense = json!({"series":[{"labels":[{"key":"__bucket","value":{"doubleValue":2f64.powi(21) / 1e9}}],
            "samples":[{"timestampMs":"1000","value":2.0},{"timestampMs":"2000","value":0.0}]}]});
        let merged = merge_metrics(&[dense], &plan, 10, false);
        for series in merged["series"].as_array().unwrap() {
            let samples = series["samples"].as_array().unwrap();
            assert_eq!(samples.len(), 1, "{series}");
            assert_eq!(samples[0]["timestampMs"], json!("1000"));
        }
    }

    #[test]
    fn searches_keep_the_newest_once() {
        let a = (
            200,
            bytes::Bytes::from(
                r#"{"traces":[{"traceID":"a","startTimeUnixNano":"5"},{"traceID":"b","startTimeUnixNano":"1"}]}"#,
            ),
        );
        let b = (
            200,
            bytes::Bytes::from(
                r#"{"traces":[{"traceID":"a","startTimeUnixNano":"5"},{"traceID":"c","startTimeUnixNano":"9"}]}"#,
            ),
        );
        let merged = merge_search(&[a, b], 2).unwrap();
        let ids: Vec<_> = merged["traces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["traceID"].clone())
            .collect();
        assert_eq!(ids, vec![json!("c"), json!("a")]);
    }
}
