//! An online snapshot taken through the admin API reopens, in a fresh data
//! directory, with exactly what was stored when it began: journal and TSDB
//! (head in the write-ahead log, older data in blocks).

use std::path::Path;

use artemis_auth::{Access, Credential, encode_verifier, hash_token};
use artemis_metrics::{
    config::Config,
    engine::{Limits, StorageKind},
    server::Metrics,
};
use artemis_protocol::remote_write::{self, Label, Sample, TimeSeries, WriteRequest};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use tower::ServiceExt;

const ADMIN: &str = "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz";

fn config(path: &Path, storage: StorageKind) -> Config {
    let limits = Limits {
        storage,
        ..Limits::default()
    };
    Config {
        data_dir: path.into(),
        credentials: vec![Credential {
            tenant: "alpha".into(),
            token_sha256: encode_verifier(&hash_token("a".repeat(43).as_bytes()).unwrap()),
            access: Access::ReadWrite,
        }],
        admin_token_sha256: Some(encode_verifier(&hash_token(ADMIN.as_bytes()).unwrap())),
        limits,
        ..Config::default()
    }
}

fn write(time: i64, value: f64) -> Request<Body> {
    write_named("up", time, value)
}

fn write_named(name: &str, time: i64, value: f64) -> Request<Body> {
    let body = remote_write::encode(&WriteRequest {
        metadata: vec![],
        timeseries: vec![TimeSeries {
            labels: vec![Label {
                name: "__name__".into(),
                value: name.into(),
            }],
            samples: vec![Sample {
                timestamp: time,
                value: Some(value),
            }],
            exemplars: vec![],
            histograms: vec![],
        }],
    })
    .unwrap();
    Request::post("/api/v1/write")
        .header("Authorization", format!("Bearer {}", "a".repeat(43)))
        .header("Content-Type", "application/x-protobuf")
        .header("Content-Encoding", "snappy")
        .header("X-Prometheus-Remote-Write-Version", "0.1.0")
        .body(Body::from(body))
        .unwrap()
}

async fn status(router: &Router, request: Request<Body>) -> (StatusCode, serde_json::Value) {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 8_388_608).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

/// The value of `up` at `time`, or None.
async fn value_at(router: &Router, time: i64) -> Option<String> {
    named_at(router, "up", time).await
}

async fn named_at(router: &Router, name: &str, time: i64) -> Option<String> {
    let request = Request::get(format!(
        "/api/v1/query?query={name}&time={}",
        time as f64 / 1000.0
    ))
    .header("Authorization", format!("Bearer {}", "a".repeat(43)))
    .body(Body::empty())
    .unwrap();
    let (code, body) = status(router, request).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    body["data"]["result"][0]["value"][1]
        .as_str()
        .map(str::to_owned)
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else if entry.file_name() != "snapshot.json" {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

async fn snapshot_restores(storage: StorageKind) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let metrics = Metrics::open(config(&data, storage)).unwrap();
    let router = metrics.data_router();
    let admin = metrics.admin_router();
    let now = artemis_metrics::query::now().millis;
    // A series that ended hours ago: maintenance cuts it from the TSDB head
    // into a block.
    let old = now - 4 * 3_600_000;
    assert_eq!(
        status(&router, write_named("old", old, 1.0)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        status(&router, write(now - 60_000, 2.0)).await.0,
        StatusCode::NO_CONTENT
    );
    metrics.maintenance().await.unwrap();
    assert_eq!(
        status(&router, write(now - 30_000, 3.0)).await.0,
        StatusCode::NO_CONTENT
    );

    let create = |token: Option<&str>| {
        let mut request = Request::post("/snapshots");
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        request.body(Body::empty()).unwrap()
    };
    assert_eq!(status(&admin, create(None)).await.0, StatusCode::FORBIDDEN);
    let (code, body) = status(&admin, create(Some(ADMIN))).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let name = body["data"]["name"].as_str().unwrap().to_owned();
    assert_eq!(body["data"]["kind"], "metrics");
    if storage == StorageKind::Tsdb {
        let files: Vec<&str> = body["data"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["path"].as_str().unwrap())
            .collect();
        assert!(
            files.iter().any(|f| f.starts_with("tsdb/blocks/")),
            "{files:?}"
        );
        assert!(
            files.iter().any(|f| f.starts_with("tsdb/wal/")),
            "{files:?}"
        );
    }

    // Written after the snapshot began: not in it.
    assert_eq!(
        status(&router, write(now - 10_000, 4.0)).await.0,
        StatusCode::NO_CONTENT
    );
    let (code, listed) = status(
        &admin,
        Request::get("/snapshots").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(listed["data"][0]["name"], name.as_str());

    let restored = dir.path().join("restored");
    copy_tree(&data.join("snapshots").join(&name), &restored);
    drop((router, admin, metrics));
    let reopened = Metrics::open(config(&restored, storage)).unwrap();
    let router = reopened.data_router();
    assert_eq!(
        named_at(&router, "old", old + 1).await.as_deref(),
        Some("1")
    );
    assert_eq!(value_at(&router, now - 59_000).await.as_deref(), Some("2"));
    assert_eq!(value_at(&router, now - 29_000).await.as_deref(), Some("3"));
    assert_eq!(value_at(&router, now - 9_000).await.as_deref(), Some("3"));

    let admin = reopened.admin_router();
    let delete = Request::delete(format!("/snapshots/{name}"))
        .header("Authorization", format!("Bearer {ADMIN}"))
        .body(Body::empty())
        .unwrap();
    // The restored directory has no snapshots of its own.
    assert_eq!(status(&admin, delete).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_tsdb_snapshot_restores_what_was_stored_when_it_began() {
    snapshot_restores(StorageKind::Tsdb).await;
}

#[tokio::test]
async fn a_journal_snapshot_restores_what_was_stored_when_it_began() {
    snapshot_restores(StorageKind::Journal).await;
}
