use artemis_rum::{
    model::{Consent, Platform, Scope, SessionStart, SessionView},
    symbols::{
        ArtifactBinding, MappingMatch, SymbolError, SymbolFrame, SymbolFrameSet, SymbolLimits,
        SymbolLookup, SymbolStore, UnresolvedReason,
    },
};
use serde_json::{Value, json};

fn scope() -> Scope {
    Scope {
        tenant: "tenant".into(),
        project: "project".into(),
    }
}
fn binding() -> ArtifactBinding {
    ArtifactBinding {
        platform: Platform::Web,
        application: "checkout".into(),
        release: "1.2".into(),
        build_id: "abc123".into(),
        artifact_id: "bundle-debug-id".into(),
        architecture: None,
    }
}
fn map(mappings: &str) -> Vec<u8> {
    serde_json::to_vec(
        &json!({"version":3,"sources":["src/app.ts"],"names":["run"],"mappings":mappings}),
    )
    .unwrap()
}
fn open(dir: &tempfile::TempDir, limits: SymbolLimits) -> SymbolStore {
    SymbolStore::open(&dir.path().join("symbols"), limits).unwrap()
}
fn unresolved(value: SymbolLookup, expected: UnresolvedReason) {
    assert_eq!(value, SymbolLookup::Unresolved { reason: expected });
}

#[test]
fn official_tc39_mapping_oracle_is_offline_and_zero_based() {
    let oracle: Value =
        serde_json::from_str(include_str!("fixtures/symbols/tc39-oracle.json")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir, SymbolLimits::default());
    for case in oracle["tests"].as_array().unwrap() {
        let mut id = binding();
        id.artifact_id = case["name"].as_str().unwrap().into();
        store
            .upload(&scope(), &id, &serde_json::to_vec(&case["map"]).unwrap())
            .unwrap();
        for check in case["checks"].as_array().unwrap() {
            let actual = store
                .lookup(
                    &scope(),
                    &id,
                    check["generatedLine"].as_u64().unwrap() as u32,
                    check["generatedColumn"].as_u64().unwrap() as u32,
                )
                .unwrap();
            if check["originalSource"].is_null() {
                unresolved(actual, UnresolvedReason::UnmappedSegment);
            } else if let SymbolLookup::Resolved {
                source_label,
                original_line,
                original_column,
                name,
                mapping_match,
                ..
            } = actual
            {
                assert_eq!(
                    source_label,
                    check["originalSource"].as_str().unwrap(),
                    "{}",
                    case["name"]
                );
                assert_eq!(
                    original_line as u64,
                    check["originalLine"].as_u64().unwrap()
                );
                assert_eq!(
                    original_column as u64,
                    check["originalColumn"].as_u64().unwrap()
                );
                assert_eq!(name.as_deref(), check["mappedName"].as_str());
                assert_eq!(mapping_match, MappingMatch::Exact);
            } else {
                panic!("oracle mapping unresolved: {}", case["name"]);
            }
        }
    }
}

