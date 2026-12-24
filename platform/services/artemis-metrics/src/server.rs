use std::{
    collections::BTreeMap,
    sync::{
        Arc, LockResult, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use artemis_auth::Keyring;
use artemis_protocol::{otlp_metrics::InvalidMetrics, remote_write};
use artemis_storage::settings::{GuardError, Runtime, UpdateError};
use axum::{
    Json, Router,
    body::{Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsServiceRequest, ExportMetricsServiceResponse,
    metrics_service_server::{MetricsService, MetricsServiceServer},
};
use promql_parser::parser::Expr;
use prost::Message;
use serde_json::{Value, json};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tonic::{
    Status,
    service::{Interceptor, interceptor::InterceptedService},
};

use crate::{
    config::Config,
    engine::{Engine, EngineError, Timestamp},
    query,
};

const MAX_RESPONSE_BYTES: usize = 64 << 20;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Config(#[from] crate::config::Error),
    #[error(transparent)]
    Engine(#[from] EngineError),
}

/// The engine behind a read/write lock that lets queries in between writes.
/// std's RwLock wakes waiting writers first, so a steady stream of remote
/// writes (a distributor catching up) kept every query waiting until its
/// timeout (2026-12-01). Here a writer yields, for at most `WRITER_YIELD`,
/// while queries are waiting, so each query gets in after the current write.
///
/// Writers also pass one at a time through `writers` before the RwLock, so
/// at most one writer is ever queued there: a query waits for one write at
/// most, not for every remote write queued behind it.
struct EngineLock {
    lock: RwLock<Engine>,
    writers: Mutex<()>,
    readers_waiting: AtomicUsize,
}

/// A write guard; the engine is released before the next writer may queue.
struct EngineWrite<'a> {
    guard: RwLockWriteGuard<'a, Engine>,
    _turn: std::sync::MutexGuard<'a, ()>,
}

impl std::ops::Deref for EngineWrite<'_> {
    type Target = Engine;
    fn deref(&self) -> &Engine {
        &self.guard
    }
}

impl std::ops::DerefMut for EngineWrite<'_> {
    fn deref_mut(&mut self) -> &mut Engine {
        &mut self.guard
    }
}

/// The turns queries take. All at once, the queries of a few dozen dashboards
/// held a gigabyte of samples between them and each took as long as all of
/// them together (2026-12-24). First come, first served; a query over a long
/// stretch also needs one of half as many `long` turns, so a burst of week-long
/// reads leaves room for the short ones.
struct QueryQueue {
    turns: Arc<Semaphore>,
    long: Arc<Semaphore>,
    waiting: AtomicUsize,
}

/// A query reading more than this is long.
const LONG_QUERY: Duration = Duration::from_secs(6 * 3600);

struct QueryTurn {
    _turn: OwnedSemaphorePermit,
    _long: Option<OwnedSemaphorePermit>,
}

impl QueryQueue {
    fn new(running: usize) -> Self {
        Self {
            turns: Arc::new(Semaphore::new(running)),
            long: Arc::new(Semaphore::new(running.div_ceil(2))),
            waiting: AtomicUsize::new(0),
        }
    }

    /// Waits for a turn; a client that hangs up gives its place away.
    async fn turn(&self, long: bool) -> Option<QueryTurn> {
        struct Waiting<'a>(&'a AtomicUsize);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Relaxed);
            }
        }
        self.waiting.fetch_add(1, Ordering::Relaxed);
        let _waiting = Waiting(&self.waiting);
        // The long turn first: a long query must not hold a turn while it waits.
        let long = match long {
            true => Some(self.long.clone().acquire_owned().await.ok()?),
            false => None,
        };
        Some(QueryTurn {
            _turn: self.turns.clone().acquire_owned().await.ok()?,
            _long: long,
        })
    }
}

const WRITER_YIELD: std::time::Duration = std::time::Duration::from_millis(50);

impl EngineLock {
    fn new(engine: Engine) -> Self {
        Self {
            lock: RwLock::new(engine),
            writers: Mutex::new(()),
            readers_waiting: AtomicUsize::new(0),
        }
    }

    fn read(&self) -> LockResult<RwLockReadGuard<'_, Engine>> {
        self.readers_waiting.fetch_add(1, Ordering::AcqRel);
        let guard = self.lock.read();
        self.readers_waiting.fetch_sub(1, Ordering::AcqRel);
        guard
    }

    fn write(&self) -> Result<EngineWrite<'_>, ()> {
        let turn = self
            .writers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let began = std::time::Instant::now();
        while self.readers_waiting.load(Ordering::Acquire) > 0 && began.elapsed() < WRITER_YIELD {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let guard = self.lock.write().map_err(|_| ())?;
        Ok(EngineWrite { guard, _turn: turn })
    }
}

struct Shared {
    engine: EngineLock,
    /// Requests served on the data port, for `cluster.close_every`.
    served: std::sync::atomic::AtomicU64,
    fallback: reqwest::Client,
    keys: Keyring,
    tenants: BTreeMap<String, Arc<Semaphore>>,
    requests: Arc<Semaphore>,
    /// Queries evaluated at once (`max_running_queries`); None on a querier.
    queries: Option<QueryQueue>,
    config: Config,
    admitting: AtomicBool,
    healthy: AtomicBool,
    accepted: AtomicU64,
    rejected: AtomicU64,
    /// Refused writes by HTTP status and reason, at most
    /// `MAX_REJECTION_REASONS` keys (later ones count as "other").
    rejections: Mutex<BTreeMap<(u16, String), u64>>,
    cache: Mutex<crate::cache::Cache>,
    cache_hits: AtomicU64,
    fallback_reads: AtomicU64,
    cache_misses: AtomicU64,
    /// A storage job thread is running (at most one).
    jobs_running: AtomicBool,
    /// Retention and disk guard, changeable while running.
    runtime: Runtime,
    /// `[cluster] role = "distributor"`: writes go to the ingesters.
    distributor: Option<Arc<crate::cluster::Distributor>>,
    /// `[cluster] role = "querier"`: reads come from the ingesters.
    querier: Option<crate::cluster::Querier>,
    /// `cluster.selects_at_once`: internal selects reading at once.
    selects: Option<Arc<Semaphore>>,
    /// Slots for selects over at most LIGHT_SELECT_MS (half as many), so a
    /// burst of day- and week-long reads does not hold up short ones.
    light_selects: Option<Arc<Semaphore>>,
    /// Identical selects in flight or just answered, by tenant and body.
    select_flights: Mutex<SelectFlights>,
    /// Selects answered by an identical one's read, for `/metrics`.
    shared_selects: AtomicU64,
}

#[derive(Clone)]
pub struct Metrics {
    shared: Arc<Shared>,
}

type RequestFailure = (StatusCode, &'static str);

struct Admission {
    tenant: String,
    _global: OwnedSemaphorePermit,
    _tenant: OwnedSemaphorePermit,
}

fn failure(status: StatusCode, message: &'static str) -> Response {
    let error_type = if status == StatusCode::UNPROCESSABLE_ENTITY {
        "execution"
    } else if status == StatusCode::SERVICE_UNAVAILABLE {
        "unavailable"
    } else {
        "bad_data"
    };
    let mut response = (
        status,
        Json(json!({"status":"error","errorType":error_type,"error":message})),
    )
        .into_response();
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
    }
    response
}

/// VictoriaMetrics' remote-write variant: the 1.0 WriteRequest in a zstd
/// frame. Decompression stops at `maximum` bytes, as the Snappy path does.
fn decode_zstd_write(
    bytes: &[u8],
    maximum: usize,
) -> Result<remote_write::WriteRequest, remote_write::RemoteWriteError> {
    use prost::Message;
    use remote_write::RemoteWriteError;
    if let Ok(Some(length)) = zstd::zstd_safe::get_frame_content_size(bytes)
        && length > maximum as u64
    {
        return Err(RemoteWriteError::TooLarge);
    }
    let decoded = zstd::bulk::decompress(bytes, maximum).map_err(|_| RemoteWriteError::Protobuf)?;
    remote_write::WriteRequest::decode(decoded.as_slice()).map_err(|_| RemoteWriteError::Protobuf)
}

fn encoded_response(bytes: Bytes) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], bytes).into_response()
}

impl Metrics {
    pub fn open(config: Config) -> Result<Self, Error> {
        config.validate()?;
        let keys = Keyring::new(&config.credentials).map_err(crate::config::Error::Invalid)?;
        let tenants = config.tenants();
        let mut engine = Engine::open(&config.data_dir, &tenants, config.limits.clone())?;
        engine.set_dialect(config.dialect);
        engine.set_background_maintenance(true);
        engine.set_query_limits(config.query);
        let runtime = Runtime::open(
            &config.data_dir,
            config.retention_secs,
            config.admin_verifier()?,
        )
        .map_err(EngineError::from)?;
        let floor = query::timestamp(runtime.floor_ns(query::nanos(query::now())))
            .expect("bounded retention");
        if engine
            .retention_floor()
            .is_none_or(|previous| floor > previous)
        {
            engine.retain_from(floor)?;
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
            crate::cluster::Role::Querier => Some(
                crate::cluster::Querier::open(&config.cluster, config.query, config.dialect)
                    .map_err(|_| crate::config::Error::Invalid("cluster querier could not open"))?,
            ),
            _ => None,
        };
        Ok(Self {
            shared: Arc::new(Shared {
                served: std::sync::atomic::AtomicU64::new(0),
                distributor,
                querier,
                engine: EngineLock::new(engine),
                fallback: reqwest::Client::new(),
                keys,
                tenants: tenants
                    .into_iter()
                    .map(|tenant| (tenant, Arc::new(Semaphore::new(config.max_tenant_requests))))
                    .collect(),
                requests: Arc::new(Semaphore::new(config.max_inflight_requests)),
                queries: (config.cluster.role != crate::cluster::Role::Querier)
                    .then(|| QueryQueue::new(config.running_queries())),
                selects: (config.cluster.selects_at_once > 0)
                    .then(|| Arc::new(Semaphore::new(config.cluster.selects_at_once))),
                light_selects: (config.cluster.selects_at_once > 0)
                    .then(|| Arc::new(Semaphore::new(config.cluster.selects_at_once.div_ceil(2)))),
                select_flights: Mutex::new(BTreeMap::new()),
                shared_selects: AtomicU64::new(0),
                cache: Mutex::new(crate::cache::Cache::new(config.cache.clone())),
                cache_hits: AtomicU64::new(0),
                fallback_reads: AtomicU64::new(0),
                jobs_running: AtomicBool::new(false),
                runtime,
                cache_misses: AtomicU64::new(0),
                config,
                admitting: AtomicBool::new(true),
                healthy: AtomicBool::new(true),
                accepted: AtomicU64::new(0),
                rejected: AtomicU64::new(0),
                rejections: Mutex::new(BTreeMap::new()),
            }),
        })
    }
    /// Starts the distributor's senders (inside the runtime).
    pub fn start_cluster(&self) {
        if let Some(distributor) = &self.shared.distributor {
            distributor.start();
        }
    }

