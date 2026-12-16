//! Sharding end to end: three ingesters on real sockets, a distributor that
//! spreads writes over them (RF=2) and a querier that reads them back, also
//! with one ingester gone.

use std::time::Duration;

use artemis_auth::{Access, Credential, encode_verifier, hash_token};
use artemis_metrics::{
    cluster::{ClusterConfig, Role},
    config::Config,
    server::Metrics,
};
use artemis_protocol::remote_write::{self, Label, Sample, TimeSeries, WriteRequest};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use tower::ServiceExt;

const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn config(dir: &std::path::Path, cluster: ClusterConfig) -> Config {
    Config {
        data_dir: dir.join("data"),
        credentials: vec![Credential {
            tenant: "alpha".into(),
            token_sha256: encode_verifier(&hash_token(TOKEN.as_bytes()).unwrap()),
            access: Access::ReadWrite,
        }],
        cluster,
        ..Config::default()
    }
}

async fn serve(metrics: &Metrics) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = metrics.data_router();
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (url, task)
}

fn write_request(time: i64, series: usize) -> Request<Body> {
    let body = remote_write::encode(&WriteRequest {
        metadata: vec![],
        timeseries: (0..series)
            .map(|i| TimeSeries {
                labels: vec![
                    Label {
                        name: "__name__".into(),
                        value: "up".into(),
                    },
                    Label {
                        name: "i".into(),
                        value: i.to_string(),
                    },
                ],
                samples: vec![Sample {
                    timestamp: time,
                    value: Some(i as f64),
                }],
                exemplars: vec![],
                histograms: vec![],
            })
            .collect(),
    })
    .unwrap();
    Request::post("/api/v1/write")
        .header("Authorization", format!("Bearer {TOKEN}"))
        .header("Content-Type", "application/x-protobuf")
        .header("Content-Encoding", "snappy")
        .header("X-Prometheus-Remote-Write-Version", "0.1.0")
        .body(Body::from(body))
        .unwrap()
}

