use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
fn invoke(config: &Path, mode: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_artemis-rum"));
    command.arg("--config").arg(config);
    if let Some(mode) = mode {
        command.arg(mode);
    }
    command.output().unwrap()
}
fn config(directory: &Path) -> std::path::PathBuf {
    let path = directory.join("rum.toml");
    let text = format!(
        "data_dir={}\ndeletion_ledger_dir={}\ndeletion_anchor_dir={}\n",
        serde_json::to_string(&directory.join("data")).unwrap(),
        serde_json::to_string(&directory.join("ledger")).unwrap(),
        serde_json::to_string(&directory.join("anchor")).unwrap()
    );
    let authorities = format!(
        "\n[[projects]]\ntenant='test'\nid='web'\npublic_key_sha256='{}'\norigins=['https://example.test']\nplatforms=['web']\n[[credentials]]\ntenant='test'\nproject='web'\ntoken_sha256='{}'\npermissions=['rum:read']\n",
        "0".repeat(64),
        "1".repeat(64)
    );
    fs::write(&path, text + &authorities).unwrap();
    path
}
#[test]
fn storage_commands_are_explicit_offline_and_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path());
    assert!(!invoke(&config, None).status.success());
    assert!(!dir.path().join("data").exists());
    assert!(invoke(&config, Some("--check-config")).status.success());
    assert!(!dir.path().join("data").exists());
    assert!(invoke(&config, Some("--init-storage")).status.success());
    assert!(!invoke(&config, Some("--init-storage")).status.success());
    for mode in ["--verify-storage", "--verify-restore"] {
        let output = invoke(&config, Some(mode));
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"storage verified and reconciled\n");
    }
    fs::remove_file(dir.path().join("anchor/head.json")).unwrap();
    assert!(!invoke(&config, Some("--verify-restore")).status.success());
    assert!(!dir.path().join("anchor/head.json").exists());
}
#[test]
fn legacy_migration_requires_explicit_command() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path());
    assert!(invoke(&config, Some("--init-storage")).status.success());
    {
        let db = redb::Database::open(dir.path().join("data/metadata.redb")).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut table = tx
                .open_table(redb::TableDefinition::<&str, &[u8]>::new("rum_v1"))
                .unwrap();
            table.remove("_deletion_head").unwrap();
            table.remove("_identity_count").unwrap();
        }
        tx.commit().unwrap();
    }
    fs::remove_dir_all(dir.path().join("ledger")).unwrap();
    fs::remove_dir_all(dir.path().join("anchor")).unwrap();
    assert!(!invoke(&config, Some("--verify-storage")).status.success());
    assert!(invoke(&config, Some("--migrate-storage")).status.success());
    assert!(invoke(&config, Some("--verify-storage")).status.success());
    assert!(!invoke(&config, Some("--migrate-storage")).status.success());
}