#[test]
fn immutable_identity_dedup_reopen_and_all_scope_dimensions() {
    let dir = tempfile::tempdir().unwrap();
    let id = binding();
    let body = map("AAAAA");
    let sha;
    {
        let store = open(&dir, SymbolLimits::default());
        let first = store.upload(&scope(), &id, &body).unwrap();
        assert!(!first.duplicate);
        sha = first.artifact.sha256;
        assert!(first.artifact.logical_bytes > body.len() as u64);
        let duplicate = store.upload(&scope(), &id, &body).unwrap();
        assert!(duplicate.duplicate);
        assert_eq!(duplicate.artifact.sha256, sha);
        assert!(matches!(
            store.upload(&scope(), &id, &map("AACA")),
            Err(SymbolError::Conflict)
        ));
        let mut variants = Vec::new();
        for dimension in 0..6 {
            let mut other = id.clone();
            match dimension {
                0 => other.application.push('x'),
                1 => other.release.push('x'),
                2 => other.build_id.push('x'),
                3 => other.artifact_id.push('x'),
                4 => other.platform = Platform::ReactNative,
                _ => other.architecture = Some("arm64".into()),
            }
            variants.push(other);
        }
        for other in variants {
            unresolved(
                store.lookup(&scope(), &other, 0, 0).unwrap(),
                UnresolvedReason::ArtifactMissing,
            );
            assert!(store.artifact(&scope(), &other).unwrap().is_none());
        }
        for other in [
            Scope {
                tenant: "other".into(),
                ..scope()
            },
            Scope {
                project: "other".into(),
                ..scope()
            },
        ] {
            unresolved(
                store.lookup(&other, &id, 0, 0).unwrap(),
                UnresolvedReason::ArtifactMissing,
            );
        }
    }
    let store = open(&dir, SymbolLimits::default());
    assert_eq!(store.artifact(&scope(), &id).unwrap().unwrap().sha256, sha);
    assert!(matches!(
        store.lookup(&scope(), &id, 0, 0).unwrap(),
        SymbolLookup::Resolved { name: Some(_), .. }
    ));
}

#[test]
fn lookup_gaps_unmapped_null_sources_and_no_linear_interpolation() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir, SymbolLimits::default());
    store
        .upload(&scope(), &binding(), &map("EACEA,G;;AAAA"))
        .unwrap();
    unresolved(
        store.lookup(&scope(), &binding(), 0, 0).unwrap(),
        UnresolvedReason::NoSegmentOnLine,
    );
    if let SymbolLookup::Resolved {
        original_line,
        original_column,
        mapping_match,
        ..
    } = store.lookup(&scope(), &binding(), 0, 3).unwrap()
    {
        assert_eq!((original_line, original_column), (1, 2));
        assert_eq!(mapping_match, MappingMatch::GreatestLowerBound);
    } else {
        panic!("expected preceding mapped segment");
    }
    unresolved(
        store.lookup(&scope(), &binding(), 0, 5).unwrap(),
        UnresolvedReason::UnmappedSegment,
    );
    unresolved(
        store.lookup(&scope(), &binding(), 0, 100).unwrap(),
        UnresolvedReason::UnmappedSegment,
    );
    unresolved(
        store.lookup(&scope(), &binding(), 1, 100).unwrap(),
        UnresolvedReason::NoSegmentOnLine,
    );
    unresolved(
        store.lookup(&scope(), &binding(), 3, 0).unwrap(),
        UnresolvedReason::NoSegmentOnLine,
    );
    let mut id = binding();
    id.artifact_id = "null-source".into();
    store
        .upload(
            &scope(),
            &id,
            br#"{"version":3,"sources":[null],"mappings":"AAAA"}"#,
        )
        .unwrap();
    unresolved(
        store.lookup(&scope(), &id, 0, 0).unwrap(),
        UnresolvedReason::SourceUnavailable,
    );
}

#[test]
fn malformed_maps_abort_every_index_row_and_do_not_consume_quota() {
    let dir = tempfile::tempdir().unwrap();
    let limits = SymbolLimits {
        max_artifacts_per_project: 1,
        max_artifacts: 1,
        ..SymbolLimits::default()
    };
    let store = open(&dir, limits);
    for mappings in [
        "g",
        "!",
        "=",
        "AAAA,",
        ",AAAA",
        "AA",
        "AAA",
        "AAAAAA",
        "AAAA,AAAA",
        "ACAA",
        "AAACD",
        "AADA",
        "AADAA",
        "B",
        "////////A",
        "ggggggE",
        "gggggggA",
    ] {
        assert!(
            store.upload(&scope(), &binding(), &map(mappings)).is_err(),
            "{mappings}"
        );
        assert!(store.artifact(&scope(), &binding()).unwrap().is_none());
    }
    assert!(
        !store
            .upload(&scope(), &binding(), &map("AAAA"))
            .unwrap()
            .duplicate
    );
}

