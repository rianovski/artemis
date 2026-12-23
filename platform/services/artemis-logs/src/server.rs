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
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsPartialSuccess, ExportLogsServiceRequest, ExportLogsServiceResponse,
    logs_service_server::{LogsService, LogsServiceServer},
};
use prost::Message;
use serde_json::json;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tonic::{Code, Status, service::interceptor::InterceptedService};

use crate::{
    api,
    config::Config,
    engine::{self, Engine},
    model::{self, MAX_BATCH_BYTES, Stream},
    otlp,
};

/// A form-encoded query is a LogQL expression and a few parameters.
const MAX_QUERY_FORM_BYTES: usize = 64 << 10;

#[derive(Clone)]
pub struct Logs(Arc<Shared>);

struct Shared {
    engine: Mutex<Engine>,
    config: Config,
    keys: Keyring,
    requests: Arc<Semaphore>,
    tenants: BTreeMap<String, Arc<Semaphore>>,
    admitting: AtomicBool,
    healthy: AtomicBool,
    accepted: AtomicU64,
    rejected: AtomicU64,
    /// Rejected HTTP requests by code and message, at most
    /// `MAX_REJECTION_REASONS` keys (the rest count under "other").
    rejections: Mutex<BTreeMap<(i32, String), u64>>,
    /// Retention and disk guard, changeable while running.
    runtime: Runtime,
    /// `[cluster]` role distributor: pushes go to the ingesters.
    distributor: Option<Arc<crate::cluster::Distributor>>,
    /// `[cluster]` role querier: reads come from the ingesters.
    querier: Option<Arc<crate::cluster::Querier>>,
    /// `[cluster]` role ingester with its ring: reads carrying
    /// `x-artemis-live` answer only the streams it first-owns among the live.
    ring: Option<Arc<artemis_cluster::ring::Ring>>,
}

struct Admission {
    tenant: String,
    _global: OwnedSemaphorePermit,
    _tenant: OwnedSemaphorePermit,
}

/// How often merged blocks to count are looked for, and the least rest
/// between two.
const COUNT_EVERY: std::time::Duration = std::time::Duration::from_secs(10);
const COUNT_NEXT: std::time::Duration = std::time::Duration::from_millis(20);

