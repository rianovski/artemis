use std::{
    collections::BTreeMap,
    io::Write,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use artemis_auth::Keyring;
use artemis_storage::settings::{GuardError, Runtime, UpdateError};
use axum::{
    Router,
    body::{Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};
use flate2::{Compression, write::GzEncoder};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::{
    config::Config,
    engine::{self, Engine, Label, MAX_BATCH_BYTES, ProfileData},
    query::{self, Range, Selection, Selector, StackValue},
    rpc, wire,
};

const FUTURE_SKEW_NS: i64 = 300_000_000_000;
const QUERY_REQUEST_BYTES: usize = 32 << 10;
const MAX_RESPONSE_BYTES: usize = 16 << 20;
pub(crate) type Result<T> = std::result::Result<T, Error>;

/// Request bodies received at once.
const MAX_UPLOADS: usize = 256;

#[derive(Clone, Debug)]
pub(crate) struct Error {
    pub(crate) status: StatusCode,
    code: &'static str,
    message: &'static str,
}

impl Error {
    pub(crate) fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
        }
    }

    pub(crate) fn invalid(message: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_argument", message)
    }

    pub(crate) fn limit(message: &'static str) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, "resource_exhausted", message)
    }

    fn unavailable() -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "profile storage unavailable",
        )
    }

    fn not_found() -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "profile or route not found",
        )
    }
}

impl From<engine::Error> for Error {
    fn from(error: engine::Error) -> Self {
        match error {
            engine::Error::Invalid(message) => Self::invalid(message),
            engine::Error::Limit(message) => Self::limit(message),
            engine::Error::Tenant => Self::not_found(),
            engine::Error::Storage(_) => Self::unavailable(),
        }
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (
            self.status,
            axum::Json(json!({"code":self.code,"message":self.message})),
        )
            .into_response()
    }
}

#[derive(Clone)]
pub struct Profiles(Arc<Shared>);

/// A push waiting for the next group commit.
struct Waiting {
    tenant: String,
    rows: Vec<ProfileData>,
    reply: std::sync::mpsc::SyncSender<Result<usize>>,
}

struct Shared {
    engine: Mutex<Engine>,
    /// Pushes queued for whoever next holds the engine lock.
    waiting: Mutex<Vec<Waiting>>,
    config: Config,
    keys: Keyring,
    global: Arc<Semaphore>,
    tenants: BTreeMap<String, Arc<Semaphore>>,
    /// Request bodies being received (bounds their memory).
    uploads: Arc<Semaphore>,
    fallback: reqwest::Client,
    fallback_reads: AtomicU64,
    healthy: AtomicBool,
    draining: AtomicBool,
    stored: AtomicU64,
    rejected: AtomicU64,
    /// Rejected requests by status and message (both static, so the set is bounded).
    rejections: Mutex<BTreeMap<(u16, &'static str), u64>>,
    /// Retention and disk guard, changeable while running.
    runtime: Runtime,
    /// `[cluster]` role distributor: pushes go to the ingesters.
    distributor: Option<Arc<crate::cluster::Distributor>>,
    /// `[cluster]` role querier: reads come from the ingesters.
    querier: Option<Arc<crate::cluster::Querier>>,
    /// `[cluster]` role ingester with its ring and `replicated_since_ms`:
    /// reads carrying `x-artemis-live` answer only its share.
    ring: Option<(Arc<artemis_cluster::ring::Ring>, u64)>,
}

struct Admission {
    tenant: String,
    _global: OwnedSemaphorePermit,
    _tenant: OwnedSemaphorePermit,
}

impl Profiles {
    pub fn open(config: Config) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        config.validate()?;
        let keys = Keyring::new(&config.credentials)?;
        let tenants = config.tenants();
        let mut engine = Engine::open(&config.data_dir, &tenants, config.limits())?;
        let runtime = Runtime::open(
            &config.data_dir,
            config.retention_secs,
            config.admin_verifier()?,
        )?;
        let floor = retention_floor(runtime.get().retention_secs)?;
        if floor > engine.floor() {
            engine.retain_from(floor)?;
        }
        let distributor = match config.cluster.role {
            crate::cluster::Role::Distributor => Some(Arc::new(
                crate::cluster::Distributor::open(&config.cluster)
                    .map_err(|e| format!("cluster distributor: {e}"))?,
            )),
            _ => None,
        };
        let querier = match config.cluster.role {
            crate::cluster::Role::Querier => Some(Arc::new(
                crate::cluster::Querier::open(&config.cluster)
                    .map_err(|e| format!("cluster querier: {e}"))?,
            )),
            _ => None,
        };
        let ring = match config.cluster.role {
            crate::cluster::Role::Ingester if !config.cluster.ingesters.is_empty() => Some((
                Arc::new(
                    artemis_cluster::ring::Ring::new(
                        &config.cluster.ingesters,
                        config.cluster.replication,
                    )
                    .map_err(|e| format!("cluster ingester ring: {e}"))?,
                ),
                config.cluster.replicated_since_ms,
            )),
            _ => None,
        };
        Ok(Self(Arc::new(Shared {
            distributor,
            querier,
            ring,
            engine: Mutex::new(engine),
            waiting: Mutex::new(Vec::new()),
            keys,
            global: Arc::new(Semaphore::new(config.max_inflight_requests)),
            uploads: Arc::new(Semaphore::new(MAX_UPLOADS)),
            fallback: reqwest::Client::new(),
            fallback_reads: AtomicU64::new(0),
            tenants: tenants
                .into_iter()
                .map(|name| (name, Arc::new(Semaphore::new(config.max_tenant_requests))))
                .collect(),
            config,
            healthy: AtomicBool::new(true),
            draining: AtomicBool::new(false),
            stored: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            rejections: Mutex::new(BTreeMap::new()),
            runtime,
        })))
    }