#[test]
fn structural_and_configured_bounds_are_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let limits = SymbolLimits {
        max_upload_bytes: 512,
        max_sources: 1,
        max_names: 1,
        max_segments: 1,
        max_generated_lines: 2,
        max_coordinate: 10,
        ..SymbolLimits::default()
    };
    let store = open(&dir, limits);
    let cases = [
        json!({"version":2,"sources":[],"mappings":""}),
        json!({"version":3,"sources":[],"mappings":"","sections":[]}),
        json!({"version":3,"sources":["a","b"],"mappings":""}),
        json!({"version":3,"sources":[],"names":["a","b"],"mappings":""}),
        json!({"version":3,"sources":[],"mappings":"A,C"}),
        json!({"version":3,"sources":[],"mappings":";;"}),
        json!({"version":3,"sources":[],"mappings":"W"}),
        json!({"version":3,"sources":[],"names":["a\nb"],"mappings":""}),
    ];
    for case in cases {
        assert!(
            store
                .upload(&scope(), &binding(), &serde_json::to_vec(&case).unwrap())
                .is_err(),
            "{case}"
        );
    }
    assert!(store.upload(&scope(), &binding(), &[b' '; 513]).is_err());
    assert!(store.lookup(&scope(), &binding(), 2, 0).is_err());
    assert!(store.lookup(&scope(), &binding(), 0, 11).is_err());
    for platform in [Platform::Ios, Platform::Android, Platform::Flutter] {
        assert!(matches!(
            store.upload(
                &scope(),
                &ArtifactBinding {
                    platform,
                    ..binding()
                },
                &map("AAAA")
            ),
            Err(SymbolError::Unsupported)
        ));
    }
    assert!(
        SymbolStore::open(
            &dir.path().join("bad"),
            SymbolLimits {
                max_segments: 0,
                ..SymbolLimits::default()
            }
        )
        .is_err()
    );
}

#[test]
fn byte_quota_is_atomic_and_reopen_preserves_usage() {
    let dir = tempfile::tempdir().unwrap();
    let probe = open(&dir, SymbolLimits::default());
    let charge = probe
        .upload(&scope(), &binding(), &map("AAAA"))
        .unwrap()
        .artifact
        .logical_bytes;
    drop(probe);
    let dir = tempfile::tempdir().unwrap();
    let limits = SymbolLimits {
        max_project_bytes: charge,
        max_store_bytes: charge * 2,
        max_artifacts_per_project: 1,
        max_artifacts: 2,
        ..SymbolLimits::default()
    };
    {
        let store = open(&dir, limits.clone());
        assert!(matches!(
            store.upload(&scope(), &binding(), &map("AAAA,CAAA")),
            Err(SymbolError::Quota)
        ));
        assert!(store.artifact(&scope(), &binding()).unwrap().is_none());
        assert_eq!(
            store
                .upload(&scope(), &binding(), &map("AAAA"))
                .unwrap()
                .artifact
                .logical_bytes,
            charge
        );
    }
    let store = open(&dir, limits);
    assert!(
        store
            .upload(&scope(), &binding(), &map("AAAA"))
            .unwrap()
            .duplicate
    );
    let mut id = binding();
    id.artifact_id.push('x');
    assert!(matches!(
        store.upload(&scope(), &id, &map("AAAA")),
        Err(SymbolError::Quota)
    ));
    let second = Scope {
        project: "projec2".into(),
        ..scope()
    };
    store.upload(&second, &binding(), &map("AAAA")).unwrap();
    assert!(matches!(
        store.upload(
            &Scope {
                project: "projec3".into(),
                ..scope()
            },
            &binding(),
            &map("AAAA")
        ),
        Err(SymbolError::Quota)
    ));
}