impl Logs {
    pub fn open(config: Config) -> Result<Self, Box<dyn std::error::Error>> {
        config.validate()?;
        let keys = Keyring::new(&config.credentials)?;
        let tenants = config.tenants();
        let mut engine = Engine::open(&config.data_dir, &tenants, config.limits.clone())?;
        engine.set_replace_metadata(
            config.loki_compat.metadata_collision == crate::compat::MetadataCollision::Replace,
        );
        let runtime = Runtime::open(
            &config.data_dir,
            config.retention_secs,
            config.admin_verifier()?,
        )?;
        let floor = retention_floor(runtime.get().retention_secs)?;
        if floor > engine.retention_floor() {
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
            crate::cluster::Role::Ingester if !config.cluster.ingesters.is_empty() => {
                Some(Arc::new(
                    artemis_cluster::ring::Ring::new(
                        &config.cluster.ingesters,
                        config.cluster.replication,
                    )
                    .map_err(|e| format!("cluster ingester ring: {e}"))?,
                ))
            }
            _ => None,
        };
        Ok(Self(Arc::new(Shared {
            distributor,
            querier,
            ring,
            engine: Mutex::new(engine),
            keys,
            requests: Arc::new(Semaphore::new(config.max_inflight_requests)),
            tenants: tenants
                .into_iter()
                .map(|tenant| (tenant, Arc::new(Semaphore::new(config.max_tenant_requests))))
                .collect(),
            config,
            admitting: AtomicBool::new(true),
            healthy: AtomicBool::new(true),
            accepted: AtomicU64::new(0),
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

    /// Counts merged blocks for the queries that read many hours (`tallies`),
    /// on a thread of its own that rests as long as it worked: reads and
    /// writes come first.
    pub fn start_counting(&self) {
        let logs = self.clone();
        std::thread::spawn(move || {
            let mut rest = COUNT_EVERY;
            while logs.0.admitting.load(Ordering::Acquire) {
                std::thread::sleep(rest);
                rest = COUNT_EVERY;
                if let Ok(Some(merged)) = logs.with_engine(|engine| Ok(engine.due_counts())) {
                    let began = std::time::Instant::now();
                    merged.count_known();
                    rest = began.elapsed().max(COUNT_NEXT);
                }
            }
        });
    }

    /// Returns when a distributor's queues can no longer be written; never
    /// for the other roles.
    pub async fn spool_failed(&self) {
        match &self.0.distributor {
            Some(distributor) => distributor.disk_failed().await,
            None => std::future::pending().await,
        }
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
            .route("/readyz", get(readiness))
            .route("/metrics", get(metrics))
            .route("/settings", get(settings).put(update_settings))
            .route("/snapshots", get(snapshots).post(snapshots))
            .route("/snapshots/{name}", axum::routing::delete(snapshots))
            .with_state(self.clone())
    }

    pub fn grpc_service(
        &self,
    ) -> InterceptedService<LogsServiceServer<Self>, AdmissionInterceptor> {
        let service = LogsServiceServer::new(self.clone())
            .max_decoding_message_size(MAX_BATCH_BYTES)
            .max_encoding_message_size(4096)
            .accept_compressed(tonic::codec::CompressionEncoding::Gzip);
        InterceptedService::new(service, AdmissionInterceptor(self.clone()))
    }

    fn available(&self) -> bool {
        self.0.healthy.load(Ordering::Acquire) && self.0.admitting.load(Ordering::Acquire)
    }

    pub fn begin_shutdown(&self) {
        self.0.admitting.store(false, Ordering::Release);
    }

    pub async fn wait_for_drain(&self) -> Result<(), &'static str> {
        let _permits = self
            .0
            .requests
            .acquire_many(self.0.config.max_inflight_requests as u32)
            .await
            .map_err(|_| "log admission closed while draining")?;
        Ok(())
    }

    fn admit(&self, headers: &HeaderMap, write: bool) -> Result<Arc<Admission>, Status> {
        if !self.available() {
            return Err(Status::unavailable("logs unavailable or draining"));
        }
        let credential = one_header(headers, header::AUTHORIZATION.as_str())
            .map_err(|_| Status::unauthenticated("one bearer credential is required"))?;
        let (tenant, access) = credential
            .and_then(|value| self.0.keys.authenticate(value))
            .ok_or_else(|| Status::unauthenticated("invalid bearer credential"))?;
        if headers.contains_key("x-artemis-tenant")
            || one_header(headers, "x-scope-orgid")
                .map_err(|_| Status::permission_denied("ambiguous tenant header"))?
                .is_some_and(|claimed| claimed != tenant)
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
        let global = self
            .0
            .requests
            .clone()
            .try_acquire_owned()
            .map_err(|_| Status::resource_exhausted("global request capacity"))?;
        let local = self.0.tenants[tenant]
            .clone()
            .try_acquire_owned()
            .map_err(|_| Status::resource_exhausted("tenant request capacity"))?;
        Ok(Arc::new(Admission {
            tenant: tenant.into(),
            _global: global,
            _tenant: local,
        }))
    }

    fn unhealthy(&self, message: &'static str) -> Status {
        self.0.healthy.store(false, Ordering::Release);
        Status::unavailable(message)
    }

    fn with_engine<T>(
        &self,
        operation: impl FnOnce(&mut Engine) -> Result<T, engine::Error>,
    ) -> Result<T, Status> {
        let mut engine = self
            .0
            .engine
            .lock()
            .map_err(|_| self.unhealthy("log state lock failed"))?;
        operation(&mut engine).map_err(|error| {
            if engine.is_poisoned() {
                return self.unhealthy("durable log storage unavailable");
            }
            self.read_error(error)
        })
    }

    fn read_error(&self, error: engine::Error) -> Status {
        match error {
            engine::Error::Storage(_) => self.unhealthy("durable log storage unavailable"),
            engine::Error::Model(error) => model_status(error),
            engine::Error::Limit(message) => Status::resource_exhausted(message),
            _ => Status::internal("log state operation failed"),
        }
    }

    fn ingest(&self, tenant: &str, streams: Vec<Stream>) -> Result<(), Status> {
        self.ingest_except(tenant, streams, &Default::default())
    }

    fn ingest_except(
        &self,
        tenant: &str,
        mut streams: Vec<Stream>,
        named: &std::collections::BTreeSet<Vec<model::Label>>,
    ) -> Result<(), Status> {
        self.0.config.loki_compat.apply_except(&mut streams, named);
        let accepted = match &self.0.distributor {
            Some(distributor) => distributor.accept(tenant, streams)?,
            None => self.with_engine(|engine| engine.ingest(tenant, streams))?,
        };
        self.0
            .accepted
            .fetch_add(accepted as u64, Ordering::Relaxed);
        Ok(())
    }

    fn export_otlp(
        &self,
        tenant: &str,
        request: ExportLogsServiceRequest,
    ) -> Result<ExportLogsServiceResponse, Status> {
        let now = now_ns().map_err(Status::unavailable)?;
        let projected = otlp::project(request, now, &self.0.config.otlp).map_err(model_status)?;
        self.ingest_except(tenant, projected.streams, &projected.named)?;
        Ok(ExportLogsServiceResponse {
            partial_success: (projected.ignored_dictionary_references > 0).then(|| {
                ExportLogsPartialSuccess {
                    rejected_log_records: 0,
                    error_message: "profile-only dictionary references ignored".into(),
                }
            }),
        })
    }

    async fn blocking<T: Send + 'static>(
        &self,
        admission: Arc<Admission>,
        operation: impl FnOnce(&Self, &str) -> Result<T, Status> + Send + 'static,
    ) -> Result<T, Status> {
        let logs = self.clone();
        tokio::task::spawn_blocking(move || operation(&logs, &admission.tenant))
            .await
            .map_err(|_| self.unhealthy("log request task failed"))?
    }

    /// One maintenance pass, counted in `/metrics`.
    pub async fn maintenance(&self) -> Result<(), Status> {
        let result = self.maintain().await;
        self.0.runtime.ops.maintenance_done(result.is_ok());
        result
    }

    async fn maintain(&self) -> Result<(), Status> {
        let Ok(permit) = self.0.requests.clone().try_acquire_owned() else {
            return Ok(());
        };
        let logs = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let now = now_ns().map_err(Status::unavailable)?;
            let floor = retention_floor(logs.0.runtime.get().retention_secs)
                .map_err(Status::unavailable)?;
            let job = logs.with_engine(|engine| {
                if floor > engine.retention_floor() {
                    engine.retain_from(floor)?;
                }
                let current = i128::from(engine.retention_floor());
                let guarded = logs.0.runtime.guard((current, i128::from(now)), |raised| {
                    let raised = u64::try_from(raised).unwrap_or(0);
                    if raised > engine.retention_floor() {
                        engine.retain_from(raised)?;
                    }
                    Ok(())
                });
                match guarded {
                    Ok(Some(raised)) => tracing::warn!(
                        floor_ns = %raised,
                        "disk guard dropped logs older than the retention"
                    ),
                    Ok(None) => {}
                    Err(GuardError::Io(error)) => {
                        tracing::warn!(%error, "disk guard could not read disk use");
                    }
                    Err(GuardError::Raise(error)) => return Err(error),
                }
                Ok(engine.compaction())
            })?;
            // One merge a pass, written without the engine's lock.
            if let Some(job) = job {
                let path = job.run().map_err(|error| logs.read_error(error))?;
                logs.with_engine(|engine| engine.finish_compaction(job, &path))?;
            }
            Ok(())
        })
        .await
        .map_err(|_| self.unhealthy("log maintenance task failed"))?
    }
}

#[derive(Clone)]
pub struct AdmissionInterceptor(Logs);
impl tonic::service::Interceptor for AdmissionInterceptor {
    fn call(&mut self, mut request: tonic::Request<()>) -> Result<tonic::Request<()>, Status> {
        let admission = self
            .0
            .admit(&request.metadata().clone().into_headers(), true)
            .inspect_err(|_| self.0.reject())?;
        request.extensions_mut().insert(admission);
        Ok(request)
    }
}

#[tonic::async_trait]
impl LogsService for Logs {
    async fn export(
        &self,
        request: tonic::Request<ExportLogsServiceRequest>,
    ) -> Result<tonic::Response<ExportLogsServiceResponse>, Status> {
        let admission = request
            .extensions()
            .get::<Arc<Admission>>()
            .cloned()
            .ok_or_else(|| Status::internal("missing log admission"))?;
        let body = request.into_inner();
        let response = self
            .blocking(admission, move |logs, tenant| {
                logs.export_otlp(tenant, body)
                    .inspect_err(|_| logs.reject())
            })
            .await?;
        Ok(tonic::Response::new(response))
    }
}

const MAX_REJECTION_REASONS: usize = 64;

impl Logs {
    fn reject(&self) {
        self.0.rejected.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts a rejection by code and message, and logs it the 1st, 2nd,
    /// 4th… time, so a flood of one rejection stays visible without a line
    /// per request.
    fn record_rejection(&self, code: i32, message: &str) {
        let mut message: String = message
            .chars()
            .filter(|c| !c.is_control() && *c != '"' && *c != '\\')
            .take(120)
            .collect();
        let count = {
            let mut reasons = self
                .0
                .rejections
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !reasons.contains_key(&(code, message.clone()))
                && reasons.len() >= MAX_REJECTION_REASONS
            {
                message = "other".into();
            }
            let count = reasons.entry((code, message.clone())).or_default();
            *count += 1;
            *count
        };
        if count.is_power_of_two() {
            tracing::warn!(code, reason = %message, count, "log request rejected");
        }
    }
}

enum Write {
    LokiJson,
    LokiSnappy,
    Otlp,
}

async fn data(State(logs): State<Logs>, request: Request) -> Response {
    let otlp = matches!(request.uri().path(), "/v1/logs" | "/otlp/v1/logs");
    let result = route(&logs, request, otlp).await;
    match &result {
        Err(error) => {
            logs.reject();
            logs.record_rejection(error.code() as i32, error.message());
        }
        Ok(response)
            if response.status().is_client_error() || response.status().is_server_error() =>
        {
            logs.reject();
            logs.record_rejection(-i32::from(response.status().as_u16()), "response status");
        }
        Ok(_) => {}
    }
    result.unwrap_or_else(|error| failure(error, otlp, None))
}

async fn route(logs: &Logs, request: Request, otlp: bool) -> Result<Response, Status> {
    if request.uri().to_string().len() > 8192 {
        return Err(Status::out_of_range("URI bytes"));
    }
    let path = request.uri().path();
    let internal = path == crate::cluster::STREAMS_PATH;
    let write = otlp || path == "/loki/api/v1/push" || internal;
    let admission = logs.admit(request.headers(), write)?;
    if internal {
        // A distributor's share: compatibility rules already applied.
        if request.method() != Method::POST
            || logs.0.distributor.is_some()
            || logs.0.querier.is_some()
        {
            return Err(Status::unimplemented("stream writes go to ingesters"));
        }
        let body = tokio::time::timeout(
            Duration::from_millis(logs.0.config.body_timeout_ms.max(10_000)),
            to_bytes(request.into_body(), MAX_BATCH_BYTES),
        )
        .await
        .map_err(|_| Status::deadline_exceeded("request body deadline exceeded"))?
        .map_err(|_| Status::out_of_range("request body bytes or interrupted body"))?;
        return logs
            .blocking(admission, move |logs, tenant| {
                let batch = crate::cluster::StreamBatch::decode(body.as_ref())
                    .map_err(|_| Status::invalid_argument("invalid stream batch"))?;
                let accepted = logs.with_engine(|engine| engine.ingest(tenant, batch.streams))?;
                logs.0
                    .accepted
                    .fetch_add(accepted as u64, Ordering::Relaxed);
                Ok(StatusCode::NO_CONTENT.into_response())
            })
            .await;
    }
    if write {
        if request.method() != Method::POST {
            return Ok(failure(
                Status::unimplemented("write requires POST"),
                otlp,
                Some(StatusCode::METHOD_NOT_ALLOWED),
            ));
        }
        let kind = one_header(request.headers(), "content-type")?
            .map(|value| value.split(';').next().unwrap_or_default().trim());
        let encoding = one_header(request.headers(), "content-encoding")?;
        let media = match (otlp, kind, encoding) {
            (true, Some(artemis_protocol::PROTOBUF), None | Some("identity" | "gzip")) => {
                Write::Otlp
            }
            (false, Some("application/json"), None | Some("identity" | "gzip")) => Write::LokiJson,
            (false, Some(artemis_protocol::PROTOBUF), None | Some("identity" | "snappy")) => {
                Write::LokiSnappy
            }
            _ => {
                return Ok(failure(
                    Status::invalid_argument("unsupported content type or encoding"),
                    otlp,
                    Some(StatusCode::UNSUPPORTED_MEDIA_TYPE),
                ));
            }
        };
        let encoding = encoding.map(str::to_owned);
        let body = tokio::time::timeout(
            Duration::from_millis(logs.0.config.body_timeout_ms),
            to_bytes(request.into_body(), MAX_BATCH_BYTES),
        )
        .await
        .map_err(|_| Status::deadline_exceeded("request body deadline exceeded"))?
        .map_err(|_| Status::out_of_range("request body bytes or interrupted body"))?;
        return logs
            .blocking(admission, move |logs, tenant| {
                let decoded = || {
                    artemis_protocol::decompress(&body, encoding.as_deref(), MAX_BATCH_BYTES)
                        .map_err(|message| {
                            if message == "body exceeds byte limit" {
                                Status::out_of_range(message)
                            } else {
                                Status::invalid_argument(message)
                            }
                        })
                };
                match media {
                    Write::LokiJson => {
                        logs.ingest(
                            tenant,
                            model::decode_json(&decoded()?).map_err(model_status)?,
                        )?;
                        Ok(StatusCode::NO_CONTENT.into_response())
                    }
                    Write::LokiSnappy => {
                        logs.ingest(tenant, model::decode_snappy(&body).map_err(model_status)?)?;
                        Ok(StatusCode::NO_CONTENT.into_response())
                    }
                    Write::Otlp => {
                        let decoded = decoded()?;
                        let request = ExportLogsServiceRequest::decode(decoded.as_slice())
                            .map_err(|_| Status::invalid_argument("invalid OTLP logs protobuf"))?;
                        let response = logs.export_otlp(tenant, request)?;
                        Ok((
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, artemis_protocol::PROTOBUF)],
                            response.encode_to_vec(),
                        )
                            .into_response())
                    }
                }
            })
            .await;
    }
    // Loki takes a query's parameters in a form body too; Artemis Insight POSTs
    // query_range that way (hub, 2026-11-30).
    let form = match *request.method() {
        Method::GET => false,
        Method::POST
            if one_header(request.headers(), "content-type")?
                .and_then(|value| value.split(';').next())
                .map(str::trim)
                == Some("application/x-www-form-urlencoded") =>
        {
            true
        }
        _ => {
            return Ok(failure(
                Status::unimplemented("query requires GET or a form POST"),
                false,
                Some(StatusCode::METHOD_NOT_ALLOWED),
            ));
        }
    };
    let partial = one_header(request.headers(), crate::cluster::PARTIAL_HEADER)?.is_some();
    // Without a ring this ingester answers every stream, as before
    // replication: the header is only sent by queriers with replication.
    let owned = match (
        one_header(request.headers(), crate::cluster::LIVE_HEADER)?,
        &logs.0.ring,
    ) {
        (Some(live), Some(ring)) => {
            Some(crate::cluster::owner_filter(ring, live).map_err(Status::failed_precondition)?)
        }
        (Some(_), None) => {
            return Err(Status::failed_precondition(
                "x-artemis-live needs cluster.ingesters on this ingester",
            ));
        }
        _ => None,
    };
    let categorized =
        one_header(request.headers(), "x-loki-response-encoding-flags")?.is_some_and(|value| {
            value
                .split(',')
                .any(|flag| flag.trim() == "categorize-labels")
        });
    let path = path.to_owned();
    let mut query = request.uri().query().map(str::to_owned);
    if form {
        let body = tokio::time::timeout(
            Duration::from_millis(logs.0.config.body_timeout_ms),
            to_bytes(request.into_body(), MAX_QUERY_FORM_BYTES),
        )
        .await
        .map_err(|_| Status::deadline_exceeded("request body deadline exceeded"))?
        .map_err(|_| Status::out_of_range("query form bytes or interrupted body"))?;
        let body = std::str::from_utf8(&body)
            .map_err(|_| Status::invalid_argument("query form is not UTF-8"))?
            .trim();
        if !body.is_empty() {
            query = Some(match query {
                Some(uri) if !uri.is_empty() => format!("{uri}&{body}"),
                _ => body.to_owned(),
            });
        }
    }
    if let Some(querier) = logs.0.querier.clone() {
        let read = api::parse(
            &path,
            query.as_deref(),
            now_ns().map_err(Status::unavailable)?,
        )?;
        if !matches!(read, api::Read::Constant { .. }) {
            let value = querier
                .read(
                    &admission.tenant,
                    &path,
                    query.as_deref().unwrap_or_default(),
                    read,
                    categorized,
                )
                .await?;
            return json_response(&value);
        }
    }
    logs.blocking(admission, move |logs, tenant| {
        let read = api::parse(
            &path,
            query.as_deref(),
            now_ns().map_err(Status::unavailable)?,
        )?;
        let mut snapshot = logs.with_engine(|engine| read.snapshot(engine, tenant))?;
        if let Some(owned) = owned {
            snapshot = snapshot.only(owned);
        }
        if partial {
            let parts = read
                .partial(&snapshot, tenant)
                .map_err(|error| logs.read_error(error))?
                .ok_or_else(|| Status::invalid_argument("partial reads are metric reads"))?;
            return Ok((
                StatusCode::OK,
                [(header::CONTENT_TYPE, artemis_protocol::PROTOBUF)],
                crate::cluster::Partial::from_parts(parts).encode_to_vec(),
            )
                .into_response());
        }
        // Answered without the engine's lock: a long read over sealed blocks
        // does not hold up pushes.
        let value = read
            .run(&snapshot, tenant, categorized)
            .map_err(|error| logs.read_error(error))?;
        json_response(&value)
    })
    .await
}

