//! An online snapshot of a journal reopens with exactly what was written
//! when it began, while the journal goes on appending and checkpointing.

use std::{fs, path::Path};

use artemis_storage::{Journal, Options, SnapshotBlock, Source, snapshot};

fn replay(root: &Path) -> Vec<(bool, Vec<u8>)> {
    let mut records = Vec::new();
    Journal::open(root.to_path_buf(), "logs", Options::default(), |record| {
        records.push((
            matches!(record.source, Source::Wal { .. }),
            record.payload.to_vec(),
        ));
        Ok(())
    })
    .unwrap();
    records
}

fn restore(snapshot: &Path, to: &Path) {
    fs::create_dir(to).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(to, fs::Permissions::from_mode(0o700)).unwrap();
    }
    for entry in fs::read_dir(snapshot).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name() != snapshot::MANIFEST {
            fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
}

#[test]
fn a_journal_snapshot_holds_what_was_written_when_it_began() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("data");
    let mut journal = Journal::open(root.clone(), "logs", Options::default(), |_| Ok(())).unwrap();
    journal.append(b"one").unwrap();
    journal
        .checkpoint(&[SnapshotBlock {
            partition: 0,
            payload: b"checkpointed".to_vec(),
        }])
        .unwrap();
    journal.append(b"two").unwrap();
    journal.append(b"three").unwrap();

    let mut taken = snapshot::Snapshot::begin(&root, "logs").unwrap();
    journal.snapshot(&mut taken, "").unwrap();
    // The store goes on before the snapshot is finished: more appends, and a
    // checkpoint that replaces the WAL and deletes the old segment.
    journal.append(b"four").unwrap();
    journal
        .checkpoint(&[SnapshotBlock {
            partition: 0,
            payload: b"later".to_vec(),
        }])
        .unwrap();
    journal.append(b"five").unwrap();
    let manifest = taken.finish().unwrap();
    drop(journal);

    let restored = dir.path().join("restored");
    restore(
        &root.join(snapshot::DIRECTORY).join(&manifest.name),
        &restored,
    );
    let records = replay(&restored);
    assert_eq!(
        records,
        [
            (false, b"checkpointed".to_vec()),
            (true, b"two".to_vec()),
            (true, b"three".to_vec()),
        ]
    );
    // The live journal is untouched by the snapshot.
    let live: Vec<_> = replay(&root)
        .into_iter()
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(live, [b"later".to_vec(), b"five".to_vec()]);
}