#[test]
fn labels_are_private_and_source_content_is_never_persisted() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = open(&dir, SymbolLimits::default());
        for (i, (raw, expected)) in [
            (
                "/Users/private/secret/app.ts?token=secret#private",
                "app.ts",
            ),
            ("C:\\Users\\private\\app.ts", "app.ts"),
            ("file:///home/private/app.ts", "app.ts"),
            (
                "https://user:password@host/Users/private/app.ts?secret",
                "app.ts",
            ),
            ("webpack:///Users/private/app.ts", "app.ts"),
            ("../src/./private/../app.ts", "src/app.ts"),
            ("data:text/plain,private", "source-0"),
            ("https://user:password@bad host/path", "source-0"),
        ]
        .into_iter()
        .enumerate()
        {
            let id = ArtifactBinding {
                artifact_id: format!("privacy-{i}"),
                ..binding()
            };
            let body = serde_json::to_vec(&json!({"version":3,"sources":[raw],"mappings":"AAAA",
                "sourceRoot":"ROOT_PRIVATE_SENTINEL","file":"FILE_PRIVATE_SENTINEL", "sourcesContent":["CONTENT_PRIVATE_SENTINEL"]})).unwrap();
            store.upload(&scope(), &id, &body).unwrap();
            match store.lookup(&scope(), &id, 0, 0).unwrap() {
                SymbolLookup::Resolved { source_label, .. } => assert_eq!(source_label, expected),
                _ => panic!("missing source"),
            }
        }
    }
    let bytes = std::fs::read(dir.path().join("symbols/symbols.redb")).unwrap();
    for secret in [
        "ROOT_PRIVATE_SENTINEL",
        "FILE_PRIVATE_SENTINEL",
        "CONTENT_PRIVATE_SENTINEL",
        "user:password",
        "/Users/private",
    ] {
        assert!(
            !bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes()),
            "persisted {secret}"
        );
    }
}

#[cfg(unix)]
#[test]
fn private_files_reject_permissive_symlink_and_hardlink_targets() {
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("symbols");
    drop(open(&dir, SymbolLimits::default()));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let file = path.join("symbols.redb");
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(SymbolStore::open(&path, SymbolLimits::default()).is_err());
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(&file, dir.path().join("alias")).unwrap();
    assert!(SymbolStore::open(&path, SymbolLimits::default()).is_err());
    fs::remove_file(dir.path().join("alias")).unwrap();
    fs::rename(&file, dir.path().join("target")).unwrap();
    symlink(dir.path().join("target"), &file).unwrap();
    assert!(SymbolStore::open(&path, SymbolLimits::default()).is_err());
    fs::remove_file(&file).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(SymbolStore::open(&path, SymbolLimits::default()).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let link = dir.path().join("linked-dir");
    symlink(&path, &link).unwrap();
    assert!(SymbolStore::open(&link, SymbolLimits::default()).is_err());
}

#[test]
fn structured_frames_derive_binding_from_the_stored_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir, SymbolLimits::default());
    store.upload(&scope(), &binding(), &map("AAAA")).unwrap();
    let id = binding();
    let session = SessionView {
        id: "1".repeat(32),
        scope: scope(),
        start: SessionStart {
            schema_version: 1,
            platform: id.platform,
            application: id.application,
            release: id.release,
            build_id: id.build_id,
            consent: Consent {
                rum: true,
                replay: false,
            },
        },
        created_at_ms: 1,
        expires_at_ms: 2,
    };
    let frame = SymbolFrame {
        artifact_id: Some(id.artifact_id),
        architecture: None,
        generated_line: Some(0),
        generated_column: Some(0),
    };
    let frames = SymbolFrameSet::new(vec![frame.clone()]).unwrap();
    assert!(matches!(
        store.resolve_frames(&session, &frames).unwrap()[0],
        SymbolLookup::Resolved { .. }
    ));
    for dimension in 0..7 {
        let mut other = session.clone();
        match dimension {
            0 => other.scope.tenant.push('x'),
            1 => other.scope.project.push('x'),
            2 => other.start.application.push('x'),
            3 => other.start.release.push('x'),
            4 => other.start.build_id.push('x'),
            5 => other.start.platform = Platform::ReactNative,
            _ => other.start.platform = Platform::Ios,
        }
        unresolved(
            store.resolve_frames(&other, &frames).unwrap().remove(0),
            if dimension == 6 {
                UnresolvedReason::UnsupportedPlatform
            } else {
                UnresolvedReason::ArtifactMissing
            },
        );
    }
    let cases = [
        (
            SymbolFrame {
                artifact_id: None,
                ..frame.clone()
            },
            UnresolvedReason::FrameMetadataMissing,
        ),
        (
            SymbolFrame {
                generated_line: None,
                ..frame.clone()
            },
            UnresolvedReason::FrameMetadataMissing,
        ),
        (
            SymbolFrame {
                generated_column: None,
                ..frame.clone()
            },
            UnresolvedReason::FrameMetadataMissing,
        ),
        (
            SymbolFrame {
                generated_column: Some(u32::MAX),
                ..frame.clone()
            },
            UnresolvedReason::PositionOutOfBounds,
        ),
        (
            SymbolFrame {
                generated_line: Some(u32::MAX),
                ..frame.clone()
            },
            UnresolvedReason::PositionOutOfBounds,
        ),
        (
            SymbolFrame {
                architecture: Some("arm64".into()),
                ..frame.clone()
            },
            UnresolvedReason::ArtifactMissing,
        ),
    ];
    let set = SymbolFrameSet::new(cases.iter().map(|(frame, _)| frame.clone()).collect()).unwrap();
    for (actual, (_, expected)) in store
        .resolve_frames(&session, &set)
        .unwrap()
        .into_iter()
        .zip(cases)
    {
        unresolved(actual, expected);
    }
    assert!(SymbolFrameSet::new(vec![frame.clone(); 65]).is_err());
    assert!(
        SymbolFrameSet::new(vec![SymbolFrame {
            artifact_id: Some("https://private/path".into()),
            ..frame.clone()
        }])
        .is_err()
    );
    assert!(
        SymbolFrameSet::new(vec![SymbolFrame {
            architecture: Some("../private".into()),
            ..frame
        }])
        .is_err()
    );
}

