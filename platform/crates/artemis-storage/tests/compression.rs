use artemis_storage::{Compression, Journal, Options, SnapshotBlock, Source, StorageError};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn manifest(root: &Path) -> Value {
    serde_json::from_slice(&fs::read(root.join("manifest.json")).unwrap()).unwrap()
}
fn compressed(payload: &[u8]) -> (tempfile::TempDir, PathBuf, Options) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("data");
    let options = Options {
        compression: Compression::Zstd,
        ..Options::default()
    };
    let mut journal = Journal::open(root.clone(), "metrics", options, |_| Ok(())).unwrap();
    journal.append(payload).unwrap();
    journal
        .checkpoint(&[SnapshotBlock {
            partition: -1,
            payload: payload.to_vec(),
        }])
        .unwrap();
    drop(journal);
    (directory, root, options)
}
fn rewrite(root: &Path, change: impl FnOnce(&mut Vec<u8>, &mut Value)) {
    let mut manifest = manifest(root);
    let path = root.join(manifest["segments"][0]["filename"].as_str().unwrap());
    let mut bytes = fs::read(&path).unwrap();
    assert_eq!(&bytes[..8], b"ARTSEG02");
    change(&mut bytes, &mut manifest);
    let length = bytes.len() - 56;
    manifest["segments"][0]["encoded_bytes"] = Value::from(length);
    bytes[44..48].copy_from_slice(&(length as u32).to_le_bytes());
    let mut crc = crc32fast::Hasher::new();
    crc.update(&bytes[..52]);
    crc.update(&bytes[56..]);
    bytes[52..56].copy_from_slice(&crc.finalize().to_le_bytes());
    fs::write(path, bytes).unwrap();
    fs::write(
        root.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
}

#[test]
fn raw_v1_migrates_to_compressed_v2_and_recovers_old_wal_rotation_without_duplicates() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("data");
    let payload = vec![b'x'; 65_536];
    let mut journal =
        Journal::open(root.clone(), "metrics", Options::default(), |_| Ok(())).unwrap();
    journal.append(&payload).unwrap();
    journal
        .checkpoint(&[SnapshotBlock {
            partition: -1,
            payload: payload.clone(),
        }])
        .unwrap();
    drop(journal);
    assert_eq!(manifest(&root)["version"], 1);
    let mut loaded = Vec::new();
    let options = Options {
        compression: Compression::Zstd,
        ..Options::default()
    };
    let mut journal = Journal::open(root.clone(), "metrics", options, |record| {
        loaded.push(record.payload.to_vec());
        Ok(())
    })
    .unwrap();
    assert_eq!(loaded, vec![payload.clone()]);
    journal.append(b"delta").unwrap();
    let old_wal = fs::read(root.join("wal.log")).unwrap();
    let mut complete = payload.clone();
    complete.extend_from_slice(b"delta");
    journal
        .checkpoint(&[SnapshotBlock {
            partition: -1,
            payload: complete.clone(),
        }])
        .unwrap();
    drop(journal);
    let state = manifest(&root);
    assert_eq!(state["version"], 2);
    let encoded = state["segments"][0]["encoded_bytes"].as_u64().unwrap();
    assert!(encoded < 100);
    fs::write(root.join("wal.log"), old_wal).unwrap();
    let mut replayed = Vec::new();
    let mut journal = Journal::open(root.clone(), "metrics", Options::default(), |record| {
        assert!(matches!(
            record.source,
            Source::Snapshot { partition: -1, .. }
        ));
        replayed.push(record.payload.to_vec());
        Ok(())
    })
    .unwrap();
    assert_eq!(replayed, vec![complete.clone()]);
    assert_eq!(journal.append(b"post").unwrap(), 3);
    drop(journal);
    let mut records = Vec::new();
    let _journal = Journal::open(root, "metrics", Options::default(), |record| {
        records.push(record.payload.to_vec());
        Ok(())
    })
    .unwrap();
    assert_eq!(records, vec![complete, b"post".to_vec()]);
}

#[test]
fn small_or_incompressible_blocks_fall_back_to_raw_without_changing_payloads() {
    let mut entropy = vec![0; 8192];
    let mut state = 12345u64;
    for byte in &mut entropy {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *byte = state as u8;
    }
    for payload in [vec![], b"small".to_vec(), entropy] {
        let (_directory, root, _) = compressed(&payload);
        let state = manifest(&root);
        assert_eq!(state["version"], 2);
        assert!(state["segments"][0].get("encoded_bytes").is_none());
        let bytes =
            fs::read(root.join(state["segments"][0]["filename"].as_str().unwrap())).unwrap();
        assert_eq!(&bytes[..8], b"ARTSEG01");
        assert_eq!(bytes.len(), payload.len() + 48);
        let mut actual = Vec::new();
        let _journal = Journal::open(root, "metrics", Options::default(), |record| {
            actual.push(record.payload.to_vec());
            Ok(())
        })
        .unwrap();
        assert_eq!(actual, vec![payload]);
    }
}

#[test]
fn compressed_checksums_and_unknown_codec_flags_fail_closed() {
    for case in 0..4 {
        let (_directory, root, options) = compressed(&vec![b'a'; 65_536]);
        if case < 2 {
            rewrite(&root, |bytes, _| bytes[48 + case] = 2);
        } else {
            let state = manifest(&root);
            let path = root.join(state["segments"][0]["filename"].as_str().unwrap());
            let mut bytes = fs::read(&path).unwrap();
            let index = if case == 2 { 40 } else { bytes.len() - 1 };
            bytes[index] ^= 1;
            fs::write(path, bytes).unwrap();
        }
        let wal = fs::read(root.join("wal.log")).unwrap();
        assert!(matches!(
            Journal::open(root.clone(), "metrics", options, |_| Ok(())),
            Err(StorageError::Corrupt(_))
        ));
        assert_eq!(fs::read(root.join("wal.log")).unwrap(), wal);
    }
}

#[test]
fn decoded_length_and_decoder_window_are_bounded_even_with_valid_outer_checksum() {
    for case in 0..3 {
        let (_directory, root, options) = compressed(&vec![b'a'; 65_536]);
        rewrite(&root, |bytes, manifest| {
            if case < 2 {
                let length = if case == 0 { 32_768u32 } else { 65_537u32 };
                bytes[40..44].copy_from_slice(&length.to_le_bytes());
                manifest["segments"][0]["payload_bytes"] = Value::from(length);
            } else {
                assert_eq!(&bytes[56..60], &[0x28, 0xb5, 0x2f, 0xfd]);
                assert_eq!(bytes[60] & 0x20, 0);
                bytes[61] = 0x70; // Advertise a 16 MiB window; the reader permits at most 8 MiB.
            }
        });
        assert!(matches!(
            Journal::open(root, "metrics", options, |_| Ok(())),
            Err(StorageError::Corrupt(_))
        ));
    }
}

#[test]
fn truncated_frames_and_manifest_size_budget_cannot_trigger_unbounded_decode() {
    for case in 0..2 {
        let (_directory, root, options) = compressed(&vec![b'a'; 65_536]);
        if case == 0 {
            rewrite(&root, |bytes, _| {
                bytes.pop();
            });
        } else {
            let mut state = manifest(&root);
            state["segments"][0]["payload_bytes"] = Value::from(options.max_segment_bytes + 1);
            fs::write(
                root.join("manifest.json"),
                serde_json::to_vec(&state).unwrap(),
            )
            .unwrap();
        }
        assert!(Journal::open(root, "metrics", options, |_| Ok(())).is_err());
    }
}
