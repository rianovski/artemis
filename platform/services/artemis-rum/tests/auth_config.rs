use artemis_auth::{encode_verifier, hash_token};
use artemis_rum::{
    auth::{Keyring, Permission, Project, ReaderCredential},
    config::Config,
    model::Platform,
};

fn verifier(token: &str) -> String {
    encode_verifier(&hash_token(token.as_bytes()).unwrap())
}

fn fixture() -> Config {
    let mut config = Config {
        deletion_ledger_dir: "ledger".into(),
        deletion_anchor_dir: "anchor".into(),
        ..Config::default()
    };
    for (tenant, project, public, private) in [
        ("alpha", "web", 'a', 'b'),
        ("alpha", "mobile", 'c', 'd'),
        ("beta", "web", 'e', 'f'),
        ("beta", "mobile", 'g', 'h'),
    ] {
        config.projects.push(Project {
            tenant: tenant.into(),
            id: project.into(),
            public_key_sha256: verifier(&public.to_string().repeat(43)),
            origins: vec!["https://app.example.com".into()],
            platforms: if project == "web" {
                vec![Platform::Web]
            } else {
                vec![
                    Platform::Android,
                    Platform::Ios,
                    Platform::ReactNative,
                    Platform::Flutter,
                ]
            },
        });
        config.credentials.push(ReaderCredential {
            tenant: tenant.into(),
            project: project.into(),
            token_sha256: verifier(&private.to_string().repeat(43)),
            permissions: vec![Permission::RumRead],
        });
    }
    config
}

#[test]
fn four_scopes_and_public_private_authority_are_isolated() {
    let config = fixture();
    config.validate().unwrap();
    let keys = Keyring::new(&config).unwrap();
    for (index, public, private) in [(0, 'a', 'b'), (1, 'c', 'd'), (2, 'e', 'f'), (3, 'g', 'h')] {
        let public = public.to_string().repeat(43);
        let private = private.to_string().repeat(43);
        let project = keys.project_key(&public).unwrap();
        assert_eq!(project.scope(), config.projects[index].scope());
        assert!(keys.reader(&public).is_none());
        assert!(keys.project_key(&private).is_none());
        let reader = keys.reader(&private).unwrap();
        assert_eq!(reader.scope, project.scope());
        assert!(reader.allows(Permission::RumRead));
        for denied in [
            Permission::ReplayRead,
            Permission::PrivacyErase,
            Permission::SymbolsWrite,
        ] {
            assert!(!reader.allows(denied));
        }
        for other in &config.projects {
            assert_eq!(
                reader.scope == other.scope(),
                project.scope() == other.scope()
            );
        }
    }
    assert!(keys.reader(&format!("Bearer {}", "b".repeat(43))).is_none());
    assert!(keys.reader(&"z".repeat(43)).is_none());
    assert!(keys.project_key("short").is_none());
    assert!(keys.project_key(&format!("{}\n", "a".repeat(43))).is_none());
    let native = keys.project_key(&"c".repeat(43)).unwrap();
    assert!(native.allows_platform(Platform::Android));
    assert!(!native.allows_platform(Platform::Web));
    let web = keys.project_key(&"a".repeat(43)).unwrap();
    assert!(web.allows_origin("https://app.example.com"));
    assert!(!web.allows_origin("https://evil.example.com"));
    assert!(!web.allows_origin("https://app.example.com.evil.test"));
}

