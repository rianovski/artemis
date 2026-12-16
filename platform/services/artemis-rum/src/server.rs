use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::json;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use zeroize::Zeroizing;

use crate::{
    auth::{Keyring, Permission, Project},
    config::Config,
    engine::{Engine, StoreError},
    model::{EventBatch, Platform, Scope, Session, SessionStart, StreamPosition, valid_id},
    symbols::{ArtifactBinding, ErrorPosition, SymbolError, SymbolStore},
};

type HttpResult<T> = Result<T, StatusCode>;
const PUBLIC_KEY: &str = "x-artemis-project-key";
const SESSION_ID: &str = "x-artemis-session-id";
const ROOT: &str = "/v1/rum/sessions";
const PRIVATE: &str = "/api/v1/rum/sessions";
const ERROR_GROUPS: &str = "/api/v1/rum/explore/error-groups";
const SYMBOLS: &str = "/api/v1/rum/symbols";

fn error_symbols_path(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix(PRIVATE)?.strip_prefix('/')?;
    let (session, rest) = rest.split_once("/errors/")?;
    let event = rest.strip_suffix("/symbols")?;
    (valid_id(session) && valid_id(event)).then(|| (session.to_owned(), event.to_owned()))
}
#[derive(Clone, Copy)]
enum ErrorRoute {
    Detail,
    Sessions,
    Releases,
}
fn error_group_path(path: &str) -> Option<(String, ErrorRoute)> {
    let rest = path.strip_prefix(ERROR_GROUPS)?.strip_prefix('/')?;
    let (id, suffix) = rest
        .split_once('/')
        .map_or((rest, None), |(id, suffix)| (id, Some(suffix)));
    if !crate::errors::valid_group_id(id) {
        return None;
    }
    let route = match suffix {
        None => ErrorRoute::Detail,
        Some("sessions") => ErrorRoute::Sessions,
        Some("releases") => ErrorRoute::Releases,
        _ => return None,
    };
    Some((id.to_owned(), route))
}

#[derive(Default)]
struct Rate {
    second: u64,
    requests: u64,
    minute: u64,
    bootstraps: u64,
}
struct ProjectBudget {
    ingest: Arc<Semaphore>,
    query: Arc<Semaphore>,
    rate: Mutex<Rate>,
}
struct Shared {
    config: Config,
    keys: Keyring,
    engine: Engine,
    symbols: SymbolStore,
    ready: AtomicBool,
    ingest: Arc<Semaphore>,
    query: Arc<Semaphore>,
    projects: BTreeMap<Scope, ProjectBudget>,
}
#[derive(Clone)]
pub struct Rum {
    shared: Arc<Shared>,
}
struct Admission {
    _global: OwnedSemaphorePermit,
    _project: OwnedSemaphorePermit,
}

impl Rum {
    pub fn open(config: Config) -> Result<Self, Box<dyn std::error::Error>> {
        config.validate()?;
        let keys = Keyring::new(&config).map_err(std::io::Error::other)?;
        let engine = Engine::open(&config.data_dir, config.limits(), &config.storage())?;
        let symbols = SymbolStore::open(&config.data_dir.join("symbols"), config.symbols.clone())?;
        let projects = config
            .projects
            .iter()
            .map(|project| {
                (
                    project.scope(),
                    ProjectBudget {
                        ingest: Arc::new(Semaphore::new(config.max_project_requests)),
                        query: Arc::new(Semaphore::new(config.max_project_requests)),
                        rate: Mutex::new(Rate::default()),
                    },
                )
            })
            .collect();
        Ok(Self {
            shared: Arc::new(Shared {
                ingest: Arc::new(Semaphore::new(config.max_inflight_requests)),
                query: Arc::new(Semaphore::new(config.max_inflight_requests)),
                config,
                keys,
                engine,
                symbols,
                ready: AtomicBool::new(true),
                projects,
            }),
        })
    }
    pub fn ingest_router(&self) -> Router {
        Router::new().fallback(ingest).with_state(self.clone())
    }
    pub fn query_router(&self) -> Router {
        Router::new().fallback(query).with_state(self.clone())
    }
    pub fn admin_router(&self) -> Router {
        Router::new().fallback(admin).with_state(self.clone())
    }
    pub fn begin_shutdown(&self) {
        self.shared.ready.store(false, Ordering::Release);
    }
    pub fn ready(&self) -> bool {
        self.shared.ready.load(Ordering::Acquire) && self.shared.engine.healthy()
    }

