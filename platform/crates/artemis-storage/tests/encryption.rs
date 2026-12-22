//! A journal and its blocks as encryption is turned on over data written
//! without it. Keys are read once per process, so each step runs this test
//! binary again with its own environment.

use std::{collections::BTreeMap, fs, path::Path, process::Command};

use artemis_storage::{
    Journal, Options, SnapshotBlock, StorageError,
    block::{Block, BlockWriter},
};

const STEP: &str = "ARTEMIS_TEST_STEP";
const OLD: &str = "11112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const NEW: &str = "22112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

fn open(root: &Path) -> Result<(Journal, Vec<String>), StorageError> {
    let mut seen = Vec::new();
    let journal = Journal::open(root.join("journal"), "test", Options::default(), |row| {
        seen.push(String::from_utf8(row.payload.to_vec()).unwrap());
        Ok(())
    })?;
    Ok((journal, seen))
}

fn step(root: &Path, name: &str) {
    match name {
        "append" => {
            let (mut journal, seen) = open(root).unwrap();
            let next = format!("customer record {}", seen.len());
            journal.append(next.as_bytes()).unwrap();
            let name = format!("{}.blk", seen.len());
            let mut block = BlockWriter::create(&root.join("blocks"), &name, 3).unwrap();
            block.add(b"key", (1, 2), 1, next.as_bytes()).unwrap();
            block.finish(&BTreeMap::new(), b"customer meta").unwrap();
        }
        "checkpoint" => {
            let (mut journal, seen) = open(root).unwrap();
            let blocks: Vec<_> = seen
                .into_iter()
                .map(|payload| SnapshotBlock {
                    partition: 0,
                    payload: payload.into_bytes(),
                })
                .collect();
            journal.checkpoint(&blocks).unwrap();
        }
        "read" => {
            let (_, seen) = open(root).unwrap();
            assert_eq!(
                seen.len(),
                fs::read_dir(root.join("blocks")).unwrap().count()
            );
            for (index, payload) in seen.iter().enumerate() {
                assert_eq!(*payload, format!("customer record {index}"));
                let block = Block::open(&root.join(format!("blocks/{index}.blk"))).unwrap();
                assert_eq!(block.read(0).unwrap(), payload.as_bytes());
                assert_eq!(block.meta(), b"customer meta");
            }
        }
        "refused" => {
            let before = fs::read(root.join("journal/wal.log")).unwrap();
            assert!(open(root).is_err());
            assert_eq!(fs::read(root.join("journal/wal.log")).unwrap(), before);
        }
        other => panic!("unknown step {other}"),
    }
}

#[test]
fn child() {
    if let Ok(name) = std::env::var(STEP) {
        step(
            Path::new(&std::env::var("ARTEMIS_TEST_ROOT").unwrap()),
            &name,
        );
    }
}

fn run(root: &Path, keys: &[&str], name: &str) {
    let file = root.join("keys");
    fs::write(&file, keys.join("\n")).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "child"])
        .env(STEP, name)
        .env("ARTEMIS_TEST_ROOT", root)
        .env_remove(artemis_vault::KEY_FILE);
    if !keys.is_empty() {
        command.env(artemis_vault::KEY_FILE, &file);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn shows(path: &Path) -> bool {
    fs::read(path)
        .unwrap()
        .windows(8)
        .any(|window| window == b"customer")
}

#[test]
fn turning_encryption_on_keeps_old_data_and_seals_new() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let wal = root.join("journal/wal.log");
    run(root, &[], "append");
    run(root, &[], "append");
    assert!(shows(&wal) && shows(&root.join("blocks/0.blk")));

    // The same log goes on with sealed frames after the plain ones.
    run(root, &[OLD], "append");
    run(root, &[OLD], "read");
    assert!(!shows(&root.join("blocks/2.blk")));
    // Without the key, or with another, nothing is read or changed.
    run(root, &[], "refused");
    run(root, &[NEW], "refused");

    // A checkpoint replaces what was plain in the log.
    run(root, &[OLD], "checkpoint");
    run(root, &[OLD], "append");
    for entry in fs::read_dir(root.join("journal")).unwrap() {
        assert!(!shows(&entry.unwrap().path()));
    }

    // A new key goes above the old one, which the old files still need.
    run(root, &[NEW, OLD], "append");
    run(root, &[NEW, OLD], "read");
    run(root, &[NEW], "refused");
    run(root, &[NEW, OLD], "checkpoint");
    run(root, &[NEW, OLD], "read");
}
