use artemis_auth::{encode_verifier, hash_token};
use artemis_rum::{
    auth::{Permission, Project, ReaderCredential},
    config::Config,
    engine::{Engine, Limits},
    model::{Consent, Platform, Scope, Session, SessionStart},
    server::Rum,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

fn digest(token: &str) -> String {
    encode_verifier(&hash_token(token.as_bytes()).unwrap())
}
fn token(ch: char) -> String {
    ch.to_string().repeat(43)
}
fn fixture() -> (tempfile::TempDir, Config) {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config {
        data_dir: dir.path().join("rum"),
        deletion_ledger_dir: dir.path().join("ledger"),
        deletion_anchor_dir: dir.path().join("anchor"),
        ..Config::default()
    };
    for (tenant, project, public, private) in [
        ("a", "one", 'a', 'b'),
        ("a", "two", 'c', 'd'),
        ("z", "one", 'e', 'f'),
        ("z", "two", 'g', 'h'),
    ] {
        config.projects.push(Project {
            tenant: tenant.into(),
            id: project.into(),
            public_key_sha256: digest(&token(public)),
            origins: vec!["https://app.example.com".into()],
            platforms: vec![
                Platform::Web,
                Platform::Android,
                Platform::Ios,
                Platform::ReactNative,
                Platform::Flutter,
            ],
        });
        config.credentials.push(ReaderCredential {
            tenant: tenant.into(),
            project: project.into(),
            token_sha256: digest(&token(private)),
            permissions: vec![Permission::RumRead],
        });
    }
    config.credentials.push(ReaderCredential {
        tenant: "a".into(),
        project: "one".into(),
        token_sha256: digest(&token('i')),
        permissions: vec![Permission::PrivacyErase],
    });
    config.credentials.push(ReaderCredential {
        tenant: "a".into(),
        project: "one".into(),
        token_sha256: digest(&token('j')),
        permissions: vec![Permission::ReplayRead],
    });
    config.credentials.push(ReaderCredential {
        tenant: "a".into(),
        project: "one".into(),
        token_sha256: digest(&token('k')),
        permissions: vec![Permission::SymbolsWrite],
    });
    Engine::initialize(&config.data_dir, config.limits(), &config.storage()).unwrap();
    (dir, config)
}
fn start(platform: &str) -> Value {
    json!({"schema_version":1,"platform":platform,"application":"fixture","release":"1","build_id":"build1","consent":{"rum":true,"replay":false}})
}
fn batch(name: &str) -> Value {
    json!({"schema_version":1,"stream_id":"1".repeat(32),"epoch":0,"batch_id":"2".repeat(32),"first_sequence":0,"events":[{"id":"3".repeat(32),"kind":"action","wall_time_ms":1,"monotonic_ms":1,"name":name,"attributes":{},"trace_id":null,"span_id":null}]})
}
fn replay_batch() -> Value {
    json!({"schema_version":1,"codec":"rrweb@2.2.2","privacy_policy_version":1,
        "stream_id":"4".repeat(32),"epoch":0,"batch_id":"5".repeat(32),
        "first_sequence":0,"checkpoint":true,"checkpoint_sequence":0,"gap_reason":null,
        "events":[{"type":2,"timestamp":200,"data":{"node":{"type":0,"id":1,"childNodes":[]},"initialOffset":{"top":0,"left":0}}}]})
}

fn symbol_headers(key: char) -> Vec<(&'static str, String)> {
    let mut headers = private_headers(key);
    headers.push(("content-type", "application/json".into()));
    headers
}
fn symbol_upload_path(artifact: &str) -> String {
    format!(
        "/api/v1/rum/symbols?platform=web&application=fixture&release=1&build_id=build1&artifact_id={artifact}"
    )
}
fn symbol_map() -> String {
    json!({"version":3,"sources":["/Users/private/app.ts?secret#fragment"],
        "sourceRoot":"PRIVATE_ROOT","sourcesContent":["PRIVATE_SOURCE_CONTENT"],"mappings":"AAAA"})
    .to_string()
}

#[tokio::test]
async fn symbols_upload_requires_scoped_build_permission_and_is_immutable() {
    let (_dir, mut config) = fixture();
    config.symbols.max_artifacts_per_project = 1;
    config.symbols.max_artifacts = 2;
    config.symbols.max_upload_bytes = 512;
    config.credentials.push(ReaderCredential {
        tenant: "a".into(),
        project: "two".into(),
        token_sha256: digest(&token('l')),
        permissions: vec![Permission::SymbolsWrite],
    });
    let rum = Rum::open(config).unwrap();
    let path = symbol_upload_path("debug1");
    for (headers, expected) in [
        (vec![], StatusCode::UNAUTHORIZED),
        (private_headers('b'), StatusCode::FORBIDDEN),
        (private_headers('j'), StatusCode::FORBIDDEN),
        (public_headers('a'), StatusCode::UNAUTHORIZED),
    ] {
        assert_eq!(
            request(rum.query_router(), "POST", &path, &headers, symbol_map())
                .await
                .0,
            expected
        );
    }
    let writer = symbol_headers('k');
    let (status, headers, first) =
        request(rum.query_router(), "POST", &path, &writer, symbol_map()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(first["duplicate"], false);
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["x-artemis-tenant"], "a");
    assert_eq!(headers["x-artemis-project"], "one");
    assert!(!first.to_string().contains("PRIVATE_SOURCE_CONTENT"));
    let (status, _, duplicate) =
        request(rum.query_router(), "POST", &path, &writer, symbol_map()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(duplicate["duplicate"], true);
    assert_eq!(duplicate["artifact"]["sha256"], first["artifact"]["sha256"]);
    assert_eq!(
        request(
            rum.query_router(),
            "POST",
            &path,
            &writer,
            json!({"version":3,"sources":["changed.ts"],"mappings":"AAAA"}).to_string()
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(
            rum.query_router(),
            "POST",
            &symbol_upload_path("debug2"),
            &writer,
            symbol_map()
        )
        .await
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        request(
            rum.query_router(),
            "POST",
            &path,
            &symbol_headers('l'),
            symbol_map()
        )
        .await
        .0,
        StatusCode::CREATED
    );
    assert_eq!(
        request(
            rum.query_router(),
            "POST",
            &symbol_upload_path("debug2"),
            &symbol_headers('l'),
            symbol_map()
        )
        .await
        .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    for bad in [
        format!("{path}&tenant=z"),
        format!("{path}&artifact_id=other"),
        path.replace("platform=web", "platform=ios"),
    ] {
        let expected = if bad.contains("platform=ios") {
            StatusCode::UNPROCESSABLE_ENTITY
        } else {
            StatusCode::BAD_REQUEST
        };
        assert_eq!(
            request(rum.query_router(), "POST", &bad, &writer, symbol_map())
                .await
                .0,
            expected
        );
    }
    assert_eq!(
        request(rum.query_router(), "POST", &path, &writer, " ".repeat(513))
            .await
            .0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        request(rum.query_router(), "GET", &path, &writer, String::new())
            .await
            .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &path,
            &public_headers('a'),
            symbol_map()
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn symbols_resolve_only_exact_stored_errors_and_respect_erasure() {
    let (dir, config) = fixture();
    let rum = Rum::open(config).unwrap();
    assert_eq!(
        request(
            rum.query_router(),
            "POST",
            &symbol_upload_path("debug1"),
            &symbol_headers('k'),
            symbol_map()
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let (_, _, session) = request(
        rum.ingest_router(),
        "POST",
        "/v1/rum/sessions",
        &public_headers('a'),
        start("web").to_string(),
    )
    .await;
    let session_id = session["session_id"].as_str().unwrap();
    let ingest = format!("/v1/rum/sessions/{session_id}/events");
    let mut producer = public_headers('a');
    producer.push((
        "authorization",
        format!("Bearer {}", session["ingest_token"].as_str().unwrap()),
    ));
    let mut error = batch("Error");
    error["events"][0]["kind"] = json!("error");
    error["events"][0]["error_frames"] = json!([
        {"artifact_id":"debug1","generated_line":0,"generated_column":0},
        {"artifact_id":"missing","generated_line":0,"generated_column":0},
        {"generated_line":0,"generated_column":0}
    ]);
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &ingest,
            &producer,
            error.to_string()
        )
        .await
        .0,
        StatusCode::OK
    );
    let path = format!(
        "/api/v1/rum/sessions/{session_id}/errors/{}/symbols?stream_id={}&epoch=0&sequence=0",
        "3".repeat(32),
        "1".repeat(32)
    );
    let (status, headers, result) = request(
        rum.query_router(),
        "GET",
        &path,
        &private_headers('b'),
        String::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(result["format"], "javascript_source_map_v3");
    assert_eq!(result["frame_metadata"], "present");
    assert_eq!(result["frames"][0]["status"], "resolved");
    assert_eq!(result["frames"][0]["source_label"], "app.ts");
    assert_eq!(result["frames"][1]["reason"], "artifact_missing");
    assert_eq!(result["frames"][2]["reason"], "frame_metadata_missing");
    assert!(!result.to_string().contains("private"));
    for (headers, expected) in [
        (private_headers('d'), StatusCode::NOT_FOUND),
        (private_headers('f'), StatusCode::NOT_FOUND),
        (private_headers('j'), StatusCode::FORBIDDEN),
        (private_headers('k'), StatusCode::FORBIDDEN),
        (producer.clone(), StatusCode::UNAUTHORIZED),
    ] {
        assert_eq!(
            request(rum.query_router(), "GET", &path, &headers, String::new())
                .await
                .0,
            expected
        );
    }
    for wrong in [
        path.replace("sequence=0", "sequence=1"),
        path.replace(&"3".repeat(32), &"4".repeat(32)),
        path.replace(&"1".repeat(32), &"2".repeat(32)),
    ] {
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                &wrong,
                &private_headers('b'),
                String::new()
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }
    for field in [
        "release=other",
        "artifact_id=debug1",
        "generated_line=0",
        "tenant=a",
    ] {
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                &format!("{path}&{field}"),
                &private_headers('b'),
                String::new()
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut invalid = error.clone();
    invalid["events"][0]["error_frames"][0]["source_path"] = json!("/private/path");
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &ingest,
            &producer,
            invalid.to_string()
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    invalid = error.clone();
    invalid["events"][0]["kind"] = json!("action");
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &ingest,
            &producer,
            invalid.to_string()
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    invalid = error.clone();
    invalid["events"][0]["error_frames"][0]["artifact_id"] = json!("file:///private");
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &ingest,
            &producer,
            invalid.to_string()
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    invalid = error;
    invalid["events"][0]["error_frames"][0]["generated_column"] = json!(16_777_216);
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &ingest,
            &producer,
            invalid.to_string()
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(
            rum.query_router(),
            "DELETE",
            &format!("/api/v1/rum/sessions/{session_id}"),
            &private_headers('i'),
            String::new()
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            rum.query_router(),
            "GET",
            &path,
            &private_headers('b'),
            String::new()
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    drop(rum);
    let disk = std::fs::read(dir.path().join("rum/symbols/symbols.redb")).unwrap();
    assert!(
        !disk
            .windows("PRIVATE_SOURCE_CONTENT".len())
            .any(|bytes| bytes == b"PRIVATE_SOURCE_CONTENT")
    );
}

#[tokio::test]
async fn symbols_reader_derives_release_and_handles_legacy_native_and_nonerror_events() {
    let (_dir, config) = fixture();
    let rum = Rum::open(config.clone()).unwrap();
    assert_eq!(
        request(
            rum.query_router(),
            "POST",
            &symbol_upload_path("debug1"),
            &symbol_headers('k'),
            symbol_map()
        )
        .await
        .0,
        StatusCode::CREATED
    );
    let mut expected_paths = Vec::new();
    for (platform, release, with_frames, kind, expected) in [
        ("web", "1", true, "error", "resolved"),
        ("web", "wrong-release", true, "error", "artifact_missing"),
        ("react_native", "1", true, "error", "artifact_missing"),
        ("ios", "1", true, "error", "unsupported_platform"),
        ("web", "1", false, "error", "legacy"),
        ("web", "1", false, "action", "nonerror"),
    ] {
        let mut declaration = start(platform);
        declaration["release"] = json!(release);
        let (_, _, session) = request(
            rum.ingest_router(),
            "POST",
            "/v1/rum/sessions",
            &public_headers('a'),
            declaration.to_string(),
        )
        .await;
        let id = session["session_id"].as_str().unwrap();
        let mut producer = public_headers('a');
        producer.push((
            "authorization",
            format!("Bearer {}", session["ingest_token"].as_str().unwrap()),
        ));
        let mut event = batch("Error");
        event["events"][0]["kind"] = json!(kind);
        if with_frames {
            event["events"][0]["error_frames"] =
                json!([{"artifact_id":"debug1","generated_line":0,"generated_column":0}]);
        }
        assert_eq!(
            request(
                rum.ingest_router(),
                "POST",
                &format!("/v1/rum/sessions/{id}/events"),
                &producer,
                event.to_string()
            )
            .await
            .0,
            StatusCode::OK
        );
        let path = format!(
            "/api/v1/rum/sessions/{id}/errors/{}/symbols?stream_id={}&sequence=0",
            "3".repeat(32),
            "1".repeat(32)
        );
        let (status, _, result) = request(
            rum.query_router(),
            "GET",
            &path,
            &private_headers('b'),
            String::new(),
        )
        .await;
        if expected == "nonerror" {
            assert_eq!(status, StatusCode::NOT_FOUND);
        } else {
            assert_eq!(status, StatusCode::OK);
            if expected == "legacy" {
                assert_eq!(result["frame_metadata"], "missing");
                assert_eq!(result["frames"], json!([]));
            } else if expected == "resolved" {
                assert_eq!(result["frames"][0]["status"], expected);
            } else {
                assert_eq!(result["frames"][0]["reason"], expected);
            }
            if platform == "ios" {
                assert_eq!(result["format"], Value::Null);
            }
        }
        expected_paths.push((path, status, result));
    }
    drop(rum);
    let reopened = Rum::open(config).unwrap();
    for (path, status, result) in expected_paths {
        let (reopened_status, _, reopened_result) = request(
            reopened.query_router(),
            "GET",
            &path,
            &private_headers('b'),
            String::new(),
        )
        .await;
        assert_eq!(reopened_status, status);
        assert_eq!(reopened_result, result);
    }
}

#[tokio::test]
async fn symbols_gzip_limit_is_enforced_before_publication() {
    use std::io::Write;
    let (_dir, mut config) = fixture();
    config.symbols.max_upload_bytes = 512;
    let rum = Rum::open(config).unwrap();
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(&vec![b' '; 8192]).unwrap();
    let body = gzip.finish().unwrap();
    assert!(body.len() < 512);
    let response = rum
        .query_router()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(symbol_upload_path("debug1"))
                .header("authorization", format!("Bearer {}", token('k')))
                .header("content-type", "application/json")
                .header("content-encoding", "gzip")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        request(
            rum.query_router(),
            "POST",
            &symbol_upload_path("debug1"),
            &symbol_headers('k'),
            symbol_map()
        )
        .await
        .0,
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn replay_requires_separate_consent_reader_scope_and_valid_capability() {
    let (_dir, config) = fixture();
    let rum = Rum::open(config.clone()).unwrap();
    let mut opted_in = start("web");
    opted_in["consent"]["replay"] = json!(true);
    let (status, _, session) = request(
        rum.ingest_router(),
        "POST",
        "/v1/rum/sessions",
        &public_headers('a'),
        opted_in.to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let id = session["session_id"].as_str().unwrap();
    let path = format!("/v1/rum/sessions/{id}/replay");
    let private_path = format!("/api/v1/rum/sessions/{id}/replay");
    let mut headers = public_headers('a');
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &path,
            &headers,
            replay_batch().to_string()
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    headers.push((
        "authorization",
        format!("Bearer {}", session["ingest_token"].as_str().unwrap()),
    ));
    let (status, cors, receipt) = request(
        rum.ingest_router(),
        "POST",
        &path,
        &headers,
        replay_batch().to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(
        cors["access-control-allow-origin"],
        "https://app.example.com"
    );
    let blob = receipt["chunk"]["blob_id"].as_str().unwrap();
    let download = format!("{private_path}/{blob}");
    for key in ['b', 'd', 'i', 'k'] {
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                &private_path,
                &private_headers(key),
                String::new()
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                &download,
                &private_headers(key),
                String::new()
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    let (status, response_headers, raw) = request(
        rum.query_router(),
        "GET",
        &download,
        &private_headers('j'),
        String::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(raw, replay_batch());
    assert_eq!(response_headers["x-artemis-tenant"], "a");
    assert_eq!(response_headers["x-artemis-project"], "one");
    assert_eq!(response_headers["x-content-type-options"], "nosniff");
    assert!(
        response_headers["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("sandbox")
    );
    assert!(
        response_headers["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );
    assert!(!response_headers.contains_key("access-control-allow-origin"));
    let (status, _, page) = request(
        rum.query_router(),
        "GET",
        &private_path,
        &private_headers('j'),
        String::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["chunks"].as_array().unwrap().len(), 1);
    for suffix in [
        "?tenant=other",
        "?after=invalid",
        "?limit=101",
        "?limit=1&limit=2",
    ] {
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                &format!("{private_path}{suffix}"),
                &private_headers('j'),
                String::new()
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        request(
            rum.query_router(),
            "POST",
            &download,
            &private_headers('j'),
            String::new()
        )
        .await
        .0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    let no_consent = bootstrap(&rum, 'a', "web").await;
    let no_consent_id = no_consent["session_id"].as_str().unwrap();
    let mut no_consent_headers = public_headers('a');
    no_consent_headers.push((
        "authorization",
        format!("Bearer {}", no_consent["ingest_token"].as_str().unwrap()),
    ));
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &format!("/v1/rum/sessions/{no_consent_id}/replay"),
            &no_consent_headers,
            replay_batch().to_string()
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let mut wrong_origin = headers.clone();
    wrong_origin
        .iter_mut()
        .find(|(k, _)| *k == "origin")
        .unwrap()
        .1 = "https://evil.example".into();
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &path,
            &wrong_origin,
            replay_batch().to_string()
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let mut wrong_project = headers.clone();
    wrong_project
        .iter_mut()
        .find(|(k, _)| *k == "x-artemis-project-key")
        .unwrap()
        .1 = token('c');
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &path,
            &wrong_project,
            replay_batch().to_string()
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    drop(rum);
    let rum = Rum::open(config).unwrap();
    let (_, _, retry) = request(
        rum.ingest_router(),
        "POST",
        &path,
        &headers,
        replay_batch().to_string(),
    )
    .await;
    assert_eq!(retry["duplicate"], true);
    assert_eq!(retry["chunk"], receipt["chunk"]);
    assert_eq!(
        request(
            rum.query_router(),
            "DELETE",
            &format!("/api/v1/rum/sessions/{id}"),
            &private_headers('i'),
            String::new()
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        request(
            rum.query_router(),
            "GET",
            &download,
            &private_headers('j'),
            String::new()
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &path,
            &headers,
            replay_batch().to_string()
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}
async fn request(
    router: Router,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: String,
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let response = router
        .oneshot(request.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), 4_194_304).await.unwrap();
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    (status, headers, value)
}
fn public_headers(key: char) -> Vec<(&'static str, String)> {
    vec![
        ("content-type", "application/json".into()),
        ("x-artemis-project-key", token(key)),
        ("origin", "https://app.example.com".into()),
    ]
}
fn private_headers(key: char) -> Vec<(&'static str, String)> {
    vec![("authorization", format!("Bearer {}", token(key)))]
}
async fn bootstrap(rum: &Rum, key: char, platform: &str) -> Value {
    let (status, headers, value) = request(
        rum.ingest_router(),
        "POST",
        "/v1/rum/sessions",
        &public_headers(key),
        start(platform).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{value}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(
        headers["access-control-allow-origin"],
        "https://app.example.com"
    );
    value
}

#[tokio::test]
async fn four_scopes_private_roles_and_capability_isolation() {
    let (_dir, config) = fixture();
    let rum = Rum::open(config).unwrap();
    let mut sessions = Vec::new();
    for public in ['a', 'c', 'e', 'g'] {
        sessions.push(bootstrap(&rum, public, "web").await);
    }
    for (index, reader) in ['b', 'd', 'f', 'h'].into_iter().enumerate() {
        let (status, headers, value) = request(
            rum.query_router(),
            "GET",
            "/api/v1/rum/sessions",
            &private_headers(reader),
            String::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(!headers.contains_key("access-control-allow-origin"));
        assert_eq!(value["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(value["sessions"][0]["id"], sessions[index]["session_id"]);
        assert!(!value.to_string().contains("capability_hash"));
        assert!(
            !value
                .to_string()
                .contains(sessions[index]["ingest_token"].as_str().unwrap())
        );
        for (other, session) in sessions.iter().enumerate() {
            let path = format!(
                "/api/v1/rum/sessions/{}",
                session["session_id"].as_str().unwrap()
            );
            let (status, _, _) = request(
                rum.query_router(),
                "GET",
                &path,
                &private_headers(reader),
                String::new(),
            )
            .await;
            assert_eq!(
                status,
                if other == index {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                }
            );
        }
    }
    for role in ['i', 'j', 'k'] {
        let (status, _, _) = request(
            rum.query_router(),
            "GET",
            "/api/v1/rum/sessions",
            &private_headers(role),
            String::new(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    for public in ['a', 'c', 'e', 'g'] {
        let (status, _, _) = request(
            rum.query_router(),
            "GET",
            "/api/v1/rum/sessions",
            &private_headers(public),
            String::new(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _, _) = request(
        rum.ingest_router(),
        "POST",
        "/v1/rum/sessions",
        &public_headers('b'),
        start("web").to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let id = sessions[0]["session_id"].as_str().unwrap();
    let path = format!("/v1/rum/sessions/{id}/events");
    let mut headers = public_headers('a');
    headers.push((
        "authorization",
        format!("Bearer {}", sessions[1]["ingest_token"].as_str().unwrap()),
    ));
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &path,
            &headers,
            batch("click").to_string()
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    headers = public_headers('c');
    headers.push((
        "authorization",
        format!("Bearer {}", sessions[0]["ingest_token"].as_str().unwrap()),
    ));
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &path,
            &headers,
            batch("click").to_string()
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn receipts_retry_conflict_erase_and_reopen() {
    let (_dir, config) = fixture();
    let rum = Rum::open(config.clone()).unwrap();
    let session = bootstrap(&rum, 'a', "web").await;
    let id = session["session_id"].as_str().unwrap();
    let path = format!("/v1/rum/sessions/{id}/events");
    let mut headers = public_headers('a');
    headers.push((
        "authorization",
        format!("Bearer {}", session["ingest_token"].as_str().unwrap()),
    ));
    let (status, _, receipt) = request(
        rum.ingest_router(),
        "POST",
        &path,
        &headers,
        batch("click").to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(receipt["duplicate"], false);
    let (status, _, receipt) = request(
        rum.ingest_router(),
        "POST",
        &path,
        &headers,
        batch("click").to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(receipt["duplicate"], true);
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &path,
            &headers,
            batch("changed").to_string()
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let events = format!(
        "/api/v1/rum/sessions/{id}/events?stream_id={}&epoch=0",
        "1".repeat(32)
    );
    let (status, _, value) = request(
        rum.query_router(),
        "GET",
        &events,
        &private_headers('b'),
        String::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["events"].as_array().unwrap().len(), 1);
    let private_path = format!("/api/v1/rum/sessions/{id}");
    assert_eq!(
        request(
            rum.query_router(),
            "DELETE",
            &private_path,
            &private_headers('b'),
            String::new()
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (status, _, value) = request(
        rum.query_router(),
        "DELETE",
        &private_path,
        &private_headers('i'),
        String::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["access_blocked"], true);
    assert_eq!(value["physical_purge_complete"], false);
    drop(rum);
    let rum = Rum::open(config).unwrap();
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &path,
            &headers,
            batch("click").to_string()
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            rum.query_router(),
            "GET",
            &private_path,
            &private_headers('b'),
            String::new()
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        request(
            rum.query_router(),
            "GET",
            &events,
            &private_headers('b'),
            String::new()
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn browser_preflight_no_key_and_native_origin_policy() {
    let (_dir, config) = fixture();
    let rum = Rum::open(config).unwrap();
    let preflight = vec![
        ("origin", "https://app.example.com".into()),
        ("access-control-request-method", "POST".into()),
        (
            "access-control-request-headers",
            "x-artemis-project-key, content-type, authorization".into(),
        ),
    ];
    let (status, headers, _) = request(
        rum.ingest_router(),
        "OPTIONS",
        "/v1/rum/sessions",
        &preflight,
        String::new(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        headers["access-control-allow-origin"],
        "https://app.example.com"
    );
    assert!(!headers.contains_key("access-control-allow-credentials"));
    for origin in [
        "null",
        "https://evil.example.com",
        "https://app.example.com.evil.test",
    ] {
        let mut headers = public_headers('a');
        headers[2].1 = origin.into();
        for platform in ["web", "android", "ios", "react_native", "flutter"] {
            let (status, headers, _) = request(
                rum.ingest_router(),
                "POST",
                "/v1/rum/sessions",
                &headers,
                start(platform).to_string(),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert!(!headers.contains_key("access-control-allow-origin"));
        }
    }
    let mut headers = public_headers('a');
    headers.pop();
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            "/v1/rum/sessions",
            &headers,
            start("web").to_string()
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    for platform in ["android", "ios", "react_native", "flutter"] {
        assert_eq!(
            request(
                rum.ingest_router(),
                "POST",
                "/v1/rum/sessions",
                &headers,
                start(platform).to_string()
            )
            .await
            .0,
            StatusCode::CREATED
        );
    }
    let mut headers = preflight.clone();
    headers.push(("origin", "https://app.example.com".into()));
    assert_eq!(
        request(
            rum.ingest_router(),
            "OPTIONS",
            "/v1/rum/sessions",
            &headers,
            String::new()
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn malformed_bounds_duplicate_headers_and_query_limits() {
    let (_dir, mut config) = fixture();
    config.body_limit_bytes = 256;
    config.decoded_limit_bytes = 256;
    let rum = Rum::open(config).unwrap();
    for body in [
        "{".into(),
        "x".repeat(257),
        start("watchos").to_string(),
        start("web")
            .to_string()
            .replace("\"rum\":true", "\"rum\":false"),
    ] {
        assert!(
            request(
                rum.ingest_router(),
                "POST",
                "/v1/rum/sessions",
                &public_headers('a'),
                body
            )
            .await
            .0
            .is_client_error()
        );
    }
    for duplicate in [
        "x-artemis-project-key",
        "origin",
        "content-type",
        "content-encoding",
        "authorization",
        "content-length",
    ] {
        let mut headers = public_headers('a');
        headers.push((duplicate, "duplicate".into()));
        if !["x-artemis-project-key", "origin", "content-type"].contains(&duplicate) {
            headers.push((duplicate, "duplicate".into()));
        }
        assert_eq!(
            request(
                rum.ingest_router(),
                "POST",
                "/v1/rum/sessions",
                &headers,
                start("web").to_string()
            )
            .await
            .0,
            StatusCode::BAD_REQUEST,
            "{duplicate}"
        );
    }
    for forged in [
        "x-artemis-tenant",
        "x-artemis-project",
        "x-tenant-id",
        "x-project-id",
    ] {
        let mut headers = public_headers('a');
        headers.push((forged, "evil".into()));
        assert_eq!(
            request(
                rum.ingest_router(),
                "POST",
                "/v1/rum/sessions",
                &headers,
                start("web").to_string()
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    for query in [
        "limit=0",
        "limit=101",
        "limit=1&limit=2",
        "tenant=z",
        "after=bad",
        "limit=-1",
        "limit=abc",
    ] {
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                &format!("/api/v1/rum/sessions?{query}"),
                &private_headers('b'),
                String::new()
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut headers = public_headers('a');
    headers.push(("content-encoding", "br".into()));
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            "/v1/rum/sessions",
            &headers,
            start("web").to_string()
        )
        .await
        .0,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    for router in [rum.ingest_router(), rum.query_router()] {
        assert_eq!(
            request(router, "GET", "/health", &[], String::new())
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        request(rum.admin_router(), "GET", "/ready", &[], String::new())
            .await
            .0,
        StatusCode::OK
    );
    rum.begin_shutdown();
    assert!(!rum.ready());
    assert_eq!(
        request(rum.admin_router(), "GET", "/ready", &[], String::new())
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            "/v1/rum/sessions",
            &public_headers('a'),
            start("web").to_string()
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn expired_write_capability_does_not_expire_private_retention() {
    let (_dir, config) = fixture();
    let id = "9".repeat(32);
    let capability = token('q');
    {
        let engine = Engine::open(&config.data_dir, Limits::default(), &config.storage()).unwrap();
        engine
            .create_session(Session {
                id: id.clone(),
                scope: Scope {
                    tenant: "a".into(),
                    project: "one".into(),
                },
                start: SessionStart {
                    schema_version: 1,
                    platform: Platform::Web,
                    application: "fixture".into(),
                    release: "1".into(),
                    build_id: "1".into(),
                    consent: Consent {
                        rum: true,
                        replay: false,
                    },
                },
                created_at_ms: 1,
                expires_at_ms: 2,
                capability_hash: digest(&capability),
            })
            .unwrap();
    }
    let rum = Rum::open(config).unwrap();
    let mut headers = public_headers('a');
    headers.push(("authorization", format!("Bearer {capability}")));
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            &format!("/v1/rum/sessions/{id}/events"),
            &headers,
            batch("click").to_string()
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    let (status, _, value) = request(
        rum.query_router(),
        "GET",
        &format!("/api/v1/rum/sessions/{id}"),
        &private_headers('b'),
        String::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["id"], id);
    let (status, _, value) = request(
        rum.query_router(),
        "GET",
        "/api/v1/rum/sessions",
        &private_headers('b'),
        String::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["sessions"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn bootstrap_rate_limit_returns_retry_after_without_starving_readers() {
    let (_dir, mut config) = fixture();
    config.max_bootstraps_per_minute = 1;
    let rum = Rum::open(config).unwrap();
    bootstrap(&rum, 'a', "web").await;
    let (status, headers, _) = request(
        rum.ingest_router(),
        "POST",
        "/v1/rum/sessions",
        &public_headers('a'),
        start("web").to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(headers["retry-after"], "1");
    assert_eq!(headers["access-control-expose-headers"], "Retry-After");
    assert_eq!(
        request(
            rum.query_router(),
            "GET",
            "/api/v1/rum/sessions",
            &private_headers('b'),
            String::new()
        )
        .await
        .0,
        StatusCode::OK
    );
    bootstrap(&rum, 'c', "web").await;
}

#[tokio::test]
async fn compressed_body_expansion_is_bounded_before_json_parsing() {
    let (_dir, mut config) = fixture();
    config.body_limit_bytes = 256;
    config.decoded_limit_bytes = 256;
    let rum = Rum::open(config).unwrap();
    // A small gzip member expanding to 1024 spaces exceeds the decoded budget.
    let compressed: Vec<u8> = vec![
        31, 139, 8, 0, 0, 0, 0, 0, 2, 255, 83, 80, 24, 5, 163, 96, 20, 140, 84, 0, 0, 141, 195,
        215, 36, 0, 4, 0, 0,
    ];
    let response = rum
        .ingest_router()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/rum/sessions")
                .header("content-type", "application/json")
                .header("content-encoding", "gzip")
                .header("origin", "https://app.example.com")
                .header("x-artemis-project-key", token('a'))
                .body(Body::from(compressed))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn lost_bootstrap_receipt_resumes_after_concurrent_retries_and_reopen() {
    let (_dir, config) = fixture();
    let rum = Rum::open(config.clone()).unwrap();
    let id = "8".repeat(32);
    let capability = token('q');
    let mut headers = public_headers('a');
    headers.push(("x-artemis-session-id", id.clone()));
    headers.push(("authorization", format!("Bearer {capability}")));
    let (one, two) = tokio::join!(
        request(
            rum.ingest_router(),
            "POST",
            "/v1/rum/sessions",
            &headers,
            start("web").to_string()
        ),
        request(
            rum.ingest_router(),
            "POST",
            "/v1/rum/sessions",
            &headers,
            start("web").to_string()
        )
    );
    assert_eq!(one.0, StatusCode::CREATED);
    assert_eq!(two.0, StatusCode::CREATED);
    assert_eq!(one.2, two.2);
    assert_eq!(one.2["session_id"], id);
    assert_eq!(one.2["ingest_token"], capability);
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    let retried = request(
        rum.ingest_router(),
        "POST",
        "/v1/rum/sessions",
        &headers,
        start("web").to_string(),
    )
    .await;
    assert_eq!(retried.2, one.2);
    let listing = request(
        rum.query_router(),
        "GET",
        "/api/v1/rum/sessions",
        &private_headers('b'),
        String::new(),
    )
    .await;
    assert_eq!(listing.2["sessions"].as_array().unwrap().len(), 1);
    let mut conflict_headers = headers.clone();
    conflict_headers.last_mut().unwrap().1 = format!("Bearer {}", token('r'));
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            "/v1/rum/sessions",
            &conflict_headers,
            start("web").to_string()
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let mut changed = start("web");
    changed["consent"]["replay"] = json!(true);
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            "/v1/rum/sessions",
            &headers,
            changed.to_string()
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let mut other_project = headers.clone();
    other_project[1].1 = token('c');
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            "/v1/rum/sessions",
            &other_project,
            start("web").to_string()
        )
        .await
        .0,
        StatusCode::CREATED
    );
    drop(rum);
    let rum = Rum::open(config.clone()).unwrap();
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            "/v1/rum/sessions",
            &headers,
            start("web").to_string()
        )
        .await
        .2,
        one.2
    );
    assert_eq!(
        request(
            rum.query_router(),
            "DELETE",
            &format!("/api/v1/rum/sessions/{id}"),
            &private_headers('i'),
            String::new()
        )
        .await
        .0,
        StatusCode::OK
    );
    drop(rum);
    let rum = Rum::open(config).unwrap();
    assert_eq!(
        request(
            rum.ingest_router(),
            "POST",
            "/v1/rum/sessions",
            &headers,
            start("web").to_string()
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn bootstrap_identity_headers_are_paired_valid_unique_and_cors_allowed() {
    let (_dir, config) = fixture();
    let rum = Rum::open(config).unwrap();
    for extra in [
        vec![("x-artemis-session-id", "8".repeat(32))],
        vec![("authorization", format!("Bearer {}", token('q')))],
        vec![
            ("x-artemis-session-id", "0".repeat(32)),
            ("authorization", format!("Bearer {}", token('q'))),
        ],
        vec![
            ("x-artemis-session-id", "bad".into()),
            ("authorization", format!("Bearer {}", token('q'))),
        ],
        vec![
            ("x-artemis-session-id", "8".repeat(32)),
            ("x-artemis-session-id", "8".repeat(32)),
            ("authorization", format!("Bearer {}", token('q'))),
        ],
    ] {
        let mut headers = public_headers('a');
        headers.extend(extra);
        assert_eq!(
            request(
                rum.ingest_router(),
                "POST",
                "/v1/rum/sessions",
                &headers,
                start("web").to_string()
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    let headers = vec![
        ("origin", "https://app.example.com".into()),
        ("access-control-request-method", "POST".into()),
        (
            "access-control-request-headers",
            "x-artemis-project-key, x-artemis-session-id, authorization, content-type".into(),
        ),
    ];
    let (status, headers, _) = request(
        rum.ingest_router(),
        "OPTIONS",
        "/v1/rum/sessions",
        &headers,
        String::new(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        headers["access-control-allow-headers"]
            .to_str()
            .unwrap()
            .contains("x-artemis-session-id")
    );
}

#[tokio::test]
async fn failed_deletion_persistence_removes_readiness_and_blocks_private_reads() {
    let (_dir, config) = fixture();
    let anchor = config.deletion_anchor_dir.join("head.json");
    let rum = Rum::open(config).unwrap();
    let session = bootstrap(&rum, 'a', "web").await;
    let path = format!(
        "/api/v1/rum/sessions/{}",
        session["session_id"].as_str().unwrap()
    );
    std::fs::remove_file(anchor).unwrap();
    assert_eq!(
        request(
            rum.query_router(),
            "DELETE",
            &path,
            &private_headers('i'),
            String::new()
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(!rum.ready());
    assert_eq!(
        request(rum.admin_router(), "GET", "/ready", &[], String::new())
            .await
            .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        request(
            rum.query_router(),
            "GET",
            &path,
            &private_headers('b'),
            String::new()
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn explorer_private_contract_filters_and_rejects_unbounded_inputs() {
    let (_dir, config) = fixture();
    let rum = Rum::open(config).unwrap();
    let own = bootstrap(&rum, 'a', "web").await;
    bootstrap(&rum, 'c', "android").await;
    for route in ["sessions", "overview"] {
        let path = format!(
            "/api/v1/rum/explore/{route}?platform=web&application=fixture&release=1&has_error=false&limit=1"
        );
        let (status, headers, value) = request(
            rum.query_router(),
            "GET",
            &path,
            &private_headers('b'),
            String::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(value["complete"], true);
        assert!(!value.to_string().contains("capability_hash"));
        assert!(
            !value
                .to_string()
                .contains(own["ingest_token"].as_str().unwrap())
        );
        if route == "sessions" {
            assert_eq!(value["sessions"][0]["session"]["id"], own["session_id"]);
        } else {
            assert_eq!(value["session_count"], 1);
            assert_eq!(value["coverage"]["sampling"], "missing");
        }
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                &path,
                &private_headers('j'),
                String::new()
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    for suffix in ["summary", "timeline"] {
        let path = format!(
            "/api/v1/rum/sessions/{}/{suffix}",
            own["session_id"].as_str().unwrap()
        );
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                &path,
                &private_headers('b'),
                String::new()
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                &path,
                &private_headers('d'),
                String::new()
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }
    for query in [
        "limit=101",
        "limit=0",
        "from_ms=2&to_ms=1",
        "platform=windows",
        "has_error=1",
        "tenant=a",
        "limit=1&limit=2",
        "after=invalid",
        "to_ms=18446744073709551615",
        "application=",
        "release=%0A",
    ] {
        let path = format!("/api/v1/rum/explore/sessions?{query}");
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                &path,
                &private_headers('b'),
                String::new()
            )
            .await
            .0,
            StatusCode::BAD_REQUEST,
            "{query}"
        );
    }
    assert_eq!(
        request(
            rum.query_router(),
            "GET",
            "/api/v1/rum/explore/sessions",
            &private_headers('b'),
            "x".into()
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn error_queries_and_success_headers_use_only_credential_scope() {
    let (_dir, config) = fixture();
    let rum = Rum::open(config).unwrap();
    for (public, reader, tenant, project) in [
        ('a', 'b', "a", "one"),
        ('c', 'd', "a", "two"),
        ('e', 'f', "z", "one"),
        ('g', 'h', "z", "two"),
    ] {
        let session = bootstrap(&rum, public, "web").await;
        let sid = session["session_id"].as_str().unwrap();
        let mut payload = batch("Checkout?private");
        payload["events"][0]["kind"] = json!("error");
        payload["events"][0]["attributes"] = json!({"error.type":"Type#private"});
        let mut headers = public_headers(public);
        headers.push((
            "authorization",
            format!("Bearer {}", session["ingest_token"].as_str().unwrap()),
        ));
        assert_eq!(
            request(
                rum.ingest_router(),
                "POST",
                &format!("/v1/rum/sessions/{sid}/events"),
                &headers,
                payload.to_string()
            )
            .await
            .0,
            StatusCode::OK
        );
        let (status, headers, value) = request(
            rum.query_router(),
            "GET",
            "/api/v1/rum/explore/error-groups?limit=1",
            &private_headers(reader),
            String::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["x-artemis-tenant"], tenant);
        assert_eq!(headers["x-artemis-project"], project);
        assert_eq!(value["items"][0]["event_count"], 1);
        assert_eq!(value["items"][0]["session_count"], 1);
        assert_eq!(value["items"][0]["name"], "Checkout");
        assert_eq!(value["items"][0]["error_type"], "Type");
        assert_eq!(value["coverage"]["resolution"], "unresolved");
        let gid = value["items"][0]["id"].as_str().unwrap();
        for path in [
            format!("/api/v1/rum/explore/error-groups/{gid}"),
            format!("/api/v1/rum/explore/error-groups/{gid}/sessions"),
            format!("/api/v1/rum/explore/error-groups/{gid}/releases"),
            format!("/api/v1/rum/sessions/{sid}/error-groups"),
            format!("/api/v1/rum/sessions/{sid}/summary"),
            format!("/api/v1/rum/sessions/{sid}/timeline"),
            "/api/v1/rum/sessions".into(),
        ] {
            let (status, headers, body) = request(
                rum.query_router(),
                "GET",
                &path,
                &private_headers(reader),
                String::new(),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            assert_eq!(headers["x-artemis-tenant"], tenant);
            assert_eq!(headers["x-artemis-project"], project);
            assert!(!headers.contains_key("access-control-allow-origin"));
            assert!(!body.to_string().contains("capability_hash"));
            assert!(
                !body
                    .to_string()
                    .contains(session["ingest_token"].as_str().unwrap())
            );
        }
        let mut spoof = private_headers(reader);
        spoof.push(("x-artemis-tenant", "spoofed".into()));
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                "/api/v1/rum/explore/error-groups",
                &spoof,
                String::new()
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        let mut spoof = private_headers(reader);
        spoof.push(("x-artemis-project", "spoofed".into()));
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                "/api/v1/rum/sessions",
                &spoof,
                String::new()
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        for path in [
            "/api/v1/rum/explore/error-groups?tenant=spoof".to_owned(),
            "/api/v1/rum/explore/error-groups?after=broken".into(),
            "/api/v1/rum/explore/error-groups?limit=101".into(),
            format!("/api/v1/rum/explore/error-groups/{gid}?limit=1"),
            format!("/api/v1/rum/explore/error-groups/{gid}/sessions?after=bad"),
            format!("/api/v1/rum/explore/error-groups/{gid}/releases?after=ff"),
        ] {
            assert_eq!(
                request(
                    rum.query_router(),
                    "GET",
                    &path,
                    &private_headers(reader),
                    String::new()
                )
                .await
                .0,
                StatusCode::BAD_REQUEST,
                "{path}"
            );
        }
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                "/api/v1/rum/explore/error-groups",
                &private_headers('j'),
                String::new()
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            request(
                rum.query_router(),
                "GET",
                "/api/v1/rum/explore/error-groups",
                &private_headers(reader),
                "x".into()
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
}