    /// Starts the distributor's senders; call inside the runtime.
    pub fn start_cluster(&self) {
        if let Some(distributor) = &self.0.distributor {
            distributor.start();
        }
    }

    pub(crate) fn distributor(&self) -> Option<&crate::cluster::Distributor> {
        self.0.distributor.as_deref()
    }

    pub fn data_router(&self) -> Router {
        Router::new()
            .fallback(data)
            .layer(axum::middleware::from_fn_with_state(self.clone(), timed))
            .with_state(self.clone())
    }

    pub fn admin_router(&self) -> Router {
        Router::new()
            .route("/healthz", get(|| async { "ok\n" }))
            .route("/readyz", get(ready))
            .route("/metrics", get(metrics))
            .route("/settings", get(settings).put(update_settings))
            .route("/snapshots", get(snapshots).post(snapshots))
            .route("/snapshots/{name}", axum::routing::delete(snapshots))
            .with_state(self.clone())
    }

    fn available(&self) -> bool {
        self.0.healthy.load(Ordering::Acquire) && !self.0.draining.load(Ordering::Acquire)
    }

    pub fn begin_shutdown(&self) {
        self.0.draining.store(true, Ordering::Release);
    }

    pub async fn wait_for_drain(&self) {
        let _ = self
            .0
            .global
            .acquire_many(self.0.config.max_inflight_requests as u32)
            .await;
    }