#[test]
fn duplicate_and_unknown_scopes_and_verifiers_fail_closed() {
    let original = fixture();
    let mut candidates = Vec::new();
    let mut config = original.clone();
    config.projects.push(config.projects[0].clone());
    candidates.push(config);
    let mut config = original.clone();
    config.projects[1].public_key_sha256 = config.projects[0].public_key_sha256.to_uppercase();
    candidates.push(config);
    let mut config = original.clone();
    config.credentials[1].token_sha256 = config.credentials[0].token_sha256.clone();
    candidates.push(config);
    let mut config = original.clone();
    config.credentials[0].token_sha256 = config.projects[0].public_key_sha256.clone();
    candidates.push(config);
    let mut config = original.clone();
    config.credentials[0].project = "missing".into();
    candidates.push(config);
    let mut config = original.clone();
    config.credentials[0].tenant = "missing".into();
    candidates.push(config);
    let mut config = original.clone();
    config.projects[0].tenant = "../alpha".into();
    candidates.push(config);
    let mut config = original.clone();
    config.projects[0].platforms.push(Platform::Web);
    candidates.push(config);
    let mut config = original.clone();
    config.credentials[0].permissions.push(Permission::RumRead);
    candidates.push(config);
    let mut config = original.clone();
    config.credentials[0].permissions.clear();
    candidates.push(config);
    let mut config = original.clone();
    config.projects[0].public_key_sha256 = "ab".repeat(31);
    candidates.push(config);
    for config in candidates {
        assert!(config.validate().is_err());
        assert!(Keyring::new(&config).is_err());
    }
}

#[test]
fn origins_are_exact_http_origins_with_secure_production_transport() {
    for origin in [
        "*",
        "null",
        "https://*.example.com",
        "https://user:password@app.example.com",
        "https://app.example.com/",
        "https://app.example.com/path",
        "https://app.example.com?secret=x",
        "https://app.example.com#fragment",
        "http://app.example.com",
        "file:///tmp/a",
        "https://app.example.com\\evil",
        "https://APP.EXAMPLE.COM",
        "https://app.example.com:443",
    ] {
        let mut config = fixture();
        config.projects[0].origins = vec![origin.into()];
        assert!(config.validate().is_err(), "accepted {origin}");
    }
    for origin in [
        "https://app.example.com",
        "https://app.example.com:8443",
        "http://localhost:3000",
        "http://127.0.0.1:3000",
        "http://[::1]:3000",
    ] {
        let mut config = fixture();
        config.projects[0].origins = vec![origin.into()];
        config.validate().unwrap();
    }
    let mut config = fixture();
    config.projects[0].origins.clear();
    assert!(config.validate().is_err());
    config.projects[0].platforms = vec![Platform::Android];
    config.validate().unwrap();
}

fn source() -> String {
    format!(
        "deletion_ledger_dir='ledger'\ndeletion_anchor_dir='anchor'\n[[projects]]\ntenant='alpha'\nid='web'\npublic_key_sha256='{}'\norigins=['https://example.com']\nplatforms=['web']\n[[credentials]]\ntenant='alpha'\nproject='web'\ntoken_sha256='{}'\npermissions=['rum:read']\n",
        verifier(&"a".repeat(43)),
        verifier(&"b".repeat(43))
    )
}

#[test]
fn strict_bounded_toml_and_loopback_listeners() {
    let parsed = Config::parse(&source()).unwrap();
    assert_eq!(parsed.ingest_bind.port(), 9020);
    assert_eq!(parsed.query_bind.port(), 9021);
    assert_eq!(parsed.admin_bind.port(), 9022);
    for prefix in [
        "typo=true",
        "ingest_bind='0.0.0.0:9020'",
        "query_bind='192.0.2.1:9021'",
        "admin_bind='[::]:9022'",
        "admin_bind='127.0.0.1:9020'",
        "ingest_bind='127.0.0.1:0'",
        "body_limit_bytes=0",
        "body_limit_bytes=1048577",
        "decoded_limit_bytes=4194305",
        "decoded_limit_bytes=1024",
        "body_timeout_ms=0",
        "max_inflight_requests=65",
        "max_project_requests=17",
        "session_ttl_secs=0",
        "max_sessions_per_project=100001",
        "max_events_per_session=100001",
        "max_project_bytes=1073741825",
        "data_dir=''",
        "shutdown_timeout_secs=0",
        "max_requests_per_second=0",
        "max_requests_per_second=10001",
        "max_bootstraps_per_minute=0",
        "max_bootstraps_per_minute=10001",
    ] {
        assert!(
            Config::parse(&format!("{prefix}\n{}", source())).is_err(),
            "accepted {prefix}"
        );
    }
    for (old, new) in [
        ("platforms=['web']", "platforms=['watchos']"),
        ("permissions=['rum:read']", "permissions=['read']"),
        ("id='web'", "id='web'\nunknown=true"),
        ("project='web'", "project='web'\nunknown=true"),
    ] {
        assert!(Config::parse(&source().replace(old, new)).is_err());
    }
    assert!(Config::parse(&" ".repeat(artemis_config::MAX_CONFIG_BYTES + 1)).is_err());
    assert!(Config::parse("").is_err());
    let error = Config::parse("secret='do-not-echo-me'")
        .unwrap_err()
        .to_string();
    assert!(!error.contains("do-not-echo-me"));
}