#[test]
fn typed_event_frames_are_optional_bounded_error_only_and_reject_raw_data() {
    use artemis_rum::model::Event;
    let legacy = json!({"id":"1".repeat(32),"kind":"error","wall_time_ms":1,"monotonic_ms":0,
        "name":"Error","attributes":{},"trace_id":null,"span_id":null});
    let decoded: Event = serde_json::from_value(legacy.clone()).unwrap();
    decoded.validate().unwrap();
    assert!(decoded.error_frames.is_none());
    assert_eq!(serde_json::to_value(decoded).unwrap(), legacy);
    for frames in [
        json!([]),
        json!([{}]),
        json!([{"artifact_id":"a","architecture":"arm64","generated_line":0,"generated_column":0}]),
    ] {
        let mut value = legacy.clone();
        value["error_frames"] = frames;
        serde_json::from_value::<Event>(value)
            .unwrap()
            .validate()
            .unwrap();
    }
    for frame in [
        json!({"source_path":"/Users/private"}),
        json!({"source_content":"private"}),
        json!({"release":"wrong"}),
        json!({"artifact_id":"https://private/file"}),
        json!({"architecture":"../private"}),
        json!({"generated_line":100000}),
        json!({"generated_column":16777216}),
        json!({"generated_column":-1}),
    ] {
        let mut value = legacy.clone();
        value["error_frames"] = json!([frame]);
        assert!(
            !serde_json::from_value::<Event>(value).is_ok_and(|event| event.validate().is_ok())
        );
    }
    let mut value = legacy.clone();
    value["error_frames"] = json!(vec![json!({}); 65]);
    assert!(
        serde_json::from_value::<Event>(value)
            .unwrap()
            .validate()
            .is_err()
    );
    for kind in ["view", "action", "network", "vital", "lifecycle", "custom"] {
        let mut value = legacy.clone();
        value["kind"] = json!(kind);
        value["error_frames"] = json!([]);
        assert!(
            serde_json::from_value::<Event>(value)
                .unwrap()
                .validate()
                .is_err()
        );
    }
}