    pub fn data_router(&self) -> Router {
        Router::new()
            .route("/internal/v1/select", axum::routing::post(internal_select))
            .route(
                "/internal/v1/metadata",
                axum::routing::post(internal_metadata),
            )
            .fallback(route)
            .layer(axum::middleware::from_fn_with_state(
                self.shared.clone(),
                timed,
            ))
            .with_state(self.shared.clone())
    }
    pub fn admin_router(&self) -> Router {
        Router::new()
            .route(
                "/healthz",
                get(|| async { Json(json!({"status":"ok","service":"artemis-metrics"})) }),
            )
            .route("/readyz", get(readiness))
            .route("/metrics", get(stats))
            .route("/settings", get(settings).put(update_settings))
            .route("/snapshots", get(snapshots).post(snapshots))
            .route("/snapshots/{name}", axum::routing::delete(snapshots))
            .with_state(self.shared.clone())
    }
    pub fn begin_shutdown(&self) {
        self.shared.admitting.store(false, Ordering::Release);
    }
    pub async fn wait_for_drain(&self) -> Result<(), &'static str> {
        // Timed-out RPCs can leave a blocking write running after the server drains.
        let _permits = self
            .shared
            .requests
            .acquire_many(self.shared.config.max_inflight_requests as u32)
            .await
            .map_err(|_| "metrics admission closed while draining")?;
        Ok(())
    }
    pub fn grpc_service(
        &self,
    ) -> InterceptedService<MetricsServiceServer<Self>, impl Interceptor + Clone + use<>> {
        let server = MetricsServiceServer::new(self.clone())
            .max_decoding_message_size(self.shared.config.limits.max_batch_bytes)
            .max_encoding_message_size(4096)
            .accept_compressed(tonic::codec::CompressionEncoding::Gzip);
        let shared = self.shared.clone();
        InterceptedService::new(server, move |mut request: tonic::Request<()>| {
            let admission = shared
                .admit(&request.metadata().clone().into_headers(), true)
                .map_err(grpc_status)?;
            request.extensions_mut().insert(Arc::new(admission));
            Ok(request)
        })
    }
    /// One maintenance pass, counted in `/metrics`.
    pub async fn maintenance(&self) -> Result<(), &'static str> {
        let result = self.maintain().await;
        self.shared.runtime.ops.maintenance_done(result.is_ok());
        result
    }

    async fn maintain(&self) -> Result<(), &'static str> {
        let Ok(permit) = self.shared.requests.clone().try_acquire_owned() else {
            return Ok(());
        };
        let shared = self.shared.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut engine = shared
                .engine
                .write()
                .map_err(|_| "metrics state lock failed")?;
            let now = query::nanos(query::now());
            let floor = query::timestamp(shared.runtime.floor_ns(now))
                .map_err(|_| "retention clock failed")?;
            if engine
                .retention_floor()
                .is_none_or(|previous| floor > previous)
                && engine.retain_from(floor).is_err()
            {
                shared.healthy.store(false, Ordering::Release);
                return Err("metrics retention checkpoint failed");
            }
            let current = engine
                .retention_floor()
                .map_or(floor, |previous| previous.max(floor));
            let guarded = shared
                .runtime
                .guard((query::nanos(current), now), |raised| {
                    let raised = query::timestamp(raised).map_err(|_| "guard floor")?;
                    if engine
                        .retention_floor()
                        .is_none_or(|previous| raised > previous)
                    {
                        engine.retain_from(raised).map_err(|_| "guard checkpoint")?;
                    }
                    Ok::<(), &'static str>(())
                });
            match guarded {
                Ok(Some(raised)) => tracing::warn!(
                    floor_ns = %raised,
                    "disk guard dropped data older than the retention"
                ),
                Ok(None) => {}
                Err(GuardError::Io(error)) => {
                    tracing::warn!(%error, "disk guard could not read disk use");
                }
                Err(GuardError::Raise(_)) => {
                    shared.healthy.store(false, Ordering::Release);
                    return Err("metrics disk guard checkpoint failed");
                }
            }
            if !shared.jobs_running.swap(true, Ordering::AcqRel) {
                match engine.next_job() {
                    Ok(Some(job)) => {
                        let jobs = shared.clone();
                        std::thread::spawn(move || run_jobs(jobs, job));
                    }
                    Ok(None) => shared.jobs_running.store(false, Ordering::Release),
                    Err(_) => {
                        shared.jobs_running.store(false, Ordering::Release);
                        shared.healthy.store(false, Ordering::Release);
                        return Err("metrics storage job failed to start");
                    }
                }
            }
            Ok(())
        })
        .await
        .map_err(|_| "metrics maintenance task failed")?
    }
}

/// Runs storage jobs (block cuts, checkpoints, compaction) one after
/// another, taking the engine lock only to finish one and start the next.
fn run_jobs(shared: Arc<Shared>, mut job: crate::tsdb::store::Job) {
    loop {
        let kind = job.kind();
        let began = std::time::Instant::now();
        let done = job.run();
        let ran_ms = began.elapsed().as_millis() as u64;
        let Ok(mut engine) = shared.engine.write() else {
            shared.healthy.store(false, Ordering::Release);
            shared.jobs_running.store(false, Ordering::Release);
            return;
        };
        let locked = std::time::Instant::now();
        let next = match engine.finish_job(done) {
            Ok(Some(next)) => Ok(Some(next)),
            Ok(None) => engine.next_job(),
            Err(error) => Err(error),
        };
        tracing::info!(
            job = kind,
            ran_ms,
            locked_ms = locked.elapsed().as_millis() as u64,
            "metrics storage job finished"
        );
        match next {
            Ok(Some(next)) => job = next,
            Ok(None) => {
                shared.jobs_running.store(false, Ordering::Release);
                return;
            }
            Err(error) => {
                tracing::error!(%error, "metrics storage job failed");
                shared.healthy.store(false, Ordering::Release);
                shared.jobs_running.store(false, Ordering::Release);
                return;
            }
        }
    }
}

impl Shared {
    fn admit(&self, headers: &HeaderMap, write: bool) -> Result<Admission, RequestFailure> {
        if !self.admitting.load(Ordering::Acquire) {
            return Err((StatusCode::SERVICE_UNAVAILABLE, "metrics is draining"));
        }
        let tenant = authorized(self, headers, write).inspect_err(|_| {
            self.rejected.fetch_add(1, Ordering::Relaxed);
        })?;
        let global = self.requests.clone().try_acquire_owned().map_err(|_| {
            (
                StatusCode::TOO_MANY_REQUESTS,
                "global request capacity exhausted",
            )
        })?;
        let local = self.tenants[tenant]
            .clone()
            .try_acquire_owned()
            .map_err(|_| {
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    "tenant request capacity exhausted",
                )
            })?;
        Ok(Admission {
            tenant: tenant.into(),
            _global: global,
            _tenant: local,
        })
    }

    fn ingest_otlp(
        &self,
        tenant: &str,
        request: ExportMetricsServiceRequest,
    ) -> Result<(), RequestFailure> {
        let diagnostic = request.clone();
        let batch =
            crate::otlp::convert_with(request, tenant, &self.config.limits, &self.config.otlp)
                .inspect_err(|error| {
                    if matches!(error, InvalidMetrics::Unsupported) {
                        tracing::warn!(
                            part = %crate::otlp::unsupported_part(&diagnostic),
                            "unsupported OTLP metrics"
                        );
                    }
                })
                .map_err(|error| match error {
                    InvalidMetrics::TooLarge => (
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "OTLP structure or converted batch exceeds limit",
                    ),
                    InvalidMetrics::Unsupported => (
                        StatusCode::BAD_REQUEST,
                        "only gauges and cumulative sums without exemplars are supported",
                    ),
                    InvalidMetrics::Invalid => (
                        StatusCode::BAD_REQUEST,
                        "invalid OTLP values, labels or metadata",
                    ),
                })?;
        // A distributor stores nothing: the converted series go to the
        // ingesters as a remote write would.
        if let Some(distributor) = &self.distributor {
            return self.write_result(distributor.accept(tenant, batch_as_write(batch)));
        }
        let mut engine = self.engine.write().map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "metrics state is unavailable",
            )
        })?;
        self.write_result(engine.ingest(batch))
    }

    fn write_result(&self, result: Result<usize, EngineError>) -> Result<(), RequestFailure> {
        match result {
            Ok(count) => {
                self.accepted.fetch_add(count as u64, Ordering::Relaxed);
                Ok(())
            }
            Err(error) => {
                self.rejected.fetch_add(1, Ordering::Relaxed);
                Err(match error {
                    EngineError::Invalid(message) => (StatusCode::BAD_REQUEST, message),
                    EngineError::Conflict => (
                        StatusCode::BAD_REQUEST,
                        "conflicting value at existing timestamp",
                    ),
                    EngineError::Limit(limit) => {
                        (StatusCode::TOO_MANY_REQUESTS, limit_message(limit))
                    }
                    EngineError::Tenant => (StatusCode::FORBIDDEN, "unknown tenant"),
                    EngineError::Unavailable(message) => (StatusCode::SERVICE_UNAVAILABLE, message),
                    EngineError::Storage(_) => {
                        self.healthy.store(false, Ordering::Release);
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            "durable metrics write failed",
                        )
                    }
                })
            }
        }
    }
}

fn grpc_status((code, message): RequestFailure) -> Status {
    match code {
        StatusCode::UNAUTHORIZED => Status::unauthenticated(message),
        StatusCode::FORBIDDEN => Status::permission_denied(message),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::PAYLOAD_TOO_LARGE => {
            Status::resource_exhausted(message)
        }
        StatusCode::SERVICE_UNAVAILABLE => Status::unavailable(message),
        _ => Status::invalid_argument(message),
    }
}

