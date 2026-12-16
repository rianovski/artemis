use artemis_rum::{
    engine::{Engine, Limits, StoreError},
    model::*,
};
use std::collections::BTreeMap;
fn scope(tenant: &str, project: &str) -> Scope {
    Scope {
        tenant: tenant.into(),
        project: project.into(),
    }
}
fn id(n: u64) -> String {
    format!("{n:032x}")
}
fn session(scope: Scope, n: u64) -> Session {
    Session {
        id: id(n),
        scope,
        start: SessionStart {
            schema_version: 1,
            platform: Platform::Web,
            application: "test".into(),
            release: "1".into(),
            build_id: "1".into(),
            consent: Consent {
                rum: true,
                replay: false,
            },
        },
        created_at_ms: 100,
        expires_at_ms: 1000,
        capability_hash: "a".repeat(64),
    }
}
fn batch(n: u64, seq: u64) -> EventBatch {
    EventBatch {
        schema_version: 1,
        stream_id: id(1),
        epoch: 0,
        batch_id: id(n),
        first_sequence: seq,
        events: vec![Event {
            id: id(n),
            kind: EventKind::View,
            wall_time_ms: 200,
            monotonic_ms: 1,
            name: "view".into(),
            attributes: BTreeMap::new(),
            error_frames: None,
            trace_id: None,
            span_id: None,
        }],
    }
}

#[test]
fn isolation_pagination_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let a = scope("a", "p");
    let b = scope("b", "p");
    let c = scope("a", "q");
    {
        let engine = open(&path, Limits::default()).unwrap();
        for s in [&a, &b, &c] {
            engine.create_session(session(s.clone(), 1)).unwrap();
        }
        engine.create_session(session(a.clone(), 2)).unwrap();
        assert_eq!(engine.list_sessions(&a, None, 1, 200).unwrap()[0].id, id(1));
        assert_eq!(
            engine.list_sessions(&a, Some(&id(1)), 1, 200).unwrap()[0].id,
            id(2)
        );
        engine.append(&a, &id(1), &batch(1, 0), 200).unwrap();
        assert!(
            engine
                .events(&b, &id(1), &id(1), 0, None, 100, 200)
                .unwrap()
                .is_empty()
        );
        assert!(
            engine
                .events(&c, &id(1), &id(1), 0, None, 100, 200)
                .unwrap()
                .is_empty()
        );
    }
    let engine = open(&path, Limits::default()).unwrap();
    assert_eq!(
        engine
            .events(&a, &id(1), &id(1), 0, None, 100, 200)
            .unwrap()
            .len(),
        1
    );
    assert!(engine.get_session(&a, &id(1), 1000).unwrap().is_some());
    assert_eq!(engine.list_sessions(&a, None, 100, 1000).unwrap().len(), 2);
    assert_eq!(
        engine
            .events(&a, &id(1), &id(1), 0, None, 100, 1000)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn dedup_identity_conflict_gap_and_overlap_are_durable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let s = scope("a", "p");
    {
        let engine = open(&path, Limits::default()).unwrap();
        engine.create_session(session(s.clone(), 1)).unwrap();
        assert!(matches!(
            engine.append(&s, &id(1), &batch(1, 1), 200),
            Err(StoreError::Gap {
                expected: 0,
                received: 1
            })
        ));
        assert!(
            !engine
                .append(&s, &id(1), &batch(1, 0), 200)
                .unwrap()
                .duplicate
        );
    }
    let engine = open(&path, Limits::default()).unwrap();
    assert!(
        engine
            .append(&s, &id(1), &batch(1, 0), 200)
            .unwrap()
            .duplicate
    );
    let mut changed = batch(1, 0);
    changed.events[0].name = "changed".into();
    assert!(matches!(
        engine.append(&s, &id(1), &changed, 200),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        engine.append(&s, &id(1), &batch(2, 0), 200),
        Err(StoreError::Conflict)
    ));
    engine.append(&s, &id(1), &batch(2, 1), 200).unwrap();
    assert_eq!(
        engine
            .events(&s, &id(1), &id(1), 0, Some(0), 100, 200)
            .unwrap()[0]
            .id,
        id(2)
    );
    let mut epoch = batch(3, 0);
    epoch.epoch = 1;
    engine.append(&s, &id(1), &epoch, 200).unwrap();
    let streams = engine.streams(&s, &id(1), None, 1).unwrap();
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0].stream_id, id(1));
    assert_eq!(streams[0].epoch, 0);
    assert_eq!(streams[0].next_sequence, 2);
    let cursor = StreamPosition::parse(&streams[0].cursor).unwrap();
    let next = engine.streams(&s, &id(1), Some(&cursor), 1).unwrap();
    assert_eq!(next[0].epoch, 1);
    assert_eq!(next[0].next_sequence, 1);
    assert!(StreamPosition::parse("invalid").is_none());
    assert!(matches!(
        engine.streams(&scope("other", "p"), &id(1), None, 10),
        Err(StoreError::NotFound)
    ));
    assert_eq!(
        engine
            .events(&s, &id(1), &id(1), 1, None, 100, 200)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn erase_reopen_late_retry_and_recreation_remain_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let s = scope("a", "p");
    {
        let engine = open(&path, Limits::default()).unwrap();
        engine.create_session(session(s.clone(), 1)).unwrap();
        engine.append(&s, &id(1), &batch(1, 0), 200).unwrap();
        engine.erase(&s, &id(1), 300).unwrap();
        engine.erase(&s, &id(1), 400).unwrap();
    }
    let mut engine = open(&path, Limits::default()).unwrap();
    assert!(engine.get_session(&s, &id(1), 200).unwrap().is_none());
    assert!(engine.list_sessions(&s, None, 100, 200).unwrap().is_empty());
    assert!(matches!(
        engine.events(&s, &id(1), &id(1), 0, None, 100, 200),
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        engine.append(&s, &id(1), &batch(1, 0), 200),
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        engine.create_session(session(s.clone(), 1)),
        Err(StoreError::Conflict)
    ));
    assert!(matches!(
        engine.erase(&s, &id(2), 300),
        Err(StoreError::NotFound)
    ));
    engine.create_session(session(s, 2)).unwrap();
    engine.compact().unwrap();
}