    /// One maintenance pass, counted in `/metrics`.
    pub async fn maintenance(&self) -> std::result::Result<(), &'static str> {
        let result = self.maintain().await;
        self.0.runtime.ops.maintenance_done(result.is_ok());
        result
    }

    async fn maintain(&self) -> std::result::Result<(), &'static str> {
        let service = self.clone();
        tokio::task::spawn_blocking(move || {
            let floor = retention_floor(service.0.runtime.get().retention_secs)
                .map_err(|_| "profile retention clock")?;
            let now = now_ns().map_err(|_| "profile retention clock")?;
            let mut engine = service.engine().map_err(|_| "profile storage lock")?;
            if floor > engine.floor() {
                engine.retain_from(floor).map_err(|error| {
                    service.storage_error(&error);
                    "profile checkpoint failed"
                })?;
            }
            let current = i128::from(engine.floor());
            let guarded = service
                .0
                .runtime
                .guard((current, i128::from(now)), |raised| {
                    let raised = i64::try_from(raised).unwrap_or(i64::MAX);
                    if raised > engine.floor() {
                        engine.retain_from(raised)?;
                    }
                    Ok(())
                });
            match guarded {
                Ok(Some(raised)) => tracing::warn!(
                    floor_ns = %raised,
                    "disk guard dropped profiles older than the retention"
                ),
                Ok(None) => {}
                Err(GuardError::Io(error)) => {
                    tracing::warn!(%error, "disk guard could not read disk use");
                }
                Err(GuardError::Raise(error)) => {
                    service.storage_error(&error);
                    return Err("profile disk guard checkpoint failed");
                }
            }
            let job = engine.compaction();
            drop(engine);
            // One merge a pass, written without the engine's lock.
            if let Some(job) = job {
                let path = job.run().map_err(|error| {
                    service.storage_error(&error);
                    "profile block merge failed"
                })?;
                service
                    .engine()
                    .map_err(|_| "profile storage lock")?
                    .finish_compaction(job, &path)
                    .map_err(|error| {
                        service.storage_error(&error);
                        "profile block merge failed"
                    })?;
            }
            Ok(())
        })
        .await
        .map_err(|_| "profile retention task failed")?
    }

    pub(crate) fn engine(&self) -> Result<MutexGuard<'_, Engine>> {
        let guard = self.0.engine.lock().map_err(|_| {
            self.0.healthy.store(false, Ordering::Release);
            Error::unavailable()
        })?;
        if guard.is_poisoned() {
            self.0.healthy.store(false, Ordering::Release);
            return Err(Error::unavailable());
        }
        Ok(guard)
    }

    pub(crate) fn ingest(&self, tenant: &str, rows: Vec<ProfileData>) -> Result<usize> {
        let latest = now_ns()
            .map_err(|_| Error::unavailable())?
            .saturating_add(FUTURE_SKEW_NS);
        // Group commit: queue the push, then whoever holds the engine lock
        // writes every queued push with one journal sync. A push another
        // holder already wrote finds the queue empty and only reads its reply.
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        self.0
            .waiting
            .lock()
            .map_err(|_| Error::unavailable())?
            .push(Waiting {
                tenant: tenant.into(),
                rows,
                reply,
            });
        {
            let engine = self.engine();
            let batch =
                std::mem::take(&mut *self.0.waiting.lock().map_err(|_| Error::unavailable())?);
            match engine {
                Ok(mut engine) => {
                    let (replies, requests): (Vec<_>, Vec<_>) = batch
                        .into_iter()
                        .map(|waiting| (waiting.reply, (waiting.tenant, waiting.rows)))
                        .unzip();
                    let results = engine.ingest_many(requests, latest);
                    drop(engine);
                    for (reply, result) in replies.into_iter().zip(results) {
                        let result = result.map_err(|error| {
                            self.storage_error(&error);
                            Error::from(error)
                        });
                        if let Ok(inserted) = result {
                            self.0.stored.fetch_add(inserted as u64, Ordering::Relaxed);
                        }
                        let _ = reply.send(result);
                    }
                }
                Err(error) => {
                    for waiting in batch {
                        let _ = waiting.reply.send(Err(error.clone()));
                    }
                }
            }
        }
        answer.recv().map_err(|_| Error::unavailable())?
    }

    fn storage_error(&self, error: &engine::Error) {
        if matches!(error, engine::Error::Storage(_)) {
            self.0.healthy.store(false, Ordering::Release);
            tracing::error!("profile storage failed");
        }
    }

    /// Counts a rejected request by status and message, and logs it the
    /// 1st, 2nd, 4th, 8th… time, so a flood of the same rejection stays
    /// visible without one log line per request.
    fn record_rejection(&self, error: &Error) {
        let count = {
            let mut reasons = self
                .0
                .rejections
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let count = reasons
                .entry((error.status.as_u16(), error.message))
                .or_default();
            *count += 1;
            *count
        };
        if count.is_power_of_two() {
            tracing::warn!(
                status = error.status.as_u16(),
                reason = error.message,
                count,
                "profile request rejected"
            );
        }
    }

    fn rejections(&self) -> MutexGuard<'_, BTreeMap<(u16, &'static str), u64>> {
        self.0
            .rejections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Checks the credential and returns the tenant; takes no permit, so a
    /// slow upload does not hold a work slot while its body arrives.
    fn authorize(&self, headers: &HeaderMap, write: bool) -> Result<String> {
        if !self.available() {
            return Err(Error::unavailable());
        }
        let (tenant, access) = one_header(headers, "authorization")
            .ok()
            .flatten()
            .and_then(|value| self.0.keys.authenticate(value))
            .ok_or(Error::new(
                StatusCode::UNAUTHORIZED,
                "unauthenticated",
                "valid bearer credential required",
            ))?;
        if headers.contains_key("x-artemis-tenant")
            || one_header(headers, "x-scope-orgid")
                .map_or(true, |scope| scope.is_some_and(|scope| scope != tenant))
            || (write && !access.can_write())
            || (!write && !access.can_read())
        {
            return Err(Error::new(
                StatusCode::FORBIDDEN,
                "permission_denied",
                "profile operation not allowed",
            ));
        }
        Ok(tenant.into())
    }

    /// Takes the tenant and global work permits, after the body is read.
    fn admit(&self, tenant: &str) -> Result<Admission> {
        let local = self.0.tenants[tenant]
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::limit("tenant profile request concurrency"))?;
        let global = self
            .0
            .global
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::limit("global profile request concurrency"))?;
        Ok(Admission {
            tenant: tenant.into(),
            _global: global,
            _tenant: local,
        })
    }
}

