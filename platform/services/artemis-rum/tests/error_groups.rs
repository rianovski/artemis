use artemis_rum::{
    engine::{Engine, Limits, StoreError},
    errors::error_group_id,
    ledger::Storage,
    model::*,
};
use std::{collections::BTreeMap, path::Path};
fn id(n: u64) -> String {
    format!("{n:032x}")
}
fn scope(tenant: &str, project: &str) -> Scope {
    Scope {
        tenant: tenant.into(),
        project: project.into(),
    }
}
fn storage(path: &Path) -> Storage {
    Storage {
        ledger_dir: path.with_extension("ledger"),
        anchor_dir: path.with_extension("anchor"),
        max_entries: 10000,
    }
}
fn open(path: &Path, limits: Limits) -> Engine {
    let witnesses = storage(path);
    if !path.join("metadata.redb").exists() {
        Engine::initialize(path, limits.clone(), &witnesses).unwrap();
    }
    Engine::open(path, limits, &witnesses).unwrap()
}
fn session(scope: &Scope, n: u64, release: &str) -> Session {
    Session {
        id: id(n),
        scope: scope.clone(),
        created_at_ms: 100 + n,
        expires_at_ms: 100000,
        capability_hash: "a".repeat(64),
        start: SessionStart {
            schema_version: 1,
            platform: Platform::Web,
            application: "fixture".into(),
            release: release.into(),
            build_id: "1".into(),
            consent: Consent {
                rum: true,
                replay: false,
            },
        },
    }
}
fn error(n: u64, name: &str, kind: Option<&str>) -> Event {
    Event {
        id: id(n),
        kind: EventKind::Error,
        wall_time_ms: 200 + n,
        monotonic_ms: n,
        name: name.into(),
        attributes: kind
            .map(|value| BTreeMap::from([("error.type".into(), serde_json::json!(value))]))
            .unwrap_or_default(),
        error_frames: None,
        trace_id: None,
        span_id: None,
    }
}
fn batch(n: u64, sequence: u64, events: Vec<Event>) -> EventBatch {
    EventBatch {
        schema_version: 1,
        stream_id: id(1),
        epoch: 0,
        batch_id: id(n),
        first_sequence: sequence,
        events,
    }
}

#[test]
fn groups_are_scoped_repeat_errors_count_one_session_and_releases_survive_selective_erasure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let engine = open(&path, Limits::default());
    let a = scope("a", "p");
    let b = scope("b", "p");
    let c = scope("a", "q");
    let d = scope("b", "q");
    let group = error_group_id(&error(1, "Checkout?private", Some("StateError#private"))).unwrap();
    for (n, release) in [(1, "1"), (2, "2"), (3, "1")] {
        engine.create_session(session(&a, n, release)).unwrap();
    }
    let first = batch(
        1,
        0,
        vec![
            error(1, "Checkout", Some("StateError")),
            error(2, "Checkout", Some("StateError")),
        ],
    );
    engine.append(&a, &id(1), &first, 200).unwrap();
    assert!(engine.append(&a, &id(1), &first, 200).unwrap().duplicate);
    for n in [2, 3] {
        engine
            .append(
                &a,
                &id(n),
                &batch(n, 0, vec![error(n, "Checkout", Some("StateError"))]),
                200,
            )
            .unwrap();
    }
    for scoped in [&b, &c] {
        engine.create_session(session(scoped, 1, "other")).unwrap();
        engine
            .append(
                scoped,
                &id(1),
                &batch(1, 0, vec![error(1, "Checkout", Some("StateError"))]),
                200,
            )
            .unwrap();
    }
    assert_eq!(engine.error_group(&a, &group).unwrap().group.event_count, 4);
    assert_eq!(
        engine.error_group(&a, &group).unwrap().group.session_count,
        3
    );
    assert_eq!(engine.error_group(&b, &group).unwrap().group.event_count, 1);
    assert_eq!(
        engine.error_group(&c, &group).unwrap().group.session_count,
        1
    );
    assert!(matches!(
        engine.error_group(&d, &group),
        Err(StoreError::NotFound)
    ));
    let coverage = engine.error_group(&a, &group).unwrap().coverage;
    assert_eq!(coverage.resolution, "unresolved");
    assert!(!coverage.semantic_stack_grouping);
    assert_eq!(coverage.first_last, "missing");
    let releases = engine
        .error_group_releases(&a, &group, None, 100)
        .unwrap()
        .items;
    assert_eq!(
        releases
            .iter()
            .map(|r| (r.release.as_str(), r.event_count, r.session_count))
            .collect::<Vec<_>>(),
        vec![("1", 3, 2), ("2", 1, 1)]
    );
    assert_eq!(
        engine
            .session_error_groups(&a, &id(1), None, 100)
            .unwrap()
            .items[0]
            .session_event_count,
        2
    );
    assert_eq!(
        engine.timeline(&a, &id(1), None, 100).unwrap().events[0]
            .error_group_id
            .as_deref(),
        Some(group.as_str())
    );
    engine.erase(&a, &id(1), 500).unwrap();
    let current = engine.error_group(&a, &group).unwrap().group;
    assert_eq!((current.event_count, current.session_count), (2, 2));
    assert_eq!(
        engine
            .error_group_sessions(&a, &group, None, 100)
            .unwrap()
            .items
            .iter()
            .map(|s| s.session.id.clone())
            .collect::<Vec<_>>(),
        vec![id(2), id(3)]
    );
    engine.erase(&a, &id(3), 501).unwrap();
    assert_eq!(
        engine
            .error_group_releases(&a, &group, None, 100)
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(engine.error_group(&a, &group).unwrap().group.event_count, 1);
    engine.erase(&a, &id(2), 502).unwrap();
    assert!(engine.error_groups(&a, None, 100).unwrap().items.is_empty());
    assert!(matches!(
        engine.error_group_sessions(&a, &group, None, 100),
        Err(StoreError::NotFound)
    ));
    assert_eq!(engine.error_group(&b, &group).unwrap().group.event_count, 1);
    drop(engine);
    let engine = open(&path, Limits::default());
    assert!(engine.error_groups(&a, None, 100).unwrap().items.is_empty());
    assert_eq!(engine.error_group(&c, &group).unwrap().group.event_count, 1);
}