#[test]
fn quotas_are_atomic_and_erasure_retains_a_bounded_tombstone_slot() {
    let dir = tempfile::tempdir().unwrap();
    let s = scope("a", "p");
    let limits = Limits {
        max_sessions_per_project: 1,
        max_events_per_session: 1,
        ..Limits::default()
    };
    let engine = open(&dir.path().join("data"), limits).unwrap();
    engine.create_session(session(s.clone(), 1)).unwrap();
    assert!(matches!(
        engine.create_session(session(s.clone(), 2)),
        Err(StoreError::Quota)
    ));
    engine.append(&s, &id(1), &batch(1, 0), 200).unwrap();
    assert!(matches!(
        engine.append(&s, &id(1), &batch(2, 1), 200),
        Err(StoreError::Quota)
    ));
    assert_eq!(
        engine
            .events(&s, &id(1), &id(1), 0, None, 100, 200)
            .unwrap()
            .len(),
        1
    );
    assert!(
        engine
            .append(&s, &id(1), &batch(1, 0), 200)
            .unwrap()
            .duplicate
    );
    engine.erase(&s, &id(1), 300).unwrap();
    assert!(matches!(
        engine.create_session(session(s, 2)),
        Err(StoreError::Quota)
    ));
}

#[test]
fn byte_quota_rejection_does_not_claim_sequence_or_dedup() {
    let dir = tempfile::tempdir().unwrap();
    let s = scope("a", "p");
    let path = dir.path().join("data");
    let engine = open(
        &path,
        Limits {
            max_project_bytes: 3000,
            ..Limits::default()
        },
    )
    .unwrap();
    engine.create_session(session(s.clone(), 1)).unwrap();
    let mut large = batch(1, 0);
    large.events[0]
        .attributes
        .insert("description".into(), serde_json::json!("x".repeat(1024)));
    assert!(matches!(
        engine.append(&s, &id(1), &large, 200),
        Err(StoreError::Quota)
    ));
    assert_eq!(engine.session_summary(&s, &id(1)).unwrap().event_count, 0);
    assert!(
        engine
            .timeline(&s, &id(1), None, 100)
            .unwrap()
            .events
            .is_empty()
    );
    assert!(
        !engine
            .append(&s, &id(1), &batch(1, 0), 200)
            .unwrap()
            .duplicate
    );
    assert_eq!(engine.session_summary(&s, &id(1)).unwrap().event_count, 1);
}