fn now_ns() -> std::result::Result<i64, &'static str> {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "clock before Unix epoch")?;
    i64::try_from(time.as_nanos()).map_err(|_| "clock exceeds supported range")
}

pub fn retention_floor(seconds: u64) -> std::result::Result<i64, &'static str> {
    let retention = i64::try_from(Duration::from_secs(seconds).as_nanos())
        .map_err(|_| "retention exceeds supported range")?;
    Ok(now_ns()?.saturating_sub(retention).max(0))
}

pub(crate) fn one_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>> {
    let values = headers.get_all(name);
    let mut values = values.iter();
    let value = values
        .next()
        .map(|value| value.to_str().map_err(|_| Error::invalid("invalid header")))
        .transpose()?;
    if values.next().is_some() {
        return Err(Error::invalid("duplicate header"));
    }
    Ok(value)
}

fn content_type(headers: &HeaderMap) -> Result<&str> {
    Ok(one_header(headers, "content-type")?
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim())
}

enum Route<'a> {
    Upload,
    List,
    Download(&'a str),
    Query,
    Compare,
    Rpc(rpc::Method),
}

impl<'a> Route<'a> {
    fn parse(method: &Method, path: &'a str) -> Result<Self> {
        match (method, path) {
            (&Method::POST, "/api/v1/profiles") => Ok(Self::Upload),
            (&Method::GET, "/api/v1/profiles") => Ok(Self::List),
            (&Method::POST, "/api/v1/profiles/query") => Ok(Self::Query),
            (&Method::POST, "/api/v1/profiles/compare") => Ok(Self::Compare),
            (&Method::POST, path) if rpc::Method::from_path(path).is_some() => {
                Ok(Self::Rpc(rpc::Method::from_path(path).expect("known RPC")))
            }
            (&Method::GET, path) if path.starts_with("/api/v1/profiles/") => {
                Ok(Self::Download(&path["/api/v1/profiles/".len()..]))
            }
            _ => Err(Error::not_found()),
        }
    }

    fn write(&self) -> bool {
        matches!(self, Self::Upload | Self::Rpc(rpc::Method::Push))
    }

    fn limit(&self) -> usize {
        match self {
            Self::Upload | Self::Rpc(rpc::Method::Push) => MAX_BATCH_BYTES,
            Self::List | Self::Download(_) => 0,
            _ => QUERY_REQUEST_BYTES,
        }
    }
}

