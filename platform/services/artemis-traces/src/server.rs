use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use artemis_auth::Keyring;
use artemis_storage::settings::{GuardError, Runtime, UpdateError};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use opentelemetry_proto::tonic::collector::trace::v1::{
    ExportTracePartialSuccess, ExportTraceServiceRequest, ExportTraceServiceResponse,
    trace_service_server::{TraceService, TraceServiceServer},
};
use prost::Message;
use serde_json::json;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tonic::{Code, Status};

use crate::{
    config::Config,
    engine::{Engine, Error as EngineError},
    model, tempo,
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Config(#[from] crate::config::Error),
    #[error(transparent)]
    Engine(#[from] EngineError),
}
/// Queries running at once. A Traces page's TraceQL metrics queries each
/// read every block in the window and keep running after the browser gives
/// up; four of them took the 4-core pod from ingest (2026-12-02). Two leave
/// ingest at least two cores and 21 of the 24 blocking threads (lookups take 2).
/// One since 0.2.85: two cold scans' block reads stalled WAL fsyncs on the
/// same Longhorn volume for minutes (2026-12-02). Two on the local disk
/// (0.2.97) made the Traces page slower, 26 s to 66 s: its eight facets share
/// one scan only when they queue behind each other, so two slots ran two
/// full scans. One slot, more decode threads (engine::QUERY_DECODE_THREADS).
/// Two again since 0.2.182: rollups and the frame-time index made most of
/// these reads half a second, and a dashboard's six at once queued to 4 s
/// on one slot while the 6-core ingesters sat at 0-3 cores (2026-12-07);
/// queries still waiting share a scan (`metrics::Waiting`).
pub const QUERY_THREADS: usize = 2;
/// Queries running or waiting; the rest of `max_inflight_requests` is left
/// to writes.
pub const QUERY_QUEUE: usize = 128;
/// Searches (the Traces page's list) get their own slot and queue: behind
/// the facet scans of every open Traces page they waited past Artemis Insight' 30 s
/// and were dropped (499) or refused (429, 2026-12-03).
/// Four since 0.2.184: a service map's per-pod drill-down sends ~15
/// two-second searches at once, each 0.3-1 s alone, and on two slots the
/// last waited 4-5 s while the ingesters used one core of six (2026-12-07).
/// Eight since 0.2.198: Artemis Insight asks for the last hour as eight 451 s
/// searches at once every 45 s; each took 0.2-0.6 s alone but 2-4 s queued
/// on four slots, with the ingesters at under one core of six (2026-12-07).
pub const SEARCH_THREADS: usize = 8;
/// A search taking this long logs where its time went.
const SLOW_SEARCH_SECS: f64 = 1.0;
/// How long one maintenance pass goes on merging sealed blocks.
const MERGE_FOR: std::time::Duration = std::time::Duration::from_secs(45);
pub const SEARCH_QUEUE: usize = 64;
/// Metrics queries over more than LONG_RANGE_SECONDS get their own slot:
/// a cold 24 h panel scanned for minutes and every 1 h panel behind it
/// passed the API's 30 s (499, 2026-12-03).
pub const LONG_THREADS: usize = 2;
pub const LONG_QUEUE: usize = 32;
/// Metrics queries that block rollups answer have slots of their own, also
/// apart by range: each takes a fraction of a second, but behind the scans
/// of queries no rollup answers they waited 16-33 s (2026-12-23).
pub const ROLLED_THREADS: usize = 3;
pub const LONG_ROLLED_THREADS: usize = 2;
const LONG_RANGE_SECONDS: u64 = 6 * 3600;
/// Lookups of one trace by ID (the trace view, and the Traces page's list
/// fetching each row) read only that trace. Behind a cold metrics query
/// they were refused as "query capacity exhausted" (2026-12-02), so they
/// get their own slots and queue.
pub const LOOKUP_THREADS: usize = 6;
pub const LOOKUP_QUEUE: usize = 192;

struct Shared {
    engine: Mutex<Engine>,
    /// `[cluster]` role ingester with replication: its place in the ring.
    membership: Option<Arc<crate::cluster::Membership>>,
    /// Span metrics for `config.apm.tenant` (Alloy's spanmetrics connector).
    span_metrics: Option<Mutex<crate::apm::SpanMetrics>>,
    apm_exports: AtomicU64,
    apm_export_failures: AtomicU64,
    /// Redaction before storage and span metrics (the hub's sanitize).
    redactor: Option<crate::redact::Redactor>,
    redacted: AtomicU64,
    /// Client and count of reads answered by `[history_fallback]`.
    fallback: reqwest::Client,
    fallback_reads: AtomicU64,
    keys: Keyring,
    config: Config,
    tenants: BTreeMap<String, Arc<Semaphore>>,
    requests: Arc<Semaphore>,
    /// Blocking threads queries may hold at once. A query reads every block
    /// in its window and can take minutes; eight of them held all eight
    /// blocking threads and writes timed out behind them (2026-12-02).
    queries: Arc<Semaphore>,
    /// Queries running or waiting for a slot.
    query_queue: Arc<Semaphore>,
    lookups: Arc<Semaphore>,
    lookup_queue: Arc<Semaphore>,
    searches: Arc<Semaphore>,
    search_queue: Arc<Semaphore>,
    longs: Arc<Semaphore>,
    /// For metrics queries rollups answer: short ones, then long ones.
    rolled: [Arc<Semaphore>; 2],
    long_queue: Arc<Semaphore>,
    admitting: AtomicBool,
    healthy: AtomicBool,
    persisted: AtomicU64,
    duplicates: AtomicU64,
    conflicts: AtomicU64,
    sampled: AtomicU64,
    ignored: AtomicU64,
    truncated: AtomicU64,
    rejected: AtomicU64,
    /// Rejected HTTP requests by gRPC code and message, at most
    /// `MAX_REJECTION_REASONS` keys (the rest count under "other").
    rejections: std::sync::Mutex<std::collections::BTreeMap<(i32, String), u64>>,
    /// Retention and disk guard, changeable while running.
    runtime: Runtime,
    /// `[cluster]` role distributor: writes go to the ingesters.
    distributor: Option<Arc<crate::cluster::Distributor>>,
    /// `[cluster]` role querier: reads come from the ingesters.
    querier: Option<Arc<crate::cluster::Querier>>,
}
#[derive(Clone)]
pub struct Traces {
    shared: Arc<Shared>,
}
struct Admission {
    tenant: String,
    _global: OwnedSemaphorePermit,
    _local: OwnedSemaphorePermit,
}

pub fn retention_floor(retention_secs: u64) -> Result<u64, &'static str> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock before epoch")?
        .as_nanos();
    u64::try_from(now.saturating_sub(u128::from(retention_secs) * 1_000_000_000))
        .map_err(|_| "system clock exceeds trace timestamp range")
}
impl Traces {
    pub fn open(config: Config) -> Result<Self, Error> {
        config.validate()?;
        let keys = Keyring::new(&config.credentials).map_err(crate::config::Error::Invalid)?;
        let tenants = config.tenants();
        let mut engine = Engine::open(
            &config.data_dir,
            &tenants,
            config.limits.clone(),
            config.indexes.clone(),
            config.sampling_ppm,
        )?;
        let runtime = Runtime::open(
            &config.data_dir,
            config.retention_secs,
            config.admin_verifier()?,
        )
        .map_err(EngineError::from)?;
        let floor =
            retention_floor(runtime.get().retention_secs).map_err(crate::config::Error::Invalid)?;
        if floor > engine.retention_floor() {
            engine.retain_from(floor)?;
        }
        let membership = crate::cluster::Membership::open(&config.cluster)
            .map_err(|_| crate::config::Error::Invalid("cluster ingester ring could not open"))?
            .map(Arc::new);
        if let Some(membership) = &membership {
            // Rollups record each row's trace owners from here on.
            crate::rollup::set_ring(membership.ring.clone());
        }
        if config.service_graph_enabled {
            engine.enable_service_graph(
                membership
                    .as_ref()
                    .map(crate::cluster::Membership::first_owner_filter),
            );
        }
        let distributor = match config.cluster.role {
            crate::cluster::Role::Distributor => Some(Arc::new(
                crate::cluster::Distributor::open(&config.cluster).map_err(|_| {
                    crate::config::Error::Invalid("cluster distributor could not open")
                })?,
            )),
            _ => None,
        };
        let querier = match config.cluster.role {
            crate::cluster::Role::Querier => Some(Arc::new(
                crate::cluster::Querier::open(&config.cluster)
                    .map_err(|_| crate::config::Error::Invalid("cluster querier could not open"))?,
            )),
            _ => None,
        };
        Ok(Self {
            shared: Arc::new(Shared {
                membership,
                engine: Mutex::new(engine),
                span_metrics: config.apm.enabled().then(|| {
                    Mutex::new(
                        crate::apm::SpanMetrics::new(&config.apm.span_metrics)
                            .with_service_graph(config.apm.service_graph.as_ref()),
                    )
                }),
                apm_exports: AtomicU64::new(0),
                apm_export_failures: AtomicU64::new(0),
                redactor: if config.redact.enabled() {
                    Some(
                        crate::redact::Redactor::new(&config.redact)
                            .map_err(crate::config::Error::Invalid)?,
                    )
                } else {
                    None
                },
                redacted: AtomicU64::new(0),
                fallback: reqwest::Client::new(),
                fallback_reads: AtomicU64::new(0),
                keys,
                tenants: tenants
                    .into_iter()
                    .map(|t| (t, Arc::new(Semaphore::new(config.max_tenant_requests))))
                    .collect(),
                requests: Arc::new(Semaphore::new(config.max_inflight_requests)),
                queries: Arc::new(Semaphore::new(QUERY_THREADS)),
                query_queue: Arc::new(Semaphore::new(QUERY_QUEUE)),
                lookups: Arc::new(Semaphore::new(LOOKUP_THREADS)),
                lookup_queue: Arc::new(Semaphore::new(LOOKUP_QUEUE)),
                searches: Arc::new(Semaphore::new(SEARCH_THREADS)),
                search_queue: Arc::new(Semaphore::new(SEARCH_QUEUE)),
                longs: Arc::new(Semaphore::new(LONG_THREADS)),
                rolled: [ROLLED_THREADS, LONG_ROLLED_THREADS]
                    .map(|slots| Arc::new(Semaphore::new(slots))),
                long_queue: Arc::new(Semaphore::new(LONG_QUEUE)),
                config,
                admitting: AtomicBool::new(true),
                healthy: AtomicBool::new(true),
                persisted: AtomicU64::new(0),
                duplicates: AtomicU64::new(0),
                conflicts: AtomicU64::new(0),
                sampled: AtomicU64::new(0),
                ignored: AtomicU64::new(0),
                truncated: AtomicU64::new(0),
                rejected: AtomicU64::new(0),
                rejections: std::sync::Mutex::new(std::collections::BTreeMap::new()),
                runtime,
                distributor,
                querier,
            }),
        })
    }
    pub fn data_router(&self) -> Router {
        Router::new()
            .fallback(route)
            .layer(axum::middleware::from_fn_with_state(self.clone(), timed))
            .with_state(self.clone())
    }
    pub fn admin_router(&self) -> Router {
        Router::new()
            .route(
                "/healthz",
                get(|| async { Json(json!({"status":"ok","service":"artemis-traces"})) }),
            )
            .route("/readyz", get(readiness))
            .route("/metrics", get(stats))
            .route("/settings", get(settings).put(update_settings))
            .route("/snapshots", get(snapshots).post(snapshots))
            .route("/snapshots/{name}", axum::routing::delete(snapshots))
            .with_state(self.clone())
    }
    pub fn grpc_service(
        &self,
    ) -> tonic::service::interceptor::InterceptedService<
        TraceServiceServer<Self>,
        AdmissionInterceptor,
    > {
        let server = TraceServiceServer::new(self.clone())
            .max_decoding_message_size(self.shared.config.limits.max_batch_bytes)
            .max_encoding_message_size(4096)
            .accept_compressed(tonic::codec::CompressionEncoding::Gzip);
        tonic::service::interceptor::InterceptedService::new(
            server,
            AdmissionInterceptor(self.clone()),
        )
    }
    /// Starts the distributor's senders; call inside the runtime.
    pub fn start_cluster(&self) {
        if let Some(distributor) = &self.shared.distributor {
            distributor.start();
        }
    }
    pub fn begin_shutdown(&self) {
        self.shared.admitting.store(false, Ordering::Release);
    }
    pub async fn wait_for_drain(&self) -> Result<(), &'static str> {
        // An expired RPC can leave its blocking commit running after the server drains.
        let _permits = self
            .shared
            .requests
            .acquire_many(self.shared.config.max_inflight_requests as u32)
            .await
            .map_err(|_| "trace admission closed while draining")?;
        Ok(())
    }
    fn admit(&self, headers: &HeaderMap, write: bool) -> Result<Arc<Admission>, Status> {
        let s = &self.shared;
        if !s.admitting.load(Ordering::Acquire) || !s.healthy.load(Ordering::Acquire) {
            return Err(Status::unavailable("traces is unavailable or draining"));
        }
        if headers.get_all(header::AUTHORIZATION).iter().count() != 1 {
            return Err(Status::unauthenticated("one bearer credential is required"));
        }
        let (tenant, access) = headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|h| s.keys.authenticate(h))
            .ok_or_else(|| Status::unauthenticated("invalid bearer credential"))?;
        if headers.contains_key("x-artemis-tenant")
            || headers.get_all("x-scope-orgid").iter().count() > 1
            || headers
                .get("x-scope-orgid")
                .is_some_and(|h| h.to_str().ok() != Some(tenant))
        {
            return Err(Status::permission_denied(
                "tenant header does not match credential",
            ));
        }
        if (write && !access.can_write()) || (!write && !access.can_read()) {
            return Err(Status::permission_denied(
                "credential does not grant this operation",
            ));
        }
        let global = s
            .requests
            .clone()
            .try_acquire_owned()
            .map_err(|_| Status::resource_exhausted("global request capacity exhausted"))?;
        let local = s.tenants[tenant]
            .clone()
            .try_acquire_owned()
            .map_err(|_| Status::resource_exhausted("tenant request capacity exhausted"))?;
        Ok(Arc::new(Admission {
            tenant: tenant.into(),
            _global: global,
            _local: local,
        }))
    }
    fn ingest(
        &self,
        admission: &Admission,
        mut request: ExportTraceServiceRequest,
    ) -> Result<ExportTraceServiceResponse, Status> {
        if let Some(distributor) = &self.shared.distributor {
            let spans = distributor.accept(&admission.tenant, request)?;
            self.shared
                .persisted
                .fetch_add(spans as u64, Ordering::Relaxed);
            return Ok(ExportTraceServiceResponse::default());
        }
        // Secrets go before anything keeps or counts the spans.
        if let Some(redactor) = &self.shared.redactor {
            let changed = redactor.apply(&mut request);
            self.shared.redacted.fetch_add(changed, Ordering::Relaxed);
        }
        // As the hub's collector, span metrics count what arrives, beside
        // (not after) storage: sampling and duplicates do not change them.
        if let Some(span_metrics) = &self.shared.span_metrics
            && self.shared.config.apm.tenant.as_deref() == Some(admission.tenant.as_str())
        {
            // With replication each trace is counted by its first owner.
            let share = self
                .shared
                .membership
                .as_ref()
                .map(|membership| membership.first_share(&request));
            span_metrics
                .lock()
                .map_err(|_| self.unhealthy("span metrics lock failed"))?
                .observe(share.as_ref().unwrap_or(&request), now_ns());
        }
        let (outcome, syncer) = {
            let mut engine = self
                .shared
                .engine
                .lock()
                .map_err(|_| self.unhealthy("trace state lock failed"))?;
            let outcome = engine
                .ingest_unsynced(&admission.tenant, request)
                .map_err(|e| self.engine_error(&engine, e))?;
            (outcome, engine.syncer())
        };
        // Group commit: the fsync runs without the engine's lock and one
        // covers every request written meanwhile.
        if let Some(sequence) = outcome.sequence
            && syncer.sync_through(sequence).is_err()
        {
            return Err(self.unhealthy("trace WAL sync failed"));
        }
        self.shared
            .persisted
            .fetch_add(outcome.persisted as u64, Ordering::Relaxed);
        self.shared
            .duplicates
            .fetch_add(outcome.duplicates as u64, Ordering::Relaxed);
        if outcome.conflicts != 0 {
            self.shared
                .conflicts
                .fetch_add(outcome.conflicts as u64, Ordering::Relaxed);
            tracing::warn!(
                tenant = %admission.tenant,
                spans = outcome.conflicts,
                "conflicting spans dropped; rest of batch kept"
            );
        }
        self.shared
            .sampled
            .fetch_add(outcome.sampled_out as u64, Ordering::Relaxed);
        self.shared
            .ignored
            .fetch_add(outcome.ignored_profile_references as u64, Ordering::Relaxed);
        self.shared
            .truncated
            .fetch_add(outcome.truncated_values as u64, Ordering::Relaxed);
        Ok(ExportTraceServiceResponse {
            partial_success: (outcome.ignored_profile_references > 0).then(|| {
                ExportTracePartialSuccess {
                    rejected_spans: 0,
                    error_message: "profile-only dictionary references ignored".into(),
                }
            }),
        })
    }
    fn unhealthy(&self, message: &'static str) -> Status {
        self.shared.healthy.store(false, Ordering::Release);
        Status::unavailable(message)
    }
    fn engine_error(&self, engine: &Engine, error: EngineError) -> Status {
        if engine.is_poisoned() {
            return self.unhealthy("trace persistence failed; restart required");
        }
        self.read_error(error)
    }
    fn read_error(&self, error: EngineError) -> Status {
        match error {
            EngineError::Model(model::Error::Invalid(message)) => Status::invalid_argument(message),
            EngineError::Model(model::Error::Limit(message)) => Status::out_of_range(message),
            EngineError::Limit("canonical record bytes") => {
                Status::out_of_range("canonical record exceeds byte limit")
            }
            // A query past its own budget is the query's, not the
            // ingester's load: 422, not 429 with Retry-After (2026-12-05).
            EngineError::Limit(message) if QUERY_BUDGETS.contains(&message) => {
                Status::failed_precondition(format!("query exceeds limit: {message}"))
            }
            EngineError::Limit(message) => Status::resource_exhausted(message),
            EngineError::Conflict => {
                Status::already_exists("conflicting span identity; batch rejected")
            }
            EngineError::Storage(_) => self.unhealthy("trace persistence is unavailable"),
            _ => Status::internal("trace engine operation failed"),
        }
    }
    /// Copies what a read needs under the lock (`Engine::snapshot`), then
    /// runs it unlocked, so a long query never holds up ingest.
    fn read_snapshot<T>(
        &self,
        tenant: &str,
        range: (u64, u64),
        trace: Option<model::TraceId>,
        operation: impl FnOnce(&crate::engine::Reader) -> Result<T, EngineError>,
    ) -> Result<T, Status> {
        let parts = {
            let engine = self
                .shared
                .engine
                .lock()
                .map_err(|_| self.unhealthy("trace state lock failed"))?;
            engine
                .snapshot_parts(tenant, range, trace)
                .map_err(|error| self.engine_error(&engine, error))?
        };
        let reader = parts.build().map_err(|error| self.read_error(error))?;
        operation(&reader).map_err(|error| self.read_error(error))
    }
    fn read<T>(
        &self,
        operation: impl FnOnce(&Engine) -> Result<T, EngineError>,
    ) -> Result<T, Status> {
        let engine = self
            .shared
            .engine
            .lock()
            .map_err(|_| self.unhealthy("trace state lock failed"))?;
        operation(&engine).map_err(|error| self.engine_error(&engine, error))
    }
    /// One maintenance pass, counted in `/metrics`.
    pub async fn maintenance(&self) -> Result<(), &'static str> {
        // Merges go on while there are more, most of a pass's interval: at
        // one a pass a backlog of 41 000 seals would take a day.
        let began = std::time::Instant::now();
        let result = loop {
            match self.maintain().await {
                Ok(true)
                    if began.elapsed() < MERGE_FOR
                        && self.shared.admitting.load(Ordering::Acquire) => {}
                Ok(_) => break Ok(()),
                Err(error) => break Err(error),
            }
        };
        self.shared.runtime.ops.maintenance_done(result.is_ok());
        result
    }

    /// Whether it merged blocks, so that more may be waiting.
    async fn maintain(&self) -> Result<bool, &'static str> {
        let Ok(permit) = self.shared.requests.clone().try_acquire_owned() else {
            return Ok(false);
        };
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut engine = this
                .shared
                .engine
                .lock()
                .map_err(|_| "trace state lock failed")?;
            let floor = retention_floor(this.shared.runtime.get().retention_secs)?;
            if floor > engine.retention_floor() && engine.retain_from(floor).is_err() {
                this.shared.healthy.store(false, Ordering::Release);
                return Err("trace retention checkpoint failed");
            }
            let current = i128::from(engine.retention_floor());
            let guarded = this
                .shared
                .runtime
                .guard((current, i128::from(now_ns())), |raised| {
                    let raised = u64::try_from(raised).unwrap_or(0);
                    if raised > engine.retention_floor() {
                        engine.retain_from(raised)?;
                    }
                    Ok::<(), EngineError>(())
                });
            match guarded {
                Ok(Some(raised)) => tracing::warn!(
                    floor_ns = %raised,
                    "disk guard dropped traces older than the retention"
                ),
                Ok(None) => {}
                Err(GuardError::Io(error)) => {
                    tracing::warn!(%error, "disk guard could not read disk use");
                }
                Err(GuardError::Raise(_)) => {
                    this.shared.healthy.store(false, Ordering::Release);
                    return Err("trace disk guard checkpoint failed");
                }
            }
            let mut job = engine.compaction();
            if job.is_none()
                && let Some(rules) = this.shared.runtime.get().thin
            {
                let before = retention_floor(rules.after_secs)?;
                job = engine.thinning(before, rules).map_err(|error| {
                    tracing::warn!(%error, "trace checkpoint before thinning failed");
                    this.shared.healthy.store(false, Ordering::Release);
                    "trace checkpoint before thinning failed"
                })?;
            }
            let Some(job) = job else {
                return Ok(false);
            };
            drop(engine);
            // Written without the engine's lock; a failed merge leaves its
            // inputs in place.
            let merged = match job.run() {
                Ok(merged) => merged,
                Err(error) => {
                    tracing::warn!(%error, "trace block merge failed; its hour is left unmerged");
                    if let Ok(mut engine) = this.shared.engine.lock() {
                        engine.give_up(&job);
                    }
                    return Ok(false);
                }
            };
            let mut engine = this
                .shared
                .engine
                .lock()
                .map_err(|_| "trace state lock failed")?;
            if engine.finish_compaction(job, merged).is_err() {
                this.shared.healthy.store(false, Ordering::Release);
                return Err("trace block merge swap failed");
            }
            Ok(true)
        })
        .await
        .map_err(|_| "trace maintenance task failed")?
    }
}