#[tonic::async_trait]
impl MetricsService for Metrics {
    async fn export(
        &self,
        request: tonic::Request<ExportMetricsServiceRequest>,
    ) -> Result<tonic::Response<ExportMetricsServiceResponse>, Status> {
        let admission = request
            .extensions()
            .get::<Arc<Admission>>()
            .cloned()
            .ok_or_else(|| Status::internal("missing metrics admission"))?;
        let shared = self.shared.clone();
        tokio::task::spawn_blocking(move || {
            shared.ingest_otlp(&admission.tenant, request.into_inner())
        })
        .await
        .map_err(|_| Status::unavailable("metrics persistence task failed"))?
        .map_err(grpc_status)?;
        Ok(tonic::Response::new(ExportMetricsServiceResponse::default()))
    }
}

async fn readiness(State(shared): State<Arc<Shared>>) -> Response {
    if shared.admitting.load(Ordering::Acquire) && shared.healthy.load(Ordering::Acquire) {
        Json(json!({"status":"ready"})).into_response()
    } else {
        failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "metrics is unavailable or draining",
        )
    }
}
async fn stats(State(shared): State<Arc<Shared>>) -> Response {
    let mut text = String::new();
    #[cfg(feature = "allocation-stats")]
    {
        let stats = stats_alloc::INSTRUMENTED_SYSTEM.stats();
        for (name, value) in [
            ("allocations_total", stats.allocations),
            ("deallocations_total", stats.deallocations),
            ("reallocations_total", stats.reallocations),
            ("allocated_bytes_total", stats.bytes_allocated),
            ("deallocated_bytes_total", stats.bytes_deallocated),
        ] {
            text.push_str(&format!(
                "# TYPE artemis_allocator_{name} counter\nartemis_allocator_{name} {value}\n"
            ));
        }
        text.push_str(&format!("# TYPE artemis_allocator_reallocated_bytes gauge\nartemis_allocator_reallocated_bytes {}\n",stats.bytes_reallocated));
    }
    if let Some(distributor) = &shared.distributor {
        distributor.stats(&mut text);
    }
    if let Some(cache) = shared
        .querier
        .as_ref()
        .and_then(|querier| querier.subquery_cache_handle())
    {
        cache.stats(&mut text);
    }
    for (name, value) in [
        ("accepted_samples_total", &shared.accepted),
        ("rejected_requests_total", &shared.rejected),
        ("query_cache_hits_total", &shared.cache_hits),
        ("history_fallback_reads_total", &shared.fallback_reads),
        ("query_cache_misses_total", &shared.cache_misses),
        ("shared_selects_total", &shared.shared_selects),
    ] {
        text.push_str(&format!(
            "# TYPE artemis_metrics_{name} counter\nartemis_metrics_{name} {}\n",
            value.load(Ordering::Relaxed)
        ));
    }
    text.push_str(&format!(
        "# TYPE artemis_metrics_out_of_order_samples_total counter\nartemis_metrics_out_of_order_samples_total {}\n",
        crate::tsdb::store::SKIPPED_OUT_OF_ORDER.load(Ordering::Relaxed)
    ));
    text.push_str(&format!(
        "# TYPE artemis_metrics_conflicting_samples_total counter\nartemis_metrics_conflicting_samples_total {}\n",
        crate::tsdb::store::SKIPPED_CONFLICTS.load(Ordering::Relaxed)
    ));
    text.push_str(&format!(
        "# TYPE artemis_metrics_out_of_order_accepted_samples_total counter\nartemis_metrics_out_of_order_accepted_samples_total {}\n",
        crate::tsdb::store::ACCEPTED_OUT_OF_ORDER.load(Ordering::Relaxed)
    ));
    if let Some(queries) = &shared.queries {
        text.push_str(&format!(
            "# TYPE artemis_metrics_queries_waiting gauge\nartemis_metrics_queries_waiting {}\n",
            queries.waiting.load(Ordering::Relaxed)
        ));
    }
    if shared.distributor.is_none() {
        text.push_str(&format!(
            "# TYPE artemis_metrics_head_series gauge\nartemis_metrics_head_series {}\n",
            crate::tsdb::store::HEAD_SERIES.load(Ordering::Relaxed)
        ));
    }
    text.push_str("# TYPE artemis_metrics_rejected_by_reason_total counter\n");
    for ((status, reason), count) in shared
        .rejections
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
    {
        text.push_str(&format!(
            "artemis_metrics_rejected_by_reason_total{{status=\"{status}\",reason=\"{reason}\"}} {count}\n"
        ));
    }
    text.push_str(
        &shared
            .runtime
            .metrics_text("metrics", shared.healthy.load(Ordering::Acquire)),
    );
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], text).into_response()
}

async fn settings(State(shared): State<Arc<Shared>>) -> Response {
    Json(shared.runtime.get()).into_response()
}

/// The snapshot admin API (`artemis_storage::settings::Runtime::snapshots`).
/// A TSDB cut, checkpoint or compaction deletes files outside the engine
/// lock, so a snapshot waits (up to a minute) for a running one to finish.
async fn snapshots(
    State(shared): State<Arc<Shared>>,
    method: axum::http::Method,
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
        shared
            .runtime
            .snapshots("metrics", call, authorization.as_deref(), |snapshot| {
                for _ in 0..600 {
                    let engine = shared
                        .engine
                        .read()
                        .map_err(|_| "metrics state lock failed".to_owned())?;
                    if engine
                        .backup_into(snapshot)
                        .map_err(|error| error.to_string())?
                    {
                        return Ok(());
                    }
                    drop(engine);
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err("a storage job kept running; try again".to_owned())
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

async fn update_settings(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok());
    match shared.runtime.update(authorization, &body) {
        Ok(settings) => Json(settings).into_response(),
        Err(UpdateError::Forbidden) => failure(
            StatusCode::FORBIDDEN,
            "changing settings needs the admin token",
        ),
        Err(UpdateError::Invalid(reason)) => failure(StatusCode::BAD_REQUEST, reason),
        Err(UpdateError::Storage) => failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "settings could not be saved",
        ),
    }
}

fn authorized<'a>(
    shared: &'a Shared,
    headers: &HeaderMap,
    write: bool,
) -> Result<&'a str, RequestFailure> {
    if headers.get_all(header::AUTHORIZATION).iter().count() != 1 {
        return Err((
            StatusCode::UNAUTHORIZED,
            "one bearer credential is required",
        ));
    }
    let identity = headers
        .get(header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok())
        .and_then(|header| shared.keys.authenticate(header));
    let Some((tenant, access)) = identity else {
        return Err((StatusCode::UNAUTHORIZED, "invalid bearer credential"));
    };
    if headers.contains_key("x-artemis-tenant")
        || headers.get_all("x-scope-orgid").iter().count() > 1
        || headers
            .get("x-scope-orgid")
            .is_some_and(|value| value.to_str().ok() != Some(tenant))
    {
        return Err((
            StatusCode::FORBIDDEN,
            "tenant header does not match credential",
        ));
    }
    if (write && !access.can_write()) || (!write && !access.can_read()) {
        return Err((
            StatusCode::FORBIDDEN,
            "credential does not grant this operation",
        ));
    }
    Ok(tenant)
}