async fn data(State(service): State<Profiles>, request: Request) -> Response {
    let result = handle(&service, request).await;
    if let Err(error) = &result {
        service.0.rejected.fetch_add(1, Ordering::Relaxed);
        service.record_rejection(error);
    }
    result.into_response()
}

/// `[history_fallback]`: a querier RPC reaching before this store's history
/// is answered by the legacy Pyroscope, body and Connect headers as sent.
async fn history_fallback(
    service: &Profiles,
    method: rpc::Method,
    headers: &HeaderMap,
    path: &str,
    body: &Bytes,
) -> Option<Response> {
    let fallback = &service.0.config.history_fallback;
    let url = fallback.url.as_deref()?;
    if headers
        .get("content-encoding")
        .is_some_and(|value| value != "identity")
    {
        return None;
    }
    let content_type = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
    let start = rpc::request_start(method, content_type, body)?;
    if start >= fallback.history_start.saturating_mul(1_000) {
        return None;
    }
    service.0.fallback_reads.fetch_add(1, Ordering::Relaxed);
    let mut request = service
        .0
        .fallback
        .post(format!("{}{path}", url.trim_end_matches('/')))
        .timeout(Duration::from_millis(fallback.timeout_ms))
        .header(header::CONTENT_TYPE, content_type)
        .body(body.clone());
    if let Some(version) = headers.get("connect-protocol-version") {
        request = request.header("connect-protocol-version", version.as_bytes());
    }
    let error = |message: &'static str| {
        Error::new(StatusCode::BAD_GATEWAY, "unavailable", message).into_response()
    };
    let Ok(answer) = request.send().await else {
        return Some(error("history fallback unreachable"));
    };
    let status = StatusCode::from_u16(answer.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let kind = answer
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| header::HeaderValue::from_bytes(value.as_bytes()).ok())
        .unwrap_or(header::HeaderValue::from_static("application/json"));
    match answer.bytes().await {
        Ok(bytes) if bytes.len() <= 64 << 20 => {
            Some((status, [(header::CONTENT_TYPE, kind)], bytes).into_response())
        }
        _ => Some(error("history fallback response unreadable or over 64 MiB")),
    }
}

