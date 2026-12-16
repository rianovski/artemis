use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use artemis_agent::{
    HealthState, router,
    telemetry::{Pipeline, http::RpcStatus, pipeline::AdmissionError, prometheus},
};
use artemis_config::{AgentConfig, MetricsConfig};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::State,
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use opentelemetry_proto::tonic::collector::metrics::v1::{
    ExportMetricsPartialSuccess, ExportMetricsServiceRequest, ExportMetricsServiceResponse,
};
use opentelemetry_proto::tonic::metrics::v1::{metric, number_data_point};
use prost::Message;
use tower::ServiceExt;

#[derive(Default)]
struct SinkState {
    calls: AtomicUsize,
    failures: AtomicUsize,
    mode: AtomicUsize,
    received: Mutex<Vec<ExportMetricsServiceRequest>>,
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

async fn receive(State(state): State<Arc<SinkState>>, bytes: Bytes) -> Response {
    state.calls.fetch_add(1, Ordering::Relaxed);
    if state.mode.load(Ordering::Relaxed) == 6 {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    if state
        .failures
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
    match state.mode.load(Ordering::Relaxed) {
        1 => return (StatusCode::BAD_REQUEST, Vec::<u8>::new()).into_response(),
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
                vec![255],
            )
                .into_response();
        }
        4 => {
            return (
                StatusCode::OK,
                [("content-type", "application/x-protobuf")],
                vec![0; 65_537],
            )
                .into_response();
        }
        _ => {}
    }
    state
        .received
        .lock()
        .unwrap()
        .push(ExportMetricsServiceRequest::decode(bytes).unwrap());
    let response = ExportMetricsServiceResponse {
        partial_success: (state.mode.load(Ordering::Relaxed) == 5).then(|| {
            ExportMetricsPartialSuccess {
                rejected_data_points: 1,
                error_message: "test rejection".into(),
            }
        }),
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
        Self::start_at("127.0.0.1:0").await
    }