/// Names the engine limit a write hit, so a refusal says which one.
fn limit_message(limit: &'static str) -> &'static str {
    match limit {
        "batch size" => "metrics capacity exhausted: batch size",
        "batch points" => "metrics capacity exhausted: batch points",
        "series" => "metrics capacity exhausted: series",
        "points" => "metrics capacity exhausted: points",
        "state bytes" => "metrics capacity exhausted: state bytes",
        "metadata" => "metrics capacity exhausted: metadata",
        "labels per series" => "metrics capacity exhausted: labels per series",
        _ => "metrics storage capacity exhausted",
    }
}

const MAX_REJECTION_REASONS: usize = 64;

fn record_rejection(shared: &Shared, status: StatusCode, message: &str) {
    let status = status.as_u16();
    let mut reason: String = message
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
        .take(120)
        .collect();
    let count = {
        let mut reasons = shared
            .rejections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !reasons.contains_key(&(status, reason.clone()))
            && reasons.len() >= MAX_REJECTION_REASONS
        {
            reason = "other".into();
        }
        let count = reasons.entry((status, reason.clone())).or_default();
        *count += 1;
        *count
    };
    if count.is_power_of_two() {
        tracing::warn!(status, reason = %reason, count, "metrics write rejected");
    }
}

/// A converted batch as a remote-write 1.0 request (millisecond samples).
fn batch_as_write(batch: crate::engine::Batch) -> remote_write::WriteRequest {
    remote_write::WriteRequest {
        timeseries: batch
            .series
            .into_iter()
            .map(|series| remote_write::TimeSeries {
                labels: series.labels,
                samples: series
                    .points
                    .into_iter()
                    .filter_map(|point| {
                        let value = match point.value? {
                            crate::engine::Value::FloatBits(bits) => f64::from_bits(bits),
                            crate::engine::Value::Integer(value) => value as f64,
                        };
                        Some(remote_write::Sample {
                            value: Some(value),
                            timestamp: point.timestamp?.millis,
                        })
                    })
                    .collect(),
                ..Default::default()
            })
            .collect(),
        metadata: batch.metadata,
    }
}

async fn route(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let path = request.uri().path();
    let otlp = path == "/v1/metrics";
    let write = otlp || path == "/api/v1/write";
    let response = handle_route(shared.clone(), request).await;
    if !write || response.status().is_success() {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let bytes = to_bytes(body, 65_536).await.unwrap_or_default();
    let message = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|value| value["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "metrics request failed".into());
    record_rejection(&shared, parts.status, &message);
    if !otlp {
        return Response::from_parts(parts, axum::body::Body::from(bytes));
    }
    let code = match parts.status.as_u16() {
        401 => 16,
        403 => 7,
        429 => 8,
        500..=599 => 14,
        _ => 3,
    };
    parts.headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static(artemis_protocol::PROTOBUF),
    );
    Response::from_parts(
        parts,
        axum::body::Body::from(artemis_protocol::RpcStatus { code, message }.encode_to_vec()),
    )
}

async fn handle_route(shared: Arc<Shared>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    let write = matches!(path.as_str(), "/api/v1/write" | "/v1/metrics");
    let admission = match shared.admit(request.headers(), write) {
        Ok(admission) => admission,
        Err((status, message)) => return failure(status, message),
    };
    if request.uri().to_string().len() > 8_192 {
        return failure(StatusCode::URI_TOO_LONG, "URI exceeds 8192 bytes");
    }
    let headers = request.headers();
    // Query times a client lets the querier round down to this many seconds,
    // so dashboards that ask for "now" share cached answers (query-proxy).
    let align = headers
        .get("x-artemis-align")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|seconds| (1..=MAX_ALIGN_SECONDS).contains(seconds));
    let otlp = path == "/v1/metrics";
    // Remote write 2.0 (symbol table); decided by the protocol headers below.
    let mut write_v2 = false;
    // VictoriaMetrics remote write: 1.0 protobuf in a zstd frame.
    let mut write_zstd = false;
    let otlp_encoding = if otlp {
        headers
            .get(header::CONTENT_ENCODING)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    } else {
        None
    };
    if otlp {
        if request.method() != Method::POST {
            return failure(StatusCode::METHOD_NOT_ALLOWED, "OTLP requires POST");
        }
        if request.uri().query().is_some()
            || headers.get_all(header::CONTENT_TYPE).iter().count() != 1
            || headers.get_all(header::CONTENT_ENCODING).iter().count() > 1
            || headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                != Some(artemis_protocol::PROTOBUF)
            || headers
                .get(header::CONTENT_ENCODING)
                .is_some_and(|value| !matches!(value.to_str(), Ok("identity" | "gzip")))
        {
            return failure(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "OTLP requires protobuf and identity/gzip encoding without query parameters",
            );
        }
    } else if write {
        // VictoriaMetrics' vmagent and vmalert send the 1.0 WriteRequest
        // compressed with zstd and without the version header.
        let version_headers = headers
            .get_all("x-prometheus-remote-write-version")
            .iter()
            .count();
        if [header::CONTENT_TYPE, header::CONTENT_ENCODING]
            .iter()
            .any(|name| headers.get_all(name).iter().count() != 1)
            || version_headers > 1
        {
            return failure(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "one unambiguous protocol header of each type is required",
            );
        }
        let encoding = headers
            .get(header::CONTENT_ENCODING)
            .and_then(|value| value.to_str().ok());
        let version = headers
            .get("x-prometheus-remote-write-version")
            .and_then(|value| value.to_str().ok());
        let content_type = headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if request.method() != Method::POST {
            return failure(StatusCode::METHOD_NOT_ALLOWED, "remote write requires POST");
        }
        let v1 = version == Some("0.1.0") && remote_write::is_v1_content_type(content_type);
        let v2 = version.is_some_and(|version| version.starts_with("2.0"))
            && remote_write::v2::is_content_type(content_type);
        let vm = encoding == Some("zstd")
            && matches!(version, None | Some("0.1.0"))
            && remote_write::is_v1_content_type(content_type);
        let snappy = encoding == Some("snappy") && version_headers == 1 && (v1 || v2);
        if request.uri().query().is_some() || !(snappy || vm) {
            return failure(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "requires remote-write 1.0 or 2.0 raw Snappy (or 1.0 zstd) protobuf headers without query parameters",
            );
        }
        write_v2 = snappy && v2;
        write_zstd = vm;
    } else if !matches!(*request.method(), Method::GET | Method::POST) {
        return failure(
            StatusCode::METHOD_NOT_ALLOWED,
            "query endpoints require GET or form POST",
        );
    }
    let query_string = request.uri().query().unwrap_or("").to_owned();
    // A query POST carries its parameters in a URL-encoded form body, in the
    // URL, or both (vmalert posts with the parameters in the URL and an
    // empty body, which Prometheus and VictoriaMetrics accept).
    let form = request.method() == Method::POST
        && !write
        && headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value.split(';').next().map(str::trim) == Some("application/x-www-form-urlencoded")
            });
    let body_limit = if write {
        shared.config.write_bytes()
    } else {
        8_192
    };
    let body = match tokio::time::timeout(
        Duration::from_millis(shared.config.body_timeout_ms),
        to_bytes(request.into_body(), body_limit),
    )
    .await
    {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => return failure(StatusCode::PAYLOAD_TOO_LARGE, "body exceeds byte limit"),
        Err(_) => {
            return failure(
                StatusCode::REQUEST_TIMEOUT,
                "request body deadline exceeded",
            );
        }
    };
    if !write && !otlp && shared.config.history_fallback.url.is_some() {
        let mut params: Vec<(String, String)> =
            url::form_urlencoded::parse(query_string.as_bytes())
                .into_owned()
                .collect();
        if form {
            params.extend(url::form_urlencoded::parse(&body).into_owned());
        }
        let now = crate::query::now().millis;
        if crate::fallback::wanted(&shared.config.history_fallback, &path, &params, now) {
            shared.fallback_reads.fetch_add(1, Ordering::Relaxed);
            return crate::fallback::forward(
                &shared.fallback,
                &shared.config.history_fallback,
                &path,
                &params,
            )
            .await;
        }
    }
    let turn = match &shared.queries {
        Some(queries) if !write && !otlp => {
            let long = long_query(&path, &query_string, form.then_some(&body[..]));
            queries.turn(long).await
        }
        _ => None,
    };
    let state = shared.clone();
    match tokio::task::spawn_blocking(move || {
        let _turn = turn;
        let admission = admission;
        let tenant = admission.tenant.as_str();
        if otlp {
            let decoded = match artemis_protocol::decompress(
                &body,
                otlp_encoding.as_deref(),
                state.config.limits.max_batch_bytes,
            ) {
                Ok(bytes) => bytes,
                Err("body exceeds byte limit") => {
                    return failure(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "decoded OTLP body exceeds limit",
                    );
                }
                Err(_) => return failure(StatusCode::BAD_REQUEST, "invalid compressed OTLP body"),
            };
            let request = match ExportMetricsServiceRequest::decode(decoded.as_slice()) {
                Ok(request) => request,
                Err(_) => return failure(StatusCode::BAD_REQUEST, "malformed OTLP protobuf"),
            };
            return match state.ingest_otlp(tenant, request) {
                Ok(()) => (
                    [(header::CONTENT_TYPE, artemis_protocol::PROTOBUF)],
                    ExportMetricsServiceResponse::default().encode_to_vec(),
                )
                    .into_response(),
                Err((status, message)) => failure(status, message),
            };
        }
        // Decode before taking the engine lock, so writers decompress and
        // parse in parallel and hold the lock only to apply.
        let decoded = if write {
            let decoded = if write_zstd {
                decode_zstd_write(&body, state.config.write_bytes())
            } else if write_v2 {
                remote_write::v2::decode(&body, state.config.write_bytes())
            } else {
                remote_write::decode(&body, state.config.write_bytes())
            };
            match decoded {
                Ok(request) => Some(request),
                Err(remote_write::RemoteWriteError::TooLarge) => {
                    return failure(StatusCode::PAYLOAD_TOO_LARGE, "decoded body exceeds limit");
                }
                Err(_) => {
                    return failure(StatusCode::BAD_REQUEST, "malformed remote-write payload");
                }
            }
        } else {
            None
        };
        // Writes take the engine exclusively; queries share it, so a long
        // query no longer queues the others behind it (2026-12-01).
        if let Some(distributor) = &state.distributor
            && let Some(request) = decoded
        {
            return match state.write_result(distributor.accept(tenant, request)) {
                Ok(()) => StatusCode::NO_CONTENT.into_response(),
                Err((status, message)) => failure(status, message),
            };
        }
        let decoded = if state.distributor.is_some() {
            None
        } else {
            decoded
        };
        if let Some(request) = decoded {
            let samples = request
                .timeseries
                .iter()
                .map(|series| series.samples.len())
                .sum::<usize>();
            // With the TSDB, convert and canonicalize before the lock.
            let limits = match state.engine.read() {
                Ok(engine) => engine.uses_tsdb().then(|| engine.limits().clone()),
                Err(_) => {
                    return failure(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "metrics state is unavailable",
                    );
                }
            };
            // Ok: prepared (or refused) outside the lock; Err: the journal
            // engine, written whole under it.
            let work = match limits {
                Some(limits) => Ok(crate::engine::Engine::prepare_write(
                    &limits, tenant, request,
                )),
                None => Err(request),
            };
            let Ok(mut engine) = state.engine.write() else {
                return failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "metrics state is unavailable",
                );
            };
            // Apply under the lock, sync the log after releasing it: one sync
            // then covers every write queued meanwhile (group commit).
            let applied = match work {
                Ok(prepared) => prepared.and_then(|p| engine.apply_prepared(p)),
                Err(request) => engine.remote_write_deferred(tenant, request),
            };
            drop(engine);
            let result = applied.and_then(|(written, pending)| {
                if let Some(pending) = pending {
                    pending.sync()?;
                }
                Ok(written)
            });
            match state.write_result(result) {
                // 2.0 senders read what was written from these headers.
                Ok(()) if write_v2 => (
                    StatusCode::NO_CONTENT,
                    [
                        (
                            "x-prometheus-remote-write-samples-written",
                            samples.to_string(),
                        ),
                        (
                            "x-prometheus-remote-write-histograms-written",
                            "0".to_owned(),
                        ),
                        (
                            "x-prometheus-remote-write-exemplars-written",
                            "0".to_owned(),
                        ),
                    ],
                )
                    .into_response(),
                Ok(()) => StatusCode::NO_CONTENT.into_response(),
                Err((status, message)) => failure(status, message),
            }
        } else {
            let mut params: Vec<(String, String)> =
                url::form_urlencoded::parse(query_string.as_bytes())
                    .into_owned()
                    .collect();
            if form {
                params.extend(url::form_urlencoded::parse(&body).into_owned());
            }
            if !form && !body.is_empty() {
                return failure(
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                    "a query body must be a URL-encoded form",
                );
            }
            let mut counts = BTreeMap::new();
            for (key, _) in &params {
                *counts.entry(key.as_str()).or_insert(0usize) += 1;
            }
            if params.len() > 64
                || counts
                    .iter()
                    .any(|(name, count)| *name != "match[]" && *count > 1)
            {
                return failure(
                    StatusCode::BAD_REQUEST,
                    "duplicate parameter or parameter limit exceeded",
                );
            }
            // A querier caches only aligned queries, for one alignment window:
            // its engine is empty, so the generation is the window instead.
            let window = match (&state.querier, align) {
                (Some(_), Some(seconds)) => {
                    let seconds = widened_align(&path, &params, seconds);
                    align_times(&path, &mut params, seconds).map(|at| (seconds, at))
                }
                _ => None,
            };
            // A querier keys each answer by its window (rounding and which
            // one): one generation for the whole cache cleared it whenever
            // queries of different roundings alternated, and with 15 s and
            // 300 s windows mixed it hit 3 of ~3000 (2026-12-06). Entries of
            // past windows leave by the FIFO limits.
            let cache_key = match (&state.querier, window) {
                (Some(_), None) => None,
                (Some(_), Some((seconds, at))) => {
                    let mut keyed = params.clone();
                    keyed.push(("\0window".into(), format!("{seconds}:{at}")));
                    crate::cache::Key::new(tenant, &path, &keyed)
                }
                (None, _) => crate::cache::Key::new(tenant, &path, &params),
            };
            let Ok(engine) = state.engine.read() else {
                return failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "metrics state is unavailable",
                );
            };
            let generation = match window {
                Some(_) => 0,
                None => engine.generation(),
            };
            if let Some(key) = &cache_key
                && let Some(bytes) = state
                    .cache
                    .lock()
                    .ok()
                    .and_then(|mut cache| cache.get(generation, key))
            {
                state.cache_hits.fetch_add(1, Ordering::Relaxed);
                return encoded_response(bytes);
            }
            if cache_key.is_some() {
                state.cache_misses.fetch_add(1, Ordering::Relaxed);
            }
            let mut annotations = query::Annotations::default();
            // A querier's engine is empty: release it rather than hold it
            // for the whole fan-out.
            let result = match &state.querier {
                Some(querier) => {
                    drop(engine);
                    let _memory = querier.query_memory();
                    let _deadline = crate::cluster::QueryDeadline::start();
                    match split_range(querier, &path, &params) {
                        Some(split) => {
                            execute_split(querier, tenant, &params, split, &mut annotations)
                        }
                        None => execute(querier, tenant, &path, &params, &mut annotations),
                    }
                }
                None => execute(&*engine, tenant, &path, &params, &mut annotations),
            };
            match result {
                Ok(value) => {
                    let mut rest = json!({"status":"success"});
                    annotations.add_to(&mut rest);
                    let mut response = String::from("{\"data\":");
                    value.write(&mut response);
                    response.push(',');
                    response.push_str(&rest.to_string()[1..]);
                    let bytes = Bytes::from(response);
                    if bytes.len() > MAX_RESPONSE_BYTES {
                        return failure(
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "response exceeds 64 MiB limit",
                        );
                    }
                    if let Some(key) = cache_key
                        && let Ok(mut cache) = state.cache.lock()
                    {
                        cache.insert(generation, key, bytes.clone());
                    }
                    encoded_response(bytes)
                }
                Err(error) => {
                    // Ingesters down is the cluster's state, not the
                    // query's: 503 lets clients retry (a roll answered 38
                    // queries 422 "exceeds storage limits", 2026-12-05).
                    let (status, message) = match &error {
                        query::Error::Invalid(message) => {
                            (StatusCode::UNPROCESSABLE_ENTITY, *message)
                        }
                        query::Error::Engine(EngineError::Unavailable(
                            crate::cluster::QUERY_DEADLINE,
                        )) => (
                            StatusCode::SERVICE_UNAVAILABLE,
                            crate::cluster::QUERY_DEADLINE,
                        ),
                        query::Error::Engine(EngineError::Unavailable(_)) => (
                            StatusCode::SERVICE_UNAVAILABLE,
                            "metrics cluster unavailable",
                        ),
                        _ => (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "query exceeds storage limits",
                        ),
                    };
                    // Which query a client got refused, for the operator.
                    let source = params
                        .iter()
                        .find(|(k, _)| k == "query")
                        .map_or("", |(_, v)| v.as_str());
                    let cut = source
                        .char_indices()
                        .nth(300)
                        .map_or(source.len(), |(i, _)| i);
                    tracing::warn!(%tenant, %path, %error, query = &source[..cut], "query refused");
                    failure(status, message)
                }
            }
        }
    })
    .await
    {
        Ok(response) => response,
        Err(_) => {
            shared.healthy.store(false, Ordering::Release);
            failure(StatusCode::SERVICE_UNAVAILABLE, "metrics operation failed")
        }
    }
}

