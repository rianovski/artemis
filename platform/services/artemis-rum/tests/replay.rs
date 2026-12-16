use artemis_rum::{
    engine::{Engine, Limits, StoreError},
    ledger::Storage,
    model::*,
    replay::*,
};
use serde_json::json;
use std::{fs, path::PathBuf};

fn id(n: u64) -> String {
    format!("{n:032x}")
}
fn scope() -> Scope {
    Scope {
        tenant: "tenant".into(),
        project: "web".into(),
    }
}
fn session(scope: Scope, consent: bool) -> Session {
    Session {
        id: id(1),
        scope,
        start: SessionStart {
            schema_version: 1,
            platform: Platform::Web,
            application: "app".into(),
            release: "1".into(),
            build_id: "build".into(),
            consent: Consent {
                rum: true,
                replay: consent,
            },
        },
        created_at_ms: 100,
        expires_at_ms: 1000,
        capability_hash: "a".repeat(64),
    }
}
fn batch(n: u64, sequence: u64, checkpoint: bool, checkpoint_sequence: u64) -> ReplayBatch {
    ReplayBatch {
        schema_version: 1,
        codec: Codec::Rrweb222,
        privacy_policy_version: 1,
        stream_id: id(2),
        epoch: 0,
        batch_id: id(n),
        first_sequence: sequence,
        checkpoint,
        checkpoint_sequence,
        gap_reason: None,
        events: vec![if checkpoint {
            json!({"type":2,"timestamp":200,"data":{"node":{"type":0,"id":1,"childNodes":[]},"initialOffset":{"top":0,"left":0}}})
        } else {
            json!({"type":3,"timestamp":201,"data":{"source":3,"id":1,"x":0,"y":10}})
        }],
    }
}
struct Fixture {
    dir: tempfile::TempDir,
    data: PathBuf,
    storage: Storage,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let storage = Storage {
            ledger_dir: dir.path().join("ledger"),
            anchor_dir: dir.path().join("anchor"),
            max_entries: 100_000,
        };
        Engine::initialize(&data, Limits::default(), &storage).unwrap();
        Self { dir, data, storage }
    }
    fn open(&self) -> Engine {
        Engine::open(&self.data, Limits::default(), &self.storage).unwrap()
    }
    fn files(&self) -> Vec<PathBuf> {
        fs::read_dir(self.data.join("replay"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect()
    }
}

#[test]
fn replay_durable_dedup_scope_dependency_gaps_and_pagination() {
    let f = Fixture::new();
    let engine = f.open();
    engine.create_session(session(scope(), true)).unwrap();
    let first = batch(10, 0, true, 0);
    let receipt = engine.append_replay(&scope(), &id(1), &first, 200).unwrap();
    let duplicate = engine.append_replay(&scope(), &id(1), &first, 201).unwrap();
    assert!(duplicate.duplicate);
    assert_eq!(duplicate.chunk, receipt.chunk);
    assert_eq!(f.files().len(), 1);
    let mut changed = first.clone();
    changed.events[0]["timestamp"] = json!(202);
    assert!(matches!(
        engine.append_replay(&scope(), &id(1), &changed, 202),
        Err(StoreError::Conflict)
    ));
    let mut other = scope();
    other.project = "other".into();
    engine.create_session(session(other.clone(), true)).unwrap();
    assert!(matches!(
        engine.replay_chunk(&other, &id(1), &receipt.chunk.blob_id),
        Err(StoreError::NotFound)
    ));
    assert!(
        engine
            .replay_chunks(&other, &id(1), None, 100)
            .unwrap()
            .chunks
            .is_empty()
    );
    assert!(matches!(
        engine.append_replay(&scope(), &id(1), &batch(11, 2, false, 0), 200),
        Err(StoreError::Gap {
            expected: 1,
            received: 2
        })
    ));
    engine
        .append_replay(&scope(), &id(1), &batch(12, 1, false, 0), 200)
        .unwrap();
    assert!(matches!(
        engine.append_replay(&scope(), &id(1), &batch(13, 2, false, 1), 200),
        Err(StoreError::Conflict)
    ));
    let mut restart = batch(14, 9, true, 9);
    restart.gap_reason = Some(GapReason::QueueLimit);
    let resumed = engine
        .append_replay(&scope(), &id(1), &restart, 200)
        .unwrap();
    assert_eq!(resumed.chunk.gap_from_sequence, Some(2));
    engine
        .append_replay(&scope(), &id(1), &batch(15, 10, false, 9), 200)
        .unwrap();
    let page = engine.replay_chunks(&scope(), &id(1), None, 2).unwrap();
    assert!(!page.complete);
    assert_eq!(page.chunks.len(), 2);
    let end = engine
        .replay_chunks(&scope(), &id(1), page.next_cursor.as_deref(), 2)
        .unwrap();
    assert!(end.complete);
    assert_eq!(end.chunks.len(), 2);
    assert!(
        engine
            .replay_chunks(&scope(), &id(1), Some("invalid"), 2)
            .is_err()
    );
    drop(engine);
    let reopened = f.open();
    let bytes = reopened
        .replay_chunk(&scope(), &id(1), &receipt.chunk.blob_id)
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        serde_json::to_value(&first).unwrap()
    );
    assert!(
        reopened
            .append_replay(&scope(), &id(1), &first, 202)
            .unwrap()
            .duplicate
    );
    assert!(matches!(
        reopened.append_replay(&scope(), &id(1), &first, 1000),
        Err(StoreError::NotFound)
    ));
    // Capability expiry stops writes; it does not shorten private retention.
    assert_eq!(
        reopened
            .replay_chunks(&scope(), &id(1), None, 100)
            .unwrap()
            .chunks
            .len(),
        4
    );
}