async fn handle(service: &Profiles, request: Request) -> Result<Response> {
    let route = Route::parse(request.method(), request.uri().path())?;
    let tenant = service.authorize(request.headers(), route.write())?;
    let limit = route.limit();
    let rpc_method = match route {
        Route::Rpc(method) => Some(method),
        _ => None,
    };
    let writes = route.write();
    if request
        .uri()
        .query()
        .is_some_and(|query| query.len() > 8192)
    {
        return Err(Error::invalid("query parameters exceed byte limit"));
    }
    let (parts, body) = request.into_parts();
    // Bodies arrive under a wide upload bound; the narrow work permits are
    // taken once the body is here. The hub's gateway mirrors agents' pushes
    // as they stream in, so permits held during the upload gave ~25 % 429
    // at a few dozen pushes a second while the store sat idle.
    let _upload = service
        .0
        .uploads
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::limit("profile upload concurrency"))?;
    let body = tokio::time::timeout(
        Duration::from_millis(service.0.config.body_timeout_ms),
        to_bytes(body, limit),
    )
    .await
    .map_err(|_| {
        Error::new(
            StatusCode::REQUEST_TIMEOUT,
            "deadline_exceeded",
            "profile request body timeout",
        )
    })?
    .map_err(|_| {
        Error::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "resource_exhausted",
            "invalid or oversized profile request body",
        )
    })?;
    if let Some(method) = rpc_method
        && let Some(answer) =
            history_fallback(service, method, &parts.headers, parts.uri.path(), &body).await
    {
        return Ok(answer);
    }
    let admission = service.admit(&tenant)?;
    if let (Some(querier), Some(method)) = (&service.0.querier, rpc_method)
        && !matches!(method, rpc::Method::Push)
    {
        if one_header(&parts.headers, "content-encoding")?.is_some_and(|e| e != "identity") {
            return Err(Error::invalid(
                "compressed querier requests are not supported",
            ));
        }
        return querier
            .read(
                &admission.tenant,
                method,
                parts.uri.path(),
                content_type(&parts.headers)?,
                body,
            )
            .await;
    }
    if service.0.querier.is_some() || (service.0.distributor.is_some() && !writes) {
        return Err(Error::invalid(
            "this cluster role does not serve the request",
        ));
    }
    let partial = one_header(&parts.headers, crate::cluster::PARTIAL_HEADER)?.is_some();
    let owned = match (
        one_header(&parts.headers, artemis_cluster::live::HEADER)?,
        &service.0.ring,
    ) {
        (Some(live), Some((ring, since))) => Some(
            crate::cluster::owned(ring, *since, live).map_err(|message| {
                Error::new(
                    StatusCode::PRECONDITION_FAILED,
                    "failed_precondition",
                    message,
                )
            })?,
        ),
        (Some(_), None) => {
            return Err(Error::new(
                StatusCode::PRECONDITION_FAILED,
                "failed_precondition",
                "x-artemis-live needs cluster.ingesters on this ingester",
            ));
        }
        _ => None,
    };
    let service = service.clone();
    tokio::task::spawn_blocking(move || {
        let route = Route::parse(&parts.method, parts.uri.path())?;
        let encoding = one_header(&parts.headers, "content-encoding")?;
        let body = if encoding.is_none() || encoding == Some("identity") {
            body
        } else {
            artemis_protocol::decompress(&body, encoding, limit)
                .map_err(Error::invalid)?
                .into()
        };
        let tenant = &admission.tenant;
        match route {
            Route::Upload => {
                if !matches!(
                    content_type(&parts.headers)?,
                    "application/octet-stream" | "application/x-protobuf"
                ) {
                    return Err(Error::invalid(
                        "pprof upload requires application/octet-stream or application/x-protobuf",
                    ));
                }
                upload(&service, tenant, &parts.uri, body)
            }
            Route::List => list(&service, tenant, &parts.uri),
            Route::Download(id) => download(&service, tenant, id),
            Route::Query | Route::Compare => {
                if content_type(&parts.headers)? != "application/json" {
                    return Err(Error::invalid("profile query requires application/json"));
                }
                if matches!(route, Route::Query) {
                    query_profiles(&service, tenant, &body)
                } else {
                    compare(&service, tenant, &body)
                }
            }
            Route::Rpc(method) => {
                if one_header(&parts.headers, "connect-protocol-version")?
                    .is_some_and(|version| version != "1")
                {
                    return Err(Error::invalid("unsupported Connect protocol version"));
                }
                rpc::handle_share(
                    &service,
                    tenant,
                    method,
                    content_type(&parts.headers)?,
                    &body,
                    partial,
                    owned,
                )
            }
        }
    })
    .await
    .map_err(|_| service_task_failed())?
}

fn service_task_failed() -> Error {
    Error::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "profile request task failed",
    )
}

fn parameters(uri: &Uri) -> Result<BTreeMap<String, String>> {
    let mut params = BTreeMap::new();
    for (key, value) in url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()) {
        if params
            .insert(key.into_owned(), value.into_owned())
            .is_some()
        {
            return Err(Error::invalid("duplicate query parameter"));
        }
    }
    Ok(params)
}

fn upload(service: &Profiles, tenant: &str, uri: &Uri, body: Bytes) -> Result<Response> {
    let mut params = parameters(uri)?;
    let name = params
        .remove("name")
        .ok_or(Error::invalid("name query parameter required"))?;
    let service_name = params
        .remove("service_name")
        .ok_or(Error::invalid("service_name query parameter required"))?;
    let mut labels = vec![
        Label {
            name: "__name__".into(),
            value: name,
        },
        Label {
            name: "service_name".into(),
            value: service_name,
        },
    ];
    for (key, value) in params {
        let name = key
            .strip_prefix("label.")
            .ok_or(Error::invalid("invalid upload query parameter"))?;
        labels.push(Label {
            name: name.into(),
            value,
        });
    }
    let inserted = service.ingest(
        tenant,
        vec![ProfileData {
            labels,
            pprof: body,
        }],
    )?;
    Ok((StatusCode::OK, axum::Json(json!({"inserted":inserted}))).into_response())
}