fn json_response(value: &serde_json::Value) -> Result<Response, Status> {
    struct Bounded(Vec<u8>);
    impl std::io::Write for Bounded {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            if self.0.len().saturating_add(data.len()) > 8 << 20 {
                return Err(std::io::Error::other("log response bytes"));
            }
            self.0.extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Bounded(Vec::new());
    serde_json::to_writer(&mut output, value)
        .map_err(|_| Status::resource_exhausted("log response bytes"))?;
    Ok(([(header::CONTENT_TYPE, "application/json")], output.0).into_response())
}

fn one_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, Status> {
    let all = headers.get_all(name);
    let mut values = all.iter();
    let value = values
        .next()
        .map(HeaderValue::to_str)
        .transpose()
        .map_err(|_| Status::invalid_argument("invalid header value"))?;
    if values.next().is_some() {
        return Err(Status::invalid_argument("duplicate header"));
    }
    Ok(value)
}

fn model_status(error: model::Error) -> Status {
    match error {
        model::Error::Invalid(message) => Status::invalid_argument(message),
        model::Error::Limit(message) => Status::out_of_range(message),
    }
}

fn failure(error: Status, otlp: bool, override_status: Option<StatusCode>) -> Response {
    let status = override_status.unwrap_or(match error.code() {
        Code::Unauthenticated => StatusCode::UNAUTHORIZED,
        Code::PermissionDenied => StatusCode::FORBIDDEN,
        Code::OutOfRange => StatusCode::PAYLOAD_TOO_LARGE,
        Code::ResourceExhausted => StatusCode::TOO_MANY_REQUESTS,
        Code::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        Code::NotFound => StatusCode::NOT_FOUND,
        Code::DeadlineExceeded => StatusCode::REQUEST_TIMEOUT,
        Code::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    });
    let mut response = if otlp {
        let body = artemis_protocol::RpcStatus {
            code: error.code() as i32,
            message: error.message().into(),
        };
        (
            status,
            [(header::CONTENT_TYPE, artemis_protocol::PROTOBUF)],
            body.encode_to_vec(),
        )
            .into_response()
    } else {
        (status, error.message().to_owned()).into_response()
    };
    if status == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    if matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
    ) {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    }
    response
}