#[test]
fn consent_quota_and_invalid_envelopes_leave_no_blobs() {
    let f = Fixture::new();
    let engine = f.open();
    engine.create_session(session(scope(), false)).unwrap();
    assert!(matches!(
        engine.append_replay(&scope(), &id(1), &batch(10, 0, true, 0), 200),
        Err(StoreError::Invalid(_))
    ));
    assert!(f.files().is_empty());
    let mut other = scope();
    other.project = "consenting".into();
    engine.create_session(session(other.clone(), true)).unwrap();
    drop(engine);
    let limited = Engine::open(
        &f.data,
        Limits {
            max_project_bytes: 1800,
            ..Limits::default()
        },
        &f.storage,
    )
    .unwrap();
    assert!(matches!(
        limited.append_replay(&other, &id(1), &batch(10, 0, true, 0), 200),
        Err(StoreError::Quota)
    ));
    assert!(f.files().is_empty());
    drop(limited);
    let engine = f.open();
    assert!(
        !engine
            .append_replay(&other, &id(1), &batch(10, 0, true, 0), 200)
            .unwrap()
            .duplicate
    );
    let invalid = [batch(12, 0, false, 0), batch(13, 5, true, 5)];
    for mut b in invalid {
        b.stream_id = id(99);
        assert!(engine.append_replay(&other, &id(1), &b, 200).is_err());
    }
    let mut b = batch(14, 1, false, 0);
    b.events[0]["extra"] = json!(true);
    assert!(b.validate().is_err());
    let mut b = batch(15, 1, false, 0);
    b.events[0]["type"] = json!(6);
    assert!(b.validate().is_err());
    let mut b = batch(16, 0, true, 0);
    b.events[0]["data"] = json!({});
    assert!(b.validate().is_err());
    let mut b = batch(17, u64::MAX, true, u64::MAX);
    assert!(b.validate().is_err());
    b.first_sequence = 0;
    b.checkpoint_sequence = 0;
    let mut nested = json!(null);
    for _ in 0..50 {
        nested = json!([nested]);
    }
    b.events[0]["data"]["node"] = nested;
    assert!(b.validate().is_err());
    assert_eq!(f.files().len(), 1);
}