#[test]
fn invalid_and_expired_records_cannot_commit() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(&dir.path().join("data"), Limits::default()).unwrap();
    let s = scope("a", "p");
    engine.create_session(session(s.clone(), 1)).unwrap();
    let mut invalid = batch(1, 0);
    invalid.events.clear();
    assert!(matches!(
        engine.append(&s, &id(1), &invalid, 200),
        Err(StoreError::Invalid(_))
    ));
    assert!(matches!(
        engine.append(&s, &id(1), &batch(1, 0), 1000),
        Err(StoreError::NotFound)
    ));
    assert!(
        !engine
            .append(&s, &id(1), &batch(1, 0), 200)
            .unwrap()
            .duplicate
    );
    assert!(matches!(
        engine.list_sessions(&s, None, 101, 200),
        Err(StoreError::Invalid(_))
    ));
}

#[test]
fn one_writer_and_private_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let engine = open(&path, Limits::default()).unwrap();
    assert!(open(&path, Limits::default()).is_err());
    drop(engine);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o077,
            0
        );
        assert_eq!(
            std::fs::metadata(path.join("metadata.redb"))
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        assert!(open(&alias, Limits::default()).is_err());
        let linkdir = dir.path().join("linkdir");
        std::fs::create_dir(&linkdir).unwrap();
        std::fs::set_permissions(&linkdir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(path.join("metadata.redb"), linkdir.join("metadata.redb"))
            .unwrap();
        assert!(open(&linkdir, Limits::default()).is_err());
    }
}

#[test]
fn bootstrap_resume_is_atomic_unchanged_and_charged_once() {
    use std::sync::{Arc, Barrier};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let limits = Limits {
        max_sessions_per_project: 1,
        ..Limits::default()
    };
    let a = scope("a", "p");
    let original;
    {
        let engine = open(&path, limits.clone()).unwrap();
        let barrier = Arc::new(Barrier::new(8));
        let results = std::thread::scope(|threads| {
            let mut workers = Vec::new();
            for offset in 0..8 {
                let engine = &engine;
                let barrier = barrier.clone();
                let mut candidate = session(a.clone(), 1);
                candidate.created_at_ms += offset;
                candidate.expires_at_ms += offset;
                workers.push(threads.spawn(move || {
                    barrier.wait();
                    engine.create_or_resume_session(candidate, 200).unwrap()
                }));
            }
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect::<Vec<_>>()
        });
        original = results[0].clone();
        for result in results {
            assert_eq!(result.created_at_ms, original.created_at_ms);
            assert_eq!(result.expires_at_ms, original.expires_at_ms);
            assert_eq!(result.capability_hash, original.capability_hash);
        }
        assert_eq!(engine.list_sessions(&a, None, 100, 200).unwrap().len(), 1);
        assert!(matches!(
            engine.create_session(original.clone()),
            Err(StoreError::Conflict)
        ));
        assert!(matches!(
            engine.create_session(session(a.clone(), 2)),
            Err(StoreError::Quota)
        ));
    }
    let engine = open(&path, limits).unwrap();
    let mut retry = original.clone();
    retry.created_at_ms = 300;
    retry.expires_at_ms = 1300;
    let resumed = engine.create_or_resume_session(retry.clone(), 300).unwrap();
    assert_eq!(resumed.created_at_ms, original.created_at_ms);
    assert_eq!(resumed.expires_at_ms, original.expires_at_ms);
    assert!(matches!(
        engine.create_or_resume_session(retry, original.expires_at_ms),
        Err(StoreError::NotFound)
    ));
    engine.erase(&a, &id(1), 400).unwrap();
    drop(engine);
    let engine = open(&path, Limits::default()).unwrap();
    assert!(matches!(
        engine.create_or_resume_session(original, 500),
        Err(StoreError::NotFound)
    ));
}