/// A range query that starts before the ring is whole: steps before the
/// first one at or after `history_until` are evaluated by the history store.
struct Split {
    /// Last history step and first ring step, as query parameters.
    history_end: String,
    ring_start: Option<String>,
}

/// Longest alignment a client may ask for.
const MAX_ALIGN_SECONDS: i64 = 300;

/// Rounds an instant or range query's times down to `seconds` (an instant
/// query without a time gets "now", rounded) and returns the alignment
/// window the answer may be cached for. None leaves the query as it was.
/// The rounding a query whose client allows `seconds` takes: wider for
/// long windows, which a few minutes barely change. Artemis Insight's APM list
/// asks `[7d]` every 45 s, rounded to 15 s it never shared an answer and
/// each read seven days again (8-11 s, ingester slots full, 2026-12-06).
fn widened_align(path: &str, params: &[(String, String)], seconds: i64) -> i64 {
    const DAY: Duration = Duration::from_secs(86_400);
    let Some((_, query)) = params.iter().find(|(name, _)| name == "query") else {
        return seconds;
    };
    let Ok(expr) = query::parse(query) else {
        return seconds;
    };
    let span = query_span(path, params, &expr);
    let widened = if span >= 7 * DAY {
        MAX_ALIGN_SECONDS
    } else if span >= DAY {
        60
    } else {
        seconds
    };
    // A range query's points are a step apart, so rounding to its step
    // moves none of them by more than one: Artemis Insight's panels (step 60 over
    // an hour, 900 over 12 h) refreshed every 15-30 s with a new 15 s
    // window each time, and the queriers answered 3% from the cache, each
    // p95 panel 7-8 s under load (2026-12-07).
    let by_step = if path == "/api/v1/query_range" {
        params
            .iter()
            .find(|(name, _)| name == "step")
            .and_then(|(_, value)| query::parse_step(value).ok())
            .and_then(|nanos| i64::try_from(nanos / 1_000_000_000).ok())
            .unwrap_or(0)
    } else {
        0
    };
    seconds.max(widened).max(by_step).min(MAX_ALIGN_SECONDS)
}

/// How far back a query reads: its longest window, and a range query's range.
fn query_span(path: &str, params: &[(String, String)], expr: &Expr) -> Duration {
    let mut span = longest_window(expr);
    if path == "/api/v1/query_range" {
        let at = |name: &str| {
            params
                .iter()
                .find(|(key, _)| key == name)
                .and_then(|(_, value)| query::parse_time(value).ok())
                .map(query::nanos)
        };
        if let (Some(start), Some(end)) = (at("start"), at("end")) {
            let range = u64::try_from(end.saturating_sub(start)).unwrap_or(0);
            span = span.saturating_add(Duration::from_nanos(range));
        }
    }
    span
}

/// Whether a query request reads more than [`LONG_QUERY`].
fn long_query(path: &str, query_string: &str, form: Option<&[u8]>) -> bool {
    let params: Vec<(String, String)> = url::form_urlencoded::parse(query_string.as_bytes())
        .into_owned()
        .chain(url::form_urlencoded::parse(form.unwrap_or_default()).into_owned())
        .collect();
    params
        .iter()
        .find(|(name, _)| name == "query")
        .and_then(|(_, source)| query::parse(source).ok())
        .is_some_and(|expr| query_span(path, &params, &expr) > LONG_QUERY)
}

/// The longest stretch of past samples `expr` reads before its evaluation
/// time: range selectors and subqueries, nested ones added up.
fn longest_window(expr: &Expr) -> Duration {
    match expr {
        Expr::MatrixSelector(selector) => selector.range,
        Expr::Subquery(subquery) => subquery
            .range
            .saturating_add(longest_window(&subquery.expr)),
        Expr::Paren(paren) => longest_window(&paren.expr),
        Expr::Unary(unary) => longest_window(&unary.expr),
        Expr::Binary(binary) => longest_window(&binary.lhs).max(longest_window(&binary.rhs)),
        Expr::Aggregate(aggregate) => longest_window(&aggregate.expr).max(
            aggregate
                .param
                .as_deref()
                .map_or(Duration::ZERO, longest_window),
        ),
        Expr::Call(call) => call
            .args
            .args
            .iter()
            .map(|arg| longest_window(arg))
            .max()
            .unwrap_or(Duration::ZERO),
        _ => Duration::ZERO,
    }
}

fn align_times(path: &str, params: &mut Vec<(String, String)>, seconds: i64) -> Option<u64> {
    let names: &[&str] = match path {
        "/api/v1/query" => &["time"],
        "/api/v1/query_range" => &["start", "end"],
        _ => return None,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let now = i64::try_from(now).ok()?;
    let round = |at: i64| at.div_euclid(seconds) * seconds;
    if path == "/api/v1/query" && !params.iter().any(|(name, _)| name == "time") {
        params.push(("time".into(), round(now).to_string()));
    }
    let mut rounded = Vec::with_capacity(names.len());
    for name in names {
        let value = params.iter().find(|(key, _)| key == name)?;
        let nanos = query::nanos(query::parse_time(&value.1).ok()?);
        let at = i64::try_from(nanos.div_euclid(1_000_000_000)).ok()?;
        // A time in the future is left as it was.
        if at > now + seconds {
            return None;
        }
        rounded.push(round(at));
    }
    for (name, at) in names.iter().zip(rounded) {
        if let Some(value) = params.iter_mut().find(|(key, _)| key == name) {
            value.1 = at.to_string();
        }
    }
    u64::try_from(now.div_euclid(seconds)).ok()
}

fn split_range(
    querier: &crate::cluster::Querier,
    path: &str,
    params: &[(String, String)],
) -> Option<Split> {
    if path != "/api/v1/query_range" {
        return None;
    }
    let until = i128::from(querier.history_until_ms()?) * 1_000_000;
    let param = |name: &str| {
        params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, v)| v.as_str())
    };
    let start = query::nanos(query::parse_time(param("start")?).ok()?);
    let end = query::nanos(query::parse_time(param("end")?).ok()?);
    let step = query::parse_step(param("step")?).ok()?;
    if step <= 0 || start >= until || start > end {
        return None;
    }
    let first_ring = start + (until - start + step - 1) / step * step;
    let seconds = |ns: i128| {
        format!(
            "{}.{:09}",
            ns.div_euclid(1_000_000_000),
            ns.rem_euclid(1_000_000_000)
        )
    };
    Some(Split {
        history_end: seconds((first_ring - step).min(end)),
        ring_start: (first_ring <= end).then(|| seconds(first_ring)),
    })
}