    fn admit(&self, scope: &Scope, private: bool, bootstrap: bool) -> HttpResult<Admission> {
        if !self.ready() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let budget = self
            .shared
            .projects
            .get(scope)
            .ok_or(StatusCode::UNAUTHORIZED)?;
        let (global, local) = if private {
            (&self.shared.query, &budget.query)
        } else {
            (&self.shared.ingest, &budget.ingest)
        };
        let global = global
            .clone()
            .try_acquire_owned()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let project = local
            .clone()
            .try_acquire_owned()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        if !private {
            let mut rate = budget
                .rate
                .lock()
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            let now = now_ms() / 1000;
            if rate.second != now {
                rate.second = now;
                rate.requests = 0;
            }
            if rate.minute != now / 60 {
                rate.minute = now / 60;
                rate.bootstraps = 0;
            }
            if rate.requests >= self.shared.config.max_requests_per_second
                || (bootstrap && rate.bootstraps >= self.shared.config.max_bootstraps_per_minute)
            {
                return Err(StatusCode::TOO_MANY_REQUESTS);
            }
            rate.requests += 1;
            if bootstrap {
                rate.bootstraps += 1;
            }
        }
        Ok(Admission {
            _global: global,
            _project: project,
        })
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}
fn single<'a>(headers: &'a HeaderMap, name: &str) -> HttpResult<Option<&'a str>> {
    if headers.get_all(name).iter().count() > 1 {
        return Err(StatusCode::BAD_REQUEST);
    }
    headers
        .get(name)
        .map(|v| v.to_str().map_err(|_| StatusCode::BAD_REQUEST))
        .transpose()
}
fn headers_valid(headers: &HeaderMap) -> HttpResult<()> {
    for name in [
        PUBLIC_KEY,
        SESSION_ID,
        "authorization",
        "origin",
        "content-type",
        "content-encoding",
        "content-length",
        "access-control-request-method",
        "access-control-request-headers",
    ] {
        single(headers, name)?;
    }
    if headers.keys().any(|name| {
        matches!(
            name.as_str(),
            "x-artemis-tenant" | "x-artemis-project" | "x-tenant-id" | "x-project-id"
        )
    }) {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}
fn json_response<T: Serialize>(status: StatusCode, value: T) -> Response {
    let mut response = (status, Json(value)).into_response();
    response
        .headers_mut()
        .insert("cache-control", HeaderValue::from_static("no-store"));
    response
}
fn failure(status: StatusCode) -> Response {
    let mut response = json_response(
        status,
        json!({"error":status.canonical_reason().unwrap_or("request failed")}),
    );
    if status == StatusCode::TOO_MANY_REQUESTS {
        response
            .headers_mut()
            .insert("retry-after", HeaderValue::from_static("1"));
    }
    response
}
fn finish(result: HttpResult<Response>) -> Response {
    result.unwrap_or_else(failure)
}
fn cors(mut response: Response, origin: Option<&str>) -> Response {
    response
        .headers_mut()
        .insert("vary", HeaderValue::from_static("Origin"));
    if let Some(origin) = origin.and_then(|origin| HeaderValue::from_str(origin).ok()) {
        response
            .headers_mut()
            .insert("access-control-allow-origin", origin);
        response.headers_mut().insert(
            "access-control-expose-headers",
            HeaderValue::from_static("Retry-After"),
        );
    }
    response
}
fn origin_allowed(project: &Project, platform: Platform, origin: Option<&str>) -> HttpResult<()> {
    if !project.allows_platform(platform) {
        return Err(StatusCode::FORBIDDEN);
    }
    if origin.is_some_and(|origin| !project.allows_origin(origin))
        || (platform == Platform::Web && origin.is_none())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}
async fn encoded_body(request: Request, config: &Config) -> HttpResult<(Vec<u8>, Option<String>)> {
    encoded_body_limit(request, config.body_limit_bytes, config.body_timeout_ms).await
}
async fn encoded_body_limit(
    request: Request,
    limit: usize,
    timeout_ms: u64,
) -> HttpResult<(Vec<u8>, Option<String>)> {
    let media =
        single(request.headers(), "content-type")?.ok_or(StatusCode::UNSUPPORTED_MEDIA_TYPE)?;
    if !media
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let encoding = single(request.headers(), "content-encoding")?.map(str::to_owned);
    if !matches!(encoding.as_deref(), None | Some("identity" | "gzip")) {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    if let Some(length) = single(request.headers(), "content-length")?
        && length
            .parse::<usize>()
            .map_err(|_| StatusCode::BAD_REQUEST)?
            > limit
    {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let body = tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        to_bytes(request.into_body(), limit),
    )
    .await
    .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
    .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    Ok((body.to_vec(), encoding))
}
fn decode<T: serde::de::DeserializeOwned>(
    body: &[u8],
    encoding: Option<&str>,
    limit: usize,
) -> HttpResult<T> {
    let body = artemis_protocol::decompress(body, encoding, limit).map_err(|error| {
        if error == "body exceeds byte limit" {
            StatusCode::PAYLOAD_TOO_LARGE
        } else {
            StatusCode::BAD_REQUEST
        }
    })?;
    serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)
}
fn store_error(error: StoreError) -> StatusCode {
    match error {
        StoreError::NotFound => StatusCode::NOT_FOUND,
        StoreError::Conflict | StoreError::Gap { .. } => StatusCode::CONFLICT,
        StoreError::Quota => StatusCode::TOO_MANY_REQUESTS,
        StoreError::Invalid(_) => StatusCode::BAD_REQUEST,
        StoreError::Storage => StatusCode::SERVICE_UNAVAILABLE,
    }
}
fn random_hex<const N: usize>() -> HttpResult<String> {
    let mut bytes = Zeroizing::new([0; N]);
    getrandom::fill(bytes.as_mut()).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
fn valid_request(request: &Request) -> HttpResult<()> {
    if request.uri().path().len() > 256
        || request
            .uri()
            .query()
            .is_some_and(|query| query.len() > 1024)
    {
        return Err(StatusCode::URI_TOO_LONG);
    }
    headers_valid(request.headers())
}
fn event_path<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(root)?.strip_prefix('/')?;
    let id = rest.strip_suffix("/events")?;
    valid_id(id).then_some(id)
}
fn session_path<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    let id = path.strip_prefix(root)?.strip_prefix('/')?;
    valid_id(id).then_some(id)
}
fn stream_path<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(root)?.strip_prefix('/')?;
    let id = rest.strip_suffix("/streams")?;
    valid_id(id).then_some(id)
}
fn replay_path<'a>(path: &'a str, root: &str) -> Option<(&'a str, Option<&'a str>)> {
    let rest = path.strip_prefix(root)?.strip_prefix('/')?;
    let (id, tail) = rest.split_once("/replay")?;
    if !valid_id(id) {
        return None;
    }
    if tail.is_empty() {
        return Some((id, None));
    }
    let blob = tail.strip_prefix('/')?;
    valid_id(blob).then_some((id, Some(blob)))
}

