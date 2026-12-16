use artemis_auth::{Access, Credential, encode_verifier, hash_token};
use artemis_metrics::{config::Config, server::Metrics};
use artemis_protocol::remote_write::{self, Label, Sample, TimeSeries, WriteRequest};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use prost::Message;

#[tokio::test]
async fn cached_query_is_tenant_scoped_and_invalidated_by_writes_and_retention_generation() {
    let dir = tempfile::tempdir().unwrap();
    let metrics = Metrics::open(config(&dir.path().join("data"))).unwrap();
    let router = metrics.data_router();
    let time = artemis_metrics::query::now().millis;
    assert_eq!(
        router
            .clone()
            .oneshot(write(time, 1.0, 'a'))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let path = format!("/api/v1/query?query=up&time={}", time / 1000 + 1);
    for _ in 0..2 {
        assert_eq!(
            json(router.clone(), get(&path, 'a')).await["data"]["result"][0]["value"][1],
            "1"
        );
    }
    let response = metrics
        .admin_router()
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let text = String::from_utf8(
        to_bytes(response.into_body(), 65_536)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(text.contains("artemis_metrics_query_cache_hits_total 1\n"));
    assert!(
        json(router.clone(), get(&path, 'b')).await["data"]["result"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        router
            .clone()
            .oneshot(write(time + 1, 2.0, 'a'))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        json(router.clone(), get(&path, 'a')).await["data"]["result"][0]["value"][1],
        "2"
    );
    metrics.maintenance().await.unwrap();
    assert_eq!(
        json(router, get(&path, 'a')).await["data"]["result"][0]["value"][1],
        "2"
    );
}
use tower::ServiceExt;

#[tokio::test]
async fn invalid_durations_leave_shared_engine_and_readiness_usable() {
    let dir = tempfile::tempdir().unwrap();
    let metrics = Metrics::open(config(&dir.path().join("data"))).unwrap();
    let router = metrics.data_router();
    for source in [
        "up offset + 1e999",
        "up offset - 1e999",
        "up OFFSET 1e999",
        "sum(up offset 1e999)",
        "up[1:1e999]",
    ] {
        let params = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("query", source)
            .finish();
        let response = router
            .clone()
            .oneshot(get(&format!("/api/v1/query?{params}"), 'a'))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{source}"
        );
        for tenant in ['a', 'b'] {
            let response = json(router.clone(), get("/api/v1/query?query=1", tenant)).await;
            assert_eq!(response["data"]["result"][1], "1");
        }
        let response = metrics
            .admin_router()
            .oneshot(Request::get("/readyz").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    assert_eq!(
        router
            .oneshot(write(artemis_metrics::query::now().millis, 1.0, 'b'))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn otlp_endpoint_authenticates_and_returns_protobuf_status_without_partial_admission() {
    use opentelemetry_proto::tonic::{
        collector::metrics::v1::{ExportMetricsServiceRequest, ExportMetricsServiceResponse},
        metrics::v1::{
            Gauge, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, metric,
            number_data_point,
        },
    };
    let dir = tempfile::tempdir().unwrap();
    let metrics = Metrics::open(config(&dir.path().join("data"))).unwrap();
    let router = metrics.data_router();
    let now = artemis_metrics::query::now();
    let data = ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            scope_metrics: vec![ScopeMetrics {
                metrics: vec![Metric {
                    name: "otlp_probe".into(),
                    data: Some(metric::Data::Gauge(Gauge {
                        data_points: vec![NumberDataPoint {
                            time_unix_nano: (now.millis as u64) * 1_000_000 + 123,
                            value: Some(number_data_point::Value::AsInt(42)),
                            ..Default::default()
                        }],
                    })),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
    };
    let build = |key: char, body: Vec<u8>| {
        Request::post("/v1/metrics")
            .header(
                "Authorization",
                format!("Bearer {}", key.to_string().repeat(43)),
            )
            .header("Content-Type", "application/x-protobuf")
            .body(Body::from(body))
            .unwrap()
    };
    let response = router
        .clone()
        .oneshot(build('d', data.encode_to_vec()))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "application/x-protobuf");
    assert!(
        ExportMetricsServiceResponse::decode(to_bytes(response.into_body(), 65_536).await.unwrap())
            .unwrap()
            .partial_success
            .is_none()
    );
    let response = router
        .clone()
        .oneshot(build('c', data.encode_to_vec()))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        artemis_protocol::RpcStatus::decode(to_bytes(response.into_body(), 65_536).await.unwrap())
            .unwrap()
            .code,
        7
    );
    let response = router.clone().oneshot(build('d', vec![255])).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        artemis_protocol::RpcStatus::decode(to_bytes(response.into_body(), 65_536).await.unwrap())
            .unwrap()
            .code,
        3
    );
    let query = json(router, get("/api/v1/query?query=otlp_probe", 'c')).await;
    assert_eq!(query["data"]["result"][0]["value"][1], "42");
}

#[tokio::test]
async fn settings_change_retention_while_running_and_only_with_the_admin_token() {
    let dir = tempfile::tempdir().unwrap();
    let admin = "z".repeat(43);
    let mut settings_config = config(&dir.path().join("data"));
    settings_config.admin_token_sha256 =
        Some(encode_verifier(&hash_token(admin.as_bytes()).unwrap()));
    let metrics = Metrics::open(settings_config.clone()).unwrap();
    let router = metrics.data_router();
    let now = artemis_metrics::query::now().millis;
    let old = now - 3 * 3_600_000;
    for time in [old, now] {
        assert_eq!(
            router
                .clone()
                .oneshot(write(time, 1.0, 'a'))
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
    }
    let at = |time: i64| format!("/api/v1/query?query=up&time={}", time / 1000 + 1);
    let found = |value: serde_json::Value| !value["data"]["result"].as_array().unwrap().is_empty();
    assert!(found(json(router.clone(), get(&at(old), 'a')).await));
    let put = |authorization: Option<String>, body: &'static str| {
        let mut request = Request::put("/settings");
        if let Some(authorization) = authorization {
            request = request.header("Authorization", authorization);
        }
        request.body(Body::from(body)).unwrap()
    };
    let body = r#"{"retention_secs":3600,"disk_guard":{"high_pct":99,"low_pct":98}}"#;
    for (authorization, status) in [
        (None, StatusCode::FORBIDDEN),
        (
            Some(format!("Bearer {}", "a".repeat(43))),
            StatusCode::FORBIDDEN,
        ),
    ] {
        let response = metrics
            .admin_router()
            .oneshot(put(authorization, body))
            .await
            .unwrap();
        assert_eq!(response.status(), status);
    }
    let response = metrics
        .admin_router()
        .oneshot(put(
            Some(format!("Bearer {admin}")),
            r#"{"retention_secs":10}"#,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = metrics
        .admin_router()
        .oneshot(put(Some(format!("Bearer {admin}")), body))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    // The next maintenance applies the shorter retention.
    metrics.maintenance().await.unwrap();
    assert!(!found(json(router.clone(), get(&at(old), 'a')).await));
    assert!(found(json(router.clone(), get(&at(now), 'a')).await));
    let response = metrics
        .admin_router()
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let text = String::from_utf8(
        to_bytes(response.into_body(), 65_536)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(
        text.contains("artemis_metrics_retention_seconds 3600\n"),
        "{text}"
    );
    assert!(
        text.contains("artemis_metrics_disk_guard_high_percent 99\n"),
        "{text}"
    );
    drop((router, metrics));
    // Saved settings win over the config file's retention after a restart.
    // Blocking tasks of the first instance may still hold its data directory
    // lock for a moment after the last handle is dropped.
    let mut attempts = 0;
    let metrics = loop {
        match Metrics::open(settings_config.clone()) {
            Ok(metrics) => break metrics,
            Err(_) if attempts < 100 => {
                attempts += 1;
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            Err(error) => panic!("reopen: {error:?}"),
        }
    };
    let response = metrics
        .admin_router()
        .oneshot(Request::get("/settings").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let saved: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65_536).await.unwrap()).unwrap();
    assert_eq!(saved["retention_secs"], 3600);
    assert_eq!(saved["disk_guard"]["low_pct"], 98);
}

#[tokio::test]
async fn a_remote_write_past_the_batch_limits_is_written_in_batches() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(&dir.path().join("data"));
    config.limits.max_batch_series = 10;
    config.limits.max_batch_points = 10;
    let metrics = Metrics::open(config).unwrap();
    let router = metrics.data_router();
    let time = artemis_metrics::query::now().millis;
    let body = remote_write::encode(&WriteRequest {
        metadata: vec![],
        timeseries: (0..25)
            .map(|index| TimeSeries {
                labels: vec![
                    Label {
                        name: "__name__".into(),
                        value: "up".into(),
                    },
                    Label {
                        name: "instance".into(),
                        value: format!("host-{index}"),
                    },
                ],
                samples: vec![Sample {
                    timestamp: time,
                    value: Some(1.0),
                }],
                exemplars: vec![],
                histograms: vec![],
            })
            .collect(),
    })
    .unwrap();
    let mut request = write(time, 1.0, 'a');
    *request.body_mut() = Body::from(body.clone());
    assert_eq!(
        router.clone().oneshot(request).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    // The sender's retry of the same request is accepted as duplicates.
    let mut retry = write(time, 1.0, 'a');
    *retry.body_mut() = Body::from(body);
    assert_eq!(
        router.clone().oneshot(retry).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    let path = format!("/api/v1/query?query=count(up)&time={}", time / 1000 + 1);
    assert_eq!(
        json(router, get(&path, 'a')).await["data"]["result"][0]["value"][1],
        "25"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_tsdb_writes_are_acknowledged_only_once_durable() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(&dir.path().join("data"));
    config.limits.storage = artemis_metrics::engine::StorageKind::Tsdb;
    config.max_inflight_requests = 64;
    config.max_tenant_requests = 64;
    let time = artemis_metrics::query::now().millis;
    {
        let metrics = Metrics::open(config.clone()).unwrap();
        let router = metrics.data_router();
        let mut writes = vec![];
        for index in 0..32 {
            let router = router.clone();
            writes.push(tokio::spawn(async move {
                let body = remote_write::encode(&WriteRequest {
                    metadata: vec![],
                    timeseries: vec![TimeSeries {
                        labels: vec![
                            Label {
                                name: "__name__".into(),
                                value: "up".into(),
                            },
                            Label {
                                name: "instance".into(),
                                value: format!("host-{index}"),
                            },
                        ],
                        samples: vec![Sample {
                            timestamp: time,
                            value: Some(1.0),
                        }],
                        exemplars: vec![],
                        histograms: vec![],
                    }],
                })
                .unwrap();
                let mut request = write(time, 1.0, 'a');
                *request.body_mut() = Body::from(body);
                router.oneshot(request).await.unwrap().status()
            }));
        }
        for write in writes {
            assert_eq!(write.await.unwrap(), StatusCode::NO_CONTENT);
        }
    }
    // Every acknowledged write is back after reopening from the log.
    let metrics = Metrics::open(config).unwrap();
    let path = format!("/api/v1/query?query=count(up)&time={}", time / 1000 + 1);
    assert_eq!(
        json(metrics.data_router(), get(&path, 'a')).await["data"]["result"][0]["value"][1],
        "32"
    );
}

fn config(path: &std::path::Path) -> Config {
    Config {
        data_dir: path.into(),
        credentials: [
            ("alpha", 'a', Access::ReadWrite),
            ("beta", 'b', Access::ReadWrite),
            ("alpha", 'c', Access::Read),
            ("alpha", 'd', Access::Write),
        ]
        .into_iter()
        .map(|(tenant, key, access)| Credential {
            tenant: tenant.into(),
            token_sha256: encode_verifier(
                &hash_token(key.to_string().repeat(43).as_bytes()).unwrap(),
            ),
            access,
        })
        .collect(),
        limits: limits(),
        ..Config::default()
    }
}
fn payload(time: i64, value: f64) -> Vec<u8> {
    remote_write::encode(&WriteRequest {
        metadata: vec![],
        timeseries: vec![TimeSeries {
            labels: vec![Label {
                name: "__name__".into(),
                value: "up".into(),
            }],
            samples: vec![Sample {
                timestamp: time,
                value: Some(value),
            }],
            exemplars: vec![],
            histograms: vec![],
        }],
    })
    .unwrap()
}
fn write(time: i64, value: f64, key: char) -> Request<Body> {
    Request::post("/api/v1/write")
        .header(
            "Authorization",
            format!("Bearer {}", key.to_string().repeat(43)),
        )
        .header("Content-Type", "application/x-protobuf")
        .header("Content-Encoding", "snappy")
        .header("X-Prometheus-Remote-Write-Version", "0.1.0")
        .body(Body::from(payload(time, value)))
        .unwrap()
}
fn get(path: &str, key: char) -> Request<Body> {
    Request::get(path)
        .header(
            "Authorization",
            format!("Bearer {}", key.to_string().repeat(43)),
        )
        .body(Body::empty())
        .unwrap()
}
async fn json(router: Router, request: Request<Body>) -> serde_json::Value {
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_slice(&to_bytes(response.into_body(), 8_388_608).await.unwrap()).unwrap()
}

#[tokio::test]
async fn real_remote_write_route_recovers_and_queries_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(&dir.path().join("data"));
    let time = artemis_metrics::query::now().millis;
    {
        let metrics = Metrics::open(config.clone()).unwrap();
        let router = metrics.data_router();
        assert_eq!(
            router
                .clone()
                .oneshot(write(time, 7.0, 'a'))
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            router
                .clone()
                .oneshot(write(time, 7.0, 'a'))
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            router
                .clone()
                .oneshot(write(time, 8.0, 'a'))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        let data = json(
            router,
            get(
                &format!("/api/v1/query?query=up&time={}", time as f64 / 1_000.0),
                'c',
            ),
        )
        .await;
        assert_eq!(data["data"]["result"][0]["value"][1], "7");
    }
    let metrics = Metrics::open(config).unwrap();
    let data = json(
        metrics.data_router(),
        get(
            &format!("/api/v1/query?query=sum(up)&time={}", time as f64 / 1_000.0),
            'a',
        ),
    )
    .await;
    assert_eq!(data["data"]["result"][0]["value"][1], "7");
}

#[tokio::test]
async fn missing_wrong_duplicate_credentials_roles_and_tenant_forgery_are_denied() {
    let dir = tempfile::tempdir().unwrap();
    let metrics = Metrics::open(config(&dir.path().join("data"))).unwrap();
    let router = metrics.data_router();
    let time = artemis_metrics::query::now().millis;
    for request in [
        Request::get("/api/v1/query?query=1")
            .body(Body::empty())
            .unwrap(),
        get("/api/v1/query?query=1", 'z'),
    ] {
        assert_eq!(
            router.clone().oneshot(request).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
    let mut duplicate = get("/api/v1/query?query=1", 'a');
    duplicate
        .headers_mut()
        .append("Authorization", "Bearer invalid".parse().unwrap());
    assert_eq!(
        router.clone().oneshot(duplicate).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let mut forged = write(time, 1.0, 'a');
    forged
        .headers_mut()
        .insert("x-scope-orgid", "beta".parse().unwrap());
    assert_eq!(
        router.clone().oneshot(forged).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        router
            .clone()
            .oneshot(write(time, 1.0, 'c'))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        router
            .clone()
            .oneshot(get("/api/v1/query?query=1", 'd'))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let mut derived = write(time, 1.0, 'd');
    derived
        .headers_mut()
        .insert("x-scope-orgid", "alpha".parse().unwrap());
    assert_eq!(
        router.clone().oneshot(derived).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    let other = json(router, get("/api/v1/query?query=up", 'b')).await;
    assert!(other["data"]["result"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn reads_before_the_history_start_are_answered_by_the_fallback() {
    // A stand-in legacy store that names itself and echoes the form it got.
    let legacy = Router::new().route(
        "/select/0/prometheus/api/v1/query",
        axum::routing::post(|body: String| async move {
            format!(r#"{{"status":"success","data":{{"resultType":"vector","result":[]}},"legacy":"{body}"}}"#)
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, legacy).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(&dir.path().join("data"));
    let now = artemis_metrics::query::now().millis;
    config.history_fallback = artemis_metrics::fallback::FallbackConfig {
        url: Some(format!("http://{address}/select/0/prometheus")),
        history_start: now / 1_000 - 3_600,
        timeout_ms: 5_000,
    };
    let router = Metrics::open(config).unwrap().data_router();
    assert_eq!(
        router
            .clone()
            .oneshot(write(now, 3.0, 'a'))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    // Within the history: answered here.
    let here = json(router.clone(), get("/api/v1/query?query=up", 'a')).await;
    assert_eq!(here["data"]["result"][0]["value"][1], "3");
    assert!(here.get("legacy").is_none());
    // A window reaching two hours back: the legacy store answers.
    let there = json(
        router.clone(),
        get("/api/v1/query?query=max_over_time(up%5B2h%5D)", 'a'),
    )
    .await;
    assert_eq!(there["legacy"], "query=max_over_time%28up%5B2h%5D%29");
    // Authorization still comes first.
    let denied = router
        .oneshot(get("/api/v1/query?query=max_over_time(up%5B2h%5D)", 'x'))
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_write_larger_than_a_batch_is_split_up_to_max_write_bytes() {
    let time = artemis_metrics::query::now().millis;
    let body = remote_write::encode(&WriteRequest {
        metadata: vec![],
        timeseries: (0..64)
            .map(|i| TimeSeries {
                labels: vec![
                    Label {
                        name: "__name__".into(),
                        value: "wide".into(),
                    },
                    Label {
                        name: "pad".into(),
                        value: format!("{i:03}{}", "x".repeat(60)),
                    },
                ],
                samples: vec![Sample {
                    timestamp: time,
                    value: Some(1.0),
                }],
                exemplars: vec![],
                histograms: vec![],
            })
            .collect(),
    })
    .unwrap();
    for (write_bytes, expected) in [
        (None, StatusCode::PAYLOAD_TOO_LARGE),
        (Some(65_536), StatusCode::NO_CONTENT),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config(&dir.path().join("data"));
        config.limits.max_batch_bytes = 1_024;
        config.max_write_bytes = write_bytes;
        let router = Metrics::open(config).unwrap().data_router();
        let mut request = write(time, 1.0, 'a');
        *request.body_mut() = Body::from(body.clone());
        assert_eq!(
            router.clone().oneshot(request).await.unwrap().status(),
            expected
        );
        if expected == StatusCode::NO_CONTENT {
            let found = json(router, get("/api/v1/query?query=count(wide)", 'a')).await;
            assert_eq!(found["data"]["result"][0]["value"][1], "64");
        }
    }
}

#[tokio::test]
async fn victoriametrics_zstd_remote_write_is_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(&dir.path().join("data"));
    config.limits.max_batch_bytes = 1_024;
    let metrics = Metrics::open(config).unwrap();
    let router = metrics.data_router();
    let time = artemis_metrics::query::now().millis;
    let protobuf = WriteRequest {
        metadata: vec![],
        timeseries: vec![TimeSeries {
            labels: vec![Label {
                name: "__name__".into(),
                value: "up".into(),
            }],
            samples: vec![Sample {
                timestamp: time,
                value: Some(7.0),
            }],
            exemplars: vec![],
            histograms: vec![],
        }],
    }
    .encode_to_vec();
    let vm = |body: Vec<u8>| {
        Request::post("/api/v1/write")
            .header("Authorization", format!("Bearer {}", "a".repeat(43)))
            .header("Content-Type", "application/x-protobuf")
            .header("Content-Encoding", "zstd")
            .header("User-Agent", "vmagent")
            .body(Body::from(body))
            .unwrap()
    };
    let frame = zstd::bulk::compress(&protobuf, 1).unwrap();
    assert_eq!(
        router.clone().oneshot(vm(frame)).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    let found = json(router.clone(), get("/api/v1/query?query=up", 'a')).await;
    assert_eq!(found["data"]["result"][0]["value"][1], "7");
    // A frame that expands past the batch limit is refused, not inflated.
    let bomb = zstd::bulk::compress(&vec![0u8; 4_096], 1).unwrap();
    assert_eq!(
        router.clone().oneshot(vm(bomb)).await.unwrap().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    // zstd is only the 1.0 message: a 2.0 version header is still refused.
    let mut v2 = vm(zstd::bulk::compress(&protobuf, 1).unwrap());
    v2.headers_mut().insert(
        "X-Prometheus-Remote-Write-Version",
        "2.0.0".parse().unwrap(),
    );
    assert_eq!(
        router.oneshot(v2).await.unwrap().status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
}

#[tokio::test]
async fn protocol_malformed_snappy_expansion_and_v2_headers_fail() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(&dir.path().join("data"));
    config.limits.max_batch_bytes = 1_024;
    let metrics = Metrics::open(config).unwrap();
    let router = metrics.data_router();
    let time = artemis_metrics::query::now().millis;
    let mut v2 = write(time, 1.0, 'a');
    v2.headers_mut().insert(
        "Content-Type",
        "application/x-protobuf;proto=io.prometheus.write.v2.Request"
            .parse()
            .unwrap(),
    );
    assert_eq!(
        router.clone().oneshot(v2).await.unwrap().status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let mut malformed = write(time, 1.0, 'a');
    *malformed.body_mut() = Body::from(vec![255]);
    assert_eq!(
        router.clone().oneshot(malformed).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let oversized = remote_write::encode(&WriteRequest {
        metadata: vec![],
        timeseries: vec![TimeSeries {
            labels: vec![Label {
                name: "__name__".into(),
                value: "x".repeat(2_000),
            }],
            samples: vec![],
            exemplars: vec![],
            histograms: vec![],
        }],
    })
    .unwrap();
    assert!(oversized.len() < 1_024);
    let mut request = write(time, 1.0, 'a');
    *request.body_mut() = Body::from(oversized);
    assert_eq!(
        router.clone().oneshot(request).await.unwrap().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let mut old = write(time - 604_801_000, 1.0, 'a');
    old.headers_mut().insert(
        "X-Prometheus-Remote-Write-Version",
        "0.1.0".parse().unwrap(),
    );
    let refused = router.clone().oneshot(old).await.unwrap();
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    // Counting a refusal reads the body; the client still gets it whole.
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(refused.into_body(), 65_536).await.unwrap()).unwrap();
    assert_eq!(body["status"], "error");
    // A refused query is not a refused write.
    let query = router
        .oneshot(get("/api/v1/query?query=(", 'a'))
        .await
        .unwrap();
    assert!(!query.status().is_success());
    let response = metrics
        .admin_router()
        .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let text = String::from_utf8(
        to_bytes(response.into_body(), 65_536)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let reasons: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("artemis_metrics_rejected_by_reason_total{"))
        .collect();
    assert_eq!(reasons.len(), 4, "{reasons:?}");
    for status in ["415", "400", "413"] {
        assert!(
            reasons
                .iter()
                .any(|line| line.contains(&format!("status=\"{status}\""))),
            "{status} in {reasons:?}"
        );
    }
    assert!(
        reasons.iter().all(|line| line.ends_with(" 1")),
        "{reasons:?}"
    );
}

#[tokio::test]
async fn labels_series_forms_admin_separation_and_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let metrics = Metrics::open(config(&dir.path().join("data"))).unwrap();
    let router = metrics.data_router();
    let time = artemis_metrics::query::now().millis;
    assert_eq!(
        router
            .clone()
            .oneshot(write(time, 1.0, 'a'))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        json(router.clone(), get("/api/v1/labels", 'a')).await["data"],
        serde_json::json!(["__name__"])
    );
    assert_eq!(
        json(router.clone(), get("/api/v1/label/__name__/values", 'a')).await["data"],
        serde_json::json!(["up"])
    );
    assert_eq!(
        json(router.clone(), get("/api/v1/series?match[]=up", 'a')).await["data"],
        serde_json::json!([{"__name__":"up"}])
    );
    let form = Request::post("/api/v1/query")
        .header("Authorization", format!("Bearer {}", "a".repeat(43)))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(Body::from("query=1%2B1"))
        .unwrap();
    assert_eq!(json(router.clone(), form).await["data"]["result"][1], "2");
    // vmalert posts with the parameters in the URL and no body at all.
    let url_post = Request::post("/api/v1/query?query=2%2B2")
        .header("Authorization", format!("Bearer {}", "a".repeat(43)))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        json(router.clone(), url_post).await["data"]["result"][1],
        "4"
    );
    let not_a_form = Request::post("/api/v1/query?query=1")
        .header("Authorization", format!("Bearer {}", "a".repeat(43)))
        .header("Content-Type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(not_a_form).await.unwrap().status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_ne!(
        router
            .clone()
            .oneshot(get("/readyz", 'a'))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        metrics
            .admin_router()
            .oneshot(Request::get("/readyz").body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    metrics.begin_shutdown();
    assert_eq!(
        router
            .oneshot(get("/api/v1/query?query=1", 'a'))
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        metrics
            .admin_router()
            .oneshot(Request::get("/readyz").body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[test]
fn config_fails_closed_and_never_echoes_source_secrets() {
    assert!(Config::parse("").is_err());
    assert!(
        Config::parse("secret='do-not-log-me'")
            .unwrap_err()
            .to_string()
            .contains("invalid TOML")
    );
    assert!(
        !Config::parse("secret='do-not-log-me'")
            .unwrap_err()
            .to_string()
            .contains("do-not-log-me")
    );
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(&dir.path().join("data"));
    config.bind = "0.0.0.0:9009".parse().unwrap();
    assert!(config.validate().is_err());
    config.allow_remote_ingress = true;
    assert!(config.validate().is_ok());
    config.credentials.push(config.credentials[0].clone());
    assert!(config.validate().is_err());
}

fn v2_body(symbols: &[&str], refs: &[u32], time: i64, value: f64, histogram: bool) -> Vec<u8> {
    use remote_write::v2;
    let request = v2::Request {
        symbols: symbols.iter().map(|symbol| (*symbol).to_owned()).collect(),
        timeseries: vec![v2::TimeSeries {
            labels_refs: refs.to_vec(),
            samples: vec![Sample {
                timestamp: time,
                value: Some(value),
            }],
            histograms: if histogram { vec![vec![8, 1]] } else { vec![] },
            exemplars: vec![],
            metadata: Some(v2::Metadata {
                r#type: 1,
                help_ref: 5,
                unit_ref: 0,
            }),
            created_timestamp: time - 1_000,
        }],
    };
    remote_write::compress(&request.encode_to_vec()).unwrap()
}

fn write_v2(body: Vec<u8>, version: &str) -> Request<Body> {
    Request::post("/api/v1/write")
        .header("Authorization", format!("Bearer {}", "a".repeat(43)))
        .header(
            "Content-Type",
            "application/x-protobuf;proto=io.prometheus.write.v2.Request",
        )
        .header("Content-Encoding", "snappy")
        .header("X-Prometheus-Remote-Write-Version", version)
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn remote_write_2_resolves_symbols_metadata_and_reports_written_samples() {
    let dir = tempfile::tempdir().unwrap();
    let metrics = Metrics::open(config(&dir.path().join("data"))).unwrap();
    let router = metrics.data_router();
    let time = artemis_metrics::query::now().millis;
    // The shape artemis-sensor sends: symbol 0 empty, sorted label refs.
    let symbols = [
        "",
        "__name__",
        "agent_cycles_total",
        "job",
        "unified-agent",
        "Cycles run.",
    ];
    let response = router
        .clone()
        .oneshot(write_v2(
            v2_body(&symbols, &[1, 2, 3, 4], time, 5.0, false),
            "2.0.0",
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        response.headers()["x-prometheus-remote-write-samples-written"],
        "1"
    );
    assert_eq!(
        response.headers()["x-prometheus-remote-write-exemplars-written"],
        "0"
    );
    let path = format!(
        "/api/v1/query?query=agent_cycles_total%7Bjob%3D%22unified-agent%22%7D&time={}",
        time / 1000 + 1
    );
    assert_eq!(
        json(router.clone(), get(&path, 'a')).await["data"]["result"][0]["value"][1],
        "5"
    );
    let metadata = json(router.clone(), get("/api/v1/metadata", 'a')).await;
    assert_eq!(metadata["data"]["agent_cycles_total"][0]["type"], "counter");
    assert_eq!(
        metadata["data"]["agent_cycles_total"][0]["help"],
        "Cycles run."
    );
    for (body, status) in [
        // A reference past the table, an odd label list, a first symbol
        // that is not empty, and a native histogram.
        (
            v2_body(&symbols, &[1, 9], time, 1.0, false),
            StatusCode::BAD_REQUEST,
        ),
        (
            v2_body(&symbols, &[1, 2, 3], time, 1.0, false),
            StatusCode::BAD_REQUEST,
        ),
        (
            v2_body(
                &["x", "__name__", "a", "b", "c", "d"],
                &[1, 2],
                time,
                1.0,
                false,
            ),
            StatusCode::BAD_REQUEST,
        ),
        (
            v2_body(&symbols, &[1, 2], time, 1.0, true),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        assert_eq!(
            router
                .clone()
                .oneshot(write_v2(body, "2.0.0"))
                .await
                .unwrap()
                .status(),
            status
        );
    }
    assert_eq!(
        router
            .oneshot(write_v2(
                v2_body(&symbols, &[1, 2], time, 1.0, false),
                "0.1.0"
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
}

/// `ARTEMIS_METRICS_TEST_STORAGE=tsdb` runs this suite against the TSDB.
fn limits() -> artemis_metrics::engine::Limits {
    let mut limits = artemis_metrics::engine::Limits::default();
    if std::env::var("ARTEMIS_METRICS_TEST_STORAGE").as_deref() == Ok("tsdb") {
        limits.storage = artemis_metrics::engine::StorageKind::Tsdb;
    }
    limits
}

/// Label names and values come from which series have a sample in the
/// range, not from every sample: a selection of every sample under a
/// 10 000 series / 100 000 point budget refused the Metrics Explorer for
/// any real workspace (2026-12-07).
#[tokio::test]
async fn labels_answer_past_ten_thousand_series_and_a_hundred_thousand_points() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(&dir.path().join("data"));
    // Budgets the hub's are far above: the old 10 000 / 100 000 were fixed
    // in the handler whatever the store allowed.
    config.limits = artemis_metrics::engine::Limits {
        max_batch_bytes: 32 << 20,
        max_batch_series: 100_000,
        max_batch_points: 100_000,
        max_tenant_series: 100_000,
        max_tenant_points: 1_000_000,
        max_tenant_state_bytes: 128 << 20,
        max_total_state_bytes: 256 << 20,
        max_wal_bytes: 256 << 20,
        ..config.limits
    };
    config.query = artemis_metrics::query::QueryLimits {
        max_series: 50_000,
        max_input_points: 500_000,
        max_input_bytes: 256 << 20,
        ..config.query
    };
    let metrics = Metrics::open(config).unwrap();
    let router = metrics.data_router();
    let now = artemis_metrics::query::now().millis;
    const SERIES: usize = 11_000;
    const SAMPLES: i64 = 10;
    for batch in 0..SERIES / 1_000 {
        let body = remote_write::encode(&WriteRequest {
            metadata: vec![],
            timeseries: (batch * 1_000..(batch + 1) * 1_000)
                .map(|n| TimeSeries {
                    labels: vec![
                        Label {
                            name: "__name__".into(),
                            value: "wide".into(),
                        },
                        Label {
                            name: "n".into(),
                            value: n.to_string(),
                        },
                    ],
                    samples: (0..SAMPLES)
                        .map(|k| Sample {
                            timestamp: now - (SAMPLES - k) * 60_000,
                            value: Some(k as f64),
                        })
                        .collect(),
                    exemplars: vec![],
                    histograms: vec![],
                })
                .collect(),
        })
        .unwrap();
        let request = Request::post("/api/v1/write")
            .header("Authorization", format!("Bearer {}", "a".repeat(43)))
            .header("Content-Type", "application/x-protobuf")
            .header("Content-Encoding", "snappy")
            .header("X-Prometheus-Remote-Write-Version", "0.1.0")
            .body(Body::from(body))
            .unwrap();
        let status = router.clone().oneshot(request).await.unwrap().status();
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let range = format!("start={}&end={}", (now - 3_600_000) / 1000, now / 1000 + 1);
    assert_eq!(
        json(
            router.clone(),
            get(&format!("/api/v1/labels?match[]=wide&{range}"), 'a')
        )
        .await["data"],
        serde_json::json!(["__name__", "n"])
    );
    let values = json(
        router.clone(),
        get(&format!("/api/v1/label/n/values?match[]=wide&{range}"), 'a'),
    )
    .await;
    assert_eq!(values["data"].as_array().unwrap().len(), SERIES);
    // No range: the last day.
    assert_eq!(
        json(router.clone(), get("/api/v1/label/__name__/values", 'a')).await["data"],
        serde_json::json!(["wide"])
    );
}