#[test]
fn tls_required_for_remote_data_listeners_and_admin_stays_local() {
    use artemis_rum::config::TlsConfig;
    let tls = TlsConfig {
        cert_file: "/etc/artemis/rum.crt".into(),
        key_file: "/etc/artemis/rum.key".into(),
        max_connections: 128,
    };
    let mut config = fixture();
    for address in [
        "0.0.0.0:9020",
        "192.0.2.1:9020",
        "[::]:9020",
        "[2001:db8::1]:9020",
    ] {
        config.ingest_bind = address.parse().unwrap();
        assert!(config.validate().is_err());
        config.ingest_tls = Some(tls.clone());
        config.validate().unwrap();
        config.ingest_tls = None;
    }
    config.ingest_bind = "127.0.0.1:9020".parse().unwrap();
    config.query_bind = "0.0.0.0:9021".parse().unwrap();
    assert!(config.validate().is_err());
    config.query_tls = Some(tls.clone());
    config.validate().unwrap();
    config.ingest_tls = Some(tls.clone());
    for address in ["0.0.0.0:9022", "[::]:9022", "192.0.2.1:9022"] {
        config.admin_bind = address.parse().unwrap();
        assert!(config.validate().is_err());
    }
    config.admin_bind = "127.0.0.1:9022".parse().unwrap();
    for address in [
        "224.0.0.1:9020",
        "255.255.255.255:9020",
        "[ff02::1]:9020",
        "127.0.0.1:0",
    ] {
        config.ingest_bind = address.parse().unwrap();
        assert!(config.validate().is_err());
    }
}

#[test]
fn tls_paths_and_connection_caps_are_bounded_and_strict() {
    let source = source();
    for table in ["ingest_tls", "query_tls"] {
        let valid = format!(
            "{source}\n[{table}]\ncert_file='/etc/artemis/rum.crt'\nkey_file='/etc/artemis/rum.key'\nmax_connections=128\n"
        );
        Config::parse(&valid).unwrap();
        for invalid in [
            valid.replace("max_connections=128", "max_connections=0"),
            valid.replace("max_connections=128", "max_connections=4097"),
            valid.replace("/etc/artemis/rum.key", "/etc/artemis/rum.crt"),
            valid.replace("/etc/artemis/rum.key", ""),
            valid.replace("/etc/artemis/rum.crt", &"x".repeat(4097)),
            format!("{valid}unknown=true\n"),
        ] {
            assert!(Config::parse(&invalid).is_err());
        }
    }
    Config::parse(include_str!("../../../configs/rum.example.toml")).unwrap();
}

#[test]
fn symbol_configuration_has_strict_nested_resource_bounds() {
    let source = source();
    Config::parse(&format!(
        "{source}\n[symbols]\nmax_upload_bytes=512\nmax_segments=10\n"
    ))
    .unwrap();
    for entry in [
        "max_upload_bytes=0",
        "max_upload_bytes=4194305",
        "max_segments=100001",
        "max_artifacts_per_project=1025",
        "max_artifacts=4097",
        "max_project_bytes=0",
        "max_store_bytes=1073741825",
        "unknown=true",
    ] {
        assert!(
            Config::parse(&format!("{source}\n[symbols]\n{entry}\n")).is_err(),
            "{entry}"
        );
    }
}