#[test]
fn deletion_removes_blobs_and_old_metadata_cannot_resurrect_replay() {
    let f = Fixture::new();
    let engine = f.open();
    engine.create_session(session(scope(), true)).unwrap();
    let receipt = engine
        .append_replay(&scope(), &id(1), &batch(10, 0, true, 0), 200)
        .unwrap();
    let backup = f.dir.path().join("before.redb");
    drop(engine);
    fs::copy(f.data.join("metadata.redb"), &backup).unwrap();
    let engine = f.open();
    engine.erase(&scope(), &id(1), 250).unwrap();
    assert!(f.files().is_empty());
    assert!(matches!(
        engine.replay_chunk(&scope(), &id(1), &receipt.chunk.blob_id),
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        engine.append_replay(&scope(), &id(1), &batch(11, 1, false, 0), 260),
        Err(StoreError::NotFound)
    ));
    drop(engine);
    fs::copy(&backup, f.data.join("metadata.redb")).unwrap();
    let restored = f.open();
    assert!(matches!(
        restored.replay_chunks(&scope(), &id(1), None, 10),
        Err(StoreError::NotFound)
    ));
    assert!(f.files().is_empty());
}

#[test]
fn recovery_collects_uncommitted_blobs_and_rejects_missing_or_corrupt_committed_data() {
    let f = Fixture::new();
    let engine = f.open();
    engine.create_session(session(scope(), true)).unwrap();
    let receipt = engine
        .append_replay(&scope(), &id(1), &batch(10, 0, true, 0), 200)
        .unwrap();
    drop(engine);
    let blob = f
        .data
        .join("replay")
        .join(format!("{}.gz", receipt.chunk.blob_id));
    let original = fs::read(&blob).unwrap();
    // Crash between publication and unlink: the temporary alias is removed before link validation.
    fs::hard_link(
        &blob,
        f.data
            .join("replay")
            .join(format!("{}.tmp", receipt.chunk.blob_id)),
    )
    .unwrap();
    fs::write(
        f.data.join("replay").join(format!("{}.gz", id(98))),
        b"orphan",
    )
    .unwrap();
    fs::write(
        f.data.join("replay").join(format!("{}.tmp", id(99))),
        b"partial",
    )
    .unwrap();
    drop(f.open());
    assert_eq!(f.files().len(), 1);
    let mut corrupt = original.clone();
    corrupt[0] ^= 1;
    fs::write(&blob, corrupt).unwrap();
    assert!(Engine::open(&f.data, Limits::default(), &f.storage).is_err());
    fs::write(&blob, &original).unwrap();
    drop(f.open());
    fs::remove_file(&blob).unwrap();
    assert!(Engine::open(&f.data, Limits::default(), &f.storage).is_err());
}

#[cfg(unix)]
#[test]
fn blob_paths_reject_symlinks_links_and_loose_permissions() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let f = Fixture::new();
    let engine = f.open();
    engine.create_session(session(scope(), true)).unwrap();
    let receipt = engine
        .append_replay(&scope(), &id(1), &batch(10, 0, true, 0), 200)
        .unwrap();
    let blob = f.files().pop().unwrap();
    assert_eq!(
        fs::metadata(&blob).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(f.data.join("replay"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let external = f.dir.path().join("external");
    fs::hard_link(&blob, &external).unwrap();
    assert!(
        engine
            .replay_chunk(&scope(), &id(1), &receipt.chunk.blob_id)
            .is_err()
    );
    fs::remove_file(&external).unwrap();
    fs::set_permissions(&blob, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        engine
            .replay_chunk(&scope(), &id(1), &receipt.chunk.blob_id)
            .is_err()
    );
    fs::set_permissions(&blob, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(&blob, &external).unwrap();
    symlink(&external, &blob).unwrap();
    assert!(
        engine
            .replay_chunk(&scope(), &id(1), &receipt.chunk.blob_id)
            .is_err()
    );
    assert!(
        engine
            .replay_chunk(&scope(), &id(1), "../external")
            .is_err()
    );
}