#[derive(Clone)]
pub struct AdmissionInterceptor(Traces);
impl tonic::service::Interceptor for AdmissionInterceptor {
    fn call(&mut self, mut request: tonic::Request<()>) -> Result<tonic::Request<()>, Status> {
        match self
            .0
            .admit(&request.metadata().clone().into_headers(), true)
        {
            Ok(admission) => {
                request.extensions_mut().insert(admission);
                Ok(request)
            }
            Err(error) => {
                self.0.shared.rejected.fetch_add(1, Ordering::Relaxed);
                Err(error)
            }
        }
    }
}
#[tonic::async_trait]
impl TraceService for Traces {
    async fn export(
        &self,
        request: tonic::Request<ExportTraceServiceRequest>,
    ) -> Result<tonic::Response<ExportTraceServiceResponse>, Status> {
        let admission = request
            .extensions()
            .get::<Arc<Admission>>()
            .cloned()
            .ok_or_else(|| Status::internal("missing trace admission"))?;
        let this = self.clone();
        let response = tokio::task::spawn_blocking(move || {
            this.ingest(&admission, request.into_inner())
                .inspect_err(|_| {
                    this.shared.rejected.fetch_add(1, Ordering::Relaxed);
                })
        })
        .await
        .map_err(|_| self.unhealthy("trace persistence task failed"))??;
        Ok(tonic::Response::new(response))
    }
}