#[test]
fn error_groups_quota_rolls_back_all_projections_and_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let engine = open(
        &path,
        Limits {
            max_project_bytes: 5000,
            ..Limits::default()
        },
    );
    let a = scope("a", "p");
    engine.create_session(session(&a, 1, "1")).unwrap();
    let group = error_group_id(&error(1, "Error", None)).unwrap();
    engine
        .append(&a, &id(1), &batch(1, 0, vec![error(1, "Error", None)]), 200)
        .unwrap();
    let large = batch(2, 1, (2..=6).map(|n| error(n, "Error", None)).collect());
    assert!(matches!(
        engine.append(&a, &id(1), &large, 200),
        Err(StoreError::Quota)
    ));
    assert_eq!(engine.error_group(&a, &group).unwrap().group.event_count, 1);
    assert_eq!(engine.session_summary(&a, &id(1)).unwrap().error_count, 1);
    assert_eq!(
        engine.timeline(&a, &id(1), None, 100).unwrap().events.len(),
        1
    );
    let retry = batch(2, 1, vec![error(2, "Error", None)]);
    assert!(!engine.append(&a, &id(1), &retry, 200).unwrap().duplicate);
    assert_eq!(engine.error_group(&a, &group).unwrap().group.event_count, 2);
    assert_eq!(
        engine.error_group(&a, &group).unwrap().group.session_count,
        1
    );
}

#[test]
fn group_release_membership_pages_are_bounded_and_restored_deletions_win() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let a = scope("a", "p");
    let engine = open(&path, Limits::default());
    for n in 1..=102 {
        engine
            .create_session(session(&a, n, &format!("release{n:03}")))
            .unwrap();
        engine
            .append(
                &a,
                &id(n),
                &batch(
                    n,
                    0,
                    vec![
                        error(n, "Shared", None),
                        error(n + 200, &format!("Unique{n:03}"), None),
                    ],
                ),
                200,
            )
            .unwrap();
    }
    let groups = engine.error_groups(&a, None, 100).unwrap();
    assert_eq!(groups.items.len(), 100);
    assert!(!groups.complete);
    let tail = engine
        .error_groups(&a, groups.next_cursor.as_deref(), 100)
        .unwrap();
    assert_eq!(tail.items.len(), 3);
    assert!(tail.complete);
    let group = error_group_id(&error(1, "Shared", None)).unwrap();
    let first = engine.error_group_sessions(&a, &group, None, 100).unwrap();
    assert_eq!(first.items.len(), 100);
    assert!(!first.complete);
    let second = engine
        .error_group_sessions(&a, &group, first.next_cursor.as_deref(), 100)
        .unwrap();
    assert_eq!(second.items.len(), 2);
    assert!(second.complete);
    let first = engine.error_group_releases(&a, &group, None, 100).unwrap();
    assert_eq!(first.items.len(), 100);
    let second = engine
        .error_group_releases(&a, &group, first.next_cursor.as_deref(), 100)
        .unwrap();
    assert_eq!(second.items.len(), 2);
    assert!(second.complete);
    assert!(engine.error_groups(&a, Some("bad"), 100).is_err());
    assert!(engine.error_groups(&a, None, 101).is_err());
    assert!(
        engine
            .error_group_releases(&a, &group, Some("0"), 100)
            .is_err()
    );
    drop(engine);
    let backup = dir.path().join("old.redb");
    std::fs::copy(path.join("metadata.redb"), &backup).unwrap();
    let engine = open(&path, Limits::default());
    engine.erase(&a, &id(1), 1000).unwrap();
    engine.erase(&a, &id(102), 1001).unwrap();
    drop(engine);
    std::fs::copy(backup, path.join("metadata.redb")).unwrap();
    let engine = open(&path, Limits::default());
    let restored = engine.error_group(&a, &group).unwrap().group;
    assert_eq!((restored.event_count, restored.session_count), (100, 100));
    assert!(engine.session_error_groups(&a, &id(1), None, 100).is_err());
    assert!(
        engine
            .session_error_groups(&a, &id(102), None, 100)
            .is_err()
    );
    assert_eq!(
        engine
            .error_group_releases(&a, &group, None, 100)
            .unwrap()
            .items
            .len(),
        100
    );
}
