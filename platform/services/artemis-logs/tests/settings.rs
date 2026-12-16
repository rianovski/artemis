use artemis_auth::{Access, Credential, encode_verifier, hash_token};
use artemis_logs::{config::Config, server::Logs};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use tower::ServiceExt;

const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn config(dir: &std::path::Path, admin: &str) -> Config {
    Config {
        data_dir: dir.join("data"),
        credentials: vec![Credential {
            tenant: "alpha".into(),
            token_sha256: encode_verifier(&hash_token(TOKEN.as_bytes()).unwrap()),
            access: Access::ReadWrite,
        }],
        admin_token_sha256: Some(encode_verifier(&hash_token(admin.as_bytes()).unwrap())),
        ..Config::default()
    }
}

async fn send(router: Router, request: Request<Body>) -> (StatusCode, String) {
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 8_388_608).await.unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

fn now_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
}

#[tokio::test]
async fn settings_change_retention_while_running_and_only_with_the_admin_token() {
    let dir = tempfile::tempdir().unwrap();
    let admin = "z".repeat(43);
    let logs = Logs::open(config(dir.path(), &admin)).unwrap();
    let now = now_ns();
    let old = now - 3 * 3_600_000_000_000;
    let push = serde_json::json!({"streams": [{
        "stream": {"job": "api"},
        "values": [[old.to_string(), "old line"], [now.to_string(), "new line"]],
    }]});
    let (status, body) = send(
        logs.data_router(),
        Request::post("/loki/api/v1/push")
            .header("Authorization", format!("Bearer {TOKEN}"))
            .header("Content-Type", "application/json")
            .body(Body::from(push.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let lines = |logs: Logs| async move {
        let path = format!(
            "/loki/api/v1/query_range?query=%7Bjob%3D%22api%22%7D&start={}&end={}&limit=10",
            old - 1_000_000_000,
            now + 1_000_000_000
        );
        let (status, body) = send(
            logs.data_router(),
            Request::get(path)
                .header("Authorization", format!("Bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        (body.contains("old line"), body.contains("new line"))
    };
    assert_eq!(lines(logs.clone()).await, (true, true));
    let put = |authorization: Option<String>, body: &'static str| {
        let mut request = Request::put("/settings");
        if let Some(authorization) = authorization {
            request = request.header("Authorization", authorization);
        }
        request.body(Body::from(body)).unwrap()
    };
    let body = r#"{"retention_secs":3600,"disk_guard":{"high_pct":99,"low_pct":98}}"#;
    for authorization in [None, Some(format!("Bearer {TOKEN}"))] {
        let (status, _) = send(logs.admin_router(), put(authorization, body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, _) = send(
        logs.admin_router(),
        put(Some(format!("Bearer {admin}")), r#"{"retention_secs":10}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = send(
        logs.admin_router(),
        put(Some(format!("Bearer {admin}")), body),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    logs.maintenance().await.unwrap();
    assert_eq!(lines(logs.clone()).await, (false, true));
    let (_, text) = send(
        logs.admin_router(),
        Request::get("/metrics").body(Body::empty()).unwrap(),
    )
    .await;
    assert!(
        text.contains("artemis_logs_retention_seconds 3600\n"),
        "{text}"
    );
    drop(logs);
    let logs = Logs::open(config(dir.path(), &admin)).unwrap();
    let (_, saved) = send(
        logs.admin_router(),
        Request::get("/settings").body(Body::empty()).unwrap(),
    )
    .await;
    let saved: serde_json::Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(saved["retention_secs"], 3600);
    assert_eq!(lines(logs).await, (false, true));
}