/// Engine limits a read hits for its own size (`read_error`).
const QUERY_BUDGETS: [&str; 10] = [
    "search visited spans",
    "search summary visited spans",
    "graph visited spans",
    "graph edges",
    "trace metrics cells",
    "trace metrics label bytes",
    "trace metrics series",
    "trace metrics response points",
    "trace metrics distribution series or points",
    "snapshot blocks",
];

const SLOW_METRICS_READ: std::time::Duration = std::time::Duration::from_secs(2);

fn failure(error: Status, otlp: bool) -> Response {
    let status = match error.code() {
        Code::Unauthenticated => StatusCode::UNAUTHORIZED,
        Code::PermissionDenied => StatusCode::FORBIDDEN,
        Code::ResourceExhausted => StatusCode::TOO_MANY_REQUESTS,
        Code::FailedPrecondition => StatusCode::UNPROCESSABLE_ENTITY,
        Code::OutOfRange => StatusCode::PAYLOAD_TOO_LARGE,
        Code::AlreadyExists => StatusCode::CONFLICT,
        Code::NotFound => StatusCode::NOT_FOUND,
        Code::Unimplemented => StatusCode::NOT_IMPLEMENTED,
        Code::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        Code::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        Code::DeadlineExceeded => StatusCode::REQUEST_TIMEOUT,
        _ => StatusCode::BAD_REQUEST,
    };
    failure_at(status, error, otlp)
}
fn failure_at(status: StatusCode, error: Status, otlp: bool) -> Response {
    let mut response = if otlp {
        (
            status,
            [(header::CONTENT_TYPE, artemis_protocol::PROTOBUF)],
            artemis_protocol::RpcStatus {
                code: error.code() as i32,
                message: error.message().into(),
            }
            .encode_to_vec(),
        )
            .into_response()
    } else {
        (status, Json(json!({"error":error.message()}))).into_response()
    };
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
    }
    if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
    }
    response
}
async fn route(State(this): State<Traces>, request: Request) -> Response {
    let otlp = request.uri().path() == "/v1/traces";
    // `rejected_requests_total` counts refused span batches only: a lookup
    // that finds no trace (a querier asks the history store for every trace
    // ID) or a full query lane is an answer to a read, not lost data. Every
    // refusal still counts by reason in `rejected_by_reason_total`.
    let write = artemis_storage::ops::Kind::of(
        request.method() == axum::http::Method::POST,
        request.uri().path(),
    ) == artemis_storage::ops::Kind::Write;
    let response = match handle(this.clone(), request, otlp).await {
        Ok(response) => response,
        Err(error) => {
            record_rejection(&this, &error);
            failure(error, otlp)
        }
    };
    if write && !response.status().is_success() {
        this.shared.rejected.fetch_add(1, Ordering::Relaxed);
    }
    response
}
const MAX_REJECTION_REASONS: usize = 64;
/// Counts a rejection by code and message, and logs it the 1st, 2nd, 4th…
/// time, so a flood of one rejection stays visible without a line per request.
fn record_rejection(this: &Traces, error: &Status) {
    let code = error.code() as i32;
    let mut message: String = error
        .message()
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
        .take(120)
        .collect();
    let count = {
        let mut reasons = this
            .shared
            .rejections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !reasons.contains_key(&(code, message.clone())) && reasons.len() >= MAX_REJECTION_REASONS
        {
            message = "other".into();
        }
        let count = reasons.entry((code, message.clone())).or_default();
        *count += 1;
        *count
    };
    if count.is_power_of_two() {
        tracing::warn!(code, reason = %message, count, "trace request rejected");
    }
}
async fn handle(this: Traces, request: Request, otlp: bool) -> Result<Response, Status> {
    let admission = this.admit(request.headers(), otlp)?;
    if request.uri().to_string().len() > 8192 {
        return Err(Status::invalid_argument("URI exceeds 8192 bytes"));
    }
    if (otlp && request.method() != Method::POST) || (!otlp && request.method() != Method::GET) {
        return Ok(failure_at(
            StatusCode::METHOD_NOT_ALLOWED,
            Status::unimplemented("unsupported HTTP method"),
            otlp,
        ));
    }
    let path = request.uri().path().to_owned();
    let query = request.uri().query().unwrap_or("").to_owned();
    if otlp && request.uri().query().is_some() {
        return Err(Status::invalid_argument(
            "OTLP does not accept query parameters",
        ));
    }
    if otlp
        && (request
            .headers()
            .get_all(header::CONTENT_TYPE)
            .iter()
            .count()
            != 1
            || request
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok())
                != Some(artemis_protocol::PROTOBUF)
            || request
                .headers()
                .get_all(header::CONTENT_ENCODING)
                .iter()
                .count()
                > 1
            || request
                .headers()
                .get(header::CONTENT_ENCODING)
                .is_some_and(|h| !matches!(h.to_str(), Ok("gzip" | "identity"))))
    {
        return Ok(failure_at(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Status::invalid_argument("OTLP requires protobuf and identity/gzip encoding"),
            true,
        ));
    }
    let encoding = request
        .headers()
        .get(header::CONTENT_ENCODING)
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned);
    let accept = request
        .headers()
        .get(header::ACCEPT)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("application/json")
        .to_owned();
    // A querier with replication names the live ingesters: this one then
    // answers its share of the ring only.
    let share = match (
        request
            .headers()
            .get(artemis_cluster::live::HEADER)
            .map(|value| value.to_str()),
        &this.shared.membership,
    ) {
        (None, _) => None,
        (Some(Ok(live)), Some(membership)) => Some(Arc::new(
            membership.share(live).map_err(Status::invalid_argument)?,
        )),
        (Some(_), _) => {
            return Err(Status::invalid_argument(
                "x-artemis-live needs a replicated ingester",
            ));
        }
    };
    let scope = match &share {
        Some(share) => format!("{}\0live={}", admission.tenant, share.header),
        None => admission.tenant.to_string(),
    };
    let max_bytes = this.shared.config.limits.max_batch_bytes;
    let body = tokio::time::timeout(
        Duration::from_millis(this.shared.config.body_timeout_ms),
        to_bytes(request.into_body(), if otlp { max_bytes } else { 0 }),
    )
    .await
    .map_err(|_| Status::deadline_exceeded("request body deadline exceeded"))?
    .map_err(|_| Status::out_of_range("body exceeds byte limit"))?;
    let history = &this.shared.config.history_fallback;
    if !otlp
        && history.enabled()
        && window_start(&path, &query).is_some_and(|start| start < history.start_nanos())
    {
        this.shared.fallback_reads.fetch_add(1, Ordering::Relaxed);
        return Ok(crate::fallback::forward(
            &this.shared.fallback,
            history,
            &path,
            &query,
            &accept,
        )
        .await);
    }
    // Identical windowed reads within 15 s share one answer (`answer_cache`).
    let cached = if otlp {
        None
    } else {
        crate::answer_cache::align(&path, &query)
    };
    let cache_key = cached.as_ref().map(|aligned| {
        (
            format!("{scope}\0{path}\0{accept}\0{}", aligned.query),
            aligned.seconds,
        )
    });
    if let Some(hit) = cache_key.as_ref().and_then(|(key, _)| cached_answer(key)) {
        return Ok(hit);
    }
    let query = cached.map_or(query, |aligned| aligned.query);
    if !otlp && let Some(querier) = this.shared.querier.clone() {
        let answer = cluster_read(&querier, &admission.tenant, &path, &query, &accept).await?;
        if let Some((key, seconds)) = cache_key
            && answer.status() == StatusCode::OK
        {
            let (parts, body) = answer.into_parts();
            let content_type = parts.headers.get(header::CONTENT_TYPE).cloned();
            let bytes = to_bytes(body, usize::MAX)
                .await
                .map_err(|_| Status::internal("trace answer could not be read"))?;
            crate::answer_cache::put(key, seconds, content_type, bytes.clone());
            return Ok(Response::from_parts(parts, axum::body::Body::from(bytes)));
        }
        return Ok(answer);
    }
    let (fallback_path, fallback_query, fallback_accept) =
        (path.clone(), query.clone(), accept.clone());
    let fallback_this = this.clone();
    // Queries wait for one of their own slots; writes never do.
    // At most QUERY_QUEUE queries wait, so waiting queries never hold all
    // the global request permits that writes need.
    // A metrics range query is visible to the query holding the slot while
    // it waits, which may count it in the same scan (`metrics::Waiting`).
    let waiting =
        (path == "/api/metrics/query_range").then(|| crate::metrics::Waiting::new(&scope, &query));
    let query_slot = if otlp {
        None
    } else {
        let lookup = path.starts_with("/api/traces/") || path.starts_with("/api/v2/traces/");
        let search = path == "/api/search";
        let (queue, slots) = if lookup {
            (&this.shared.lookup_queue, &this.shared.lookups)
        } else if search {
            (&this.shared.search_queue, &this.shared.searches)
        } else {
            let long = long_range(&path, &query);
            let rolled = path == "/api/metrics/query_range" && crate::metrics::rolled_up(&query);
            let slots = match (rolled, long) {
                (true, _) => &this.shared.rolled[usize::from(long)],
                (false, true) => &this.shared.longs,
                (false, false) => &this.shared.queries,
            };
            let queue = if long {
                &this.shared.long_queue
            } else {
                &this.shared.query_queue
            };
            (queue, slots)
        };
        let queued = queue
            .clone()
            .try_acquire_owned()
            .map_err(|_| Status::resource_exhausted("query capacity exhausted"))?;
        let slot = slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Status::unavailable("query slots closed"))?;
        Some((queued, slot))
    };
    drop(waiting);
    // A query queued behind an identical one finds its answer here.
    if let Some(hit) = cache_key.as_ref().and_then(|(key, _)| cached_answer(key)) {
        return Ok(hit);
    }
    // The work runs in its own task holding the slot until it ends, also
    // when the caller gave up (499): a scan that went on without its slot
    // competed with the next ones for CPU, and its answer was lost. Now it
    // fills the answer cache for the caller's retry.
    let work = tokio::spawn(async move {
        let _query_slot = query_slot;
        let answer = tokio::task::spawn_blocking(move || {
            let _admission = &admission;
            if otlp {
                let decoded = artemis_protocol::decompress(&body, encoding.as_deref(), max_bytes)
                    .map_err(|message| {
                    if message == "body exceeds byte limit" {
                        Status::out_of_range(message)
                    } else {
                        Status::invalid_argument(message)
                    }
                })?;
                let request = ExportTraceServiceRequest::decode(decoded.as_slice())
                    .map_err(|_| Status::invalid_argument("malformed OTLP protobuf"))?;
                let response = this.ingest(&admission, request)?;
                return Ok((
                    [(header::CONTENT_TYPE, artemis_protocol::PROTOBUF)],
                    response.encode_to_vec(),
                )
                    .into_response());
            }
            query_trace(&this, &admission.tenant, &path, &query, &accept, share)
        })
        .await
        .map_err(|_| Status::unavailable("trace request task failed"))??;
        match cache_key {
            Some((key, seconds))
                if answer.status() == StatusCode::OK
                    && answer
                        .extensions()
                        .get::<crate::fallback::Wanted>()
                        .is_none() =>
            {
                let (parts, body) = answer.into_parts();
                let content_type = parts.headers.get(header::CONTENT_TYPE).cloned();
                let bytes = to_bytes(body, usize::MAX)
                    .await
                    .map_err(|_| Status::internal("trace answer could not be read"))?;
                crate::answer_cache::put(key, seconds, content_type, bytes.clone());
                Ok(Response::from_parts(parts, axum::body::Body::from(bytes)))
            }
            _ => Ok::<Response, Status>(answer),
        }
    });
    let answer: Response = work
        .await
        .map_err(|_| Status::unavailable("trace request task failed"))??;
    if answer
        .extensions()
        .get::<crate::fallback::Wanted>()
        .is_some()
    {
        let shared = &fallback_this.shared;
        shared.fallback_reads.fetch_add(1, Ordering::Relaxed);
        return Ok(crate::fallback::forward(
            &shared.fallback,
            &shared.config.history_fallback,
            &fallback_path,
            &fallback_query,
            &fallback_accept,
        )
        .await);
    }
    Ok(answer)
}