/// History part and ring part of a split range query, joined per series.
/// If the history store fails, the ring answers the whole range alone.
fn execute_split(
    querier: &crate::cluster::Querier,
    tenant: &str,
    params: &[(String, String)],
    split: Split,
    annotations: &mut query::Annotations,
) -> Result<query::Answer, query::Error> {
    let param = |name: &str| {
        params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .unwrap_or_default()
    };
    let path = "/api/v1/query_range";
    let Ok(history) = querier.history_range(
        tenant,
        param("query"),
        (param("start"), &split.history_end, param("step")),
    ) else {
        return execute(querier, tenant, path, params, annotations);
    };
    let Some(ring_start) = split.ring_start else {
        return Ok(history.into());
    };
    let ring_params: Vec<(String, String)> = params
        .iter()
        .map(|(key, value)| {
            let value = if key == "start" {
                ring_start.clone()
            } else {
                value.clone()
            };
            (key.clone(), value)
        })
        .collect();
    let ring = execute(querier, tenant, path, &ring_params, annotations)?;
    Ok(join_matrices(history, ring.into_json()).into())
}

fn join_matrices(history: Value, ring: Value) -> Value {
    let mut joined: BTreeMap<String, (Value, Vec<Value>)> = BTreeMap::new();
    for part in [history, ring] {
        let Some(series) = part.get("result").and_then(Value::as_array) else {
            continue;
        };
        for row in series {
            let metric = row.get("metric").cloned().unwrap_or_else(|| json!({}));
            let entry = joined
                .entry(metric.to_string())
                .or_insert_with(|| (metric, Vec::new()));
            if let Some(values) = row.get("values").and_then(Value::as_array) {
                entry.1.extend(values.iter().cloned());
            }
        }
    }
    json!({
        "resultType": "matrix",
        "result": joined
            .into_values()
            .map(|(metric, values)| json!({"metric": metric, "values": values}))
            .collect::<Vec<_>>(),
    })
}

fn execute(
    engine: &dyn query::Source,
    tenant: &str,
    path: &str,
    params: &[(String, String)],
    annotations: &mut query::Annotations,
) -> Result<query::Answer, query::Error> {
    let param = |name: &str| {
        params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    let required = |name: &str| {
        param(name).ok_or(query::Error::Invalid("required query parameter is missing"))
    };
    match path {
        "/api/v1/query" => query::instant_annotated(
            engine,
            tenant,
            required("query")?,
            param("time")
                .map(query::parse_time)
                .transpose()?
                .unwrap_or_else(query::now),
        )
        .map(|(data, notes)| {
            *annotations = notes;
            data.into()
        }),
        "/api/v1/query_range" => query::range_annotated(
            engine,
            tenant,
            required("query")?,
            query::parse_time(required("start")?)?,
            query::parse_time(required("end")?)?,
            query::parse_step(required("step")?)?,
        )
        .map(|(data, notes)| {
            *annotations = notes;
            data
        }),
        "/api/v1/metadata" => {
            let metadata = engine.metadata(tenant)?;
            let mut result: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            for entry in metadata {
                if param("metric").is_some_and(|name| name != entry.metric_family_name) {
                    continue;
                }
                let kind = match entry.r#type {
                    1 => "counter",
                    2 => "gauge",
                    3 => "histogram",
                    4 => "gaugehistogram",
                    5 => "summary",
                    6 => "info",
                    7 => "stateset",
                    _ => "unknown",
                };
                result
                    .entry(entry.metric_family_name)
                    .or_default()
                    .push(json!({"type":kind,"help":entry.help,"unit":entry.unit}));
            }
            Ok(json!(result).into())
        }
        _ if path == "/api/v1/labels"
            || path == "/api/v1/series"
            || (path.starts_with("/api/v1/label/") && path.ends_with("/values")) =>
        {
            // Without a range, the last day, as VictoriaMetrics does: every
            // series of the store is far past any query limit.
            let end = param("end")
                .map(query::parse_time)
                .transpose()?
                .unwrap_or_else(query::now);
            let start = param("start")
                .map(query::parse_time)
                .transpose()?
                .unwrap_or(Timestamp::milliseconds(
                    end.millis.saturating_sub(LABELS_DEFAULT_RANGE_MS),
                ));
            if start > end {
                return Err(query::Error::Invalid("start is after end"));
            }
            let limits = engine.query_limits();
            let filters: Vec<_> = params
                .iter()
                .filter(|(key, _)| key == "match[]")
                .map(|(_, value)| value.as_str())
                .collect();
            if path == "/api/v1/series" && filters.is_empty() {
                return Err(query::Error::Invalid("series endpoint requires match[]"));
            }
            // Each ingester sends only what the answer uses, each once:
            // every label of every series was hundreds of MB for the hub's
            // metric names (2026-12-07).
            let projection = if path == "/api/v1/series" {
                query::Projection::All
            } else if let Some(name) = path
                .strip_prefix("/api/v1/label/")
                .and_then(|path| path.strip_suffix("/values"))
            {
                query::Projection::Values(name.to_owned())
            } else {
                query::Projection::Names
            };
            let mut rows = BTreeMap::new();
            let mut count = 0usize;
            for source in if filters.is_empty() {
                vec![None]
            } else {
                filters.into_iter().map(Some).collect()
            } {
                let matchers = if let Some(source) = source {
                    let Expr::VectorSelector(vs) = query::parse(source)? else {
                        return Err(query::Error::Invalid(
                            "match[] requires an instant selector",
                        ));
                    };
                    query::selector(&vs)?
                } else {
                    vec![]
                };
                // Only which series have a sample in the range matters, which
                // a store's index answers. Selecting every sample under a
                // 10 000 series / 100 000 point budget refused the Metrics
                // Explorer for any real workspace (2026-12-07).
                let found = engine.label_index(
                    tenant,
                    &matchers,
                    (start, end),
                    &projection,
                    (
                        limits.max_series,
                        limits.max_input_points.saturating_sub(count),
                    ),
                )?;
                count += found.len();
                for labels in found {
                    rows.insert(labels, ());
                }
            }
            if path == "/api/v1/series" {
                return Ok(json!(
                    rows.keys()
                        .map(|labels| labels
                            .iter()
                            .map(|label| (label.name.as_str(), label.value.as_str()))
                            .collect::<BTreeMap<_, _>>())
                        .collect::<Vec<_>>()
                )
                .into());
            }
            let label_name = path
                .strip_prefix("/api/v1/label/")
                .and_then(|path| path.strip_suffix("/values"));
            let mut values = std::collections::BTreeSet::new();
            for labels in rows.keys() {
                for label in labels {
                    if let Some(name) = label_name {
                        if label.name == name {
                            values.insert(label.value.clone());
                        }
                    } else {
                        values.insert(label.name.clone());
                    }
                }
            }
            Ok(json!(values).into())
        }
        _ => Err(query::Error::Invalid("endpoint is not implemented")),
    }
}

/// The range of `/api/v1/labels`, `/label/…/values` and `/series` without
/// `start`.
const LABELS_DEFAULT_RANGE_MS: i64 = 24 * 3600 * 1000;

/// Largest form body `timed` keeps for the slow-query log.
const FORM_LOG_BYTES: usize = 64 << 10;

/// The body of a form-encoded POST read up to `FORM_LOG_BYTES`, with the
/// request rebuilt around it; any other request goes on untouched.
async fn form_body(
    post: bool,
    uri: &axum::http::Uri,
    request: axum::extract::Request,
) -> (axum::extract::Request, Option<String>) {
    let form = post
        && artemis_storage::ops::Kind::of(true, uri.path()) == artemis_storage::ops::Kind::Query
        && request
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("application/x-www-form-urlencoded"))
        && request
            .headers()
            .get(axum::http::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<usize>().ok())
            .is_some_and(|length| length <= FORM_LOG_BYTES);
    if !form {
        return (request, None);
    }
    let (parts, body) = request.into_parts();
    match axum::body::to_bytes(body, FORM_LOG_BYTES).await {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            (
                axum::extract::Request::from_parts(parts, axum::body::Body::from(bytes)),
                Some(text),
            )
        }
        // Content-Length said it fit; a body that did not is refused as
        // the handler would refuse it.
        Err(_) => (
            axum::extract::Request::from_parts(parts, axum::body::Body::empty()),
            None,
        ),
    }
}

/// Times each data request for `artemis_metrics_request_duration_seconds`.
async fn timed(
    axum::extract::State(this): axum::extract::State<Arc<Shared>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let post = request.method() == axum::http::Method::POST;
    let uri = request.uri().clone();
    // A form POST read (Grafana, the ruler, Artemis Insight) carries its query in
    // the body: keep a small one so a slow read can be logged with it.
    let (request, form) = form_body(post, &uri, request).await;
    let started = std::time::Instant::now();
    let mut response = next.run(request).await;
    let every = this.config.cluster.close_every;
    if every > 0 && this.served.fetch_add(1, Ordering::Relaxed) % every == every - 1 {
        response.headers_mut().insert(
            axum::http::header::CONNECTION,
            axum::http::HeaderValue::from_static("close"),
        );
    }
    this.runtime.ops.observe_http(
        post,
        uri.path(),
        form.as_deref().or(uri.query()),
        started.elapsed().as_secs_f64(),
        response.status().as_u16(),
    );
    response
}

/// A select at least this long logs where its time went.
const SLOW_SELECT_SECS: f64 = 3.0;
/// One series per value of the labels `by`, cut to them, holding the
/// newest real samples (at most two, as a VictoriaMetrics querier keeps) of
/// the member whose real sample is newest; a value whose members hold only
/// staleness markers is left out. `group by (by) (last_over_time(x[d]))`
/// reads only whether some member has a real sample in the window, which
/// the newest one answers (`cluster::SelectRequest::group_by`).
fn group_latest(series: Vec<crate::engine::Series>, by: &[String]) -> Vec<crate::engine::Series> {
    let mut groups: std::collections::BTreeMap<
        Vec<artemis_protocol::remote_write::Label>,
        crate::engine::Series,
    > = std::collections::BTreeMap::new();
    for member in series {
        let mut real: Vec<_> = member
            .points
            .iter()
            .filter(|point| !point.value.is_some_and(|value| value.is_stale()))
            .cloned()
            .collect();
        let Some(newest) = real.last().map(|point| point.timestamp) else {
            continue;
        };
        real.drain(..real.len().saturating_sub(2));
        let labels: Vec<_> = member
            .labels
            .into_iter()
            .filter(|label| by.contains(&label.name))
            .collect();
        match groups.get(&labels) {
            Some(kept)
                if kept
                    .points
                    .last()
                    .is_some_and(|point| point.timestamp >= newest) => {}
            _ => {
                groups.insert(
                    labels.clone(),
                    crate::engine::Series {
                        labels,
                        points: real,
                    },
                );
            }
        }
    }
    groups.into_values().collect()
}

/// How long a finished select's answer serves identical selects. Queriers
/// round "now" to shared windows, so the same panel arrives from every
/// querier and Artemis Insight replica at once: 16 slots full of identical 7-day
/// reads kept every other select waiting 6-20 s (2026-12-06).
/// Longest window (ms) a select may read in the light lane.
const LIGHT_SELECT_MS: i64 = 2 * 3_600_000;

