use std::{
    collections::BTreeSet,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use artemis_auth::{Credential, Keyring};
use artemis_config::{ConfigError, LoggingConfig};
use serde::Deserialize;

use crate::engine::Limits;

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub bind: SocketAddr,
    pub admin_bind: SocketAddr,
    pub allow_remote_ingress: bool,
    /// Lets the admin listener bind beyond loopback (for a settings client
    /// or scraper in another pod).
    pub allow_remote_admin: bool,
    pub data_dir: PathBuf,
    pub max_inflight_requests: usize,
    pub max_tenant_requests: usize,
    pub body_timeout_ms: u64,
    pub shutdown_timeout_secs: u64,
    pub retention_secs: u64,
    pub maintenance_interval_secs: u64,
    /// The head is sealed into a block once it holds this many bytes ...
    pub seal_bytes: usize,
    /// ... or spans this many seconds of profile time, keeping the newest
    /// `seal_grace_secs` for late profiles.
    pub seal_age_secs: u64,
    pub seal_grace_secs: u64,
    pub logging: LoggingConfig,
    pub credentials: Vec<Credential>,
    /// SHA-256 (hex) of the token that may change the runtime settings
    /// (`PUT /settings` on the admin listener); without it they are
    /// read-only.
    pub admin_token_sha256: Option<String>,
    pub cluster: crate::cluster::ClusterConfig,
    /// Queries reaching before this store's history go to the legacy store.
    pub history_fallback: HistoryFallback,
}

/// `[history_fallback]`: a querier RPC whose window starts before
/// `history_start` (Unix seconds) is sent to the legacy Pyroscope at `url`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct HistoryFallback {
    pub url: Option<String>,
    pub history_start: i64,
    pub timeout_ms: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: ([127, 0, 0, 1], 9015).into(),
            admin_bind: ([127, 0, 0, 1], 9016).into(),
            allow_remote_ingress: false,
            allow_remote_admin: false,
            data_dir: "data/profiles".into(),
            max_inflight_requests: 4,
            max_tenant_requests: 2,
            body_timeout_ms: 2000,
            shutdown_timeout_secs: 15,
            retention_secs: 604_800,
            maintenance_interval_secs: 60,
            seal_bytes: Limits::default().seal_bytes,
            seal_age_secs: Limits::default().seal_age_secs,
            seal_grace_secs: Limits::default().seal_grace_secs,
            logging: LoggingConfig::default(),
            credentials: Vec::new(),
            admin_token_sha256: None,
            cluster: crate::cluster::ClusterConfig::default(),
            history_fallback: HistoryFallback::default(),
        }
    }
}

impl Config {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, Box<dyn std::error::Error>> {
        let config: Self =
            toml::from_str(&artemis_config::read_config(path)?).map_err(ConfigError::Parse)?;
        config.validate()?;
        Ok(config)
    }

    pub fn limits(&self) -> Limits {
        Limits {
            seal_bytes: self.seal_bytes,
            seal_age_secs: self.seal_age_secs,
            seal_grace_secs: self.seal_grace_secs,
        }
    }

    pub fn tenants(&self) -> Vec<String> {
        self.credentials
            .iter()
            .map(|credential| credential.tenant.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// The admin token's verifier, if one is configured.
    pub fn admin_verifier(&self) -> Result<Option<[u8; 32]>, &'static str> {
        self.admin_token_sha256
            .as_deref()
            .map(|hex| artemis_auth::decode_verifier(hex).ok_or("invalid admin_token_sha256"))
            .transpose()
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if let Some(url) = &self.history_fallback.url
            && (!(url.starts_with("http://") || url.starts_with("https://"))
                || self.history_fallback.history_start <= 0
                || !(1_000..=300_000).contains(&self.history_fallback.timeout_ms))
        {
            return Err(
                "history_fallback needs an http(s) url, history_start and timeout_ms 1000..=300000",
            );
        }
        if self.bind.port() == 0
            || self.admin_bind.port() == 0
            || self.bind.port() == self.admin_bind.port()
            || (!self.bind.ip().is_loopback() && !self.allow_remote_ingress)
            || self.bind.ip().is_multicast()
            || matches!(self.bind.ip(), std::net::IpAddr::V4(ip) if ip.is_broadcast())
            || (!self.admin_bind.ip().is_loopback() && !self.allow_remote_admin)
            || self.admin_bind.ip().is_multicast()
            || self.data_dir.as_os_str().is_empty()
            || self.tenants().len() > 32
            || !(1..=1024).contains(&self.max_inflight_requests)
            || !(1..=self.max_inflight_requests).contains(&self.max_tenant_requests)
            || !(100..=30_000).contains(&self.body_timeout_ms)
            || !(1..=300).contains(&self.shutdown_timeout_secs)
            || !(60..=31_536_000).contains(&self.retention_secs)
            || !(1..=3600).contains(&self.maintenance_interval_secs)
            || self.limits().validate().is_err()
        {
            return Err("invalid profile listener or resource bounds");
        }
        Keyring::new(&self.credentials)?;
        self.admin_verifier()?;
        self.cluster.validate()?;
        Ok(())
    }
}
