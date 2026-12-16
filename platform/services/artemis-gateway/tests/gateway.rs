use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use artemis_config::GatewayConfig;
use artemis_gateway::{Gateway, auth, limiter::Bucket};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::State,
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsPartialSuccess, ExportMetricsServiceResponse,
};
use prost::Message;
use tower::ServiceExt;

const TOKEN_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TOKEN_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const HASH_A: &str = "66d34fba71f8f450f7e45598853e53bfc23bbd129027cbb131a2f4ffd7878cd0";
const HASH_B: &str = "f01b57226261ae3756b93936e1c4e6b849f9a5b0933fa3b91843bf4195b9d964";

#[tokio::test]
async fn explicit_backend_secret_replaces_client_authority_and_preserves_remote_write() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let app = Router::new().route(
        "/api/v1/write",
        post(move |headers: HeaderMap, body: Bytes| {
            let calls = observed.clone();
            async move {
                assert_eq!(headers["authorization"], format!("Bearer {TOKEN_B}"));
                assert_eq!(headers["x-scope-orgid"], "alpha");
                assert_eq!(headers["content-encoding"], "snappy");
                assert_eq!(headers["x-prometheus-remote-write-version"], "0.1.0");
                assert!(
                    headers["user-agent"]
                        .to_str()
                        .unwrap()
                        .starts_with("artemis-gateway/")
                );
                assert!(
                    artemis_protocol::remote_write::decode(&body, 262_144)
                        .unwrap()
                        .timeseries
                        .is_empty()
                );
                calls.fetch_add(1, Ordering::Relaxed);
                StatusCode::NO_CONTENT
            }
        }),
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let source = format!(
        "audit_log=false\n[[tenants]]\nid='alpha'\ntoken_sha256='{HASH_A}'\nupstream_token_env='ARTEMIS_BACKEND_TOKEN'\n[tenants.routes]\n'/api/v1/write'='http://{address}/api/v1/write'"
    );
    let config = GatewayConfig::parse(&source).unwrap();
    assert!(Gateway::start_with_secrets(config.clone(), |_| None).is_err());
    let error = Gateway::start_with_secrets(config.clone(), |_| {
        Some(zeroize::Zeroizing::new("never log this raw secret".into()))
    })
    .err()
    .unwrap();
    assert!(!error.to_string().contains("never log"));
    let mut gateway = Gateway::start_with_secrets(config, |name| {
        assert_eq!(name, "ARTEMIS_BACKEND_TOKEN");
        Some(zeroize::Zeroizing::new(TOKEN_B.into()))
    })
    .unwrap();
    let app = gateway.data_router();
    let body = artemis_protocol::remote_write::encode(&Default::default()).unwrap();
    let build = |body: Vec<u8>| {
        let mut request = request(Some(TOKEN_A), "/api/v1/write", body);
        request
            .headers_mut()
            .insert("content-encoding", "snappy".parse().unwrap());
        request.headers_mut().insert(
            "x-prometheus-remote-write-version",
            "0.1.0".parse().unwrap(),
        );
        request
    };
    assert_eq!(
        app.clone()
            .oneshot(build(body.clone()))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let mut v2 = build(body.clone());
    v2.headers_mut().insert(
        "content-type",
        "application/x-protobuf;proto=io.prometheus.write.v2.Request"
            .parse()
            .unwrap(),
    );
    assert_eq!(
        app.clone().oneshot(v2).await.unwrap().status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let mut wrong = build(body.clone());
    wrong
        .headers_mut()
        .insert("content-encoding", "gzip".parse().unwrap());
    assert_eq!(
        app.clone().oneshot(wrong).await.unwrap().status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let mut version = build(body);
    version.headers_mut().insert(
        "x-prometheus-remote-write-version",
        "2.0.0".parse().unwrap(),
    );
    assert_eq!(
        app.clone().oneshot(version).await.unwrap().status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let oversized =
        artemis_protocol::remote_write::encode(&artemis_protocol::remote_write::WriteRequest {
            timeseries: vec![artemis_protocol::remote_write::TimeSeries {
                labels: vec![artemis_protocol::remote_write::Label {
                    name: "long".into(),
                    value: "x".repeat(262_145),
                }],
                samples: vec![],
                exemplars: vec![],
                histograms: vec![],
            }],
            metadata: vec![],
        })
        .unwrap();
    assert!(oversized.len() < 262_144);
    assert_eq!(
        app.clone()
            .oneshot(build(oversized))
            .await
            .unwrap()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        app.oneshot(build(vec![255])).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    gateway.shutdown().await.unwrap();
    task.abort();
    assert!(GatewayConfig::parse(&source.replace("ARTEMIS_BACKEND_TOKEN", "lower-case")).is_err());
}

#[derive(Default)]
struct SinkState {
    calls: AtomicUsize,
    transient: AtomicUsize,
    mode: AtomicUsize,
    delay_ms: AtomicUsize,
    records: Mutex<Vec<(String, Vec<u8>, bool)>>,
}
struct Sink {
    state: Arc<SinkState>,
    url: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Sink {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn receive(State(state): State<Arc<SinkState>>, headers: HeaderMap, body: Bytes) -> Response {
    state.calls.fetch_add(1, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(
        state.delay_ms.load(Ordering::Relaxed) as u64,
    ))
    .await;
    if state
        .transient
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            value.checked_sub(1)
        })
        .is_ok()
    {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [("retry-after", "0")],
            Vec::<u8>::new(),
        )
            .into_response();
    }
    state.records.lock().unwrap().push((
        headers
            .get("x-scope-orgid")
            .unwrap()
            .to_str()
            .unwrap()
            .into(),
        body.to_vec(),
        headers.contains_key("authorization"),
    ));
    let mode = state.mode.load(Ordering::Relaxed);
    let response = match mode {
        1 => {
            return (
                StatusCode::BAD_REQUEST,
                [("content-type", "application/x-protobuf")],
                vec![10, 0],
            )
                .into_response();
        }
        2 => {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "3600")],
                Vec::<u8>::new(),
            )
                .into_response();
        }
        3 => {
            return (
                StatusCode::OK,
                [("content-type", "application/x-protobuf")],
                vec![0; 65_537],
            )
                .into_response();
        }
        4 => ExportMetricsServiceResponse {
            partial_success: Some(ExportMetricsPartialSuccess {
                rejected_data_points: 1,
                error_message: "fixture partial rejection".into(),
            }),
        },
        _ => ExportMetricsServiceResponse::default(),
    };
    (
        StatusCode::OK,
        [("content-type", "application/x-protobuf")],
        response.encode_to_vec(),
    )
        .into_response()
}

impl Sink {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1/metrics", listener.local_addr().unwrap());
        let state = Arc::new(SinkState::default());
        let app = Router::new()
            .route("/v1/metrics", post(receive))
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { state, url, task }
    }
}

