use artemis_agent::{HealthState, router};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use serde_json::Value;
use tower::ServiceExt;

#[tokio::test]
async fn liveness_reports_honest_milestone() {
    let app = router(HealthState::default());
    let result = app
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::OK);
    assert_eq!(result.headers()["content-type"], "application/json");
    let body = to_bytes(result.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["service"], "artemis-agent");
    assert_eq!(json["milestone"], "phase-1");
    assert_eq!(json["telemetry_enabled"], false);
}

#[tokio::test]
async fn readiness_tracks_startup_and_drain() {
    let state = HealthState::default();
    let app = router(state.clone());
    for (ready, expected) in [
        (false, StatusCode::SERVICE_UNAVAILABLE),
        (true, StatusCode::OK),
        (false, StatusCode::SERVICE_UNAVAILABLE),
    ] {
        state.set_ready(ready);
        let result = app
            .clone()
            .oneshot(Request::get("/readyz").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(result.status(), expected);
    }
}

#[tokio::test]
async fn telemetry_routes_are_not_exposed() {
    for path in ["/metrics", "/v1/metrics", "/api/v1/write", "/api/v1/query"] {
        let result = router(HealthState::default())
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(result.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn health_endpoint_rejects_writes() {
    let result = router(HealthState::default())
        .oneshot(Request::post("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(result.status(), StatusCode::METHOD_NOT_ALLOWED);
}