fn cached_answer(key: &str) -> Option<Response> {
    let (content_type, body) = crate::answer_cache::get(key)?;
    let mut response = Response::new(axum::body::Body::from(body));
    if let Some(content_type) = content_type {
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, content_type);
    }
    Some(response)
}

/// A read in the querier role: the ingesters' answers, merged.
async fn cluster_read(
    querier: &crate::cluster::Querier,
    tenant: &str,
    path: &str,
    query: &str,
    accept: &str,
) -> Result<Response, Status> {
    if path == "/api/echo" {
        return Ok("echo".into_response());
    }
    let id = path
        .strip_prefix("/api/v2/traces/")
        .map(|id| (true, id))
        .or_else(|| path.strip_prefix("/api/traces/").map(|id| (false, id)));
    if let Some((v2, id)) = id {
        let wants_json = matches!(accept, "application/json" | "*/*");
        let wants_protobuf = matches!(accept, "application/protobuf" | "application/x-protobuf");
        if !wants_json && !wants_protobuf {
            return Ok(StatusCode::NOT_ACCEPTABLE.into_response());
        }
        let id = model::trace_id(id)
            .map_err(|_| Status::invalid_argument("trace ID requires 32 nonzero hex digits"))?;
        let trace = querier
            .trace(tenant, &id, query)
            .await?
            .ok_or_else(|| Status::not_found("trace not found"))?;
        if wants_protobuf {
            let bytes = if v2 {
                TraceByIdResponse { trace: Some(trace) }.encode_to_vec()
            } else {
                trace.encode_to_vec()
            };
            return Ok(([(header::CONTENT_TYPE, "application/protobuf")], bytes).into_response());
        }
        let trace = trace_json(&trace, v2)
            .map_err(|_| Status::internal("trace JSON serialization failed"))?;
        return if v2 {
            json_response(&serde_json::json!({"trace": trace, "status": "COMPLETE"}))
        } else {
            json_response(&trace)
        };
    }
    querier
        .read(tenant, path, query, accept, window_start(path, query))
        .await
}