async fn query(router: axum::Router, source: &str, time: i64) -> serde_json::Value {
    let params = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("query", source)
        .append_pair("time", &(time / 1000 + 1).to_string())
        .finish();
    let response = router
        .oneshot(
            Request::get(format!("/api/v1/query?{params}"))
                .header("Authorization", format!("Bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn scalar(answer: &serde_json::Value) -> Option<f64> {
    answer["data"]["result"][0]["value"][1]
        .as_str()?
        .parse()
        .ok()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writes_spread_over_the_ring_and_reads_survive_one_ingester_down() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens");
    std::fs::write(&tokens, format!("alpha {TOKEN}\n")).unwrap();
    let mut ingesters = Vec::new();
    let mut urls = Vec::new();
    for index in 0..3 {
        let ingester = Metrics::open(config(
            &dir.path().join(format!("ingester-{index}")),
            ClusterConfig {
                role: Role::Ingester,
                ..ClusterConfig::default()
            },
        ))
        .unwrap();
        let (url, task) = serve(&ingester).await;
        urls.push(url);
        ingesters.push((ingester, task));
    }
    let cluster = |role| ClusterConfig {
        role,
        ingesters: urls.clone(),
        replication: 2,
        spool_dir: Some(dir.path().join("spool")),
        tokens_file: Some(tokens.clone()),
        timeout_ms: 5_000,
        latest_pushdown: true,
        ..ClusterConfig::default()
    };
    let distributor = Metrics::open(config(
        &dir.path().join("distributor"),
        cluster(Role::Distributor),
    ))
    .unwrap();
    distributor.start_cluster();
    let querier =
        Metrics::open(config(&dir.path().join("querier"), cluster(Role::Querier))).unwrap();

    let time = artemis_metrics::query::now().millis;
    let response = distributor
        .data_router()
        .oneshot(write_request(time, 300))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    // The senders deliver in the background.
    let mut count = None;
    for _ in 0..100 {
        count = scalar(&query(querier.data_router(), "count(up)", time).await);
        if count == Some(300.0) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(count, Some(300.0));
    assert_eq!(
        scalar(&query(querier.data_router(), "sum(up)", time).await),
        Some(44_850.0)
    );
    // A group over last_over_time is sent grouped by the ingesters and
    // answers as the same query without the grouping pushed down.
    for (grouped, plain) in [
        (
            "count(group by (i) (last_over_time(up[5m])))",
            "count(count by (i) (last_over_time(up[5m])))",
        ),
        (
            "count(group by (nope) (last_over_time(up[5m])))",
            "count(count by (nope) (last_over_time(up[5m])))",
        ),
        (
            "count(group by (__name__, i) ((last_over_time(up{i=~\"1.*\"}[5m]))))",
            "count(count by (__name__, i) (last_over_time(up{i=~\"1.*\"}[5m])))",
        ),
    ] {
        let want = scalar(&query(querier.data_router(), plain, time).await);
        assert!(want.is_some(), "{plain}");
        assert_eq!(
            scalar(&query(querier.data_router(), grouped, time).await),
            want,
            "{grouped}"
        );
    }
    assert_eq!(
        scalar(
            &query(
                querier.data_router(),
                "count(group by (i) (last_over_time(up[5m])))",
                time
            )
            .await
        ),
        Some(300.0)
    );

    // Each series is on exactly two ingesters, spread roughly evenly.
    // (the second replica may still be in flight when the querier sees all)
    let mut held = Vec::new();
    for _ in 0..100 {
        held.clear();
        for (ingester, _) in &ingesters {
            held.push(
                scalar(&query(ingester.data_router(), "count(up)", time).await).unwrap_or(0.0),
            );
        }
        if held.iter().sum::<f64>() == 600.0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(held.iter().sum::<f64>(), 600.0, "{held:?}");
    assert!(held.iter().all(|n| (120.0..=280.0).contains(n)), "{held:?}");

    // Label values come from the ingesters' indexes, merged over replicas;
    // with one ingester gone below, still every one.
    let values = |router: axum::Router| async move {
        let path = format!(
            "/api/v1/label/i/values?match[]=up&start={}&end={}",
            time / 1000 - 60,
            time / 1000 + 60
        );
        let response = router
            .oneshot(
                Request::get(path)
                    .header("Authorization", format!("Bearer {TOKEN}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await.unwrap())
                .unwrap();
        body["data"].as_array().unwrap().len()
    };
    assert_eq!(values(querier.data_router()).await, 300);
    let response = querier
        .data_router()
        .oneshot(
            Request::get(format!(
                "/api/v1/labels?match[]=up&start={}&end={}",
                time / 1000 - 60,
                time / 1000 + 60
            ))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .body(Body::empty())
            .unwrap(),
        )
        .await
        .unwrap();
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!(body["data"], serde_json::json!(["__name__", "i"]));

    // One ingester gone: every series still has a replica.
    ingesters[1].1.abort();
    let _ = (&mut ingesters[1].1).await;
    assert_eq!(values(querier.data_router()).await, 300);
    assert_eq!(
        scalar(&query(querier.data_router(), "count(up)", time).await),
        Some(300.0)
    );
    assert_eq!(
        scalar(&query(querier.data_router(), "sum(up)", time).await),
        Some(44_850.0)
    );

    // Writes keep being accepted; the absent ingester's share waits in its spool.
    let response = distributor
        .data_router()
        .oneshot(write_request(time + 1_000, 300))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_querier_reads_history_from_the_store_it_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens");
    std::fs::write(&tokens, format!("alpha {TOKEN}\n")).unwrap();
    let now = artemis_metrics::query::now().millis;
    let old = now - 3_600_000;

    // The store from before the ring holds the old sample only.
    let history = Metrics::open(config(
        &dir.path().join("history"),
        ClusterConfig::default(),
    ))
    .unwrap();
    let response = history
        .data_router()
        .oneshot(write_request(old, 3))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let (history_url, _history_task) = serve(&history).await;

    let mut urls = Vec::new();
    let mut ingesters = Vec::new();
    for index in 0..2 {
        let ingester = Metrics::open(config(
            &dir.path().join(format!("ingester-{index}")),
            ClusterConfig {
                role: Role::Ingester,
                ..ClusterConfig::default()
            },
        ))
        .unwrap();
        // The ring holds only the new sample.
        let response = ingester
            .data_router()
            .oneshot(write_request(now - 120_000, 3))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let (url, task) = serve(&ingester).await;
        urls.push(url);
        ingesters.push((ingester, task));
    }
    let querier_config = |history: Option<String>| ClusterConfig {
        role: Role::Querier,
        ingesters: urls.clone(),
        replication: 2,
        tokens_file: Some(tokens.clone()),
        timeout_ms: 5_000,
        history,
        history_until_ms: now - 300_000,
        history_tokens_file: Some(tokens.clone()),
        ..ClusterConfig::default()
    };
    let querier = Metrics::open(config(
        &dir.path().join("querier"),
        querier_config(Some(history_url)),
    ))
    .unwrap();

    // A range over both: steps before `until` come from history, later
    // ones from the ring, joined per series.
    let range = |router: axum::Router| async move {
        let params = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("query", "up")
            .append_pair("start", &((old - 60_000) / 1000).to_string())
            .append_pair("end", &(now / 1000 + 1).to_string())
            .append_pair("step", "60")
            .finish();
        let response = router
            .oneshot(
                Request::get(format!("/api/v1/query_range?{params}"))
                    .header("Authorization", format!("Bearer {TOKEN}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1 << 22).await.unwrap())
                .unwrap();
        body["data"]["result"].as_array().unwrap().clone()
    };
    let series = range(querier.data_router()).await;
    assert_eq!(series.len(), 3, "{series:?}");
    for row in &series {
        let times: Vec<f64> = row["values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v[0].as_f64().unwrap())
            .collect();
        assert!(
            times.iter().any(|t| (*t as i64) * 1000 < now - 300_000),
            "history part missing: {times:?}"
        );
        assert!(
            times.iter().any(|t| (*t as i64) * 1000 >= now - 300_000),
            "ring part missing: {times:?}"
        );
        assert!(
            times.windows(2).all(|w| w[0] < w[1]),
            "steps out of order: {times:?}"
        );
    }
    assert_eq!(
        scalar(&query(querier.data_router(), "count(up)", now - 60_000).await),
        Some(3.0)
    );

    // A querier whose memory bound is smaller than the selection refuses
    // the query rather than holding it.
    let tight = Metrics::open(config(
        &dir.path().join("tight"),
        ClusterConfig {
            memory_bytes: 1_000,
            ..querier_config(None)
        },
    ))
    .unwrap();
    let params = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("query", "count(up)")
        .append_pair("time", &(now / 1000).to_string())
        .finish();
    let response = tight
        .data_router()
        .oneshot(
            Request::get(format!("/api/v1/query?{params}"))
                .header("Authorization", format!("Bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // Ingesters out past what replication covers is the cluster's state:
    // 503, so clients retry, not 422. It comes as soon as the failures pass
    // what the ring tolerates, without waiting for an ingester that never
    // answers (the DRC outage held queries 30 s, 2026-12-06).
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let down = Metrics::open(config(
        &dir.path().join("down"),
        ClusterConfig {
            ingesters: vec![
                "http://127.0.0.1:9".into(),
                "http://127.0.0.1:19".into(),
                format!("http://{}", silent.local_addr().unwrap()),
            ],
            timeout_ms: 20_000,
            ..querier_config(None)
        },
    ))
    .unwrap();
    let began = std::time::Instant::now();
    let response = down
        .data_router()
        .oneshot(
            Request::get(format!("/api/v1/query?{params}"))
                .header("Authorization", format!("Bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "{:?}",
        began.elapsed()
    );
    drop(silent);

    // Without history the old steps are gone.
    let bare = Metrics::open(config(&dir.path().join("bare"), querier_config(None))).unwrap();
    for row in range(bare.data_router()).await {
        let times: Vec<f64> = row["values"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v[0].as_f64().unwrap())
            .collect();
        assert!(
            times.iter().all(|t| (*t as i64) * 1000 >= now - 600_000),
            "{times:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_nth_response_asks_the_client_to_reconnect() {
    let dir = tempfile::tempdir().unwrap();
    let store = Metrics::open(config(
        dir.path(),
        ClusterConfig {
            close_every: 3,
            ..ClusterConfig::default()
        },
    ))
    .unwrap();
    let time = artemis_metrics::query::now().millis;
    let mut closed = vec![];
    for i in 0..6 {
        let response = store
            .data_router()
            .oneshot(write_request(time + i, 1))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        closed.push(
            response
                .headers()
                .get("connection")
                .is_some_and(|v| v == "close"),
        );
    }
    assert_eq!(closed, [false, false, true, false, false, true]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn otlp_metrics_to_a_distributor_reach_the_ingesters() {
    use opentelemetry_proto::tonic::{
        collector::metrics::v1::ExportMetricsServiceRequest,
        common::v1::{AnyValue, KeyValue, any_value},
        metrics::v1::{
            Gauge, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, metric,
            number_data_point,
        },
    };
    use prost::Message;

    let dir = tempfile::tempdir().unwrap();
    let tokens = dir.path().join("tokens");
    std::fs::write(&tokens, format!("alpha {TOKEN}\n")).unwrap();
    let mut urls = Vec::new();
    let mut ingesters = Vec::new();
    for index in 0..2 {
        let ingester = Metrics::open(config(
            &dir.path().join(format!("ingester-{index}")),
            ClusterConfig {
                role: Role::Ingester,
                ..ClusterConfig::default()
            },
        ))
        .unwrap();
        let (url, task) = serve(&ingester).await;
        urls.push(url);
        ingesters.push((ingester, task));
    }
    let cluster = |role| ClusterConfig {
        role,
        ingesters: urls.clone(),
        replication: 2,
        spool_dir: Some(dir.path().join("spool")),
        tokens_file: Some(tokens.clone()),
        timeout_ms: 5_000,
        ..ClusterConfig::default()
    };
    let distributor = Metrics::open(config(
        &dir.path().join("distributor"),
        cluster(Role::Distributor),
    ))
    .unwrap();
    distributor.start_cluster();
    let querier =
        Metrics::open(config(&dir.path().join("querier"), cluster(Role::Querier))).unwrap();

    let time = artemis_metrics::query::now().millis;
    let point = |i: i64| NumberDataPoint {
        attributes: vec![KeyValue {
            key: "i".into(),
            value: Some(AnyValue {
                value: Some(any_value::Value::StringValue(i.to_string())),
            }),
            ..Default::default()
        }],
        time_unix_nano: (time as u64) * 1_000_000,
        value: Some(number_data_point::Value::AsDouble(i as f64)),
        ..Default::default()
    };
    let body = ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            scope_metrics: vec![ScopeMetrics {
                metrics: vec![Metric {
                    name: "otlp_up".into(),
                    data: Some(metric::Data::Gauge(Gauge {
                        data_points: (0..5).map(point).collect(),
                    })),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
    .encode_to_vec();
    let response = distributor
        .data_router()
        .oneshot(
            Request::post("/v1/metrics")
                .header("Authorization", format!("Bearer {TOKEN}"))
                .header("Content-Type", "application/x-protobuf")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut sum = None;
    for _ in 0..100 {
        sum = scalar(&query(querier.data_router(), "sum(otlp_up)", time).await);
        if sum == Some(10.0) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(sum, Some(10.0));
}
