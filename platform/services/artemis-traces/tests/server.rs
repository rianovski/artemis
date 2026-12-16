use artemis_auth::{Access, Credential, encode_verifier, hash_token};
use artemis_traces::{
    config::Config,
    server::{TraceByIdResponse, Traces},
};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use opentelemetry_proto::tonic::{
    collector::trace::v1::{ExportTraceServiceRequest, trace_service_client::TraceServiceClient},
    common::v1::{AnyValue, KeyValue, any_value},
    resource::v1::Resource,
    trace::v1::{ResourceSpans, ScopeSpans, Span, Status, span::SpanKind},
};
use prost::Message;
use tower::{Service, ServiceExt};

const ALPHA: &str = "alpha-secret-00000000000000000000000000";
const BETA: &str = "beta-secret-000000000000000000000000000";
const READ: &str = "read-secret-000000000000000000000000000";
const WRITE: &str = "write-secret-00000000000000000000000000";
fn config(dir: &std::path::Path) -> Config {
    Config {
        data_dir: dir.join("data"),
        credentials: [
            ("alpha", ALPHA, Access::ReadWrite),
            ("beta", BETA, Access::ReadWrite),
            ("alpha", READ, Access::Read),
            ("alpha", WRITE, Access::Write),
        ]
        .into_iter()
        .map(|(tenant, token, access)| Credential {
            tenant: tenant.into(),
            token_sha256: encode_verifier(&hash_token(token.as_bytes()).unwrap()),
            access,
        })
        .collect(),
        ..Config::default()
    }
}
fn batch() -> ExportTraceServiceRequest {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    ExportTraceServiceRequest {
        resource_spans: vec![ResourceSpans {
            scope_spans: vec![ScopeSpans {
                spans: vec![Span {
                    trace_id: vec![1; 16],
                    span_id: vec![2; 8],
                    name: "actual-operation".into(),
                    start_time_unix_nano: now,
                    end_time_unix_nano: now + 123,
                    attributes: vec![KeyValue {
                        key: "nonfinite".into(),
                        value: Some(AnyValue {
                            value: Some(any_value::Value::DoubleValue(f64::NEG_INFINITY)),
                        }),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
    }
}
fn http(method: &str, path: &str, token: Option<&str>, body: Vec<u8>) -> Request<Body> {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/x-protobuf");
    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    req.body(Body::from(body)).unwrap()
}
const TRACE: &str = "/api/traces/01010101010101010101010101010101";

#[tokio::test]
async fn http_auth_roles_tenant_isolation_protocol_errors_and_exact_tempo_retrieval() {
    let dir = tempfile::tempdir().unwrap();
    let traces = Traces::open(config(dir.path())).unwrap();
    let router = traces.data_router();
    for (token, status) in [(None, 401), (Some(READ), 403), (Some(ALPHA), 200)] {
        assert_eq!(
            router
                .clone()
                .oneshot(http("POST", "/v1/traces", token, batch().encode_to_vec()))
                .await
                .unwrap()
                .status()
                .as_u16(),
            status
        );
    }
    assert_eq!(
        router
            .clone()
            .oneshot(http("GET", TRACE, Some(WRITE), vec![]))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        router
            .clone()
            .oneshot(http("GET", TRACE, Some(BETA), vec![]))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let mut spoof = http("GET", TRACE, Some(ALPHA), vec![]);
    spoof
        .headers_mut()
        .insert("x-scope-orgid", "beta".parse().unwrap());
    assert_eq!(
        router.clone().oneshot(spoof).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let response = router
        .clone()
        .oneshot(http("GET", TRACE, Some(ALPHA), vec![]))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let json: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1_048_576).await.unwrap()).unwrap();
    let span = &json["batches"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(span["traceId"], "AQEBAQEBAQEBAQEBAQEBAQ==");
    assert_eq!(span["spanId"], "AgICAgICAgI=");
    assert_eq!(span["kind"], "SPAN_KIND_UNSPECIFIED");
    // An unset status with no message is left out, as Tempo does.
    assert!(span.get("status").is_none());
    assert_eq!(span["attributes"][0]["value"]["doubleValue"], "-Infinity");
    for (path, v2) in [
        (TRACE, false),
        (
            "/api/v2/traces/01010101010101010101010101010101?start=0&end=9999999999",
            true,
        ),
    ] {
        let mut req = http("GET", path, Some(ALPHA), vec![]);
        req.headers_mut()
            .insert("accept", "application/protobuf".parse().unwrap());
        let response = router.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1_048_576).await.unwrap();
        let trace = if v2 {
            TraceByIdResponse::decode(bytes).unwrap().trace.unwrap()
        } else {
            ExportTraceServiceRequest::decode(bytes).unwrap()
        };
        assert_eq!(
            trace.resource_spans[0].scope_spans[0].spans[0].name,
            "actual-operation"
        );
    }
    for (path, body, status) in [
        ("/v1/traces", vec![0xff], 400),
        ("/v1/traces", vec![0; 1_048_577], 413),
    ] {
        let response = router
            .clone()
            .oneshot(http("POST", path, Some(ALPHA), body))
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
        artemis_protocol::RpcStatus::decode(to_bytes(response.into_body(), 4096).await.unwrap())
            .unwrap();
    }
    for path in [
        format!("{TRACE}?start=2&end=1"),
        format!("{TRACE}?q={{}}"),
        "/api/traces/00000000000000000000000000000000".into(),
    ] {
        assert_eq!(
            router
                .clone()
                .oneshot(http("GET", &path, Some(ALPHA), vec![]))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        router
            .clone()
            .oneshot(http("GET", "/api/unsupported", Some(ALPHA), vec![]))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_IMPLEMENTED
    );
    traces.begin_shutdown();
    assert_eq!(
        router
            .oneshot(http("GET", TRACE, Some(ALPHA), vec![]))
            .await
            .unwrap()
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn grpc_real_transport_gzip_auth_limits_and_http_share_durable_state() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.max_tenant_requests = 1;
    let traces = Traces::open(config).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let service = traces.grpc_service();
    let server = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(service)
            .serve_with_incoming_shutdown(
                tokio_stream::wrappers::TcpListenerStream::new(listener),
                async {
                    let _ = stopped.await;
                },
            )
            .await
            .unwrap();
    });
    let mut client = TraceServiceClient::connect(format!("http://{address}"))
        .await
        .unwrap()
        .send_compressed(tonic::codec::CompressionEncoding::Gzip);
    assert_eq!(
        client.export(batch()).await.unwrap_err().code(),
        tonic::Code::Unauthenticated
    );
    for (token, expected) in [(READ, Some(tonic::Code::PermissionDenied)), (ALPHA, None)] {
        let mut req = tonic::Request::new(batch());
        req.metadata_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        let result = client.export(req).await;
        if let Some(code) = expected {
            assert_eq!(result.unwrap_err().code(), code);
        } else {
            assert!(result.is_ok());
        }
    }
    let mut oversized = batch();
    oversized.resource_spans[0].scope_spans[0].spans[0].name = "a".repeat(1_048_577);
    let mut req = tonic::Request::new(oversized);
    req.metadata_mut()
        .insert("authorization", format!("Bearer {ALPHA}").parse().unwrap());
    let code = client.export(req).await.unwrap_err().code();
    assert!(matches!(
        code,
        tonic::Code::OutOfRange | tonic::Code::ResourceExhausted
    ));
    // A decoding rejection releases its admission; the same connection can immediately export again.
    let mut req = tonic::Request::new(ExportTraceServiceRequest::default());
    req.metadata_mut()
        .insert("authorization", format!("Bearer {ALPHA}").parse().unwrap());
    assert!(client.export(req).await.is_ok());
    assert_eq!(
        traces
            .data_router()
            .oneshot(http("GET", TRACE, Some(ALPHA), vec![]))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        traces
            .data_router()
            .oneshot(http("GET", TRACE, Some(BETA), vec![]))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    drop(client);
    stop.send(()).unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn grpc_admission_before_decode_holds_shared_capacity_until_body_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.max_tenant_requests = 1;
    let traces = Traces::open(cfg).unwrap();
    let (sender, receiver) =
        tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(1);
    let request = Request::builder()
        .method("POST")
        .uri("/opentelemetry.proto.collector.trace.v1.TraceService/Export")
        .header("content-type", "application/grpc")
        .header("authorization", format!("Bearer {ALPHA}"))
        .body(Body::from_stream(
            tokio_stream::wrappers::ReceiverStream::new(receiver),
        ))
        .unwrap();
    let mut service = traces.grpc_service();
    let blocked = ServiceExt::<Request<Body>>::ready(&mut service)
        .await
        .unwrap()
        .call(request);
    assert_eq!(
        traces
            .data_router()
            .oneshot(http("GET", "/api/echo", Some(ALPHA), vec![]))
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        traces
            .data_router()
            .oneshot(http("GET", "/api/echo", Some(BETA), vec![]))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    drop(blocked);
    assert!(sender.is_closed());
    assert_eq!(
        traces
            .data_router()
            .oneshot(http("GET", "/api/echo", Some(ALPHA), vec![]))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
}

#[test]
fn configuration_rejects_unknown_fields_unsafe_listeners_duplicate_ports_and_bad_budgets() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    assert!(cfg.validate().is_ok());
    cfg.grpc_bind = cfg.bind;
    assert!(cfg.validate().is_err());
    cfg = config(dir.path());
    cfg.bind = "0.0.0.0:9011".parse().unwrap();
    assert!(cfg.validate().is_err());
    cfg.allow_remote_ingress = true;
    assert!(cfg.validate().is_ok());
    cfg.sampling_ppm = 1_000_001;
    assert!(cfg.validate().is_err());
    assert!(Config::parse("unknown_setting=true").is_err());
}

#[tokio::test]
async fn search_and_graph_respect_tenant_scope_and_escaped_values() {
    fn attr(key: &str, value: &str) -> KeyValue {
        KeyValue {
            key: key.into(),
            value: Some(AnyValue {
                value: Some(any_value::Value::StringValue(value.into())),
            }),
            ..Default::default()
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let traces = Traces::open(config(dir.path())).unwrap();
    let router = traces.data_router();
    let mut batch = batch();
    let client = &mut batch.resource_spans[0];
    client.resource = Some(Resource {
        attributes: vec![attr("service.name", "cli\"ent")],
        ..Default::default()
    });
    let root = &mut client.scope_spans[0].spans[0];
    root.kind = SpanKind::Client as i32;
    let mut server = root.clone();
    server.parent_span_id = server.span_id.clone();
    server.span_id = vec![3; 8];
    server.name = "server-operation".into();
    server.kind = SpanKind::Server as i32;
    server.status = Some(Status {
        code: 2,
        ..Default::default()
    });
    server.attributes = vec![attr("http.route", "/a&&b\"c")];
    batch.resource_spans.push(ResourceSpans {
        resource: Some(Resource {
            attributes: vec![attr("service.name", "server")],
            ..Default::default()
        }),
        scope_spans: vec![ScopeSpans {
            spans: vec![server],
            ..Default::default()
        }],
        ..Default::default()
    });
    assert_eq!(
        router
            .clone()
            .oneshot(http(
                "POST",
                "/v1/traces",
                Some(ALPHA),
                batch.encode_to_vec()
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let expression = r#"{ resource.service.name = "server" && span.http.route = "/a&&b\"c" }"#;
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("q", expression)
        .append_pair("spss", "2")
        .finish();
    for (token, expected) in [(ALPHA, 1), (BETA, 0)] {
        let response = router
            .clone()
            .oneshot(http(
                "GET",
                &format!("/api/search?{query}"),
                Some(token),
                vec![],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let value: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(value["traces"].as_array().unwrap().len(), expected);
        if expected == 1 {
            let trace = &value["traces"][0];
            assert_eq!(trace["rootServiceName"], "cli\"ent");
            // Tempo's span set: the matched span with the attributes the
            // query named, and per-service span and error counts.
            assert_eq!(trace["spanSet"]["matched"], 1);
            let span = &trace["spanSet"]["spans"][0];
            assert_eq!(span["spanID"].as_str().unwrap().len(), 16);
            let keys: Vec<&str> = span["attributes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a["key"].as_str().unwrap())
                .collect();
            assert_eq!(keys, ["service.name", "http.route"]);
            assert_eq!(trace["spanSets"][0], trace["spanSet"]);
            assert!(
                trace["serviceStats"]["server"]["spanCount"]
                    .as_u64()
                    .unwrap()
                    >= 1
            );
        }
        let response = router
            .clone()
            .oneshot(http(
                "GET",
                "/api/service-graph/metrics",
                Some(token),
                vec![],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(
            text.contains(
                "artemis_trace_graph_retained_errors{client=\"cli\\\"ent\",server=\"server\"} 1"
            ),
            expected == 1
        );
    }
    // Grouped alternatives, anchored regexes, nil checks and select().
    for (expression, expected) in [
        (
            r#"{ (kind = server || kind = client) && resource.service.name =~ "ser.*" && span.http.route != nil } | select(resource.service.name)"#,
            1,
        ),
        (r#"{ resource.service.name =~ "erv" }"#, 0),
        (
            r#"{ resource.service.name = "cli\"ent" } >> { resource.service.name = "server" }"#,
            1,
        ),
        (
            r#"{ resource.service.name = "cli\"ent" } > { resource.service.name = "server" }"#,
            1,
        ),
        (
            r#"{ resource.service.name = "server" } >> { resource.service.name = "cli\"ent" }"#,
            0,
        ),
        (
            r#"{ name = "nope" || (resource.service.name = "server" && kind = server) }"#,
            1,
        ),
        (
            r#"{ resource.service.name !~ "cli.*" && span.missing = nil }"#,
            1,
        ),
    ] {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("q", expression)
            .finish();
        let response = router
            .clone()
            .oneshot(http(
                "GET",
                &format!("/api/search?{query}"),
                Some(ALPHA),
                vec![],
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{expression}");
        let value: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(
            value["traces"].as_array().unwrap().len(),
            expected,
            "{expression}"
        );
    }
    for query in [
        "limit=0",
        "limit=1&limit=1",
        "spss=x",
        "q=%7B+name+%3D%7E+%22%28%22+%7D",
        "q=%7B+name+%3D+%22a%22+%7C%7C+%7D",
        "start=10&end=1",
        "q=%7Bstatus+%3D+500%7D",
    ] {
        assert_eq!(
            router
                .clone()
                .oneshot(http(
                    "GET",
                    &format!("/api/search?{query}"),
                    Some(ALPHA),
                    vec![]
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
}

#[tokio::test]
async fn discovery_reuses_index_and_keeps_tag_types_with_bounded_scans() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.limits.max_query_spans = 1;
    let traces = Traces::open(config).unwrap();
    let router = traces.data_router();
    for (id, service, status) in [(1, "target", 503), (2, "other", 200)] {
        let mut batch = batch();
        let resource = &mut batch.resource_spans[0];
        let attribute = |key: &str, value| KeyValue {
            key: key.into(),
            value: Some(AnyValue { value: Some(value) }),
            ..Default::default()
        };
        resource.resource = Some(Resource {
            attributes: vec![attribute(
                "service.name",
                any_value::Value::StringValue(service.into()),
            )],
            ..Default::default()
        });
        let span = &mut resource.scope_spans[0].spans[0];
        span.trace_id = vec![id; 16];
        span.attributes = vec![attribute(
            "http.status_code",
            any_value::Value::IntValue(status),
        )];
        assert_eq!(
            router
                .clone()
                .oneshot(http(
                    "POST",
                    "/v1/traces",
                    Some(ALPHA),
                    batch.encode_to_vec()
                ))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    let path = "/api/v2/search/tag/span.http.status_code/values";
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("q", r#"{ resource.service.name = "target" }"#)
        .finish();
    let response = router
        .clone()
        .oneshot(http("GET", &format!("{path}?{query}"), Some(READ), vec![]))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(
        body["tagValues"],
        serde_json::json!([{"type": "int", "value": "503"}])
    );
    let response = router
        .oneshot(http("GET", path, Some(READ), vec![]))
        .await
        .unwrap();
    // The query's own span budget: 422 with the reason, not 429 (a retry
    // would only hit it again).
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(response.headers().get("retry-after").is_none());
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .starts_with("query exceeds limit: "),
        "{body}"
    );
}

#[tokio::test]
async fn service_graph_pairs_once_after_commit_and_resets_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.service_graph_enabled = true;
    cfg.limits.max_graph_edges = 1;
    let mut client = batch();
    let root = &mut client.resource_spans[0];
    root.resource = Some(Resource {
        attributes: vec![KeyValue {
            key: "service.name".into(),
            value: Some(AnyValue {
                value: Some(any_value::Value::StringValue("upstream".into())),
            }),
            ..Default::default()
        }],
        ..Default::default()
    });
    root.scope_spans[0].spans[0].kind = SpanKind::Client as i32;
    root.scope_spans[0].spans[0].status = Some(Status {
        code: 2,
        ..Default::default()
    });
    let mut server = client.clone();
    let root = &mut server.resource_spans[0];
    root.resource.as_mut().unwrap().attributes[0]
        .value
        .as_mut()
        .unwrap()
        .value = Some(any_value::Value::StringValue("downstream".into()));
    let span = &mut root.scope_spans[0].spans[0];
    span.kind = SpanKind::Server as i32;
    span.parent_span_id = span.span_id.clone();
    span.span_id = vec![0x88; 8];
    span.status = None;
    let endpoint = "/api/service-graph/prometheus";
    let send = |router: axum::Router, body: &ExportTraceServiceRequest| {
        router.oneshot(http(
            "POST",
            "/v1/traces",
            Some(WRITE),
            body.encode_to_vec(),
        ))
    };
    let scrape = |router: axum::Router, token| async move {
        let response = router
            .oneshot(http("GET", endpoint, Some(token), vec![]))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        String::from_utf8(
            to_bytes(response.into_body(), 16_384)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap()
    };
    {
        let router = Traces::open(cfg.clone()).unwrap().data_router();
        for _ in 0..2 {
            assert_eq!(
                send(router.clone(), &server).await.unwrap().status(),
                StatusCode::OK
            );
        }
        assert!(!scrape(router, READ).await.contains("client=\"upstream\""));
    }
    {
        let router = Traces::open(cfg.clone()).unwrap().data_router();
        for _ in 0..2 {
            assert_eq!(
                send(router.clone(), &client).await.unwrap().status(),
                StatusCode::OK
            );
        }
        let output = scrape(router.clone(), READ).await;
        for name in [
            "request_total",
            "request_failed_total",
            "request_server_seconds_count",
        ] {
            assert!(output.contains(&format!("traces_service_graph_{name}{{client=\"upstream\",server=\"downstream\",connection_type=\"\"}} 1\n")), "{output}");
        }
        assert!(
            !scrape(router.clone(), BETA)
                .await
                .contains("client=\"upstream\"")
        );
        let mut extra = client.clone();
        extra.resource_spans[0].scope_spans[0].spans[0].trace_id = vec![0x55; 16];
        let mut child = server.clone();
        child.resource_spans[0].scope_spans[0].spans[0].trace_id = vec![0x55; 16];
        child.resource_spans[0]
            .resource
            .as_mut()
            .unwrap()
            .attributes[0]
            .value
            .as_mut()
            .unwrap()
            .value = Some(any_value::Value::StringValue("overflow".into()));
        assert_eq!(
            send(router.clone(), &extra).await.unwrap().status(),
            StatusCode::OK
        );
        assert_eq!(
            send(router.clone(), &child).await.unwrap().status(),
            StatusCode::OK
        );
        let output = scrape(router, READ).await;
        assert!(output.contains("artemis_trace_graph_dropped_pairs_total 1\n"));
        assert!(!output.contains("overflow"));
    }
    let router = Traces::open(cfg).unwrap().data_router();
    let output = scrape(router, READ).await;
    assert!(!output.contains("client=\"upstream\""));
    assert!(output.contains("artemis_trace_graph_dropped_pairs_total 0\n"));
}

#[tokio::test]
async fn settings_change_retention_while_running_and_only_with_the_admin_token() {
    let dir = tempfile::tempdir().unwrap();
    let admin = "z".repeat(43);
    let mut settings_config = config(dir.path());
    settings_config.admin_token_sha256 =
        Some(encode_verifier(&hash_token(admin.as_bytes()).unwrap()));
    let traces = Traces::open(settings_config.clone()).unwrap();
    let router = traces.data_router();
    let mut old = batch();
    {
        let span = &mut old.resource_spans[0].scope_spans[0].spans[0];
        span.trace_id = vec![3; 16];
        span.start_time_unix_nano -= 3 * 3_600_000_000_000;
        span.end_time_unix_nano -= 3 * 3_600_000_000_000;
    }
    for request in [old, batch()] {
        let response = router
            .clone()
            .oneshot(http(
                "POST",
                "/v1/traces",
                Some(ALPHA),
                request.encode_to_vec(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    const OLD: &str = "/api/traces/03030303030303030303030303030303";
    let status = |router: axum::Router, path: &'static str| async move {
        router
            .oneshot(http("GET", path, Some(ALPHA), vec![]))
            .await
            .unwrap()
            .status()
    };
    assert_eq!(status(router.clone(), OLD).await, StatusCode::OK);
    let put = |token: Option<&str>, body: &'static str| {
        let mut request = Request::put("/settings");
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        request.body(Body::from(body)).unwrap()
    };
    let body = r#"{"retention_secs":3600,"disk_guard":{"high_pct":99,"low_pct":98}}"#;
    for token in [None, Some(ALPHA)] {
        let response = traces
            .admin_router()
            .oneshot(put(token, body))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let response = traces
        .admin_router()
        .oneshot(put(Some(&admin), r#"{"retention_secs":10}"#))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = traces
        .admin_router()
        .oneshot(put(Some(&admin), body))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    traces.maintenance().await.unwrap();
    assert_eq!(status(router.clone(), OLD).await, StatusCode::NOT_FOUND);
    assert_eq!(status(router.clone(), TRACE).await, StatusCode::OK);
    let response = traces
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
        text.contains("artemis_traces_retention_seconds 3600\n"),
        "{text}"
    );
    drop((router, traces));
    let traces = Traces::open(settings_config).unwrap();
    let response = traces
        .admin_router()
        .oneshot(Request::get("/settings").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let saved: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65_536).await.unwrap()).unwrap();
    assert_eq!(saved["retention_secs"], 3600);
    assert_eq!(
        status(traces.data_router(), OLD).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn reads_before_the_history_start_or_missing_traces_go_to_the_legacy_tempo() {
    use axum::{extract::Request as Incoming, routing::get};
    let legacy = axum::Router::new().fallback(get(|request: Incoming| async move {
        let org = request
            .headers()
            .get("x-scope-orgid")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned();
        format!("legacy {org} {}", request.uri().path())
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, legacy).await.unwrap() });
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.history_fallback = artemis_traces::fallback::FallbackConfig {
        url: Some(format!("http://{address}")),
        history_start: now - 3_600,
        timeout_ms: 5_000,
        org_id: Some("single-tenant".into()),
    };
    let router = Traces::open(config).unwrap().data_router();
    let pushed = router
        .clone()
        .oneshot(http(
            "POST",
            "/v1/traces",
            Some(ALPHA),
            batch().encode_to_vec(),
        ))
        .await
        .unwrap();
    assert_eq!(pushed.status(), StatusCode::OK);
    let body = |path: String| {
        let router = router.clone();
        async move {
            let answer = router
                .oneshot(http("GET", &path, Some(READ), vec![]))
                .await
                .unwrap();
            let status = answer.status();
            let bytes = to_bytes(answer.into_body(), 1 << 20).await.unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    };
    let (status, old) = body(format!("/api/search?start={}&end={now}", now - 7_200)).await;
    assert_eq!(
        (status, old.as_str()),
        (StatusCode::OK, "legacy single-tenant /api/search")
    );
    let (_, recent) = body(format!("/api/search?start={}&end={}", now - 60, now + 60)).await;
    assert!(recent.contains("\"traces\""), "{recent}");
    let (_, tags) = body(format!(
        "/api/v2/search/tags?start={}&end={now}",
        now - 7_200
    ))
    .await;
    assert!(tags.starts_with("legacy"), "{tags}");
    let (status, held) = body(format!("/api/traces/{}", "01".repeat(16))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!held.starts_with("legacy"), "{held}");
    let (_, missing) = body(format!("/api/traces/{}", "02".repeat(16))).await;
    assert!(missing.starts_with("legacy"), "{missing}");
    let (_, short) = body("/api/traces/0123456789abcdef".into()).await;
    assert!(short.starts_with("legacy"), "{short}");
}

#[tokio::test]
async fn rejected_requests_count_refused_writes_and_not_missing_traces() {
    let dir = tempfile::tempdir().unwrap();
    let traces = Traces::open(config(dir.path())).unwrap();
    let router = traces.data_router();
    let send = |request: Request<Body>| {
        let router = router.clone();
        async move { router.oneshot(request).await.unwrap().status() }
    };
    let accepted = http("POST", "/v1/traces", Some(ALPHA), batch().encode_to_vec());
    assert_eq!(send(accepted).await, StatusCode::OK);
    // A querier asks the history store for every trace ID; most are elsewhere.
    for _ in 0..3 {
        let missing = http(
            "GET",
            "/api/traces/02020202020202020202020202020202",
            Some(ALPHA),
            vec![],
        );
        assert_eq!(send(missing).await, StatusCode::NOT_FOUND);
    }
    let malformed = http("POST", "/v1/traces", Some(ALPHA), vec![0xff]);
    assert_eq!(send(malformed).await, StatusCode::BAD_REQUEST);
    let response = traces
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
        text.contains("artemis_traces_rejected_requests_total 1\n"),
        "{text}"
    );
    // Every refusal still counts by reason, reads included.
    assert!(
        text.contains(
            r#"artemis_traces_rejected_by_reason_total{code="5",reason="trace not found"} 3"#
        ),
        "{text}"
    );
}

#[tokio::test]
async fn search_names_a_trace_without_its_root_by_its_earliest_orphan() {
    fn service(name: &str) -> Option<Resource> {
        Some(Resource {
            attributes: vec![KeyValue {
                key: "service.name".into(),
                value: Some(AnyValue {
                    value: Some(any_value::Value::StringValue(name.into())),
                }),
                ..Default::default()
            }],
            ..Default::default()
        })
    }
    let dir = tempfile::tempdir().unwrap();
    let traces = Traces::open(config(dir.path())).unwrap();
    let router = traces.data_router();
    let mut batch = batch();
    // The gateway's parent is in a browser that sent nothing.
    let gateway = &mut batch.resource_spans[0];
    gateway.resource = service("gateway");
    let entry = &mut gateway.scope_spans[0].spans[0];
    entry.parent_span_id = vec![9; 8];
    entry.name = "GET /".into();
    let mut call = entry.clone();
    call.parent_span_id = call.span_id.clone();
    call.span_id = vec![3; 8];
    call.name = "inner".into();
    call.start_time_unix_nano += 10;
    batch.resource_spans.push(ResourceSpans {
        resource: service("api"),
        scope_spans: vec![ScopeSpans {
            spans: vec![call],
            ..Default::default()
        }],
        ..Default::default()
    });
    let pushed = router
        .clone()
        .oneshot(http(
            "POST",
            "/v1/traces",
            Some(ALPHA),
            batch.encode_to_vec(),
        ))
        .await
        .unwrap();
    assert_eq!(pushed.status(), StatusCode::OK);
    let response = router
        .oneshot(http("GET", "/api/search?q=%7B%7D", Some(ALPHA), vec![]))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let value: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1 << 16).await.unwrap()).unwrap();
    let trace = &value["traces"][0];
    assert_eq!(trace["rootServiceName"], "gateway");
    assert_eq!(trace["rootTraceName"], "GET /");
}