/// Whether a metrics query spans more than LONG_RANGE_SECONDS.
fn long_range(path: &str, query: &str) -> bool {
    if !path.starts_with("/api/metrics/") {
        return false;
    }
    let value_of = |wanted: &str| {
        query.split('&').find_map(|part| {
            part.split_once('=')
                .filter(|(name, _)| *name == wanted)
                .and_then(|(_, value)| value.parse::<u64>().ok())
        })
    };
    match (value_of("start"), value_of("end")) {
        (Some(start), Some(end)) => {
            // Seconds, or Unix nanoseconds as some clients send.
            let range = end.saturating_sub(start);
            let range = if end > 1_000_000_000_000_000 {
                range / 1_000_000_000
            } else {
                range
            };
            range > LONG_RANGE_SECONDS
        }
        _ => false,
    }
}

/// The start (Unix nanoseconds) of a windowed read, or `None` for a read
/// without one (trace by ID, echo, service graph) or that does not parse,
/// which this store then answers or rejects itself.
fn window_start(path: &str, query: &str) -> Option<u64> {
    let tags = ["/api/search/tags", "/api/v2/search/tags"];
    if tags.contains(&path)
        || (path.starts_with("/api/search/tag/") || path.starts_with("/api/v2/search/tag/"))
            && path.ends_with("/values")
    {
        return tempo::discovery(query)
            .ok()
            .map(|discovery| discovery.start);
    }
    match path {
        "/api/search" => tempo::search(query).ok().map(|search| search.start),
        "/api/metrics/query_range" | "/api/metrics/query" => {
            crate::metrics::Query::parse(query, path == "/api/metrics/query")
                .ok()
                .map(|query| query.range().0)
        }
        _ => None,
    }
}

