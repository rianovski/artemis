use artemis_auth::{Access, Credential, encode_verifier, hash_token};
use artemis_logs::{config::Config, server::Logs};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use tower::ServiceExt;

const TOKEN: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

async fn send(router: Router, request: Request<Body>) -> (StatusCode, String) {
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 8_388_608).await.unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

/// Artemis Insight POSTs `query_range` as a form, as Loki allows: same answer as GET.
#[tokio::test]
async fn a_form_post_query_answers_as_get_does() {
    let dir = tempfile::tempdir().unwrap();
    let logs = Logs::open(Config {
        data_dir: dir.path().join("data"),
        credentials: vec![Credential {
            tenant: "alpha".into(),
            token_sha256: encode_verifier(&hash_token(TOKEN.as_bytes()).unwrap()),
            access: Access::ReadWrite,
        }],
        ..Config::default()
    })
    .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let push = serde_json::json!({"streams": [{
        "stream": {"project": "shop"},
        "values": [[now.to_string(), "level=error msg=boom"]],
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
    let params = format!(
        "query=%7Bproject%3D%22shop%22%7D&start={}&end={}&limit=10",
        now - 60_000_000_000,
        now + 1
    );
    let (status, get) = send(
        logs.data_router(),
        Request::get(format!("/loki/api/v1/query_range?{params}"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{get}");
    assert!(get.contains("boom"), "{get}");
    let (status, post) = send(
        logs.data_router(),
        Request::post("/loki/api/v1/query_range")
            .header("Authorization", format!("Bearer {TOKEN}"))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(Body::from(params))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{post}");
    assert_eq!(get, post);
    let (status, _) = send(
        logs.data_router(),
        Request::post("/loki/api/v1/query_range")
            .header("Authorization", format!("Bearer {TOKEN}"))
            .header("Content-Type", "application/json")
            .body(Body::from("{}"))
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}