const SELECT_SHARE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a finished select over a long window serves identical ones: a
/// select's body carries the querier's aligned times, so an identical one
/// later in the same alignment window asks for the same rows. Each querier
/// pod missed its own cache at another moment of that window and read the
/// same seven days again: 7-day span selects took 60% of the ingesters'
/// read time, every other select waiting ~2.5 s for a slot (2026-12-07).
fn select_share(span_ms: i64) -> std::time::Duration {
    const DAY_MS: i64 = 86_400_000;
    std::time::Duration::from_secs(if span_ms >= 7 * DAY_MS {
        300
    } else if span_ms >= DAY_MS {
        60
    } else {
        SELECT_SHARE.as_secs()
    })
}

/// Bytes of answers kept past SELECT_SHARE for long windows; beyond it the
/// oldest-keyed leave at SELECT_SHARE as before.
const SELECT_SHARE_BYTES: usize = 256 << 20;
/// Largest answer kept past SELECT_SHARE.
const SELECT_SHARE_ANSWER_BYTES: usize = 32 << 20;

/// One select's answer, shared by identical requests (`internal_select`).
struct SelectAnswer {
    done: std::time::Instant,
    /// How long it serves identical selects (`select_share`).
    share: std::time::Duration,
    result: Result<Bytes, (StatusCode, &'static str)>,
}

type SelectFlights = BTreeMap<(String, Bytes), Arc<tokio::sync::OnceCell<Arc<SelectAnswer>>>>;

/// A querier's select (`cluster::Querier`): this store's rows for the
/// matchers, as protobuf `cluster::Selected`. Identical selects (same
/// tenant and body) in flight or answered within SELECT_SHARE take one
/// read's answer.
async fn internal_select(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let tenant = match authorized(&shared, &headers, false) {
        Ok(tenant) => tenant.to_owned(),
        Err((status, message)) => return failure(status, message),
    };
    let cell = {
        let mut flights = shared
            .select_flights
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut long_bytes = 0;
        flights.retain(|_, cell| {
            cell.get().is_none_or(|answer| {
                let elapsed = answer.done.elapsed();
                if elapsed < SELECT_SHARE {
                    return true;
                }
                let size = answer.result.as_ref().map_or(0, Bytes::len);
                if elapsed < answer.share
                    && size <= SELECT_SHARE_ANSWER_BYTES
                    && long_bytes + size <= SELECT_SHARE_BYTES
                {
                    long_bytes += size;
                    return true;
                }
                false
            })
        });
        flights
            .entry((tenant.clone(), body.clone()))
            .or_insert_with(|| Arc::new(tokio::sync::OnceCell::new()))
            .clone()
    };
    let mut ran = false;
    let answer = cell
        .get_or_init(|| {
            ran = true;
            async {
                let share = serde_json::from_slice::<crate::cluster::SelectRequest>(&body)
                    .map_or(SELECT_SHARE, |request| {
                        select_share(request.end.0.saturating_sub(request.start.0))
                    });
                let result = run_select(shared.clone(), tenant, body).await;
                Arc::new(SelectAnswer {
                    // Refusals and failures are not kept past SELECT_SHARE.
                    share: if result.is_ok() { share } else { SELECT_SHARE },
                    result,
                    done: std::time::Instant::now(),
                })
            }
        })
        .await
        .clone();
    if !ran {
        shared.shared_selects.fetch_add(1, Ordering::Relaxed);
    }
    match &answer.result {
        Ok(bytes) => (
            [(header::CONTENT_TYPE, artemis_protocol::PROTOBUF)],
            bytes.clone(),
        )
            .into_response(),
        Err((status, message)) => failure(*status, message),
    }
}

/// Reads one select: protobuf `cluster::Selected`, or a status and reason.
async fn run_select(
    shared: Arc<Shared>,
    tenant: String,
    body: Bytes,
) -> Result<Bytes, (StatusCode, &'static str)> {
    let Ok(request) = serde_json::from_slice::<crate::cluster::SelectRequest>(&body) else {
        return Err((StatusCode::BAD_REQUEST, "malformed select request"));
    };
    let cut = request.cut();
    let received = std::time::Instant::now();
    let span_secs = request.end.0.saturating_sub(request.start.0);
    let matchers = match crate::cluster::matchers_of(request.matchers) {
        Ok(matchers) => matchers,
        Err(message) => return Err((StatusCode::BAD_REQUEST, message)),
    };
    // Short windows read in their own lane: at the quarter-hour bursts 282
    // of 404 slow selects read under 0.2 s and waited ~5.7 s behind 24 h
    // and 7 d reads for one of 16 slots (2026-12-07).
    let lane = if span_secs <= LIGHT_SELECT_MS {
        &shared.light_selects
    } else {
        &shared.selects
    };
    let free = lane
        .as_ref()
        .map_or(0, |selects| selects.available_permits());
    let parsed = received.elapsed();
    let permit = match (lane, &shared.selects) {
        // A short select takes a free slot of either lane, the first that
        // frees otherwise: at 06:43 the light lane held 87 selects ~4 s
        // while long-window slots stood free (2026-12-07). Long selects
        // keep to their own lane, so short ones never wait behind them.
        (Some(light), Some(heavy)) if span_secs <= LIGHT_SELECT_MS => {
            let taken = light
                .clone()
                .try_acquire_owned()
                .or_else(|_| heavy.clone().try_acquire_owned());
            match taken {
                Ok(permit) => Some(permit),
                Err(_) => {
                    let permit = tokio::select! {
                        permit = light.clone().acquire_owned() => permit,
                        permit = heavy.clone().acquire_owned() => permit,
                    };
                    match permit {
                        Ok(permit) => Some(permit),
                        Err(_) => {
                            return Err((StatusCode::SERVICE_UNAVAILABLE, "selects closed"));
                        }
                    }
                }
            }
        }
        (Some(selects), _) => match selects.clone().acquire_owned().await {
            Ok(permit) => Some(permit),
            Err(_) => return Err((StatusCode::SERVICE_UNAVAILABLE, "selects closed")),
        },
        (None, _) => None,
    };
    let state = shared.clone();
    let waited = received.elapsed();
    let asked = (request.max_series, request.max_points);
    let described = matchers
        .iter()
        .map(|matcher| match matcher {
            crate::engine::Matcher::Equal(name, value) => format!("{name}={value:?}"),
            crate::engine::Matcher::NotEqual(name, value) => format!("{name}!={value:?}"),
            crate::engine::Matcher::Regex(name, regex, false) => {
                format!("{name}=~{:?}", regex.as_str())
            }
            crate::engine::Matcher::Regex(name, regex, true) => {
                format!("{name}!~{:?}", regex.as_str())
            }
        })
        .collect::<Vec<_>>()
        .join(",");
    if request.labels_only {
        let state = shared.clone();
        let described_labels = described.clone();
        let answer = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let began = std::time::Instant::now();
            let start = crate::cluster::time_of(request.start);
            let end = crate::cluster::time_of(request.end);
            let found = state
                .engine
                .read()
                .map_err(|_| EngineError::Unavailable("metrics state"))?
                .label_index(
                    &tenant,
                    &matchers,
                    (start, end),
                    request
                        .projection
                        .as_ref()
                        .unwrap_or(&crate::query::Projection::All),
                    (request.max_series, request.max_points),
                )?;
            // Label lookups hold select slots too: log them as selects are.
            if received.elapsed().as_secs_f64() >= SLOW_SELECT_SECS {
                tracing::warn!(
                    waited_secs = waited.as_secs_f64(),
                    free_slots = free,
                    read_secs = began.elapsed().as_secs_f64(),
                    window_secs = span_secs,
                    series = found.len(),
                    matchers = %described_labels,
                    "slow label select"
                );
            }
            Ok::<_, EngineError>(
                found
                    .into_iter()
                    .map(|labels| crate::engine::Series {
                        labels,
                        points: Vec::new(),
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .await;
        return match answer {
            Ok(Ok(series)) => Ok(Bytes::from(
                crate::cluster::Selected { series }.encode_to_vec(),
            )),
            Ok(Err(EngineError::Limit(_) | EngineError::Invalid(_))) => Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "query exceeds storage limits",
            )),
            Ok(Err(EngineError::Tenant)) => Err((StatusCode::FORBIDDEN, "unknown tenant")),
            _ => Err((StatusCode::SERVICE_UNAVAILABLE, "series read failed")),
        };
    }
    let answer = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let began = std::time::Instant::now();
        let start = crate::cluster::time_of(request.start);
        let end = crate::cluster::time_of(request.end);
        // Blocks are read after the lock is dropped: a select that takes
        // seconds would otherwise hold back the writes waiting for the
        // lock, and every select queued behind them.
        let selection = state
            .engine
            .read()
            .map_err(|_| EngineError::Unavailable("metrics state"))?
            .prepare_select(
                &tenant,
                &matchers,
                (start, end),
                request.first.map(crate::cluster::time_of),
                (request.max_series, request.max_points),
                cut,
            )?;
        let prepared = began.elapsed();
        let series = selection.run().map(|series| match &request.group_by {
            Some(by) => group_latest(series, by),
            None => series,
        });
        // Where a slow select's time went (2026-12-06: selects took ~6 s
        // with the CPU idle; waiting for a slot, the state lock or reading
        // blocks?).
        let total = received.elapsed();
        if total.as_secs_f64() >= SLOW_SELECT_SECS {
            tracing::warn!(
                waited_secs = waited.as_secs_f64(),
                matchers_secs = parsed.as_secs_f64(),
                free_slots = free,
                queued_secs = began.duration_since(received).saturating_sub(waited).as_secs_f64(),
                prepare_secs = prepared.as_secs_f64(),
                read_secs = (began.elapsed() - prepared).as_secs_f64(),
                window_secs = span_secs,
                series = series.as_ref().map_or(0, Vec::len),
                matchers = %matchers
                    .iter()
                    .map(|matcher| match matcher {
                        crate::engine::Matcher::Equal(name, value) => format!("{name}={value:?}"),
                        crate::engine::Matcher::NotEqual(name, value) => format!("{name}!={value:?}"),
                        crate::engine::Matcher::Regex(name, regex, false) => format!("{name}=~{:?}", regex.as_str()),
                        crate::engine::Matcher::Regex(name, regex, true) => format!("{name}!~{:?}", regex.as_str()),
                    })
                    .collect::<Vec<_>>()
                    .join(","),
                "slow select"
            );
        }
        series
    })
    .await;
    match answer {
        Ok(Ok(series)) => Ok(Bytes::from(
            crate::cluster::Selected { series }.encode_to_vec(),
        )),
        Ok(Err(EngineError::Limit(reason))) => {
            // Which budget a refused select hit: the querier's answer says
            // only "exceeds storage limits" (APM [7d] reads, 2026-12-06).
            tracing::warn!(
                reason,
                window_secs = span_secs,
                max_series = asked.0,
                max_points = asked.1,
                matchers = %described,
                "select refused at a limit"
            );
            Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "query exceeds storage limits",
            ))
        }
        Ok(Err(EngineError::Invalid(_))) => Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "query exceeds storage limits",
        )),
        Ok(Err(EngineError::Tenant)) => Err((StatusCode::FORBIDDEN, "unknown tenant")),
        _ => Err((StatusCode::SERVICE_UNAVAILABLE, "select failed")),
    }
}