    async fn start_at(address: &str) -> Self {
        let state = Arc::new(SinkState::default());
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        let url = format!("http://{}/v1/metrics", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/v1/metrics", post(receive))
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { state, url, task }
    }

    fn config(&self) -> MetricsConfig {
        AgentConfig::parse(&format!("[metrics]\nexporter_url='{}'\n[metrics.limits]\nflush_interval_ms=10\nretry_backoff_ms=1\nretry_max_delay_ms=20", self.url)).unwrap().metrics.unwrap()
    }
}

fn request(name: &str) -> ExportMetricsServiceRequest {
    prometheus::parse(
        &format!("{name}{{rack=\"a\"}} 17\n"),
        1_700_000_000_000_000_000,
        "pipeline",
        "localhost:9100",
        10,
    )
    .unwrap()
}

async fn wait_for(predicate: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !predicate() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("condition timed out");
}

#[tokio::test]
async fn http_admission_applies_metric_rules_before_cardinality_and_export() {
    let sink = Sink::start().await;
    let config = AgentConfig::parse(&format!(
        "[metrics]\nexporter_url='{}'\n[metrics.limits]\nmax_active_series=1\nflush_interval_ms=10\n\
        [[metrics.process]]\nname='bytes_used'\nrename_to='group_bytes_used'\naggregate='sum'\n",
        sink.url
    )).unwrap().metrics.unwrap();
    let mut pipeline = Pipeline::start(config).unwrap();
    let state = HealthState::with_pipeline(pipeline.ingest.clone());
    state.set_ready(true);
    let app = router(state);
    let payload = prometheus::parse(
        "bytes_used{shard=\"a\"} 17\nbytes_used{shard=\"b\"} 25\n",
        1,
        "fixture",
        "localhost:9100",
        10,
    )
    .unwrap()
    .encode_to_vec();
    let response = app
        .oneshot(
            Request::post("/v1/metrics")
                .header("content-type", "application/x-protobuf")
                .body(Body::from(payload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    pipeline.shutdown().await.unwrap();
    let stats = pipeline.ingest.stats();
    assert_eq!(stats.active_series.load(Ordering::Relaxed), 1);
    assert_eq!(stats.aggregated_samples.load(Ordering::Relaxed), 1);
    assert_eq!(stats.exported_samples.load(Ordering::Relaxed), 1);
    let received = sink.state.received.lock().unwrap();
    let metric = &received[0].resource_metrics[0].scope_metrics[0].metrics[0];
    assert_eq!(metric.name, "group_bytes_used");
    let Some(metric::Data::Gauge(gauge)) = &metric.data else {
        panic!("expected gauge")
    };
    assert_eq!(
        gauge.data_points[0].value,
        Some(number_data_point::Value::AsDouble(42.0))
    );
    assert!(gauge.data_points[0].attributes.is_empty());
}

#[tokio::test]
async fn shutdown_flushes_and_protobuf_batch_merge_preserves_all_samples() {
    let sink = Sink::start().await;
    let mut config = sink.config();
    config.limits.flush_interval_ms = 60_000;
    let mut pipeline = Pipeline::start(config).unwrap();
    pipeline.ingest.admit(request("first")).unwrap();
    pipeline.ingest.admit(request("second")).unwrap();
    tokio::time::timeout(Duration::from_secs(2), pipeline.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sink.state.calls.load(Ordering::Relaxed), 1);
    let captured = sink.state.received.lock().unwrap();
    assert_eq!(captured[0].resource_metrics.len(), 2);
    assert_eq!(
        pipeline
            .ingest
            .stats()
            .exported_samples
            .load(Ordering::Relaxed),
        2
    );
    assert_eq!(
        pipeline
            .ingest
            .stats()
            .buffered_bytes
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        pipeline
            .ingest
            .stats()
            .buffered_samples
            .load(Ordering::Relaxed),
        0
    );
    assert!(!pipeline.ingest.is_ready());
}

#[tokio::test]
async fn queue_item_rejection_does_not_consume_cardinality() {
    let sink = Sink::start().await;
    let mut config = sink.config();
    config.limits.queue_items = 1;
    let mut pipeline = Pipeline::start(config).unwrap();
    pipeline.ingest.admit(request("first")).unwrap();
    assert!(matches!(
        pipeline.ingest.admit(request("second")),
        Err(AdmissionError::Overloaded)
    ));
    assert_eq!(
        pipeline
            .ingest
            .stats()
            .active_series
            .load(Ordering::Relaxed),
        1
    );
    assert_eq!(
        pipeline
            .ingest
            .stats()
            .accepted_samples
            .load(Ordering::Relaxed),
        1
    );
    pipeline.shutdown().await.unwrap();
}

#[tokio::test]
async fn byte_budget_counts_queued_and_inflight_batches() {
    let sink = Sink::start().await;
    let mut config = sink.config();
    config.limits.max_request_bytes = 256;
    config.limits.batch_bytes = 256;
    config.limits.queue_bytes = 256;
    let mut pipeline = Pipeline::start(config).unwrap();
    let input = prometheus::parse(
        &format!("temperature{{rack=\"{}\"}} 17\n", "a".repeat(100)),
        1,
        "pipeline",
        "localhost:9100",
        10,
    )
    .unwrap();
    pipeline.ingest.admit(input.clone()).unwrap();
    assert!(matches!(
        pipeline.ingest.admit(input),
        Err(AdmissionError::Overloaded)
    ));
    assert!(
        pipeline
            .ingest
            .stats()
            .buffered_bytes
            .load(Ordering::Relaxed)
            <= 256
    );
    pipeline.shutdown().await.unwrap();
    assert_eq!(
        pipeline
            .ingest
            .stats()
            .buffered_bytes
            .load(Ordering::Relaxed),
        0
    );
}

#[tokio::test]
async fn cardinality_rejection_is_atomic_and_ttl_releases_capacity() {
    let sink = Sink::start().await;
    let mut config = sink.config();
    config.limits.max_active_series = 1;
    config.limits.series_ttl_secs = 1;
    let mut pipeline = Pipeline::start(config).unwrap();
    pipeline.ingest.admit(request("first")).unwrap();
    assert!(matches!(
        pipeline.ingest.admit(request("second")),
        Err(AdmissionError::Cardinality)
    ));
    pipeline.ingest.admit(request("first")).unwrap();
    tokio::time::sleep(Duration::from_millis(1050)).await;
    pipeline.ingest.admit(request("second")).unwrap();
    assert_eq!(
        pipeline
            .ingest
            .stats()
            .active_series
            .load(Ordering::Relaxed),
        1
    );
    pipeline.shutdown().await.unwrap();
}

#[tokio::test]
async fn transient_export_failure_retries_and_restores_readiness() {
    let sink = Sink::start().await;
    sink.state.failures.store(1, Ordering::Relaxed);
    let mut pipeline = Pipeline::start(sink.config()).unwrap();
    pipeline.ingest.admit(request("retried")).unwrap();
    wait_for(|| {
        pipeline
            .ingest
            .stats()
            .exported_samples
            .load(Ordering::Relaxed)
            == 1
    })
    .await;
    assert_eq!(sink.state.calls.load(Ordering::Relaxed), 2);
    assert_eq!(
        pipeline
            .ingest
            .stats()
            .export_retries
            .load(Ordering::Relaxed),
        1
    );
    assert!(pipeline.ingest.is_ready());
    pipeline.shutdown().await.unwrap();
}

#[tokio::test]
async fn permanent_invalid_large_and_overbudget_responses_are_not_retried() {
    for mode in 1..=4 {
        let sink = Sink::start().await;
        sink.state.mode.store(mode, Ordering::Relaxed);
        let mut pipeline = Pipeline::start(sink.config()).unwrap();
        pipeline.ingest.admit(request("rejected")).unwrap();
        wait_for(|| {
            pipeline
                .ingest
                .stats()
                .dropped_samples
                .load(Ordering::Relaxed)
                == 1
        })
        .await;
        assert_eq!(sink.state.calls.load(Ordering::Relaxed), 1, "mode {mode}");
        assert_eq!(
            pipeline
                .ingest
                .stats()
                .export_retries
                .load(Ordering::Relaxed),
            0
        );
        assert!(!pipeline.ingest.is_ready());
        sink.state.mode.store(0, Ordering::Relaxed);
        pipeline.ingest.admit(request("rejected")).unwrap();
        wait_for(|| {
            pipeline
                .ingest
                .stats()
                .exported_samples
                .load(Ordering::Relaxed)
                == 1
        })
        .await;
        assert!(pipeline.ingest.is_ready());
        pipeline.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn downstream_partial_success_is_not_retried() {
    let sink = Sink::start().await;
    sink.state.mode.store(5, Ordering::Relaxed);
    let mut config = sink.config();
    config.limits.flush_interval_ms = 60_000;
    let mut pipeline = Pipeline::start(config).unwrap();
    pipeline.ingest.admit(request("first")).unwrap();
    pipeline.ingest.admit(request("second")).unwrap();
    pipeline.shutdown().await.unwrap();
    assert_eq!(sink.state.calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        pipeline
            .ingest
            .stats()
            .exported_samples
            .load(Ordering::Relaxed),
        1
    );
    assert_eq!(
        pipeline
            .ingest
            .stats()
            .dropped_samples
            .load(Ordering::Relaxed),
        1
    );
}

#[tokio::test]
async fn network_interruption_recovers_within_retry_budget() {
    let reservation = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = reservation.local_addr().unwrap();
    drop(reservation);
    let config = AgentConfig::parse(&format!("[metrics]\nexporter_url='http://{address}/v1/metrics'\n[metrics.limits]\nflush_interval_ms=10\nretry_backoff_ms=100\nretry_max_delay_ms=1000\nexport_attempts=5")).unwrap().metrics.unwrap();
    let mut pipeline = Pipeline::start(config).unwrap();
    pipeline.ingest.admit(request("network_recovery")).unwrap();
    wait_for(|| {
        pipeline
            .ingest
            .stats()
            .export_retries
            .load(Ordering::Relaxed)
            >= 1
    })
    .await;
    assert!(!pipeline.ingest.is_ready());
    let sink = Sink::start_at(&address.to_string()).await;
    wait_for(|| {
        pipeline
            .ingest
            .stats()
            .exported_samples
            .load(Ordering::Relaxed)
            == 1
    })
    .await;
    assert!(pipeline.ingest.is_ready());
    assert_eq!(
        pipeline
            .ingest
            .stats()
            .dropped_samples
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(sink.state.received.lock().unwrap().len(), 1);
    pipeline.shutdown().await.unwrap();
}

#[tokio::test]
async fn slow_downstream_keeps_inflight_bytes_charged_and_rejects_overload() {
    let sink = Sink::start().await;
    sink.state.mode.store(6, Ordering::Relaxed);
    let mut config = sink.config();
    config.limits.queue_items = 1;
    config.limits.batch_samples = 1;
    config.limits.export_timeout_ms = 100;
    config.limits.export_attempts = 1;
    let mut pipeline = Pipeline::start(config).unwrap();
    pipeline.ingest.admit(request("slow")).unwrap();
    wait_for(|| sink.state.calls.load(Ordering::Relaxed) == 1).await;
    assert!(
        pipeline
            .ingest
            .stats()
            .buffered_bytes
            .load(Ordering::Relaxed)
            > 0
    );
    pipeline.ingest.admit(request("slow")).unwrap();
    assert!(matches!(
        pipeline.ingest.admit(request("slow")),
        Err(AdmissionError::Overloaded)
    ));
    pipeline.shutdown().await.unwrap();
    assert_eq!(
        pipeline
            .ingest
            .stats()
            .buffered_bytes
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        pipeline
            .ingest
            .stats()
            .dropped_samples
            .load(Ordering::Relaxed),
        2
    );
}

#[tokio::test]
async fn http_ingress_validates_types_limits_and_returns_protobuf_errors() {
    let sink = Sink::start().await;
    let mut config = sink.config();
    config.limits.max_request_bytes = 256;
    let mut pipeline = Pipeline::start(config).unwrap();
    let state = HealthState::with_pipeline(pipeline.ingest.clone());
    state.set_ready(true);
    let app = router(state);
    for (body, content_type, expected) in [
        (
            vec![],
            "application/json",
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
        (vec![255], "application/x-protobuf", StatusCode::BAD_REQUEST),
        (
            vec![0; 257],
            "application/x-protobuf",
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        let result = app
            .clone()
            .oneshot(
                Request::post("/v1/metrics")
                    .header("content-type", content_type)
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(result.status(), expected);
        assert_eq!(result.headers()["content-type"], "application/x-protobuf");
        let bytes = to_bytes(result.into_body(), 1024).await.unwrap();
        assert!(!RpcStatus::decode(bytes).unwrap().message.is_empty());
    }
    let result = app
        .clone()
        .oneshot(
            Request::post("/v1/metrics")
                .header("content-type", "application/x-protobuf")
                .body(Body::from(request("http_metric").encode_to_vec()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::OK);
    let bytes = to_bytes(result.into_body(), 1024).await.unwrap();
    assert!(
        ExportMetricsServiceResponse::decode(bytes)
            .unwrap()
            .partial_success
            .is_none()
    );
    let metrics = app
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(metrics.status(), StatusCode::OK);
    let bytes = to_bytes(metrics.into_body(), 16_384).await.unwrap();
    assert!(
        std::str::from_utf8(&bytes)
            .unwrap()
            .contains("artemis_accepted_samples_total 1")
    );
    pipeline.shutdown().await.unwrap();
}