#[test]
fn bootstrap_identity_binds_metadata_consent_and_capability_per_scope() {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(&dir.path().join("data"), Limits::default()).unwrap();
    let original = session(scope("a", "p"), 1);
    engine
        .create_or_resume_session(original.clone(), 200)
        .unwrap();
    for changed in 0..7 {
        let mut candidate = original.clone();
        match changed {
            0 => candidate.capability_hash = "b".repeat(64),
            1 => candidate.start.release = "2".into(),
            2 => candidate.start.build_id = "2".into(),
            3 => candidate.start.application = "other".into(),
            4 => candidate.start.platform = Platform::Android,
            5 => candidate.start.consent.replay = true,
            _ => candidate.start.consent.rum = false,
        }
        assert!(engine.create_or_resume_session(candidate, 200).is_err());
    }
    for other_scope in [scope("b", "p"), scope("a", "q")] {
        let mut candidate = original.clone();
        candidate.scope = other_scope.clone();
        candidate.capability_hash = "c".repeat(64);
        let result = engine.create_or_resume_session(candidate, 200).unwrap();
        assert_eq!(result.scope, other_scope);
        assert_eq!(result.capability_hash, "c".repeat(64));
    }
}

fn open(path: &std::path::Path, limits: Limits) -> artemis_rum::engine::Result<Engine> {
    let storage = artemis_rum::ledger::Storage {
        ledger_dir: path.with_extension("ledger"),
        anchor_dir: path.with_extension("anchor"),
        max_entries: 100_000,
    };
    if !path.join("metadata.redb").exists() {
        Engine::initialize(path, limits.clone(), &storage)?;
    }
    Engine::open(path, limits, &storage)
}

#[test]
fn explorer_filters_bounded_empty_pages_and_tenant_scope() {
    use artemis_rum::explore::SessionFilter;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let engine = open(&path, Limits::default()).unwrap();
    let a = scope("a", "p");
    for n in 1..=502 {
        let mut value = session(a.clone(), n);
        value.created_at_ms = n;
        value.expires_at_ms = 10000;
        if n == 502 {
            value.start.platform = Platform::Android;
            value.start.release = "2".into();
        }
        engine.create_session(value).unwrap();
    }
    engine
        .create_session(session(scope("b", "p"), 502))
        .unwrap();
    let filter = SessionFilter {
        platform: Some(Platform::Android),
        application: Some("test".into()),
        release: Some("2".into()),
        has_error: Some(false),
        ..SessionFilter::default()
    };
    let page = engine.explore_sessions(&a, &filter, None, 100).unwrap();
    assert_eq!(page.scanned, 500);
    assert!(page.sessions.is_empty());
    assert!(!page.complete);
    let page = engine
        .explore_sessions(&a, &filter, page.next_cursor.as_deref(), 100)
        .unwrap();
    assert_eq!(page.scanned, 2);
    assert_eq!(page.sessions.len(), 1);
    assert_eq!(page.sessions[0].session.id, id(502));
    assert!(page.complete);
    let window = SessionFilter {
        from_ms: 501,
        to_ms: 501,
        ..SessionFilter::default()
    };
    assert_eq!(
        engine
            .explore_sessions(&a, &window, None, 100)
            .unwrap()
            .sessions
            .len(),
        1
    );
    assert!(
        engine
            .explore_sessions(&a, &window, Some("broken"), 100)
            .is_err()
    );
    assert!(engine.explore_sessions(&a, &window, None, 101).is_err());
}

