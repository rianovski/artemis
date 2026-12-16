use artemis_auth::{Access, Credential, encode_verifier, hash_token};
use artemis_logs::{config::Config, server::Logs};
use opentelemetry_proto::tonic::{
    collector::logs::v1::{ExportLogsServiceRequest, logs_service_client::LogsServiceClient},
    common::v1::{AnyValue, any_value},
    logs::v1::{LogRecord, ResourceLogs, ScopeLogs},
};

#[tokio::test]
async fn grpc_export_requires_authorized_tenant_and_commits_through_storage() {
    let directory = tempfile::tempdir().unwrap();
    let token = "a".repeat(43);
    let config = Config {
        data_dir: directory.path().join("data"),
        credentials: vec![Credential {
            tenant: "alpha".into(),
            token_sha256: encode_verifier(&hash_token(token.as_bytes()).unwrap()),
            access: Access::ReadWrite,
        }],
        ..Config::default()
    };
    let logs = Logs::open(config.clone()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, done) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(logs.grpc_service())
            .serve_with_incoming_shutdown(
                tokio_stream::wrappers::TcpListenerStream::new(listener),
                async move {
                    let _ = done.await;
                },
            )
            .await
    });
    let mut client = LogsServiceClient::connect(format!("http://{address}"))
        .await
        .unwrap()
        .send_compressed(tonic::codec::CompressionEncoding::Gzip);
    let batch = ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            scope_logs: vec![ScopeLogs {
                log_records: vec![LogRecord {
                    body: Some(AnyValue {
                        value: Some(any_value::Value::StringValue("grpc committed event".into())),
                    }),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }],
    };
    assert_eq!(
        client.export(batch.clone()).await.unwrap_err().code(),
        tonic::Code::Unauthenticated
    );
    let mut request = tonic::Request::new(batch.clone());
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    request
        .metadata_mut()
        .insert("x-scope-orgid", "beta".parse().unwrap());
    assert_eq!(
        client.export(request).await.unwrap_err().code(),
        tonic::Code::PermissionDenied
    );
    let mut request = tonic::Request::new(batch);
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    assert!(
        client
            .export(request)
            .await
            .unwrap()
            .into_inner()
            .partial_success
            .is_none()
    );
    drop(client);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    let engine =
        artemis_logs::engine::Engine::open(&config.data_dir, &config.tenants(), config.limits)
            .unwrap();
    let query = artemis_logs::query::Query::parse(r#"{service_name="unknown_service"}"#).unwrap();
    let rows = engine
        .query(
            "alpha",
            &query,
            0,
            i64::MAX as u64,
            artemis_logs::query::Direction::Backward,
            10,
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].event.line, "grpc committed event");
}
