pub mod auth;
pub mod limiter;
pub mod stats;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use artemis_config::{GatewayConfig, GatewayLimits, GatewayTenant};
use artemis_protocol::{
    PROTOBUF, RpcStatus, decompress, response_bytes, retry_delay, retryable, verified_client,
};
use axum::{
    Json, Router,
    body::{Bytes, to_bytes},
    extract::{Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use prost::Message;
use reqwest::Client;
use serde::Serialize;
use thiserror::Error;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};

use limiter::Bucket;
use stats::TenantStats;

#[derive(Debug, Error)]
pub enum GatewayError {
    #[error(transparent)]
    Config(#[from] artemis_config::ConfigError),
    #[error("could not initialize verified HTTP client")]
    Client(#[from] reqwest::Error),
    #[error("gateway worker failed")]
    Task(#[from] tokio::task::JoinError),
}

struct Tenant {
    config: GatewayTenant,
    verifier: [u8; 32],
    upstream_credential: Option<header::HeaderValue>,
    limiter: Mutex<Bucket>,
    requests: Arc<Semaphore>,
    bytes: Arc<Semaphore>,
    queue: Arc<Semaphore>,
    lanes: BTreeMap<Signal, Lane>,
    stats: Arc<TenantStats>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Signal {
    Metrics,
    Traces,
    Logs,
}

impl Signal {
    fn for_route(path: &str) -> Self {
        match path {
            "/v1/metrics" | "/api/v1/write" => Self::Metrics,
            "/v1/traces" => Self::Traces,
            "/v1/logs" => Self::Logs,
            _ => unreachable!("validated gateway route"),
        }
    }
}

struct Lane {
    sender: mpsc::Sender<Job>,
    requests: Arc<Semaphore>,
    queue: Arc<Semaphore>,
}

fn reservation(capacity: usize, signals: usize) -> usize {
    usize::from(signals > 1 && capacity >= signals)
}

fn acquire(
    reserved: &Arc<Semaphore>,
    shared: &Arc<Semaphore>,
) -> Result<OwnedSemaphorePermit, tokio::sync::TryAcquireError> {
    reserved
        .clone()
        .try_acquire_owned()
        .or_else(|_| shared.clone().try_acquire_owned())
}

struct Shared {
    tenants: Vec<Arc<Tenant>>,
    requests: Arc<Semaphore>,
    limits: GatewayLimits,
    admitting: AtomicBool,
    auth_failures: AtomicU64,
    global_overload: AtomicU64,
    stopped: Arc<Notify>,
    audit_log: bool,
}

struct Charge {
    tenant: Arc<Tenant>,
    bytes: usize,
    _permit: OwnedSemaphorePermit,
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.tenant
            .stats
            .buffered_bytes
            .fetch_sub(self.bytes as u64, Ordering::Relaxed);
        self.tenant
            .stats
            .buffered_requests
            .fetch_sub(1, Ordering::Relaxed);
    }
}

struct Job {
    body: Bytes,
    path: String,
    url: reqwest::Url,
    reply: oneshot::Sender<ProxyReply>,
    _charge: Charge,
    queued: OwnedSemaphorePermit,
}

struct ProxyReply {
    status: StatusCode,
    body: Vec<u8>,
    content_type: String,
    retry_after: Option<String>,
}

impl ProxyReply {
    fn error(status: StatusCode, message: &'static str) -> Self {
        Self {
            status,
            body: RpcStatus {
                code: 0,
                message: message.into(),
            }
            .encode_to_vec(),
            content_type: PROTOBUF.into(),
            retry_after: None,
        }
    }
}

impl IntoResponse for ProxyReply {
    fn into_response(self) -> Response {
        let mut response = (self.status, self.body).into_response();
        if let Ok(value) = self.content_type.parse() {
            response.headers_mut().insert(header::CONTENT_TYPE, value);
        }
        if let Some(value) = self.retry_after.and_then(|value| value.parse().ok()) {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        response
    }
}

fn error(status: StatusCode, message: &'static str) -> Response {
    ProxyReply::error(status, message).into_response()
}

pub struct Gateway {
    shared: Arc<Shared>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    stop: watch::Sender<bool>,
}

impl Gateway {
    pub fn start(config: GatewayConfig) -> Result<Self, GatewayError> {
        Self::start_with_secrets(config, |name| {
            std::env::var(name).ok().map(zeroize::Zeroizing::new)
        })
    }

    pub fn start_with_secrets(
        config: GatewayConfig,
        secrets: impl Fn(&str) -> Option<zeroize::Zeroizing<String>>,
    ) -> Result<Self, GatewayError> {
        config.validate()?;
        // Resolve every credential before spawning workers so a missing secret fails atomically.
        let credentials: Vec<_> = config
            .tenants
            .iter()
            .map(|tenant| {
                let Some(name) = &tenant.upstream_token_env else {
                    return Ok(None);
                };
                let token = secrets(name).ok_or(artemis_config::ConfigError::Gateway(
                    "configured upstream credential is missing",
                ))?;
                auth::hash_token(token.as_bytes()).ok_or(artemis_config::ConfigError::Gateway(
                    "invalid upstream credential shape",
                ))?;
                let value = zeroize::Zeroizing::new(format!("Bearer {}", token.as_str()));
                let mut value = header::HeaderValue::from_str(value.as_str()).map_err(|_| {
                    artemis_config::ConfigError::Gateway("invalid upstream credential header")
                })?;
                value.set_sensitive(true);
                Ok(Some(value))
            })
            .collect::<Result<_, artemis_config::ConfigError>>()?;
        let client = verified_client(config.limits.upstream_timeout_ms)?;
        let (stop, stop_rx) = watch::channel(false);
        let stopped = Arc::new(Notify::new());
        let limits = config.limits.clone();
        let audit = config.audit_log;
        let mut tenants = Vec::new();
        let mut tasks = Vec::new();
        for (config, upstream_credential) in config.tenants.into_iter().zip(credentials) {
            let verifier = auth::decode_verifier(&config.token_sha256).ok_or(
                artemis_config::ConfigError::Gateway("invalid token verifier"),
            )?;
            let signals: BTreeSet<_> = config
                .routes
                .keys()
                .map(|path| Signal::for_route(path))
                .collect();
            let requests = reservation(config.max_inflight_requests, signals.len());
            let queue = reservation(config.queue_items, signals.len());
            let mut lanes = BTreeMap::new();
            let mut receivers = Vec::new();
            for signal in signals {
                let (sender, receiver) = mpsc::channel(config.queue_items);
                lanes.insert(
                    signal,
                    Lane {
                        sender,
                        requests: Arc::new(Semaphore::new(requests)),
                        queue: Arc::new(Semaphore::new(queue)),
                    },
                );
                receivers.push(receiver);
            }
            let stats = Arc::new(TenantStats::default());
            stats.worker_alive.store(true, Ordering::Relaxed);
            let tenant = Arc::new(Tenant {
                verifier,
                upstream_credential,
                limiter: Mutex::new(Bucket::new(config.requests_per_second, config.burst)),
                requests: Arc::new(Semaphore::new(
                    config.max_inflight_requests - requests * lanes.len(),
                )),
                bytes: Arc::new(Semaphore::new(config.queue_bytes)),
                queue: Arc::new(Semaphore::new(config.queue_items - queue * lanes.len())),
                lanes,
                stats,
                config,
            });
            for receiver in receivers {
                tasks.push(tokio::spawn(worker(
                    tenant.clone(),
                    receiver,
                    stop_rx.clone(),
                    client.clone(),
                    limits.clone(),
                    stopped.clone(),
                    audit,
                )));
            }
            tenants.push(tenant);
        }
        Ok(Self {
            shared: Arc::new(Shared {
                tenants,
                requests: Arc::new(Semaphore::new(config.limits.max_inflight_requests)),
                limits: config.limits,
                admitting: AtomicBool::new(true),
                auth_failures: AtomicU64::new(0),
                global_overload: AtomicU64::new(0),
                stopped,
                audit_log: config.audit_log,
            }),
            tasks,
            stop,
        })
    }

    pub fn data_router(&self) -> Router {
        Router::new()
            .fallback(route)
            .with_state(self.shared.clone())
    }
    pub fn admin_router(&self) -> Router {
        Router::new()
            .route("/healthz", get(health))
            .route("/readyz", get(readiness))
            .route("/metrics", get(metrics))
            .with_state(self.shared.clone())
    }
    pub fn stats(&self, id: &str) -> Option<Arc<TenantStats>> {
        self.shared
            .tenants
            .iter()
            .find(|tenant| tenant.config.id == id)
            .map(|tenant| tenant.stats.clone())
    }
    pub fn begin_shutdown(&self) {
        self.shared.admitting.store(false, Ordering::Release);
        let _ = self.stop.send(true);
    }
    pub async fn worker_stopped(&self) {
        self.shared.stopped.notified().await;
    }
    pub async fn shutdown(&mut self) -> Result<(), GatewayError> {
        self.begin_shutdown();
        for task in &mut self.tasks {
            task.await?;
        }
        Ok(())
    }
    pub async fn abort(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        for task in &mut self.tasks {
            if !task.is_finished() {
                let _ = task.await;
            }
        }
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.begin_shutdown();
        for task in &self.tasks {
            task.abort();
        }
    }
}

fn authenticate(state: &Shared, request: &Request) -> Option<Arc<Tenant>> {
    if request
        .headers()
        .get_all(header::AUTHORIZATION)
        .iter()
        .count()
        != 1
    {
        return None;
    }
    let token = request
        .headers()
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let token = auth::bearer(token)?;
    let digest = auth::hash_token(token.as_bytes())?;
    let mut matched = None;
    for tenant in &state.tenants {
        if auth::matches(&tenant.verifier, &digest) {
            matched = Some(tenant.clone());
        }
    }
    matched
}

async fn route(State(state): State<Arc<Shared>>, request: Request) -> Response {
    if !state.admitting.load(Ordering::Acquire) {
        return error(StatusCode::SERVICE_UNAVAILABLE, "gateway is draining");
    }
    let Ok(_global) = state.requests.clone().try_acquire_owned() else {
        state.global_overload.fetch_add(1, Ordering::Relaxed);
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "global inflight budget exhausted",
        );
    };
    let Some(tenant) = authenticate(&state, &request) else {
        state.auth_failures.fetch_add(1, Ordering::Relaxed);
        if state.audit_log {
            tracing::warn!(target:"artemis.audit",status=401,"gateway authentication denied");
        }
        let mut response = error(StatusCode::UNAUTHORIZED, "bearer credentials required");
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
        return response;
    };
    let path = request.uri().path().to_owned();
    let reject = |status: StatusCode, message: &'static str| {
        tenant
            .stats
            .rejected_requests
            .fetch_add(1, Ordering::Relaxed);
        if state.audit_log {
            tracing::warn!(target:"artemis.audit",tenant=%tenant.config.id,status=status.as_u16(),"gateway request denied");
        }
        error(status, message)
    };
    if request.headers().contains_key("x-scope-orgid")
        || request.headers().contains_key("x-artemis-tenant")
    {
        return reject(
            StatusCode::FORBIDDEN,
            "client tenant identity headers are forbidden",
        );
    }
    let Some(url) = tenant.config.routes.get(&path).cloned() else {
        return reject(
            StatusCode::FORBIDDEN,
            "route is not authorized for this tenant",
        );
    };
    if request.method() != Method::POST {
        return reject(
            StatusCode::METHOD_NOT_ALLOWED,
            "ingestion requires HTTP POST",
        );
    }
    if request.uri().query().is_some() {
        return reject(
            StatusCode::BAD_REQUEST,
            "query parameters are not supported on ingestion routes",
        );
    }
    let allowed = tenant
        .limiter
        .lock()
        .map(|mut bucket| bucket.allow(Instant::now()))
        .unwrap_or(false);
    if !allowed {
        tenant
            .stats
            .rate_limited_requests
            .fetch_add(1, Ordering::Relaxed);
        let mut reply = ProxyReply::error(
            StatusCode::TOO_MANY_REQUESTS,
            "tenant request rate exhausted",
        );
        reply.retry_after = Some("1".into());
        return reply.into_response();
    }
    let lane = &tenant.lanes[&Signal::for_route(&path)];
    let Ok(_inflight) = acquire(&lane.requests, &tenant.requests) else {
        tenant
            .stats
            .overloaded_requests
            .fetch_add(1, Ordering::Relaxed);
        return reject(
            StatusCode::SERVICE_UNAVAILABLE,
            "tenant inflight budget exhausted",
        );
    };
    let headers = request.headers();
    let remote_write = path == "/api/v1/write";
    if headers.get_all(header::CONTENT_TYPE).iter().count() != 1
        || headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::trim)
            != Some(PROTOBUF)
    {
        return reject(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "binary protobuf content type is required",
        );
    }
    if headers.get_all(header::CONTENT_ENCODING).iter().count() > 1 {
        return reject(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "ambiguous content encoding",
        );
    }
    if remote_write
        && (headers
            .get_all("x-prometheus-remote-write-version")
            .iter()
            .count()
            != 1
            || headers
                .get("x-prometheus-remote-write-version")
                .and_then(|value| value.to_str().ok())
                != Some("0.1.0")
            || !headers
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(artemis_protocol::remote_write::is_v1_content_type))
    {
        return reject(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "only remote-write 1.0 is supported",
        );
    }
    let encoding = match headers.get(header::CONTENT_ENCODING).map(|v| v.to_str()) {
        Some(Ok("snappy")) if remote_write => Some("snappy".to_owned()),
        _ if remote_write => {
            return reject(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "remote-write requires raw Snappy",
            );
        }
        None => None,
        Some(Ok(value @ ("identity" | "gzip"))) => Some(value.to_owned()),
        _ => {
            return reject(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported content encoding",
            );
        }
    };
    let body = match tokio::time::timeout(
        Duration::from_millis(state.limits.body_timeout_ms),
        to_bytes(request.into_body(), state.limits.max_request_bytes),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => {
            return reject(
                StatusCode::PAYLOAD_TOO_LARGE,
                "compressed body exceeds byte limit",
            );
        }
        Err(_) => return reject(StatusCode::REQUEST_TIMEOUT, "request body timeout"),
    };
    let body = if remote_write {
        match artemis_protocol::remote_write::decoded_length(&body, state.limits.max_request_bytes)
        {
            Ok(_) => body,
            Err(artemis_protocol::remote_write::RemoteWriteError::TooLarge) => {
                return reject(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "decoded remote-write body exceeds limit",
                );
            }
            Err(_) => return reject(StatusCode::BAD_REQUEST, "invalid raw Snappy header"),
        }
    } else {
        match decompress(&body, encoding.as_deref(), state.limits.max_request_bytes) {
            Ok(body) => Bytes::from(body),
            Err("body exceeds byte limit") => {
                return reject(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "decoded body exceeds byte limit",
                );
            }
            Err(_) => return reject(StatusCode::BAD_REQUEST, "invalid compressed body"),
        }
    };
    let Some((queued, slot)) = acquire(&lane.queue, &tenant.queue)
        .ok()
        .and_then(|queued| lane.sender.try_reserve().ok().map(|slot| (queued, slot)))
    else {
        tenant
            .stats
            .overloaded_requests
            .fetch_add(1, Ordering::Relaxed);
        return reject(
            StatusCode::SERVICE_UNAVAILABLE,
            "tenant queue full or closed",
        );
    };
    let Ok(permit) = tenant
        .bytes
        .clone()
        .try_acquire_many_owned(body.len() as u32)
    else {
        tenant
            .stats
            .overloaded_requests
            .fetch_add(1, Ordering::Relaxed);
        return reject(
            StatusCode::SERVICE_UNAVAILABLE,
            "tenant buffered-byte budget exhausted",
        );
    };
    if !state.admitting.load(Ordering::Acquire) {
        return reject(StatusCode::SERVICE_UNAVAILABLE, "gateway is draining");
    }
    let (reply, receive) = oneshot::channel();
    tenant
        .stats
        .admitted_requests
        .fetch_add(1, Ordering::Relaxed);
    tenant
        .stats
        .buffered_bytes
        .fetch_add(body.len() as u64, Ordering::Relaxed);
    tenant
        .stats
        .buffered_requests
        .fetch_add(1, Ordering::Relaxed);
    let charge = Charge {
        tenant: tenant.clone(),
        bytes: body.len(),
        _permit: permit,
    };
    slot.send(Job {
        body,
        path,
        url,
        reply,
        _charge: charge,
        queued,
    });
    match tokio::time::timeout(
        Duration::from_millis(state.limits.response_timeout_ms),
        receive,
    )
    .await
    {
        Ok(Ok(reply)) => reply.into_response(),
        Ok(Err(_)) => reject(StatusCode::SERVICE_UNAVAILABLE, "gateway worker stopped"),
        Err(_) => {
            tenant
                .stats
                .timed_out_requests
                .fetch_add(1, Ordering::Relaxed);
            reject(
                StatusCode::GATEWAY_TIMEOUT,
                "gateway response deadline exceeded; delivery may be ambiguous",
            )
        }
    }
}

async fn forward(
    client: &Client,
    limits: &GatewayLimits,
    tenant: &Tenant,
    url: &reqwest::Url,
    body: &Bytes,
    remote_write: bool,
) -> ProxyReply {
    let mut last = ProxyReply::error(
        StatusCode::BAD_GATEWAY,
        "upstream transport failure; delivery may be ambiguous",
    );
    for attempt in 0..limits.export_attempts {
        tenant
            .stats
            .upstream_attempts
            .fetch_add(1, Ordering::Relaxed);
        let retry_header;
        let mut request = client
            .post(url.clone())
            .header(header::CONTENT_TYPE, PROTOBUF)
            .header("accept-encoding", "gzip")
            .header("x-scope-orgid", &tenant.config.id)
            .header(
                header::USER_AGENT,
                concat!("artemis-gateway/", env!("CARGO_PKG_VERSION")),
            )
            .body(body.clone());
        if let Some(credential) = &tenant.upstream_credential {
            request = request.header(header::AUTHORIZATION, credential.clone());
        }
        if remote_write {
            request = request
                .header(header::CONTENT_ENCODING, "snappy")
                .header("x-prometheus-remote-write-version", "0.1.0");
        }
        match request.send().await {
            Ok(response) => {
                let status = response.status();
                let content_type = response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .filter(|s| s.len() <= 128)
                    .unwrap_or(PROTOBUF)
                    .to_owned();
                let retry_after = response
                    .headers()
                    .get(header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .filter(|s| s.len() <= 128)
                    .map(str::to_owned);
                retry_header = retry_after.clone();
                match response_bytes(response, limits.max_response_bytes).await {
                    Ok(body) => {
                        last = ProxyReply {
                            status,
                            body,
                            content_type,
                            retry_after,
                        };
                        if !retryable(status) {
                            return last;
                        }
                    }
                    Err("response transport error") => {
                        last = ProxyReply::error(
                            StatusCode::BAD_GATEWAY,
                            "upstream response interrupted; delivery may be ambiguous",
                        );
                    }
                    Err(_) => {
                        return ProxyReply::error(
                            StatusCode::BAD_GATEWAY,
                            "upstream response invalid or too large",
                        );
                    }
                }
            }
            Err(error)
                if error.is_connect()
                    || error.is_timeout()
                    || error.is_request()
                    || error.is_body() =>
            {
                last = ProxyReply::error(
                    StatusCode::BAD_GATEWAY,
                    "upstream transport failure; delivery may be ambiguous",
                );
                retry_header = None;
            }
            Err(_) => {
                return ProxyReply::error(
                    StatusCode::BAD_GATEWAY,
                    "permanent upstream request failure",
                );
            }
        }
        if attempt + 1 == limits.export_attempts {
            break;
        }
        let Some(delay) = retry_delay(
            retry_header.as_deref(),
            limits.retry_backoff_ms,
            limits.retry_max_delay_ms,
            attempt,
        ) else {
            break;
        };
        tenant
            .stats
            .upstream_retries
            .fetch_add(1, Ordering::Relaxed);
        tokio::time::sleep(delay).await;
    }
    last
}

struct WorkerGuard {
    stats: Arc<TenantStats>,
    stopped: Arc<Notify>,
}
impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.stats.worker_alive.store(false, Ordering::Relaxed);
        self.stopped.notify_one();
    }
}

async fn worker(
    tenant: Arc<Tenant>,
    mut receiver: mpsc::Receiver<Job>,
    mut stop: watch::Receiver<bool>,
    client: Client,
    limits: GatewayLimits,
    stopped: Arc<Notify>,
    audit: bool,
) {
    let _guard = WorkerGuard {
        stats: tenant.stats.clone(),
        stopped,
    };
    let mut draining = false;
    loop {
        let job = tokio::select! {
            biased;
            _=stop.changed(),if !draining=>{ receiver.close();draining=true;continue; }
            job=receiver.recv()=>job,
        };
        let Some(Job {
            body,
            path,
            url,
            mut reply,
            _charge,
            queued,
        }) = job
        else {
            break;
        };
        drop(queued);
        let result = tokio::select! {
            biased;
            _=reply.closed()=>None,
            result=forward(&client,&limits,&tenant,&url,&body,path=="/api/v1/write")=>Some(result),
        };
        if let Some(result) = result {
            tenant
                .stats
                .completed_requests
                .fetch_add(1, Ordering::Relaxed);
            if !result.status.is_success() {
                tenant
                    .stats
                    .upstream_failures
                    .fetch_add(1, Ordering::Relaxed);
            }
            if audit {
                tracing::info!(target:"artemis.audit",tenant=%tenant.config.id,path=%path,status=result.status.as_u16(),"gateway upstream request completed");
            }
            let _ = reply.send(result);
        } else {
            tenant
                .stats
                .canceled_requests
                .fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
    service: &'static str,
    version: &'static str,
}
async fn health() -> Json<Health> {
    Json(Health {
        status: "ok",
        service: "artemis-gateway",
        version: env!("CARGO_PKG_VERSION"),
    })
}
async fn readiness(State(state): State<Arc<Shared>>) -> impl IntoResponse {
    let ready = state.admitting.load(Ordering::Acquire)
        && state
            .tenants
            .iter()
            .all(|tenant| tenant.lanes.values().all(|lane| !lane.sender.is_closed()));
    (
        if ready {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Json(Health {
            status: if ready { "ready" } else { "not_ready" },
            service: "artemis-gateway",
            version: env!("CARGO_PKG_VERSION"),
        }),
    )
}
async fn metrics(State(state): State<Arc<Shared>>) -> impl IntoResponse {
    let mut output = format!(
        "# TYPE artemis_gateway_auth_failures_total counter\nartemis_gateway_auth_failures_total {}\n# TYPE artemis_gateway_global_overload_total counter\nartemis_gateway_global_overload_total {}\n",
        state.auth_failures.load(Ordering::Relaxed),
        state.global_overload.load(Ordering::Relaxed)
    );
    let snapshots: Vec<_> = state
        .tenants
        .iter()
        .map(|tenant| (&tenant.config.id, tenant.stats.snapshot()))
        .collect();
    if let Some((_, first)) = snapshots.first() {
        for (index, (name, kind, _)) in first.iter().enumerate() {
            output.push_str(&format!("# TYPE {name} {kind}\n"));
            for (id, values) in &snapshots {
                output.push_str(&format!("{name}{{tenant=\"{id}\"}} {}\n", values[index].2));
            }
        }
    }
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        output,
    )
}