#[test]
fn explorer_timeline_summary_retry_metrics_and_delete_restore() {
    use artemis_rum::explore::SessionFilter;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data");
    let a = scope("a", "p");
    let engine = open(&path, Limits::default()).unwrap();
    engine.create_session(session(a.clone(), 1)).unwrap();
    let mut first = batch(1, 0);
    first.events[0].kind = EventKind::Error;
    first.events[0].wall_time_ms = 300;
    engine.append(&a, &id(1), &first, 200).unwrap();
    assert!(engine.append(&a, &id(1), &first, 200).unwrap().duplicate);
    let mut network = batch(2, 0);
    network.stream_id = id(2);
    network.epoch = 7;
    network.events[0].wall_time_ms = 100;
    network.events[0].kind = EventKind::Network;
    network.events[0]
        .attributes
        .insert("duration_ms".into(), serde_json::json!(12));
    network.events[0]
        .attributes
        .insert("failed".into(), serde_json::json!(true));
    engine.append(&a, &id(1), &network, 200).unwrap();
    let page = engine.timeline(&a, &id(1), None, 1).unwrap();
    assert_eq!(page.events[0].stream_id, id(2));
    assert_eq!(page.events[0].epoch, 7);
    assert_eq!(page.events[0].sequence, 0);
    assert!(!page.complete);
    let second = engine
        .timeline(&a, &id(1), page.next_cursor.as_deref(), 1)
        .unwrap();
    assert_eq!(second.events[0].event.wall_time_ms, 300);
    assert!(second.complete);
    assert!(
        engine
            .timeline(&scope("b", "p"), &id(1), None, 100)
            .is_err()
    );
    let summary = engine.session_summary(&a, &id(1)).unwrap();
    assert_eq!(
        (
            summary.event_count,
            summary.error_count,
            summary.network_count
        ),
        (2, 1, 1)
    );
    assert_eq!(summary.network_duration_ms.sum, 12.0);
    assert_eq!(
        (summary.first_event_ms, summary.last_event_ms),
        (Some(100), Some(300))
    );
    for (n, available, value) in [
        (3, false, None),
        (4, true, Some(10.0)),
        (5, true, Some(25.0)),
        (6, false, None),
    ] {
        let mut metric = batch(n, n - 2);
        metric.events[0].kind = EventKind::Vital;
        metric.events[0].name = "LCP".into();
        metric.events[0]
            .attributes
            .insert("metric_id".into(), serde_json::json!(id(99)));
        metric.events[0]
            .attributes
            .insert("available".into(), serde_json::json!(available));
        if let Some(value) = value {
            metric.events[0]
                .attributes
                .insert("value".into(), serde_json::json!(value));
        }
        engine.append(&a, &id(1), &metric, 200).unwrap();
        assert!(engine.append(&a, &id(1), &metric, 200).unwrap().duplicate);
        let summary = engine.session_summary(&a, &id(1)).unwrap();
        let aggregate = &summary.vitals["LCP"];
        assert_eq!(aggregate.count, u64::from(available));
        assert_eq!(aggregate.missing, u64::from(!available));
        assert_eq!(aggregate.sum, value.unwrap_or(0.0));
        assert_eq!(summary.unsupported_vital_count, 0);
    }
    let summary = engine.session_summary(&a, &id(1)).unwrap();
    assert_eq!(summary.vital_count, 4);
    assert_eq!(summary.event_count, 6);
    assert_eq!(
        engine
            .explore_sessions(
                &a,
                &SessionFilter {
                    has_error: Some(true),
                    ..SessionFilter::default()
                },
                None,
                100
            )
            .unwrap()
            .sessions
            .len(),
        1
    );
    drop(engine);
    let snapshot = dir.path().join("snapshot.redb");
    std::fs::copy(path.join("metadata.redb"), &snapshot).unwrap();
    let engine = open(&path, Limits::default()).unwrap();
    assert_eq!(engine.session_summary(&a, &id(1)).unwrap().event_count, 6);
    engine.erase(&a, &id(1), 400).unwrap();
    assert!(engine.session_summary(&a, &id(1)).is_err());
    assert!(engine.timeline(&a, &id(1), None, 100).is_err());
    assert!(
        engine
            .explore_sessions(&a, &SessionFilter::default(), None, 100)
            .unwrap()
            .sessions
            .is_empty()
    );
    drop(engine);
    std::fs::copy(snapshot, path.join("metadata.redb")).unwrap();
    let engine = open(&path, Limits::default()).unwrap();
    assert!(engine.session_summary(&a, &id(1)).is_err());
    assert!(
        engine
            .explore_sessions(&a, &SessionFilter::default(), None, 100)
            .unwrap()
            .sessions
            .is_empty()
    );
    assert!(engine.timeline(&a, &id(1), None, 100).is_err());
}