async fn ingest(State(rum): State<Rum>, request: Request) -> Response {
    if let Err(status) = valid_request(&request) {
        return cors(failure(status), None);
    }
    if request.method() == Method::OPTIONS {
        return finish(preflight(&rum, &request));
    }
    let origin = single(request.headers(), "origin")
        .ok()
        .flatten()
        .map(str::to_owned);
    let allowed_origin = single(request.headers(), PUBLIC_KEY)
        .ok()
        .flatten()
        .and_then(|token| rum.shared.keys.project_key(token))
        .and_then(|project| {
            origin
                .as_deref()
                .filter(|origin| project.allows_origin(origin))
        })
        .map(str::to_owned);
    cors(
        finish(ingest_inner(rum, request).await),
        allowed_origin.as_deref(),
    )
}
fn preflight(rum: &Rum, request: &Request) -> HttpResult<Response> {
    if request.uri().path() != ROOT
        && event_path(request.uri().path(), ROOT).is_none()
        && !replay_path(request.uri().path(), ROOT).is_some_and(|(_, blob)| blob.is_none())
    {
        return Err(StatusCode::NOT_FOUND);
    }
    if request.uri().query().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let origin = single(request.headers(), "origin")?.ok_or(StatusCode::FORBIDDEN)?;
    if !rum
        .shared
        .config
        .projects
        .iter()
        .any(|project| project.allows_platform(Platform::Web) && project.allows_origin(origin))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    if single(request.headers(), "access-control-request-method")? != Some("POST") {
        return Err(StatusCode::FORBIDDEN);
    }
    if single(request.headers(), "access-control-request-headers")?.is_some_and(|headers| {
        headers.len() > 512
            || headers.split(',').any(|header| {
                !matches!(
                    header.trim().to_ascii_lowercase().as_str(),
                    PUBLIC_KEY | SESSION_ID | "authorization" | "content-type" | "content-encoding"
                )
            })
    }) {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut response = cors(
        json_response(StatusCode::NO_CONTENT, json!(null)),
        Some(origin),
    );
    *response.body_mut() = Body::empty();
    response.headers_mut().insert(
        "access-control-allow-methods",
        HeaderValue::from_static("POST"),
    );
    response.headers_mut().insert(
        "access-control-allow-headers",
        HeaderValue::from_static(
            "x-artemis-project-key, x-artemis-session-id, authorization, content-type, content-encoding",
        ),
    );
    response.headers_mut().insert(
        "vary",
        HeaderValue::from_static(
            "Origin, Access-Control-Request-Method, Access-Control-Request-Headers",
        ),
    );
    Ok(response)
}
async fn ingest_inner(rum: Rum, request: Request) -> HttpResult<Response> {
    let path = request.uri().path().to_owned();
    let bootstrap = path == ROOT;
    let replay = replay_path(&path, ROOT).filter(|(_, blob)| blob.is_none());
    let replay_upload = replay.is_some();
    let id = event_path(&path, ROOT)
        .or_else(|| replay.map(|(id, _)| id))
        .map(str::to_owned);
    if !bootstrap && id.is_none() {
        return Err(StatusCode::NOT_FOUND);
    }
    if request.method() != Method::POST {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    if request.uri().query().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let project = rum
        .shared
        .keys
        .project_key(single(request.headers(), PUBLIC_KEY)?.ok_or(StatusCode::UNAUTHORIZED)?)
        .ok_or(StatusCode::UNAUTHORIZED)?
        .clone();
    let admission = rum.admit(&project.scope(), false, bootstrap)?;
    let origin = single(request.headers(), "origin")?.map(str::to_owned);
    let capability = single(request.headers(), "authorization")?
        .map(|source| {
            artemis_auth::bearer(source)
                .map(str::to_owned)
                .ok_or(StatusCode::UNAUTHORIZED)
        })
        .transpose()?
        .map(Zeroizing::new);
    if !bootstrap && capability.is_none() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let requested_id = single(request.headers(), SESSION_ID)?.map(str::to_owned);
    if bootstrap {
        if requested_id.is_some() != capability.is_some()
            || requested_id.as_deref().is_some_and(|id| !valid_id(id))
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    } else if requested_id.is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let (body, encoding) = encoded_body(request, &rum.shared.config).await?;
    tokio::task::spawn_blocking(move || {
        let _admission = admission;
        let now = now_ms();
        let scope = project.scope();
        if bootstrap {
            let start: SessionStart = decode(
                &body,
                encoding.as_deref(),
                rum.shared.config.decoded_limit_bytes,
            )?;
            start.validate().map_err(|_| StatusCode::BAD_REQUEST)?;
            origin_allowed(&project, start.platform, origin.as_deref())?;
            let resumable = requested_id.is_some();
            let id = match requested_id {
                Some(id) => id,
                None => random_hex::<16>()?,
            };
            let token = match capability {
                Some(token) => token,
                None => Zeroizing::new(random_hex::<32>()?),
            };
            let expires = now
                .checked_add(rum.shared.config.session_ttl_secs * 1000)
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
            let session = Session {
                id: id.clone(),
                scope,
                start,
                created_at_ms: now,
                expires_at_ms: expires,
                capability_hash: artemis_auth::encode_verifier(
                    &artemis_auth::hash_token(token.as_bytes())
                        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?,
                ),
            };
            let expires = if resumable {
                rum.shared
                    .engine
                    .create_or_resume_session(session, now)
                    .map_err(store_error)?
                    .expires_at_ms
            } else {
                rum.shared
                    .engine
                    .create_session(session)
                    .map_err(store_error)?;
                expires
            };
            Ok(json_response(
                StatusCode::CREATED,
                json!({"session_id":id,"ingest_token":token.as_str(),"expires_at_ms":expires}),
            ))
        } else {
            let id = id.ok_or(StatusCode::NOT_FOUND)?;
            let session = rum
                .shared
                .engine
                .get_session(&scope, &id, now)
                .map_err(store_error)?
                .ok_or(StatusCode::NOT_FOUND)?;
            let digest = artemis_auth::hash_token(
                capability
                    .as_ref()
                    .ok_or(StatusCode::UNAUTHORIZED)?
                    .as_bytes(),
            )
            .ok_or(StatusCode::UNAUTHORIZED)?;
            let verifier = artemis_auth::decode_verifier(&session.capability_hash)
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
            if !artemis_auth::matches(&verifier, &digest) {
                return Err(StatusCode::UNAUTHORIZED);
            }
            if now >= session.expires_at_ms {
                return Err(StatusCode::UNAUTHORIZED);
            }
            origin_allowed(&project, session.start.platform, origin.as_deref())?;
            if replay_upload {
                if !session.start.consent.replay {
                    return Err(StatusCode::FORBIDDEN);
                }
                let batch: crate::replay::ReplayBatch = decode(
                    &body,
                    encoding.as_deref(),
                    rum.shared
                        .config
                        .decoded_limit_bytes
                        .min(crate::replay::MAX_DECODED_BYTES),
                )?;
                let receipt = rum
                    .shared
                    .engine
                    .append_replay(&scope, &id, &batch, now)
                    .map_err(store_error)?;
                return Ok(json_response(StatusCode::OK, receipt));
            }
            let batch: EventBatch = decode(
                &body,
                encoding.as_deref(),
                rum.shared.config.decoded_limit_bytes,
            )?;
            batch.validate().map_err(|_| StatusCode::BAD_REQUEST)?;
            let receipt = rum
                .shared
                .engine
                .append(&scope, &id, &batch, now)
                .map_err(store_error)?;
            Ok(json_response(StatusCode::OK, receipt))
        }
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}

fn parameters(query: Option<&str>, allowed: &[&str]) -> HttpResult<BTreeMap<String, String>> {
    let mut params = BTreeMap::new();
    for (key, value) in url::form_urlencoded::parse(query.unwrap_or("").as_bytes()) {
        if !allowed.contains(&key.as_ref())
            || params
                .insert(key.into_owned(), value.into_owned())
                .is_some()
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    Ok(params)
}
fn number(params: &BTreeMap<String, String>, name: &str) -> HttpResult<Option<u64>> {
    params
        .get(name)
        .map(|value| value.parse::<u64>().map_err(|_| StatusCode::BAD_REQUEST))
        .transpose()
}
fn symbol_error(error: SymbolError) -> StatusCode {
    match error {
        SymbolError::Invalid(_) => StatusCode::BAD_REQUEST,
        SymbolError::Unsupported => StatusCode::UNPROCESSABLE_ENTITY,
        SymbolError::Conflict => StatusCode::CONFLICT,
        SymbolError::Quota => StatusCode::TOO_MANY_REQUESTS,
        SymbolError::Storage => StatusCode::SERVICE_UNAVAILABLE,
    }
}
async fn upload_symbols(rum: Rum, request: Request) -> HttpResult<Response> {
    if request.method() != Method::POST {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    if single(request.headers(), PUBLIC_KEY)?.is_some() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let token = artemis_auth::bearer(
        single(request.headers(), "authorization")?.ok_or(StatusCode::UNAUTHORIZED)?,
    )
    .ok_or(StatusCode::UNAUTHORIZED)?;
    let identity = rum
        .shared
        .keys
        .reader(token)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !identity.allows(Permission::SymbolsWrite) {
        return Err(StatusCode::FORBIDDEN);
    }
    let admission = rum.admit(&identity.scope, true, false)?;
    let params = parameters(
        request.uri().query(),
        &[
            "platform",
            "application",
            "release",
            "build_id",
            "artifact_id",
            "architecture",
        ],
    )?;
    let required = |name: &str| params.get(name).cloned().ok_or(StatusCode::BAD_REQUEST);
    let binding = ArtifactBinding {
        platform: match required("platform")?.as_str() {
            "web" => Platform::Web,
            "react_native" => Platform::ReactNative,
            "android" | "ios" | "flutter" => return Err(StatusCode::UNPROCESSABLE_ENTITY),
            _ => return Err(StatusCode::BAD_REQUEST),
        },
        application: required("application")?,
        release: required("release")?,
        build_id: required("build_id")?,
        artifact_id: required("artifact_id")?,
        architecture: params.get("architecture").cloned(),
    };
    let (body, encoding) = encoded_body_limit(
        request,
        rum.shared.config.symbols.max_upload_bytes,
        rum.shared.config.body_timeout_ms,
    )
    .await?;
    tokio::task::spawn_blocking(move || {
        let _admission = admission;
        let raw = artemis_protocol::decompress(
            &body,
            encoding.as_deref(),
            rum.shared.config.symbols.max_upload_bytes,
        )
        .map_err(|error| {
            if error == "body exceeds byte limit" {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            }
        })?;
        let result = rum
            .shared
            .symbols
            .upload(&identity.scope, &binding, &raw)
            .map_err(symbol_error)?;
        let status = if result.duplicate {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        };
        let mut response = json_response(status, result);
        response.headers_mut().insert(
            "x-artemis-tenant",
            HeaderValue::from_str(&identity.scope.tenant)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
        );
        response.headers_mut().insert(
            "x-artemis-project",
            HeaderValue::from_str(&identity.scope.project)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
        );
        Ok(response)
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
}
async fn query(State(rum): State<Rum>, request: Request) -> Response {
    finish(query_inner(rum, request).await)
}
async fn query_inner(rum: Rum, request: Request) -> HttpResult<Response> {
    valid_request(&request)?;
    let path = request.uri().path().to_owned();
    if path == SYMBOLS {
        return upload_symbols(rum, request).await;
    }
    let error_symbols = error_symbols_path(&path);
    let replay =
        replay_path(&path, PRIVATE).map(|(id, blob)| (id.to_owned(), blob.map(str::to_owned)));
    let explore = matches!(
        path.as_str(),
        "/api/v1/rum/explore/sessions" | "/api/v1/rum/explore/overview"
    );
    let timeline_id = path
        .strip_suffix("/timeline")
        .and_then(|p| session_path(p, PRIVATE))
        .map(str::to_owned);
    let summary_id = path
        .strip_suffix("/summary")
        .and_then(|p| session_path(p, PRIVATE))
        .map(str::to_owned);
    let group_list = path == ERROR_GROUPS;
    let group_route = error_group_path(&path);
    let session_groups = path
        .strip_suffix("/error-groups")
        .and_then(|p| session_path(p, PRIVATE))
        .map(str::to_owned);
    let list = path == PRIVATE;
    let event_id = event_path(&path, PRIVATE).map(str::to_owned);
    let stream_session = stream_path(&path, PRIVATE).map(str::to_owned);
    let session_id = session_path(&path, PRIVATE).map(str::to_owned);
    if !list
        && !explore
        && !group_list
        && group_route.is_none()
        && session_groups.is_none()
        && timeline_id.is_none()
        && summary_id.is_none()
        && event_id.is_none()
        && session_id.is_none()
        && stream_session.is_none()
        && replay.is_none()
        && error_symbols.is_none()
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let erase = request.method() == Method::DELETE && session_id.is_some();
    if request.method() != Method::GET && !erase {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    if single(request.headers(), PUBLIC_KEY)?.is_some() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let token = artemis_auth::bearer(
        single(request.headers(), "authorization")?.ok_or(StatusCode::UNAUTHORIZED)?,
    )
    .ok_or(StatusCode::UNAUTHORIZED)?;
    let reader = rum
        .shared
        .keys
        .reader(token)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !reader.allows(if erase {
        Permission::PrivacyErase
    } else if replay.is_some() {
        Permission::ReplayRead
    } else {
        Permission::RumRead
    }) {
        return Err(StatusCode::FORBIDDEN);
    }
    let admission = rum.admit(&reader.scope, true, false)?;
    let params = parameters(
        request.uri().query(),
        if explore {
            &[
                "from_ms",
                "to_ms",
                "platform",
                "application",
                "release",
                "has_error",
                "after",
                "limit",
            ]
        } else if list
            || replay.as_ref().is_some_and(|(_, blob)| blob.is_none())
            || stream_session.is_some()
            || timeline_id.is_some()
            || group_list
            || session_groups.is_some()
            || group_route
                .as_ref()
                .is_some_and(|(_, route)| !matches!(route, ErrorRoute::Detail))
        {
            &["after", "limit"]
        } else if error_symbols.is_some() {
            &["stream_id", "epoch", "sequence"]
        } else if event_id.is_some() {
            &["stream_id", "epoch", "after_sequence", "limit"]
        } else {
            &[]
        },
    )?;
    let limit = number(&params, "limit")?.unwrap_or(50);
    if !(1..=100).contains(&limit) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let filter = crate::explore::SessionFilter {
        from_ms: number(&params, "from_ms")?.unwrap_or(0),
        to_ms: number(&params, "to_ms")?.unwrap_or(crate::model::MAX_TIMESTAMP_MS),
        platform: params
            .get("platform")
            .map(|v| match v.as_str() {
                "web" => Ok(Platform::Web),
                "android" => Ok(Platform::Android),
                "ios" => Ok(Platform::Ios),
                "react_native" => Ok(Platform::ReactNative),
                "flutter" => Ok(Platform::Flutter),
                _ => Err(StatusCode::BAD_REQUEST),
            })
            .transpose()?,
        application: params.get("application").cloned(),
        release: params.get("release").cloned(),
        has_error: params
            .get("has_error")
            .map(|v| match v.as_str() {
                "true" => Ok(true),
                "false" => Ok(false),
                _ => Err(StatusCode::BAD_REQUEST),
            })
            .transpose()?,
    };
    if !filter.validate() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let stream = params.get("stream_id").cloned();
    if (event_id.is_some() || error_symbols.is_some()) && !stream.as_deref().is_some_and(valid_id) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let epoch = number(&params, "epoch")?.unwrap_or(0);
    let error_sequence = number(&params, "sequence")?;
    if error_symbols.is_some() && error_sequence.is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let after_sequence = number(&params, "after_sequence")?;
    let after = params.get("after").cloned();
    let stream_after = if stream_session.is_some() {
        after
            .as_deref()
            .map(|cursor| StreamPosition::parse(cursor).ok_or(StatusCode::BAD_REQUEST))
            .transpose()?
    } else {
        None
    };
    if list && after.as_deref().is_some_and(|id| !valid_id(id)) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if request.headers().contains_key("content-encoding") {
        return Err(StatusCode::BAD_REQUEST);
    }
    let body = tokio::time::timeout(
        Duration::from_millis(rum.shared.config.body_timeout_ms),
        to_bytes(request.into_body(), 0),
    )
    .await
    .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
    .map_err(|_| StatusCode::BAD_REQUEST)?;
    if !body.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let tenant_header =
        HeaderValue::from_str(&reader.scope.tenant).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let project_header = HeaderValue::from_str(&reader.scope.project)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    tokio::task::spawn_blocking(move || {
        let _admission = admission;
        let engine = &rum.shared.engine;
        let scope = &reader.scope;
        let now = now_ms();
        if let Some((session, event)) = error_symbols {
            let position = ErrorPosition { event_id: event, stream_id: stream.ok_or(StatusCode::BAD_REQUEST)?, epoch,
                sequence: error_sequence.ok_or(StatusCode::BAD_REQUEST)? };
            Ok(json_response(StatusCode::OK, engine.symbolicate_error(&rum.shared.symbols, scope, &session, &position).map_err(store_error)?))
        } else if let Some((id, blob)) = replay {
            if let Some(blob) = blob {
                let raw = engine.replay_chunk(scope, &id, &blob).map_err(store_error)?;
                let mut response = Response::new(Body::from(raw));
                response.headers_mut().insert("content-type", HeaderValue::from_static("application/json"));
                response.headers_mut().insert("cache-control", HeaderValue::from_static("no-store"));
                response.headers_mut().insert("x-content-type-options", HeaderValue::from_static("nosniff"));
                response.headers_mut().insert("content-security-policy", HeaderValue::from_static("default-src 'none'; sandbox"));
                response.headers_mut().insert("content-disposition", HeaderValue::from_static("attachment; filename=\"replay.json\""));
                Ok(response)
            } else {
                Ok(json_response(StatusCode::OK, engine.replay_chunks(scope, &id, after.as_deref(), limit as usize).map_err(store_error)?))
            }
        } else if group_list {
            Ok(json_response(StatusCode::OK,engine.error_groups(scope,after.as_deref(),limit as usize).map_err(store_error)?))
        } else if let Some((id,route)) = group_route {
            match route {
                ErrorRoute::Detail => Ok(json_response(StatusCode::OK,engine.error_group(scope,&id).map_err(store_error)?)),
                ErrorRoute::Sessions => Ok(json_response(StatusCode::OK,engine.error_group_sessions(scope,&id,after.as_deref(),limit as usize).map_err(store_error)?)),
                ErrorRoute::Releases => Ok(json_response(StatusCode::OK,engine.error_group_releases(scope,&id,after.as_deref(),limit as usize).map_err(store_error)?)),
            }
        } else if let Some(id) = session_groups {
            Ok(json_response(StatusCode::OK,engine.session_error_groups(scope,&id,after.as_deref(),limit as usize).map_err(store_error)?))
        } else if explore {
            let page = engine.explore_sessions(scope,&filter,after.as_deref(),limit as usize).map_err(store_error)?;
            if path.ends_with("/overview") {
                let mut aggregates = crate::explore::SessionSummary::default();
                let mut sessions_with_errors = 0;
                for session in &page.sessions {
                    aggregates.merge(&session.summary);
                    if session.summary.error_count > 0 { sessions_with_errors += 1; }
                }
                Ok(json_response(StatusCode::OK,json!({"session_count":page.sessions.len(),"sessions_with_errors":sessions_with_errors,"aggregates":aggregates,"next_cursor":page.next_cursor,"scanned":page.scanned,"complete":page.complete,"coverage":{"counts":"exact_observed_page","sampling":"missing","population_estimate":"missing","vitals":"latest_metric_instance","window":"session_created_at"}})))
            } else { Ok(json_response(StatusCode::OK,page)) }
        } else if let Some(id) = timeline_id {
            Ok(json_response(StatusCode::OK,engine.timeline(scope,&id,after.as_deref(),limit as usize).map_err(store_error)?))
        } else if let Some(id) = summary_id {
            Ok(json_response(StatusCode::OK,engine.session_summary(scope,&id).map_err(store_error)?))
        } else if list {
            let sessions = engine.list_sessions(scope,after.as_deref(),limit as usize,now).map_err(store_error)?;
            Ok(json_response(StatusCode::OK,json!({"sessions":sessions.iter().map(Session::public).collect::<Vec<_>>()})))
        } else if let Some(id) = stream_session {
            let streams = engine.streams(scope,&id,stream_after.as_ref(),limit as usize).map_err(store_error)?;
            Ok(json_response(StatusCode::OK,json!({"streams":streams})))
        } else if let Some(id) = event_id {
            let events = engine.events(scope,&id,&stream.ok_or(StatusCode::BAD_REQUEST)?,epoch,after_sequence,limit as usize,now).map_err(store_error)?;
            Ok(json_response(StatusCode::OK,json!({"events":events})))
        } else {
            let id = session_id.ok_or(StatusCode::NOT_FOUND)?;
            if erase {
                engine.erase(scope,&id,now).map_err(store_error)?;
                Ok(json_response(StatusCode::OK,json!({"access_blocked":true,"logical_records_removed":true,"physical_purge_complete":false})))
            } else {
                let session = engine.get_session(scope,&id,now).map_err(store_error)?.ok_or(StatusCode::NOT_FOUND)?;
                Ok(json_response(StatusCode::OK,session.public()))
            }
        }
    }).await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?.map(|mut response| {
        response.headers_mut().insert("x-artemis-tenant",tenant_header);
        response.headers_mut().insert("x-artemis-project",project_header);
        response
    })
}
async fn admin(State(rum): State<Rum>, request: Request) -> Response {
    if let Err(status) = valid_request(&request) {
        return failure(status);
    }
    if request.method() != Method::GET || request.uri().query().is_some() {
        return failure(StatusCode::NOT_FOUND);
    }
    match request.uri().path() {
        "/health" | "/healthz" => json_response(StatusCode::OK, json!({"status":"ok"})),
        "/ready" | "/readyz" => json_response(
            if rum.ready() {
                StatusCode::OK
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            },
            json!({"ready":rum.ready()}),
        ),
        _ => failure(StatusCode::NOT_FOUND),
    }
}