fn query_trace(
    this: &Traces,
    tenant: &str,
    path: &str,
    query: &str,
    accept: &str,
    share: Option<Arc<crate::cluster::Share>>,
) -> Result<Response, Status> {
    let wants_json = matches!(accept, "application/json" | "*/*");
    let (v2_tags, tag_path) = path
        .strip_prefix("/api/v2/search/")
        .map(|suffix| (true, suffix))
        .or_else(|| {
            path.strip_prefix("/api/search/")
                .map(|suffix| (false, suffix))
        })
        .unwrap_or((false, ""));
    if tag_path == "tags" || tag_path.starts_with("tag/") {
        if !wants_json {
            return Ok(StatusCode::NOT_ACCEPTABLE.into_response());
        }
        let discovery = tempo::discovery(query)?;
        if tag_path == "tags" {
            let scopes =
                this.read_snapshot(tenant, (discovery.start, discovery.end), None, |engine| {
                    engine.tag_names(tenant, &discovery, &discovery.scopes)
                })?;
            if v2_tags {
                return json_response(&serde_json::json!({"scopes": scopes}));
            }
            let names: std::collections::BTreeSet<_> =
                scopes.into_iter().flat_map(|scope| scope.tags).collect();
            let names: Vec<_> = names.into_iter().take(discovery.limit).collect();
            return json_response(&serde_json::json!({"tagNames": names}));
        }
        let name = tag_path
            .strip_prefix("tag/")
            .and_then(|name| name.strip_suffix("/values"))
            .ok_or_else(|| Status::invalid_argument("invalid tag values route"))?;
        if name.contains(['&', '=']) {
            return Err(Status::invalid_argument("invalid tag identifier"));
        }
        let (name, _) = url::form_urlencoded::parse(name.as_bytes())
            .next()
            .ok_or_else(|| Status::invalid_argument("empty tag identifier"))?;
        let (scope, key) = tempo::tag_identifier(&name)?;
        let scopes = scope.as_slice();
        let scopes = if scopes.is_empty() {
            &[crate::engine::Scope::Resource, crate::engine::Scope::Span]
        } else {
            scopes
        };
        let tags =
            this.read_snapshot(tenant, (discovery.start, discovery.end), None, |engine| {
                engine.tag_values(tenant, &discovery, scopes, key)
            })?;
        if v2_tags {
            return json_response(&serde_json::json!({"tagValues": tags}));
        }
        let values: std::collections::BTreeSet<_> = tags.into_iter().map(|tag| tag.value).collect();
        return json_response(&serde_json::json!({"tagValues": values}));
    }
    match path {
        "/api/echo" if query.is_empty() => return Ok("echo".into_response()),
        "/api/metrics/query_range" | "/api/metrics/query" => {
            if !wants_json {
                return Ok(StatusCode::NOT_ACCEPTABLE.into_response());
            }
            let parsed = crate::metrics::Query::parse(query, path == "/api/metrics/query")?
                .with_share(share);
            if path == "/api/metrics/query_range"
                && let Some(answer) = crate::metrics::take_answer(&parsed.scope(tenant), query)
            {
                return json_response(&answer);
            }
            let query = parsed.prepare(tenant);
            let range = query.range();
            let (reused, scan_minutes) = (
                query.reused_cells(),
                (range.1.saturating_sub(range.0)) / 60_000_000_000,
            );
            let started = std::time::Instant::now();
            let parts = {
                let engine = this
                    .shared
                    .engine
                    .lock()
                    .map_err(|_| this.unhealthy("trace state lock failed"))?;
                let locked = started.elapsed();
                let parts = engine
                    .snapshot_parts(tenant, range, None)
                    .map_err(|error| this.engine_error(&engine, error))?;
                (parts, locked)
            };
            let (parts, locked) = parts;
            let reader = parts.build().map_err(|error| this.read_error(error))?;
            let built = started.elapsed();
            let answer = query
                .run(&reader, tenant)
                .map_err(|error| this.read_error(error))?;
            let total = started.elapsed();
            // Where a slow metrics query spent its time, and how much the
            // minute cache gave it: Error Tracking's 1 h counts stayed 5-14 s
            // per poll on 2026-12-06 while the same query from a shell took
            // 0.7 s after the first.
            if total >= SLOW_METRICS_READ {
                tracing::warn!(
                    lock_secs = locked.as_secs_f64(),
                    snapshot_secs = (built - locked).as_secs_f64(),
                    run_secs = (total - built).as_secs_f64(),
                    reused_cells = reused,
                    scan_minutes,
                    "slow metrics read"
                );
            }
            return json_response(&answer);
        }
        "/api/search" => {
            if !wants_json {
                return Ok(StatusCode::NOT_ACCEPTABLE.into_response());
            }
            let search = tempo::search(query)?;
            // Where a slow search's time goes: the state lock, copying the
            // head's spans in the window, building them into a reader, or
            // the scan (2026-12-07: 2-3 s windows took 3-8 s in bursts while
            // each took 0.15-0.35 s alone).
            let began = std::time::Instant::now();
            let (parts, locked, copied) = {
                let engine = this
                    .shared
                    .engine
                    .lock()
                    .map_err(|_| this.unhealthy("trace state lock failed"))?;
                let locked = began.elapsed();
                let parts = engine
                    .snapshot_parts(tenant, (search.start, search.end), None)
                    .map_err(|error| this.engine_error(&engine, error))?;
                (parts, locked, began.elapsed())
            };
            let reader = parts.build().map_err(|error| this.read_error(error))?;
            let built = began.elapsed();
            let traces = reader
                .search_summaries(tenant, &search)
                .map_err(|error| this.read_error(error))?;
            let total = began.elapsed();
            if total.as_secs_f64() >= SLOW_SEARCH_SECS {
                let split = crate::engine::Reader::last_search_split();
                tracing::warn!(
                    visit_secs = split.visit.as_secs_f64(),
                    fetch_secs = split.fetch.as_secs_f64(),
                    fetched_frames = split.fetched_frames,
                    lock_secs = locked.as_secs_f64(),
                    copy_secs = (copied - locked).as_secs_f64(),
                    build_secs = (built - copied).as_secs_f64(),
                    scan_secs = (total - built).as_secs_f64(),
                    window_secs = search.end.saturating_sub(search.start) / 1_000_000_000,
                    traces = traces.len(),
                    "slow search"
                );
            }
            #[derive(serde::Serialize)]
            struct SearchResponse {
                traces: Vec<crate::engine::TraceSummary>,
            }
            return json_response(&SearchResponse { traces });
        }
        "/api/service-graph/metrics" if query.is_empty() => return graph_metrics(this, tenant),
        "/api/service-graph/prometheus" if query.is_empty() => {
            let metrics = this
                .read(|engine| engine.service_graph_metrics(tenant))?
                .ok_or_else(|| Status::not_found("service graph generator is disabled"))?;
            return Ok((
                [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
                metrics.exposition(),
            )
                .into_response());
        }
        _ => {}
    }
    let (v2, id) = if let Some(id) = path.strip_prefix("/api/v2/traces/") {
        (true, id)
    } else if let Some(id) = path.strip_prefix("/api/traces/") {
        (false, id)
    } else {
        return Err(Status::unimplemented("endpoint is not implemented"));
    };
    let wants_protobuf = matches!(accept, "application/protobuf" | "application/x-protobuf");
    if !wants_json && !wants_protobuf {
        return Ok(StatusCode::NOT_ACCEPTABLE.into_response());
    }
    // Time bounds choose the blocks read, an hour wider on each side, as in
    // Tempo; without them every retained span is returned.
    let mut parameters = tempo::parameters(query)?;
    let start = tempo::seconds(&mut parameters, "start", 0)?;
    let end = tempo::seconds(&mut parameters, "end", u64::MAX)?;
    if !parameters.is_empty() || start > end {
        return Err(Status::invalid_argument(
            "unsupported trace query parameter or bounds",
        ));
    }
    const NEAR: u64 = 3_600 * 1_000_000_000;
    let near = (start.saturating_sub(NEAR), end.saturating_add(NEAR));
    let history = &this.shared.config.history_fallback;
    let id = match model::trace_id(id) {
        Ok(id) => id,
        // Tempo also takes shorter (64-bit) IDs.
        Err(_) if history.enabled() => return Ok(crate::fallback::wanted()),
        Err(_) => {
            return Err(Status::invalid_argument(
                "trace ID requires 32 nonzero hex digits",
            ));
        }
    };
    let trace = this.read_snapshot(tenant, (0, u64::MAX), Some(id), |engine| {
        engine.trace_near(tenant, id, near)
    })?;
    // A trace missing here, or begun before the history start, may be (more)
    // complete in the legacy store.
    let begun_before = |trace: &ExportTraceServiceRequest| {
        trace
            .resource_spans
            .iter()
            .flat_map(|resource| &resource.scope_spans)
            .flat_map(|scope| &scope.spans)
            .any(|span| span.start_time_unix_nano < history.start_nanos())
    };
    if history.enabled() && trace.as_ref().is_none_or(begun_before) {
        return Ok(crate::fallback::wanted());
    }
    let trace = trace.ok_or_else(|| Status::not_found("trace not found"))?;
    if wants_protobuf {
        let bytes = if v2 {
            TraceByIdResponse { trace: Some(trace) }.encode_to_vec()
        } else {
            trace.encode_to_vec()
        };
        return Ok(([(header::CONTENT_TYPE, "application/protobuf")], bytes).into_response());
    }
    let trace =
        trace_json(&trace, v2).map_err(|_| Status::internal("trace JSON serialization failed"))?;
    if v2 {
        #[derive(serde::Serialize)]
        struct TraceResponse {
            trace: serde_json::Value,
            status: &'static str,
        }
        json_response(&TraceResponse {
            trace,
            status: "COMPLETE",
        })
    } else {
        json_response(&trace)
    }
}

fn json_response(value: &impl serde::Serialize) -> Result<Response, Status> {
    // Trace lookups may be 64 MiB (engine `trace`).
    const LIMIT: usize = 96 << 20;
    struct Output(Vec<u8>);
    impl std::io::Write for Output {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > LIMIT - self.0.len() {
                return Err(std::io::Error::other("response byte limit"));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Output(Vec::new());
    serde_json::to_writer(&mut output, value).map_err(|error| {
        if error.is_io() {
            Status::out_of_range("response exceeds byte limit")
        } else {
            Status::internal("trace JSON serialization failed")
        }
    })?;
    Ok(([(header::CONTENT_TYPE, "application/json")], output.0).into_response())
}

fn graph_metrics(this: &Traces, tenant: &str) -> Result<Response, Status> {
    use crate::service_graph::escape;
    use std::fmt::Write;
    let edges = this.read(|engine| engine.service_graph(tenant))?;
    let mut output = String::from(concat!(
        "# TYPE artemis_trace_graph_retained_requests gauge\n",
        "# TYPE artemis_trace_graph_retained_errors gauge\n",
        "# TYPE artemis_trace_graph_retained_server_duration_seconds gauge\n",
    ));
    for edge in edges {
        let labels = format!(
            "client=\"{}\",server=\"{}\"",
            escape(&edge.client),
            escape(&edge.server)
        );
        let _ = writeln!(
            output,
            "artemis_trace_graph_retained_requests{{{labels}}} {}",
            edge.retained_requests
        );
        let _ = writeln!(
            output,
            "artemis_trace_graph_retained_errors{{{labels}}} {}",
            edge.retained_errors
        );
        let _ = writeln!(
            output,
            "artemis_trace_graph_retained_server_duration_seconds{{{labels}}} {}.{:09}",
            edge.retained_duration_ns / 1_000_000_000,
            edge.retained_duration_ns % 1_000_000_000
        );
    }
    Ok((
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
        output,
    )
        .into_response())
}

#[derive(Clone, PartialEq, Message)]
pub struct TraceByIdResponse {
    #[prost(message, optional, tag = "1")]
    pub trace: Option<ExportTraceServiceRequest>,
}

fn trace_json(
    trace: &ExportTraceServiceRequest,
    v2: bool,
) -> Result<serde_json::Value, serde_json::Error> {
    use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value::Value};
    use opentelemetry_proto::tonic::trace::v1::{span::SpanKind, status::StatusCode};
    fn fix_value(value: &AnyValue, json: &mut serde_json::Value) {
        match &value.value {
            Some(Value::DoubleValue(number)) if !number.is_finite() => {
                json["doubleValue"] = json!(if number.is_nan() {
                    "NaN"
                } else if number.is_sign_positive() {
                    "Infinity"
                } else {
                    "-Infinity"
                });
            }
            Some(Value::ArrayValue(array)) => {
                for (i, v) in array.values.iter().enumerate() {
                    fix_value(v, &mut json["arrayValue"]["values"][i]);
                }
            }
            Some(Value::KvlistValue(list)) => {
                fix_attrs(&list.values, &mut json["kvlistValue"]["values"])
            }
            _ => {}
        }
    }
    fn fix_attrs(attrs: &[KeyValue], json: &mut serde_json::Value) {
        for (i, attr) in attrs.iter().enumerate() {
            if let Some(v) = &attr.value {
                fix_value(v, &mut json[i]["value"]);
            }
        }
    }
    let mut value = serde_json::to_value(trace)?;
    for (r, resource) in trace.resource_spans.iter().enumerate() {
        let target = &mut value["resourceSpans"][r];
        if let Some(resource) = &resource.resource {
            fix_attrs(&resource.attributes, &mut target["resource"]["attributes"]);
        }
        for (s, scope) in resource.scope_spans.iter().enumerate() {
            let target = &mut target["scopeSpans"][s];
            if let Some(scope) = &scope.scope {
                fix_attrs(&scope.attributes, &mut target["scope"]["attributes"]);
            }
            for (i, span) in scope.spans.iter().enumerate() {
                let target = &mut target["spans"][i];
                target["traceId"] = BASE64.encode(&span.trace_id).into();
                target["spanId"] = BASE64.encode(&span.span_id).into();
                target["parentSpanId"] = BASE64.encode(&span.parent_span_id).into();
                if let Ok(kind) = SpanKind::try_from(span.kind) {
                    target["kind"] = kind.as_str_name().into();
                }
                match &span.status {
                    // Tempo leaves out an unset status with no message.
                    Some(status) if status.code != 0 || !status.message.is_empty() => {
                        if let Ok(code) = StatusCode::try_from(status.code) {
                            target["status"]["code"] = code.as_str_name().into();
                        }
                    }
                    _ => {
                        if let Some(object) = target.as_object_mut() {
                            object.remove("status");
                        }
                    }
                }
                fix_attrs(&span.attributes, &mut target["attributes"]);
                for (j, event) in span.events.iter().enumerate() {
                    fix_attrs(&event.attributes, &mut target["events"][j]["attributes"]);
                }
                for (j, link) in span.links.iter().enumerate() {
                    let target = &mut target["links"][j];
                    target["traceId"] = BASE64.encode(&link.trace_id).into();
                    target["spanId"] = BASE64.encode(&link.span_id).into();
                    fix_attrs(&link.attributes, &mut target["attributes"]);
                }
            }
        }
    }
    if !v2
        && let Some(object) = value.as_object_mut()
        && let Some(batches) = object.remove("resourceSpans")
    {
        object.insert("batches".into(), batches);
    }
    Ok(value)
}
async fn readiness(State(this): State<Traces>) -> Response {
    if this.shared.admitting.load(Ordering::Acquire) && this.shared.healthy.load(Ordering::Acquire)
    {
        Json(json!({"status":"ready"})).into_response()
    } else {
        failure(
            Status::unavailable("traces is unavailable or draining"),
            false,
        )
    }
}
async fn stats(State(this): State<Traces>) -> Response {
    let mut text = String::new();
    for (name, value) in [
        ("persisted_spans_total", &this.shared.persisted),
        ("duplicate_spans_total", &this.shared.duplicates),
        ("conflicting_spans_total", &this.shared.conflicts),
        ("sampled_out_spans_total", &this.shared.sampled),
        ("ignored_profile_references_total", &this.shared.ignored),
        ("rejected_requests_total", &this.shared.rejected),
        ("truncated_values_total", &this.shared.truncated),
        ("redacted_values_total", &this.shared.redacted),
        ("history_fallback_reads_total", &this.shared.fallback_reads),
        ("apm_exports_total", &this.shared.apm_exports),
        (
            "apm_export_failures_total",
            &this.shared.apm_export_failures,
        ),
    ] {
        text.push_str(&format!(
            "# TYPE artemis_traces_{name} counter\nartemis_traces_{name} {}\n",
            value.load(Ordering::Relaxed)
        ));
    }
    if let Some(distributor) = &this.shared.distributor {
        distributor.stats(&mut text);
    }
    text.push_str(&format!(
        "# TYPE artemis_traces_rolled_up_blocks_total counter\nartemis_traces_rolled_up_blocks_total {}\n",
        crate::metrics::ROLLED_BLOCKS.load(Ordering::Relaxed)
    ));
    {
        let stats = &crate::metrics::ROLL_STATS;
        let load = |counter: &std::sync::atomic::AtomicU64| counter.load(Ordering::Relaxed);
        text.push_str("# TYPE artemis_traces_rollup_skipped_blocks_total counter\n");
        for (reason, counter) in [
            ("cut", &stats.cut),
            ("head_shared", &stats.head_shared),
            ("missing", &stats.missing),
            ("head_exact_shared", &stats.exact_shared),
            ("head_exact_error", &stats.exact_error),
            ("head_bloom_overflow", &stats.bloom_overflow),
            ("head_bloom_shared", &stats.bloom_shared),
        ] {
            text.push_str(&format!(
                "artemis_traces_rollup_skipped_blocks_total{{reason=\"{reason}\"}} {}\n",
                load(counter)
            ));
        }
        text.push_str("# TYPE artemis_traces_rollup_seconds_total counter\n");
        for (stage, counter) in [
            ("head_check", &stats.head_check_us),
            ("read", &stats.read_us),
            ("count", &stats.count_us),
            ("head_visit", &stats.head_visit_us),
            ("block_visit", &stats.block_visit_us),
        ] {
            text.push_str(&format!(
                "artemis_traces_rollup_seconds_total{{stage=\"{stage}\"}} {}\n",
                load(counter) as f64 / 1e6
            ));
        }
    }
    {
        let (rollup_bytes, rollups) = crate::rollup::cache_usage();
        let (key_bytes, keys) = crate::sealed::key_cache_usage();
        let (time_bytes, times) = crate::sealed::time_cache_usage();
        let (answer_bytes, answers, answer_hits, answer_misses, answer_evicted) =
            crate::answer_cache::usage();
        text.push_str(&format!(
            "# TYPE artemis_traces_answer_cache_reads_total counter\nartemis_traces_answer_cache_reads_total{{result=\"hit\"}} {answer_hits}\nartemis_traces_answer_cache_reads_total{{result=\"miss\"}} {answer_misses}\n# TYPE artemis_traces_answer_cache_evicted_total counter\nartemis_traces_answer_cache_evicted_total {answer_evicted}\n# TYPE artemis_traces_answer_cache_entries gauge\nartemis_traces_answer_cache_entries {answers}\n"
        ));
        let (frame_bytes, frames, frame_hits, frame_misses) = crate::sealed::frame_cache_usage();
        text.push_str(&format!(
            "# TYPE artemis_traces_frame_cache_reads_total counter\nartemis_traces_frame_cache_reads_total{{result=\"hit\"}} {frame_hits}\nartemis_traces_frame_cache_reads_total{{result=\"miss\"}} {frame_misses}\n"
        ));
        text.push_str("# TYPE artemis_traces_cache_bytes gauge\n");
        text.push_str(&format!(
            "artemis_traces_cache_bytes{{cache=\"frames\"}} {frame_bytes}\nartemis_traces_cache_bytes{{cache=\"answers\"}} {answer_bytes}\n"
        ));
        text.push_str(&format!(
            "artemis_traces_cache_bytes{{cache=\"rollup\"}} {rollup_bytes}\nartemis_traces_cache_bytes{{cache=\"span_ids\"}} {key_bytes}\nartemis_traces_cache_bytes{{cache=\"frame_times\"}} {time_bytes}\n"
        ));
        let (column_bytes, column_tables, column_frames) = crate::columns::usage();
        text.push_str(&format!(
            "artemis_traces_cache_bytes{{cache=\"columns\"}} {column_bytes}\n# TYPE artemis_traces_column_frames_total counter\n"
        ));
        for (result, frames) in column_frames {
            text.push_str(&format!(
                "artemis_traces_column_frames_total{{result=\"{result}\"}} {frames}\n"
            ));
        }
        let (timeline_bytes, timelines, rows, damaged) = crate::timeline::usage();
        text.push_str(&format!(
            "artemis_traces_cache_bytes{{cache=\"timelines\"}} {timeline_bytes}\n# TYPE artemis_traces_timeline_rows_total counter\nartemis_traces_timeline_rows_total {rows}\n# TYPE artemis_traces_timeline_damaged_total counter\nartemis_traces_timeline_damaged_total {damaged}\n"
        ));
        let (minute_entries, minute_cells) = crate::metrics::cache_usage();
        text.push_str(&format!(
            "# TYPE artemis_traces_minute_cache_cells gauge\nartemis_traces_minute_cache_cells {minute_cells}\n"
        ));
        text.push_str("# TYPE artemis_traces_cache_entries gauge\n");
        text.push_str(&format!(
            "artemis_traces_cache_entries{{cache=\"minutes\"}} {minute_entries}\nartemis_traces_cache_entries{{cache=\"columns\"}} {column_tables}\nartemis_traces_cache_entries{{cache=\"timelines\"}} {timelines}\n"
        ));
        text.push_str(&format!(
            "artemis_traces_cache_entries{{cache=\"rollup\"}} {rollups}\nartemis_traces_cache_entries{{cache=\"span_ids\"}} {keys}\nartemis_traces_cache_entries{{cache=\"frame_times\"}} {times}\nartemis_traces_cache_entries{{cache=\"frames\"}} {frames}\n"
        ));
    }
    text.push_str("# TYPE artemis_traces_block_bytes gauge\n");
    for (kind, bytes) in crate::sealed::bytes_by_kind(&this.shared.config.data_dir) {
        text.push_str(&format!(
            "artemis_traces_block_bytes{{kind=\"{kind}\"}} {bytes}\n"
        ));
    }
    text.push_str("# TYPE artemis_traces_rejected_by_reason_total counter\n");
    for ((code, reason), count) in this
        .shared
        .rejections
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
    {
        text.push_str(&format!(
            "artemis_traces_rejected_by_reason_total{{code=\"{code}\",reason=\"{reason}\"}} {count}\n"
        ));
    }
    // try_lock: a scrape never waits behind a seal or a long query.
    if let Ok(engine) = this.shared.engine.try_lock() {
        let (blocks, footer_bytes) = engine.sealed_blocks();
        text.push_str(&format!(
            "# TYPE artemis_traces_sealed_blocks gauge\nartemis_traces_sealed_blocks {blocks}\n# TYPE artemis_traces_sealed_footer_bytes gauge\nartemis_traces_sealed_footer_bytes {footer_bytes}\n"
        ));
    }
    text.push_str(
        &this
            .shared
            .runtime
            .metrics_text("traces", this.shared.healthy.load(Ordering::Acquire)),
    );
    (
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
        Body::from(text),
    )
        .into_response()
}

async fn settings(State(this): State<Traces>) -> Response {
    Json(this.shared.runtime.get()).into_response()
}

async fn update_settings(
    State(this): State<Traces>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok());
    match this.shared.runtime.update(authorization, &body) {
        Ok(settings) => Json(settings).into_response(),
        Err(UpdateError::Forbidden) => (
            StatusCode::FORBIDDEN,
            "changing settings needs the admin token",
        )
            .into_response(),
        Err(UpdateError::Invalid(reason)) => (StatusCode::BAD_REQUEST, reason).into_response(),
        Err(UpdateError::Storage) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "settings could not be saved",
        )
            .into_response(),
    }
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// Sends span metrics to the metrics backend every `apm.flush_interval_secs`.
pub struct ApmExporter {
    client: reqwest::Client,
    endpoint: url::Url,
    authorization: Option<reqwest::header::HeaderValue>,
    max_series_per_request: usize,
    /// `apm.instance_label` and its value.
    instance: Option<(String, String)>,
}

impl ApmExporter {
    /// None when span metrics are off.
    pub fn new(config: &Config) -> Result<Option<Self>, crate::config::Error> {
        let apm = &config.apm;
        let Some(endpoint) = apm.metrics_endpoint.clone().filter(|_| apm.enabled()) else {
            return Ok(None);
        };
        let authorization = apm
            .token_env
            .as_deref()
            .map(|name| {
                let token = zeroize::Zeroizing::new(
                    std::env::var(name)
                        .map_err(|_| crate::config::Error::Invalid("apm.token_env is not set"))?,
                );
                let mut value =
                    reqwest::header::HeaderValue::from_str(&format!("Bearer {}", token.as_str()))
                        .map_err(|_| {
                        crate::config::Error::Invalid("apm token is not a header value")
                    })?;
                value.set_sensitive(true);
                Ok::<_, crate::config::Error>(value)
            })
            .transpose()?;
        let client = artemis_protocol::verified_client_builder(apm.request_timeout_ms)
            .build()
            .map_err(|_| crate::config::Error::Invalid("apm HTTP client"))?;
        let instance = match (&apm.instance_label, &apm.instance_env) {
            (Some(label), Some(env)) => Some((
                label.clone(),
                std::env::var(env)
                    .map_err(|_| crate::config::Error::Invalid("apm.instance_env is not set"))?,
            )),
            (None, None) => None,
            _ => {
                return Err(crate::config::Error::Invalid(
                    "apm.instance_label needs instance_env",
                ));
            }
        };
        Ok(Some(Self {
            client,
            endpoint,
            authorization,
            max_series_per_request: apm.max_series_per_request,
            instance,
        }))
    }

    /// One flush: the current series, or nothing when there are none. A failed
    /// send loses nothing: the series are cumulative and go again next time.
    pub async fn flush(&self, traces: &Traces) {
        let Some(span_metrics) = &traces.shared.span_metrics else {
            return;
        };
        let Some(mut request) = (match span_metrics.lock() {
            Ok(mut metrics) => metrics.export(now_ns()),
            Err(_) => return,
        }) else {
            return;
        };
        if let Some((label, value)) = &self.instance {
            crate::apm::label_points(&mut request, label, value);
        }
        for part in crate::apm::SpanMetrics::split(request, self.max_series_per_request) {
            let mut request = self
                .client
                .post(self.endpoint.clone())
                .header(reqwest::header::CONTENT_TYPE, "application/x-protobuf")
                .body(prost::Message::encode_to_vec(&part));
            if let Some(value) = &self.authorization {
                request = request.header(reqwest::header::AUTHORIZATION, value.clone());
            }
            match request.send().await {
                Ok(response) if response.status().is_success() => {
                    traces.shared.apm_exports.fetch_add(1, Ordering::Relaxed);
                }
                Ok(response) => {
                    traces
                        .shared
                        .apm_export_failures
                        .fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(status = response.status().as_u16(), "span metrics refused");
                }
                Err(_) => {
                    traces
                        .shared
                        .apm_export_failures
                        .fetch_add(1, Ordering::Relaxed);
                    tracing::warn!("span metrics not delivered");
                }
            }
        }
    }
}

/// Times each data request for `artemis_traces_request_duration_seconds`.
async fn timed(
    axum::extract::State(this): axum::extract::State<Traces>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let post = request.method() == axum::http::Method::POST;
    let uri = request.uri().clone();
    let started = std::time::Instant::now();
    let response = next.run(request).await;
    this.shared.runtime.ops.observe_http(
        post,
        uri.path(),
        uri.query(),
        started.elapsed().as_secs_f64(),
        response.status().as_u16(),
    );
    response
}

/// The snapshot admin API (`artemis_storage::settings::Runtime::snapshots`).
async fn snapshots(
    State(this): State<Traces>,
    method: Method,
    name: Option<axum::extract::Path<String>>,
    headers: HeaderMap,
) -> Response {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let name = name.map(|axum::extract::Path(name)| name);
    let answer = tokio::task::spawn_blocking(move || {
        let Some(call) =
            artemis_storage::settings::SnapshotCall::of(method.as_str(), name.as_deref())
        else {
            return (
                405,
                r#"{"status":"error","error":"method not allowed"}"#.to_owned(),
            );
        };
        this.shared
            .runtime
            .snapshots("traces", call, authorization.as_deref(), |snapshot| {
                let engine = this
                    .shared
                    .engine
                    .lock()
                    .map_err(|_| "traces state lock failed".to_owned())?;
                engine
                    .backup_into(snapshot)
                    .map_err(|error| error.to_string())
            })
    })
    .await;
    match answer {
        Ok((status, body)) => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            [(header::CONTENT_TYPE, "application/json")],
            body,
        )
            .into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

#[cfg(test)]
mod long_range_tests {
    #[test]
    fn long_metrics_ranges_get_their_own_lane() {
        let path = "/api/metrics/query_range";
        assert!(super::long_range(
            path,
            "q=x&start=1796188556&end=1796274956&step=900"
        ));
        assert!(!super::long_range(
            path,
            "q=x&start=1796271356&end=1796274956&step=60"
        ));
        assert!(!super::long_range(
            path,
            "start=1796271356000000000&end=1796274956000000000"
        ));
        assert!(!super::long_range("/api/search", "start=1&end=1796274956"));
    }
}