fn list(service: &Profiles, tenant: &str, uri: &Uri) -> Result<Response> {
    let mut params = parameters(uri)?;
    let mut time = |name| {
        params
            .remove(name)
            .and_then(|value| value.parse().ok())
            .ok_or(Error::invalid(
                "start_ns and end_ns must be Unix nanoseconds",
            ))
    };
    let range = Range::nanos(time("start_ns")?, time("end_ns")?)?;
    let selector = Selector::parse(&params.remove("selector").unwrap_or_default())?;
    let limit = params
        .remove("limit")
        .map_or(Some(100), |value| value.parse::<usize>().ok())
        .filter(|limit| (1..=256).contains(limit))
        .ok_or(Error::invalid("invalid profile list limit"))?;
    if !params.is_empty() {
        return Err(Error::invalid("unknown profile list parameter"));
    }
    let snapshot = service.engine()?.snapshot(tenant, range.start, range.end)?;
    let wants = |key: &engine::SeriesKey| selector.matches(&key.labels);
    let filter = engine::Filter {
        exact: selector.exact(),
        wants: &wants,
    };
    let rows = snapshot.list(&filter, limit + 1)?;
    let truncated = rows.len() > limit;
    let profiles: Vec<_> = rows
        .iter()
        .take(limit)
        .map(|(key, entry)| engine::Metadata::of(key, entry))
        .collect();
    json_response(&json!({"profiles":profiles,"truncated":truncated}))
}

fn download(service: &Profiles, tenant: &str, id: &str) -> Result<Response> {
    let id = engine::parse_id(id).ok_or_else(Error::not_found)?;
    let time = engine::id_time(&id);
    if time < 0 || time == i64::MAX {
        return Err(Error::not_found());
    }
    let snapshot = service.engine()?.snapshot(tenant, time, time + 1)?;
    let (key, entry) = snapshot.find(id)?.ok_or_else(Error::not_found)?;
    let pprof = entry.pprof(&key)?;
    let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
    gzip.write_all(&pprof).map_err(|_| service_task_failed())?;
    let bytes = gzip.finish().map_err(|_| service_task_failed())?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"profile.pprof.gz\"",
            ),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct NativeSelection {
    #[serde(deserialize_with = "wire::read_i64")]
    start_ns: i64,
    #[serde(deserialize_with = "wire::read_i64")]
    end_ns: i64,
    #[serde(rename = "profileTypeID")]
    profile_type_id: String,
    #[serde(default)]
    label_selector: String,
}

impl NativeSelection {
    fn selection(self) -> Result<Selection> {
        Ok(Selection::new(
            Range::nanos(self.start_ns, self.end_ns)?,
            &self.label_selector,
            self.profile_type_id,
            Vec::new(),
        )?)
    }
}