fn config(a: &Sink, b: &Sink) -> GatewayConfig {
    GatewayConfig::parse(&format!("audit_log=false\n[limits]\nretry_backoff_ms=1\nretry_max_delay_ms=20\n[[tenants]]\nid='a'\ntoken_sha256='{HASH_A}'\n[tenants.routes]\n'/v1/metrics'='{}'\n[[tenants]]\nid='b'\ntoken_sha256='{HASH_B}'\n[tenants.routes]\n'/v1/metrics'='{}'",a.url,b.url)).unwrap()
}

fn request(token: Option<&str>, path: &str, body: impl Into<Body>) -> Request<Body> {
    let mut builder = Request::post(path).header("content-type", "application/x-protobuf");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    builder.body(body.into()).unwrap()
}

async fn wait(predicate: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !predicate() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[test]
fn verifier_matches_a_known_sha256_vector_and_rejects_weak_shape() {
    let vector = b"0123456789abcdef0123456789abcdef";
    assert_eq!(
        auth::encode_verifier(&auth::hash_token(vector).unwrap()),
        "3eb1bd439947eb762998e566ccc2e099c791118b2f40579cc4f7da2b5061b7f9"
    );
    assert!(auth::matches(
        &auth::decode_verifier(HASH_A).unwrap(),
        &auth::hash_token(TOKEN_A.as_bytes()).unwrap()
    ));
    assert!(!auth::matches(
        &auth::decode_verifier(HASH_A).unwrap(),
        &auth::hash_token(TOKEN_B.as_bytes()).unwrap()
    ));
    for token in [
        b"short".as_slice(),
        b"this token contains spaces and fails validation".as_slice(),
    ] {
        assert!(auth::hash_token(token).is_none());
    }
    assert!(auth::hash_token(&[b'a'; 257]).is_none());
    assert!(auth::decode_verifier("bad").is_none());
}

#[test]
fn bucket_enforces_burst_and_refills_without_wall_clock_sleeps() {
    let mut bucket = Bucket::new(2, 2);
    let now = Instant::now();
    assert!(bucket.allow(now));
    assert!(bucket.allow(now));
    assert!(!bucket.allow(now));
    assert!(!bucket.allow(now + Duration::from_millis(499)));
    assert!(bucket.allow(now + Duration::from_millis(500)));
    assert!(!bucket.allow(now + Duration::from_millis(500)));
    assert!(bucket.allow(now + Duration::from_secs(10)));
    assert!(bucket.allow(now + Duration::from_secs(10)));
    assert!(!bucket.allow(now + Duration::from_secs(10)));
}

#[tokio::test]
async fn authentication_authorization_and_tenant_headers_cannot_be_spoofed() {
    let a = Sink::start().await;
    let b = Sink::start().await;
    let mut gateway = Gateway::start(config(&a, &b)).unwrap();
    let app = gateway.data_router();
    for token in [
        None,
        Some("bad"),
        Some("ccccccccccccccccccccccccccccccccccccccccccc"),
    ] {
        let response = app
            .clone()
            .oneshot(request(token, "/v1/metrics", Vec::new()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()["www-authenticate"], "Bearer");
    }
    let forbidden = app
        .clone()
        .oneshot(request(Some(TOKEN_A), "/v1/traces", Vec::new()))
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    let mut spoof = request(Some(TOKEN_A), "/v1/metrics", Vec::new());
    spoof
        .headers_mut()
        .insert("x-scope-orgid", "b".parse().unwrap());
    assert_eq!(
        app.clone().oneshot(spoof).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let mut duplicate = request(Some(TOKEN_A), "/v1/metrics", Vec::new());
    duplicate.headers_mut().append(
        "authorization",
        format!("Bearer {TOKEN_B}").parse().unwrap(),
    );
    assert_eq!(
        app.clone().oneshot(duplicate).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    for path in ["/healthz", "/readyz", "/metrics"] {
        assert_eq!(
            app.clone()
                .oneshot(request(Some(TOKEN_A), path, Vec::new()))
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        a.state.calls.load(Ordering::Relaxed) + b.state.calls.load(Ordering::Relaxed),
        0
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn authorized_routes_preserve_payload_and_map_credentials_to_tenants() {
    let a = Sink::start().await;
    let b = Sink::start().await;
    let mut gateway = Gateway::start(config(&a, &b)).unwrap();
    let app = gateway.data_router();
    assert_eq!(
        app.clone()
            .oneshot(request(Some(TOKEN_A), "/v1/metrics", b"tenant-a".to_vec()))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        app.oneshot(request(Some(TOKEN_B), "/v1/metrics", b"tenant-b".to_vec()))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        a.state.records.lock().unwrap().as_slice(),
        &[("a".into(), b"tenant-a".to_vec(), false)]
    );
    assert_eq!(
        b.state.records.lock().unwrap().as_slice(),
        &[("b".into(), b"tenant-b".to_vec(), false)]
    );
    gateway.shutdown().await.unwrap();
    for id in ["a", "b"] {
        assert_eq!(
            gateway
                .stats(id)
                .unwrap()
                .buffered_bytes
                .load(Ordering::Relaxed),
            0
        );
    }
}

#[tokio::test]
async fn rate_limits_are_per_tenant_and_do_not_starve_another_tenant() {
    let a = Sink::start().await;
    let b = Sink::start().await;
    let mut config = config(&a, &b);
    config.tenants[0].requests_per_second = 1;
    config.tenants[0].burst = 1;
    let mut gateway = Gateway::start(config).unwrap();
    let app = gateway.data_router();
    assert_eq!(
        app.clone()
            .oneshot(request(Some(TOKEN_A), "/v1/metrics", Vec::new()))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let limited = app
        .clone()
        .oneshot(request(Some(TOKEN_A), "/v1/metrics", Vec::new()))
        .await
        .unwrap();
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.headers()["retry-after"], "1");
    assert_eq!(
        app.oneshot(request(Some(TOKEN_B), "/v1/metrics", Vec::new()))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        gateway
            .stats("a")
            .unwrap()
            .rate_limited_requests
            .load(Ordering::Relaxed),
        1
    );
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn stalled_tenant_does_not_block_another_worker_and_inflight_is_bounded() {
    let a = Sink::start().await;
    let b = Sink::start().await;
    a.state.delay_ms.store(250, Ordering::Relaxed);
    let mut config = config(&a, &b);
    config.tenants[0].max_inflight_requests = 1;
    let mut gateway = Gateway::start(config).unwrap();
    let app = gateway.data_router();
    let pending = tokio::spawn(app.clone().oneshot(request(
        Some(TOKEN_A),
        "/v1/metrics",
        vec![0; 100],
    )));
    wait(|| a.state.calls.load(Ordering::Relaxed) == 1).await;
    assert_eq!(
        gateway
            .stats("a")
            .unwrap()
            .buffered_bytes
            .load(Ordering::Relaxed),
        100
    );
    assert_eq!(
        app.clone()
            .oneshot(request(Some(TOKEN_A), "/v1/metrics", Vec::new()))
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    let response = tokio::time::timeout(
        Duration::from_millis(200),
        app.oneshot(request(Some(TOKEN_B), "/v1/metrics", Vec::new())),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(pending.await.unwrap().unwrap().status(), StatusCode::OK);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn stalled_metrics_preserve_admission_for_traces_in_the_same_tenant() {
    let a = Sink::start().await;
    let b = Sink::start().await;
    a.state.delay_ms.store(750, Ordering::Relaxed);
    let mut config = config(&a, &b);
    config.tenants[0].max_inflight_requests = 3;
    config.tenants[0].queue_items = 2;
    config.tenants[0]
        .routes
        .insert("/v1/traces".into(), b.url.parse().unwrap());
    let mut gateway = Gateway::start(config).unwrap();
    let app = gateway.data_router();
    let send_metric = || {
        tokio::spawn(
            app.clone()
                .oneshot(request(Some(TOKEN_A), "/v1/metrics", Vec::new())),
        )
    };
    let first = send_metric();
    wait(|| a.state.calls.load(Ordering::Relaxed) == 1).await;
    let second = send_metric();
    let stats = gateway.stats("a").unwrap();
    wait(|| stats.buffered_requests.load(Ordering::Relaxed) == 2).await;
    let rejected = app
        .clone()
        .oneshot(request(Some(TOKEN_A), "/v1/metrics", Vec::new()))
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::SERVICE_UNAVAILABLE);
    let trace = tokio::time::timeout(
        Duration::from_millis(400),
        app.oneshot(request(Some(TOKEN_A), "/v1/traces", Vec::new())),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(trace.status(), StatusCode::OK);
    assert_eq!(a.state.calls.load(Ordering::Relaxed), 1);
    gateway.shutdown().await.unwrap();
    for pending in [first, second] {
        assert_eq!(pending.await.unwrap().unwrap().status(), StatusCode::OK);
    }
    assert_eq!(stats.buffered_requests.load(Ordering::Relaxed), 0);
    assert!(!stats.worker_alive.load(Ordering::Relaxed));
}

#[tokio::test]
async fn retries_preserve_downstream_partial_success_and_permanent_errors() {
    for mode in 0..=4 {
        let a = Sink::start().await;
        let b = Sink::start().await;
        a.state.mode.store(mode, Ordering::Relaxed);
        if mode == 0 {
            a.state.transient.store(1, Ordering::Relaxed);
        }
        let mut gateway = Gateway::start(config(&a, &b)).unwrap();
        let response = gateway
            .data_router()
            .oneshot(request(Some(TOKEN_A), "/v1/metrics", Vec::new()))
            .await
            .unwrap();
        let expected = match mode {
            1 => StatusCode::BAD_REQUEST,
            2 => StatusCode::TOO_MANY_REQUESTS,
            3 => StatusCode::BAD_GATEWAY,
            _ => StatusCode::OK,
        };
        assert_eq!(response.status(), expected, "mode {mode}");
        let body = to_bytes(response.into_body(), 131_072).await.unwrap();
        if mode == 4 {
            assert_eq!(
                ExportMetricsServiceResponse::decode(body)
                    .unwrap()
                    .partial_success
                    .unwrap()
                    .rejected_data_points,
                1
            );
        }
        assert_eq!(
            a.state.calls.load(Ordering::Relaxed),
            if mode == 0 { 2 } else { 1 }
        );
        gateway.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn compressed_decoded_and_tenant_byte_limits_are_enforced() {
    use std::io::Write;
    let a = Sink::start().await;
    let b = Sink::start().await;
    a.state.delay_ms.store(200, Ordering::Relaxed);
    let mut config = config(&a, &b);
    config.limits.max_request_bytes = 256;
    config.tenants[0].queue_bytes = 256;
    let mut gateway = Gateway::start(config).unwrap();
    let app = gateway.data_router();
    assert_eq!(
        app.clone()
            .oneshot(request(Some(TOKEN_A), "/v1/metrics", vec![0; 257]))
            .await
            .unwrap()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let mut writer = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    writer.write_all(&vec![0; 257]).unwrap();
    let mut bomb = request(Some(TOKEN_A), "/v1/metrics", writer.finish().unwrap());
    bomb.headers_mut()
        .insert("content-encoding", "gzip".parse().unwrap());
    assert_eq!(
        app.clone().oneshot(bomb).await.unwrap().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let pending = tokio::spawn(app.clone().oneshot(request(
        Some(TOKEN_A),
        "/v1/metrics",
        vec![0; 200],
    )));
    wait(|| a.state.calls.load(Ordering::Relaxed) == 1).await;
    assert_eq!(
        app.oneshot(request(Some(TOKEN_A), "/v1/metrics", vec![0; 100]))
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(
        gateway
            .stats("a")
            .unwrap()
            .buffered_bytes
            .load(Ordering::Relaxed)
            <= 256
    );
    assert_eq!(pending.await.unwrap().unwrap().status(), StatusCode::OK);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancellation_and_response_deadline_release_buffered_bytes() {
    let a = Sink::start().await;
    let b = Sink::start().await;
    a.state.delay_ms.store(400, Ordering::Relaxed);
    let mut config = config(&a, &b);
    config.limits.response_timeout_ms = 100;
    let mut gateway = Gateway::start(config).unwrap();
    let result = gateway
        .data_router()
        .oneshot(request(Some(TOKEN_A), "/v1/metrics", vec![0; 100]))
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::GATEWAY_TIMEOUT);
    let stats = gateway.stats("a").unwrap();
    wait(|| stats.buffered_bytes.load(Ordering::Relaxed) == 0).await;
    assert_eq!(stats.canceled_requests.load(Ordering::Relaxed), 1);
    gateway.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_denies_new_requests_and_drains_acknowledged_work() {
    let a = Sink::start().await;
    let b = Sink::start().await;
    a.state.delay_ms.store(50, Ordering::Relaxed);
    let mut gateway = Gateway::start(config(&a, &b)).unwrap();
    let app = gateway.data_router();
    let pending = tokio::spawn(app.clone().oneshot(request(
        Some(TOKEN_A),
        "/v1/metrics",
        vec![1; 10],
    )));
    wait(|| a.state.calls.load(Ordering::Relaxed) == 1).await;
    gateway.begin_shutdown();
    assert_eq!(
        app.oneshot(request(Some(TOKEN_B), "/v1/metrics", Vec::new()))
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    gateway.shutdown().await.unwrap();
    assert_eq!(pending.await.unwrap().unwrap().status(), StatusCode::OK);
    assert_eq!(
        gateway
            .stats("a")
            .unwrap()
            .buffered_requests
            .load(Ordering::Relaxed),
        0
    );
    let response = gateway
        .admin_router()
        .oneshot(Request::get("/readyz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[test]
fn unsafe_duplicate_and_inconsistent_configurations_fail_startup() {
    assert!(GatewayConfig::parse("").is_err());
    let good = format!(
        "[[tenants]]\nid='a'\ntoken_sha256='{HASH_A}'\n[tenants.routes]\n'/v1/metrics'='https://receiver.example/v1/metrics'"
    );
    assert!(GatewayConfig::parse(&good).is_ok());
    for prefix in [
        "bind='0.0.0.0:4318'\n",
        "admin_bind='0.0.0.0:8081'\n",
        "bind='127.0.0.1:0'\n",
        "shutdown_timeout_secs=0\n",
        "unknown=true\n",
    ] {
        assert!(GatewayConfig::parse(&format!("{prefix}{good}")).is_err());
    }
    for replacement in [
        good.replace(HASH_A, "not-a-verifier"),
        good.replace("https://receiver.example", "http://receiver.example"),
        good.replace("'/v1/metrics'", "'/healthz'"),
        good.replace("id='a'", "id='escape\"label'"),
    ] {
        assert!(GatewayConfig::parse(&replacement).is_err());
    }
    let duplicate = format!(
        "{good}\n[[tenants]]\nid='b'\ntoken_sha256='{HASH_A}'\n[tenants.routes]\n'/v1/metrics'='https://receiver.example/v1/metrics'"
    );
    assert!(GatewayConfig::parse(&duplicate).is_err());
}