/// A querier's metadata read: this store's metadata as a protobuf
/// `WriteRequest` with only `metadata` set.
async fn internal_metadata(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let tenant = match authorized(&shared, &headers, false) {
        Ok(tenant) => tenant.to_owned(),
        Err((status, message)) => return failure(status, message),
    };
    let state = shared.clone();
    let answer = tokio::task::spawn_blocking(move || {
        let engine = state
            .engine
            .read()
            .map_err(|_| EngineError::Unavailable("metrics state"))?;
        engine.metadata(&tenant)
    })
    .await;
    match answer {
        Ok(Ok(metadata)) => (
            [(header::CONTENT_TYPE, artemis_protocol::PROTOBUF)],
            remote_write::WriteRequest {
                timeseries: vec![],
                metadata,
            }
            .encode_to_vec(),
        )
            .into_response(),
        _ => failure(StatusCode::SERVICE_UNAVAILABLE, "metadata failed"),
    }
}

#[cfg(test)]
mod queue_tests {
    use std::{sync::atomic::Ordering, time::Duration};

    use super::{QueryQueue, long_query};

    #[tokio::test]
    async fn long_queries_leave_a_turn_and_a_dropped_wait_leaves_the_queue() {
        let queue = QueryQueue::new(2);
        let long = queue.turn(true).await;
        assert!(long.is_some());
        let wait = Duration::from_millis(20);
        assert!(tokio::time::timeout(wait, queue.turn(true)).await.is_err());
        assert_eq!(queue.waiting.load(Ordering::Relaxed), 0);
        let short = tokio::time::timeout(wait, queue.turn(false)).await;
        assert!(short.is_ok());
        assert!(tokio::time::timeout(wait, queue.turn(false)).await.is_err());
        drop(long);
        assert!(tokio::time::timeout(wait, queue.turn(true)).await.is_ok());
    }

    #[test]
    fn a_query_is_long_by_its_window_and_its_range() {
        let range = "/api/v1/query_range";
        assert!(!long_query("/api/v1/query", "query=rate(a[5m])", None));
        assert!(long_query("/api/v1/query", "query=rate(a[7d])", None));
        assert!(long_query("/api/v1/query", "", Some(b"query=rate(a[7d])")));
        assert!(!long_query(range, "query=a&start=0&end=3600&step=60", None));
        assert!(long_query(range, "query=a&start=0&end=86400&step=60", None));
        assert!(!long_query("/api/v1/labels", "", None));
        assert!(!long_query("/api/v1/query", "query=rate(", None));
        // What the parser itself cannot take is refused later, not a panic here.
        let huge = "query=up offset 1e999";
        assert!(!long_query("/api/v1/query", huge, None));
        let params = vec![("query".to_owned(), "up offset 1e999".to_owned())];
        assert_eq!(super::widened_align("/api/v1/query", &params, 15), 15);
    }
}

#[cfg(test)]
mod align_tests {
    use super::align_times;

    fn param<'a>(params: &'a [(String, String)], name: &str) -> &'a str {
        &params.iter().find(|(key, _)| key == name).unwrap().1
    }

    #[test]
    fn aligned_queries_round_their_times_down_and_share_a_window() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let mut instant = vec![
            ("query".into(), "up".into()),
            ("time".into(), format!("{}.25", now - 7)),
        ];
        assert!(align_times("/api/v1/query", &mut instant, 15).is_some());
        assert_eq!(
            param(&instant, "time"),
            ((now - 7).div_euclid(15) * 15).to_string()
        );

        let mut bare = vec![("query".into(), "up".into())];
        assert!(align_times("/api/v1/query", &mut bare, 15).is_some());
        assert_eq!(param(&bare, "time").parse::<i64>().unwrap() % 15, 0);

        let mut range = vec![
            ("query".into(), "up".into()),
            ("start".into(), (now - 3601).to_string()),
            ("end".into(), (now - 1).to_string()),
            ("step".into(), "60".into()),
        ];
        assert!(align_times("/api/v1/query_range", &mut range, 15).is_some());
        assert_eq!(
            param(&range, "start"),
            ((now - 3601).div_euclid(15) * 15).to_string()
        );
        assert_eq!(
            param(&range, "end"),
            ((now - 1).div_euclid(15) * 15).to_string()
        );
        assert_eq!(param(&range, "step"), "60");
    }

    #[test]
    fn other_paths_future_times_and_bad_times_are_left_alone() {
        let mut series = vec![("match[]".into(), "up".into())];
        assert!(align_times("/api/v1/series", &mut series, 15).is_none());
        let mut future = vec![
            ("query".into(), "up".into()),
            ("time".into(), "99999999999".into()),
        ];
        assert!(align_times("/api/v1/query", &mut future, 15).is_none());
        assert_eq!(param(&future, "time"), "99999999999");
        let mut bad = vec![
            ("query".into(), "up".into()),
            ("time".into(), "soon".into()),
        ];
        assert!(align_times("/api/v1/query", &mut bad, 15).is_none());
        assert_eq!(param(&bad, "time"), "soon");
    }
}

#[cfg(test)]
mod widened_align_tests {
    use super::{MAX_ALIGN_SECONDS, SELECT_SHARE, select_share, widened_align};

    #[test]
    fn long_window_selects_are_shared_longer() {
        let day = 86_400_000;
        assert_eq!(select_share(3_600_000), SELECT_SHARE);
        assert_eq!(select_share(day - 1), SELECT_SHARE);
        assert_eq!(select_share(day).as_secs(), 60);
        assert_eq!(select_share(7 * day + 300_000).as_secs(), 300);
        assert_eq!(select_share(-5), SELECT_SHARE);
    }

    fn params(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect()
    }

    #[test]
    fn long_windows_round_wider_than_the_client_asked() {
        let instant = |query: &str| {
            widened_align(
                "/api/v1/query",
                &params(&[("query", query), ("time", "1700000000")]),
                15,
            )
        };
        assert_eq!(instant("up"), 15);
        assert_eq!(instant("rate(x[5m])"), 15);
        assert_eq!(instant("sum by (a) (increase(x[1d]))"), 60);
        assert_eq!(
            instant("group by (v) (max_over_time(x{a=\"b\"}[7d])) or on() vector(0)"),
            MAX_ALIGN_SECONDS
        );
        // Nested subquery windows add up.
        assert_eq!(
            instant("max_over_time(rate(x[1h])[167h:5m])"),
            MAX_ALIGN_SECONDS
        );
        assert_eq!(instant("not promql ("), 15);
        // A range query's own span counts too.
        let range = widened_align(
            "/api/v1/query_range",
            &params(&[
                ("query", "rate(x[5m])"),
                ("start", "1700000000"),
                ("end", "1700604800"),
            ]),
            15,
        );
        assert_eq!(range, MAX_ALIGN_SECONDS);
        // A range query rounds to its step, up to the longest alignment.
        let stepped = |step: &str| {
            widened_align(
                "/api/v1/query_range",
                &params(&[
                    ("query", "rate(x[5m])"),
                    ("start", "1700000000"),
                    ("end", "1700003600"),
                    ("step", step),
                ]),
                15,
            )
        };
        assert_eq!(stepped("60"), 60);
        assert_eq!(stepped("1m"), 60);
        assert_eq!(stepped("900"), MAX_ALIGN_SECONDS);
        assert_eq!(stepped("5"), 15);
        assert_eq!(stepped("nonsense"), 15);
        // Never narrower than the client allowed.
        assert_eq!(
            widened_align("/api/v1/query", &params(&[("query", "up")]), 120),
            120
        );
    }
}

#[cfg(test)]
mod group_latest_tests {
    use super::group_latest;
    use crate::engine::{Point, STALE_NAN_BITS, Series, Timestamp, Value};
    use artemis_protocol::remote_write::Label;

    fn series(pairs: &[(&str, &str)], points: &[(i64, f64)]) -> Series {
        Series {
            labels: pairs
                .iter()
                .map(|(name, value)| Label {
                    name: (*name).into(),
                    value: (*value).into(),
                })
                .collect(),
            points: points
                .iter()
                .map(|(t, v)| {
                    Point::new(Timestamp::milliseconds(*t), Value::FloatBits(v.to_bits()))
                })
                .collect(),
        }
    }

    #[test]
    fn groups_keep_the_member_with_the_newest_real_sample() {
        let stale = f64::from_bits(STALE_NAN_BITS);
        let found = group_latest(
            vec![
                series(
                    &[("__name__", "x"), ("job", "a"), ("pod", "1")],
                    &[(1, 1.0), (2, 2.0)],
                ),
                series(
                    &[("__name__", "x"), ("job", "a"), ("pod", "2")],
                    &[(3, 3.0), (4, stale)],
                ),
                series(
                    &[("__name__", "x"), ("job", "b"), ("pod", "3")],
                    &[(5, stale)],
                ),
                series(
                    &[("__name__", "x"), ("job", "c"), ("pod", "4")],
                    &[(1, 1.0), (2, 2.0), (3, 3.0)],
                ),
            ],
            &["job".to_string()],
        );
        let shown: Vec<(String, Vec<i64>)> = found
            .iter()
            .map(|s| {
                (
                    s.labels
                        .iter()
                        .map(|l| format!("{}={}", l.name, l.value))
                        .collect(),
                    s.points
                        .iter()
                        .map(|p| p.timestamp.unwrap().millis)
                        .collect(),
                )
            })
            .collect();
        // job=b holds only a staleness marker: no group. job=a keeps pod 2's
        // real sample (3), the newest; job=c its two newest.
        assert_eq!(
            shown,
            vec![
                ("job=a".to_string(), vec![3]),
                ("job=c".to_string(), vec![2, 3])
            ]
        );
    }
}