fn query_profiles(service: &Profiles, tenant: &str, bytes: &[u8]) -> Result<Response> {
    let request: NativeSelection = wire::json(bytes)?;
    let selection = request.selection()?;
    let snapshot = selection.snapshot(&*service.engine()?, tenant)?;
    let (stacks, profiles) = selection.merge(&snapshot)?;
    let values: Vec<_> = stacks
        .values
        .into_iter()
        .map(|(frames, value)| StackValue {
            frames,
            value: value.to_string(),
        })
        .collect();
    json_response(&json!({"profiles":profiles,"total":stacks.total.to_string(),"stacks":values}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeCompare {
    baseline: NativeSelection,
    comparison: NativeSelection,
}

fn compare(service: &Profiles, tenant: &str, bytes: &[u8]) -> Result<Response> {
    let request: NativeCompare = wire::json(bytes)?;
    let baseline = request.baseline.selection()?;
    let comparison = request.comparison.selection()?;
    if baseline.type_id != comparison.type_id {
        return Err(Error::invalid(
            "comparison requires identical profile types",
        ));
    }
    let (left, right) = {
        let engine = service.engine()?;
        (
            baseline.snapshot(&engine, tenant)?,
            comparison.snapshot(&engine, tenant)?,
        )
    };
    let (left, _) = baseline.merge(&left)?;
    let (right, _) = comparison.merge(&right)?;
    let totals = (left.total, right.total);
    json_response(&json!({
        "baselineTotal":totals.0.to_string(),"comparisonTotal":totals.1.to_string(),
        "delta":(totals.1 - totals.0).to_string(),"stacks":query::difference(left, right)
    }))
}

pub(crate) fn json_response(data: &impl serde::Serialize) -> Result<Response> {
    let body = serde_json::to_vec(data).map_err(|_| service_task_failed())?;
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(Error::limit("profile response bytes"));
    }
    Ok(([(header::CONTENT_TYPE, "application/json")], body).into_response())
}

async fn ready(State(service): State<Profiles>) -> StatusCode {
    if service.available() {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    }
}

async fn metrics(State(service): State<Profiles>) -> Response {
    let stored = service.0.stored.load(Ordering::Relaxed);
    let fallback_reads = service.0.fallback_reads.load(Ordering::Relaxed);
    let rejected = service.0.rejected.load(Ordering::Relaxed);
    let footprint = service
        .0
        .engine
        .lock()
        .map(|engine| engine.footprint())
        .unwrap_or_default();
    let mut reasons = String::from("# TYPE artemis_profiles_rejected_by_reason_total counter\n");
    for ((status, message), count) in service.rejections().iter() {
        reasons.push_str(&format!(
            "artemis_profiles_rejected_by_reason_total{{status=\"{status}\",reason=\"{message}\"}} {count}\n"
        ));
    }
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], format!(
        "# TYPE artemis_profiles_stored_total counter\nartemis_profiles_stored_total {stored}\n\
         # TYPE artemis_profiles_history_fallback_reads_total counter\nartemis_profiles_history_fallback_reads_total {fallback_reads}\n\
         # TYPE artemis_profiles_rejected_total counter\nartemis_profiles_rejected_total {rejected}\n\
         # TYPE artemis_profiles_head_profiles gauge\nartemis_profiles_head_profiles {}\n\
         # TYPE artemis_profiles_head_bytes gauge\nartemis_profiles_head_bytes {}\n\
         # TYPE artemis_profiles_blocks gauge\nartemis_profiles_blocks {}\n\
         # TYPE artemis_profiles_block_index_bytes gauge\nartemis_profiles_block_index_bytes {}\n{reasons}{}",
        footprint.head_profiles,
        footprint.head_bytes,
        footprint.blocks,
        footprint.block_heap_bytes,
        {
            let mut text = service.0.runtime.metrics_text("profiles", service.0.healthy.load(Ordering::Acquire));
            if let Some(distributor) = &service.0.distributor {
                distributor.stats(&mut text);
            }
            text
        }
    )).into_response()
}

async fn settings(State(service): State<Profiles>) -> Response {
    axum::Json(service.0.runtime.get()).into_response()
}

async fn update_settings(
    State(service): State<Profiles>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok());
    match service.0.runtime.update(authorization, &body) {
        Ok(settings) => axum::Json(settings).into_response(),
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

/// Times each data request for `artemis_profiles_request_duration_seconds`.
async fn timed(
    axum::extract::State(this): axum::extract::State<Profiles>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let post = request.method() == axum::http::Method::POST;
    let uri = request.uri().clone();
    let started = std::time::Instant::now();
    let response = next.run(request).await;
    this.0.runtime.ops.observe_http(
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
    State(this): State<Profiles>,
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
        this.0
            .runtime
            .snapshots("profiles", call, authorization.as_deref(), |snapshot| {
                let engine = this
                    .0
                    .engine
                    .lock()
                    .map_err(|_| "profiles state lock failed".to_owned())?;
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
