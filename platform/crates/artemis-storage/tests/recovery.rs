use std::{
    fs::{self, OpenOptions},
    io::{Seek, SeekFrom, Write},
};

use artemis_storage::{Journal, Options, SnapshotBlock, Source, StorageError};
use proptest::prelude::*;

fn private_tempdir() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    directory
}

#[test]
fn fresh_data_directories_are_created_private_without_relaxing_existing_permissions() {
    let directory = private_tempdir();
    let root = directory.path().join("parent").join("metrics");
    let journal = open(&root);
    drop(journal);
    let _journal = open(&root);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let public = directory.path().join("public");
        fs::create_dir(&public).unwrap();
        fs::set_permissions(&public, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Journal::open(public.clone(), "metrics", Options::default(), |_| Ok(())).is_err());
        assert_eq!(
            fs::metadata(public).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
}

fn open(path: &std::path::Path) -> Journal {
    Journal::open(path.into(), "metrics", Options::default(), |_| Ok(())).unwrap()
}

#[test]
fn durable_append_replays_in_order_and_excludes_concurrent_writers() {
    let directory = private_tempdir();
    let mut journal = open(directory.path());
    assert_eq!(journal.append(b"first").unwrap(), 1);
    assert_eq!(journal.append(b"second").unwrap(), 2);
    assert!(matches!(
        Journal::open(
            directory.path().into(),
            "metrics",
            Options::default(),
            |_| Ok(())
        ),
        Err(StorageError::Locked)
    ));
    drop(journal);
    let mut records = Vec::new();
    let journal = Journal::open(
        directory.path().into(),
        "metrics",
        Options::default(),
        |record| {
            records.push((record.source, record.payload.to_vec()));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        records,
        vec![
            (Source::Wal { sequence: 1 }, b"first".to_vec()),
            (Source::Wal { sequence: 2 }, b"second".to_vec())
        ]
    );
    assert_eq!(journal.sequence(), 2);
}

#[test]
fn unacknowledged_short_header_and_payload_tails_are_repaired_only_at_eof() {
    for payload_tail in [false, true] {
        let directory = private_tempdir();
        let mut journal = open(directory.path());
        journal.append(b"acknowledged").unwrap();
        let good = journal.wal_bytes();
        drop(journal);
        let mut file = OpenOptions::new()
            .append(true)
            .open(directory.path().join("wal.log"))
            .unwrap();
        if payload_tail {
            // A valid next-frame header followed by only part of its payload
            // models a writer killed before completing/fsyncing that request.
            let payload = b"unacknowledged data";
            let mut header = Vec::new();
            header.extend_from_slice(&2_u64.to_le_bytes());
            header.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            header.extend_from_slice(&crc32fast::hash(&header).to_le_bytes());
            header.extend_from_slice(&crc32fast::hash(payload).to_le_bytes());
            file.write_all(&header).unwrap();
            file.write_all(&payload[..3]).unwrap();
        } else {
            file.write_all(b"partial").unwrap();
        }
        drop(file);
        let mut records = Vec::new();
        let mut journal = Journal::open(
            directory.path().into(),
            "metrics",
            Options::default(),
            |record| {
                records.push(record.payload.to_vec());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(records, vec![b"acknowledged".to_vec()]);
        assert_eq!(journal.wal_bytes(), good);
        assert_eq!(journal.append(b"after recovery").unwrap(), 2);
    }
}

#[test]
fn complete_corrupt_header_or_payload_is_never_silently_discarded() {
    for offset in [32 + 8, 32 + 20] {
        let directory = private_tempdir();
        let mut journal = open(directory.path());
        journal.append(b"acknowledged").unwrap();
        let length = journal.wal_bytes();
        drop(journal);
        let mut file = OpenOptions::new()
            .write(true)
            .open(directory.path().join("wal.log"))
            .unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&[255]).unwrap();
        drop(file);
        assert!(matches!(
            Journal::open(
                directory.path().into(),
                "metrics",
                Options::default(),
                |_| Ok(())
            ),
            Err(StorageError::Corrupt(_))
        ));
        assert_eq!(
            fs::metadata(directory.path().join("wal.log"))
                .unwrap()
                .len(),
            length
        );
    }
}

#[test]
fn snapshot_recovery_loads_partitions_then_only_new_wal_records() {
    let directory = private_tempdir();
    let mut journal = open(directory.path());
    journal.append(b"old one").unwrap();
    journal.append(b"old two").unwrap();
    journal
        .checkpoint(&[
            SnapshotBlock {
                partition: -1,
                payload: b"older partition".to_vec(),
            },
            SnapshotBlock {
                partition: 5,
                payload: b"newer partition".to_vec(),
            },
        ])
        .unwrap();
    assert_eq!(journal.wal_bytes(), 32);
    assert_eq!(journal.segment_count(), 2);
    assert_eq!(journal.append(b"new delta").unwrap(), 3);
    drop(journal);
    let mut records = Vec::new();
    let journal = Journal::open(
        directory.path().into(),
        "metrics",
        Options::default(),
        |record| {
            records.push((record.source, record.payload.to_vec()));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        records,
        vec![
            (
                Source::Snapshot {
                    through_sequence: 2,
                    partition: -1
                },
                b"older partition".to_vec()
            ),
            (
                Source::Snapshot {
                    through_sequence: 2,
                    partition: 5
                },
                b"newer partition".to_vec()
            ),
            (Source::Wal { sequence: 3 }, b"new delta".to_vec())
        ]
    );
    assert_eq!(journal.sequence(), 3);
}

#[test]
fn crash_between_manifest_publish_and_wal_rotation_rebases_without_duplicates() {
    let directory = private_tempdir();
    let mut journal = open(directory.path());
    journal.append(b"old one").unwrap();
    journal.append(b"old two").unwrap();
    let stale_wal = fs::read(directory.path().join("wal.log")).unwrap();
    journal
        .checkpoint(&[SnapshotBlock {
            partition: 1,
            payload: b"complete state".to_vec(),
        }])
        .unwrap();
    drop(journal);
    fs::write(directory.path().join("wal.log"), stale_wal).unwrap();
    let mut records = Vec::new();
    let mut journal = Journal::open(
        directory.path().into(),
        "metrics",
        Options::default(),
        |record| {
            records.push(record.payload.to_vec());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(records, vec![b"complete state".to_vec()]);
    assert_eq!(journal.wal_bytes(), 32);
    assert_eq!(journal.append(b"next").unwrap(), 3);
    drop(journal);
    let mut records = Vec::new();
    let _journal = Journal::open(
        directory.path().into(),
        "metrics",
        Options::default(),
        |record| {
            records.push(record.payload.to_vec());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(records, vec![b"complete state".to_vec(), b"next".to_vec()]);
}

#[test]
fn repeated_checkpoint_without_new_writes_uses_a_new_generation_and_cleans_only_owned_orphans() {
    let directory = private_tempdir();
    let mut journal = open(directory.path());
    journal.append(b"old").unwrap();
    journal
        .checkpoint(&[SnapshotBlock {
            partition: 1,
            payload: b"old snapshot".to_vec(),
        }])
        .unwrap();
    fs::write(directory.path().join("segment-user-file.seg"), b"unrelated").unwrap();
    journal
        .checkpoint(&[SnapshotBlock {
            partition: 1,
            payload: b"retained state".to_vec(),
        }])
        .unwrap();
    assert_eq!(
        fs::read(directory.path().join("segment-user-file.seg")).unwrap(),
        b"unrelated"
    );
    assert!(
        !directory
            .path()
            .join("segment-00000000000000000001-000000.seg")
            .exists()
    );
    assert!(
        directory
            .path()
            .join("segment-00000000000000000002-000000.seg")
            .exists()
    );
    drop(journal);
    let mut records = Vec::new();
    let _journal = Journal::open(
        directory.path().into(),
        "metrics",
        Options::default(),
        |record| {
            records.push(record.payload.to_vec());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(records, vec![b"retained state".to_vec()]);
}

#[test]
fn snapshot_corruption_missing_wal_wrong_kind_and_application_rejection_fail_closed() {
    let directory = private_tempdir();
    let mut journal = open(directory.path());
    journal.append(b"data").unwrap();
    journal
        .checkpoint(&[SnapshotBlock {
            partition: 1,
            payload: b"snapshot data".to_vec(),
        }])
        .unwrap();
    drop(journal);
    assert!(matches!(
        Journal::open(directory.path().into(), "logs", Options::default(), |_| Ok(
            ()
        )),
        Err(StorageError::WrongKind)
    ));
    assert!(
        Journal::open(
            directory.path().into(),
            "metrics",
            Options::default(),
            |_| Err(StorageError::Corrupt("application encoding rejected"))
        )
        .is_err()
    );
    let mut file = OpenOptions::new()
        .write(true)
        .open(
            directory
                .path()
                .join("segment-00000000000000000001-000000.seg"),
        )
        .unwrap();
    file.seek(SeekFrom::Start(48)).unwrap();
    file.write_all(b"X").unwrap();
    drop(file);
    assert!(matches!(
        Journal::open(
            directory.path().into(),
            "metrics",
            Options::default(),
            |_| Ok(())
        ),
        Err(StorageError::Corrupt(_))
    ));
    let other = private_tempdir();
    let mut journal = open(other.path());
    journal.append(b"ack").unwrap();
    drop(journal);
    fs::remove_file(other.path().join("wal.log")).unwrap();
    assert!(
        Journal::open(other.path().into(), "metrics", Options::default(), |_| Ok(
            ()
        ))
        .is_err()
    );
}

#[test]
fn wal_capacity_rejects_without_mutation_and_checkpoint_releases_capacity() {
    let directory = private_tempdir();
    let options = Options {
        max_record_bytes: 128,
        max_wal_bytes: 180,
        max_segment_bytes: 128,
        ..Default::default()
    };
    let mut journal =
        Journal::open(directory.path().into(), "metrics", options, |_| Ok(())).unwrap();
    journal.append(&[1; 128]).unwrap();
    assert!(journal.needs_checkpoint(1));
    assert!(journal.needs_checkpoint(usize::MAX));
    assert!(matches!(journal.append(&[2]), Err(StorageError::Limit(_))));
    assert!(!journal.is_poisoned());
    assert_eq!(journal.sequence(), 1);
    journal
        .checkpoint(&[SnapshotBlock {
            partition: 0,
            payload: vec![1; 128],
        }])
        .unwrap();
    assert_eq!(journal.append(&[2]).unwrap(), 2);
}

#[test]
fn wal_batch_checks_the_whole_budget_and_replays_individual_frames() {
    let directory = private_tempdir();
    let options = Options {
        max_record_bytes: 64,
        max_wal_bytes: 116,
        ..Default::default()
    };
    let root = directory.path().to_path_buf();
    let mut journal = Journal::open(root.clone(), "metrics", options, |_| Ok(())).unwrap();
    assert!(journal.needs_checkpoint_batch(&[&[0; 50], &[0; 1]]));
    assert!(matches!(
        journal.append_batch(&[&[0; 50], &[0; 1]]),
        Err(StorageError::Limit(_))
    ));
    assert_eq!(journal.sequence(), 0);
    assert_eq!(journal.wal_bytes(), 32);
    assert_eq!(journal.append_batch(&[b"first", b"second"]).unwrap(), 2);
    drop(journal);

    let mut replayed = Vec::new();
    let journal = Journal::open(root, "metrics", options, |row| {
        replayed.push((row.source, row.payload.to_vec()));
        Ok(())
    })
    .unwrap();
    assert_eq!(journal.sequence(), 2);
    assert_eq!(
        replayed,
        [
            (Source::Wal { sequence: 1 }, b"first".to_vec()),
            (Source::Wal { sequence: 2 }, b"second".to_vec()),
        ]
    );
}

#[test]
fn unowned_directory_and_foreign_database_wal_are_not_accepted() {
    let directory = private_tempdir();
    fs::write(directory.path().join("important.txt"), b"user data").unwrap();
    assert!(
        Journal::open(
            directory.path().into(),
            "metrics",
            Options::default(),
            |_| Ok(())
        )
        .is_err()
    );
    assert_eq!(
        fs::read(directory.path().join("important.txt")).unwrap(),
        b"user data"
    );
    let a = private_tempdir();
    let b = private_tempdir();
    let mut first = open(a.path());
    first.append(b"a").unwrap();
    let mut second = open(b.path());
    second.append(b"b").unwrap();
    drop(first);
    drop(second);
    fs::copy(a.path().join("wal.log"), b.path().join("wal.log")).unwrap();
    assert!(matches!(
        Journal::open(b.path().into(), "metrics", Options::default(), |_| Ok(())),
        Err(StorageError::Corrupt(_))
    ));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]
    #[test]
    fn arbitrary_committed_bytes_survive_reopen_and_checkpoint(payloads in prop::collection::vec(prop::collection::vec(any::<u8>(),0..1024),0..12)) {
        let directory=private_tempdir();let mut journal=open(directory.path());
        for payload in &payloads {journal.append(payload).unwrap();}drop(journal);
        let mut recovered=Vec::new();let mut journal=Journal::open(directory.path().into(),"metrics",Options::default(),|record|{recovered.push(record.payload.to_vec());Ok(())}).unwrap();
        prop_assert_eq!(&recovered,&payloads);
        let blocks:Vec<_>=payloads.iter().enumerate().map(|(i,payload)|SnapshotBlock{partition:i as i64,payload:payload.clone()}).collect();journal.checkpoint(&blocks).unwrap();drop(journal);
        let mut recovered=Vec::new();let journal=Journal::open(directory.path().into(),"metrics",Options::default(),|record|{recovered.push(record.payload.to_vec());Ok(())}).unwrap();
        prop_assert_eq!(&recovered,&payloads);prop_assert_eq!(journal.sequence(),payloads.len() as u64);
    }
}

#[test]
fn group_commit_syncs_unsynced_frames_across_threads_and_a_checkpoint() {
    let directory = private_tempdir();
    let mut journal = open(directory.path());
    let syncer = journal.syncer();
    assert_eq!(journal.append_unsynced(b"one").unwrap(), 1);
    assert_eq!(journal.append_unsynced(b"two").unwrap(), 2);
    // Callers sync concurrently; each returns once its frame is durable.
    std::thread::scope(|scope| {
        for sequence in [1, 2, 2, 1] {
            let syncer = syncer.clone();
            scope.spawn(move || syncer.sync_through(sequence).unwrap());
        }
    });
    journal.checkpoint(&[]).unwrap();
    // A frame written to the rotated WAL syncs through the swapped file.
    assert_eq!(journal.append_unsynced(b"three").unwrap(), 3);
    syncer.sync_through(3).unwrap();
    // A sequence already durable answers without another fsync.
    syncer.sync_through(1).unwrap();
    assert!(!journal.is_poisoned());
    drop(journal);
    let mut records = Vec::new();
    Journal::open(
        directory.path().into(),
        "metrics",
        Options::default(),
        |record| {
            records.push(record.payload.to_vec());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(records, vec![b"three".to_vec()]);
}