async fn readiness(State(logs): State<Logs>) -> Response {
    let spool = logs.0.distributor.as_ref().is_none_or(|d| d.ready());
    if logs.available() && spool {
        axum::Json(json!({"status": "ready"})).into_response()
    } else {
        failure(
            Status::unavailable("logs unavailable or draining"),
            false,
            None,
        )
    }
}

async fn metrics(State(logs): State<Logs>) -> Response {
    let accepted = logs.0.accepted.load(Ordering::Relaxed);
    let rejected = logs.0.rejected.load(Ordering::Relaxed);
    let mut body = format!(
        "# TYPE artemis_logs_accepted_total counter\nartemis_logs_accepted_total {accepted}\n# TYPE artemis_logs_rejected_requests_total counter\nartemis_logs_rejected_requests_total {rejected}\n"
    );
    body.push_str("# TYPE artemis_logs_rejected_by_reason_total counter\n");
    for ((code, reason), count) in logs
        .0
        .rejections
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
    {
        body.push_str(&format!(
            "artemis_logs_rejected_by_reason_total{{code=\"{code}\",reason=\"{reason}\"}} {count}\n"
        ));
    }
    // try_lock: a scrape never waits behind a seal or a long query.
    if let Ok(engine) = logs.0.engine.try_lock() {
        let (blocks, footer_bytes) = engine.sealed_blocks();
        body.push_str(&format!(
            "# TYPE artemis_logs_sealed_blocks gauge\nartemis_logs_sealed_blocks {blocks}\n# TYPE artemis_logs_sealed_footer_bytes gauge\nartemis_logs_sealed_footer_bytes {footer_bytes}\n"
        ));
        let tallies = engine.tallies();
        body.push_str(&format!(
            "# TYPE artemis_logs_kept_count_files gauge\nartemis_logs_kept_count_files {}\n# TYPE artemis_logs_counted_frames_total counter\nartemis_logs_counted_frames_total{{from=\"kept\"}} {}\nartemis_logs_counted_frames_total{{from=\"lines\"}} {}\n",
            tallies.files(),
            tallies.kept.load(Ordering::Relaxed),
            tallies.read.load(Ordering::Relaxed),
        ));
    }
    body.push_str(
        &logs
            .0
            .runtime
            .metrics_text("logs", logs.0.healthy.load(Ordering::Acquire)),
    );
    if let Some(distributor) = &logs.0.distributor {
        distributor.stats(&mut body);
    }
    (
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
        Body::from(body),
    )
        .into_response()
}

async fn settings(State(logs): State<Logs>) -> Response {
    axum::Json(logs.0.runtime.get()).into_response()
}

async fn update_settings(
    State(logs): State<Logs>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok());
    match logs.0.runtime.update(authorization, &body) {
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

fn now_ns() -> Result<u64, &'static str> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "system clock before epoch")?
        .as_nanos();
    u64::try_from(nanos)
        .ok()
        .filter(|time| *time <= model::MAX_TIME_NS)
        .ok_or("system clock exceeds supported nanoseconds")
}

pub fn retention_floor(retention_secs: u64) -> Result<u64, &'static str> {
    Ok(now_ns()?.saturating_sub(retention_secs.saturating_mul(1_000_000_000)))
}

/// Times each data request for `artemis_logs_request_duration_seconds`.
async fn timed(
    axum::extract::State(this): axum::extract::State<Logs>,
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
    State(this): State<Logs>,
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
            .snapshots("logs", call, authorization.as_deref(), |snapshot| {
                let engine = this
                    .0
                    .engine
                    .lock()
                    .map_err(|_| "logs state lock failed".to_owned())?;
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
