use std::{
    collections::BTreeSet,
    net::SocketAddr,
    path::{Path, PathBuf},
};

pub use artemis_config::GatewayTls as TlsConfig;
use artemis_config::{ConfigError, LoggingConfig};
use serde::Deserialize;

use crate::auth::Keyring;
pub use crate::auth::{Permission, Project, ReaderCredential};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Read(#[from] ConfigError),
    #[error("invalid RUM configuration: {0}")]
    Invalid(&'static str),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub ingest_bind: SocketAddr,
    pub query_bind: SocketAddr,
    pub admin_bind: SocketAddr,
    pub ingest_tls: Option<TlsConfig>,
    pub query_tls: Option<TlsConfig>,
    pub data_dir: PathBuf,
    pub deletion_ledger_dir: PathBuf,
    pub deletion_anchor_dir: PathBuf,
    pub max_deletion_entries: u64,
    pub body_limit_bytes: usize,
    pub decoded_limit_bytes: usize,
    pub body_timeout_ms: u64,
    pub shutdown_timeout_secs: u64,
    pub max_inflight_requests: usize,
    pub max_project_requests: usize,
    pub max_requests_per_second: u64,
    pub max_bootstraps_per_minute: u64,
    pub session_ttl_secs: u64,
    pub max_sessions_per_project: usize,
    pub max_events_per_session: usize,
    pub max_project_bytes: usize,
    pub symbols: crate::symbols::SymbolLimits,
    pub logging: LoggingConfig,
    pub projects: Vec<Project>,
    pub credentials: Vec<ReaderCredential>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            ingest_bind: ([127, 0, 0, 1], 9020).into(),
            query_bind: ([127, 0, 0, 1], 9021).into(),
            admin_bind: ([127, 0, 0, 1], 9022).into(),
            ingest_tls: None,
            query_tls: None,
            data_dir: "data/rum".into(),
            deletion_ledger_dir: PathBuf::new(),
            deletion_anchor_dir: PathBuf::new(),
            max_deletion_entries: 100_000,
            body_limit_bytes: 262_144,
            decoded_limit_bytes: 1_048_576,
            body_timeout_ms: 2_000,
            shutdown_timeout_secs: 15,
            max_inflight_requests: 16,
            max_project_requests: 4,
            max_requests_per_second: 100,
            max_bootstraps_per_minute: 60,
            session_ttl_secs: 86_400,
            max_sessions_per_project: 10_000,
            max_events_per_session: 10_000,
            max_project_bytes: 268_435_456,
            symbols: crate::symbols::SymbolLimits::default(),
            logging: LoggingConfig::default(),
            projects: vec![],
            credentials: vec![],
        }
    }
}

impl Config {
    pub fn storage(&self) -> crate::ledger::Storage {
        crate::ledger::Storage {
            ledger_dir: self.deletion_ledger_dir.clone(),
            anchor_dir: self.deletion_anchor_dir.clone(),
            max_entries: self.max_deletion_entries,
        }
    }
    pub fn limits(&self) -> crate::engine::Limits {
        crate::engine::Limits {
            max_sessions_per_project: self.max_sessions_per_project as u64,
            max_events_per_session: self.max_events_per_session as u64,
            max_project_bytes: self.max_project_bytes as u64,
        }
    }
    pub fn load(path: impl AsRef<Path>) -> Result<Self, Error> {
        Self::parse(&artemis_config::read_config(path)?)
    }

    pub fn parse(source: &str) -> Result<Self, Error> {
        if source.len() > artemis_config::MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge.into());
        }
        let config: Self = toml::from_str(source).map_err(ConfigError::Parse)?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), Error> {
        self.symbols
            .validate()
            .map_err(|_| Error::Invalid("invalid symbol limits"))?;
        let listeners = [self.ingest_bind, self.query_bind, self.admin_bind];
        for (address, tls) in [
            (self.ingest_bind, &self.ingest_tls),
            (self.query_bind, &self.query_tls),
        ] {
            if address.port() == 0
                || address.ip().is_multicast()
                || matches!(address.ip(), std::net::IpAddr::V4(ip) if ip.is_broadcast())
                || (!address.ip().is_loopback() && tls.is_none())
            {
                return Err(Error::Invalid(
                    "ingest/query listeners require nonzero ports and TLS outside loopback",
                ));
            }
            if tls.as_ref().is_some_and(|tls| {
                tls.cert_file.as_os_str().is_empty()
                    || tls.key_file.as_os_str().is_empty()
                    || tls.cert_file.as_os_str().as_encoded_bytes().len() > 4096
                    || tls.key_file.as_os_str().as_encoded_bytes().len() > 4096
                    || tls.cert_file == tls.key_file
                    || !(1..=4096).contains(&tls.max_connections)
            }) {
                return Err(Error::Invalid(
                    "invalid TLS certificate/key paths or connection limit",
                ));
            }
        }
        if !self.admin_bind.ip().is_loopback()
            || self.admin_bind.port() == 0
            || listeners
                .iter()
                .map(SocketAddr::port)
                .collect::<BTreeSet<_>>()
                .len()
                != 3
        {
            return Err(Error::Invalid(
                "admin requires loopback and listeners require distinct nonzero ports",
            ));
        }
        if self.deletion_ledger_dir.as_os_str().is_empty()
            || self.deletion_anchor_dir.as_os_str().is_empty()
            || !(1..=100_000).contains(&self.max_deletion_entries)
            || self.data_dir == self.deletion_ledger_dir
            || self.data_dir == self.deletion_anchor_dir
            || self.deletion_ledger_dir == self.deletion_anchor_dir
            || self.data_dir.as_os_str().is_empty()
            || !(256..=1_048_576).contains(&self.body_limit_bytes)
            || !(self.body_limit_bytes..=4_194_304).contains(&self.decoded_limit_bytes)
            || !(100..=30_000).contains(&self.body_timeout_ms)
            || !(1..=300).contains(&self.shutdown_timeout_secs)
            || !(1..=64).contains(&self.max_inflight_requests)
            || !(1..=self.max_inflight_requests).contains(&self.max_project_requests)
            || !(1..=10_000).contains(&self.max_requests_per_second)
            || !(1..=10_000).contains(&self.max_bootstraps_per_minute)
            || !(60..=2_592_000).contains(&self.session_ttl_secs)
            || !(1..=100_000).contains(&self.max_sessions_per_project)
            || !(1..=100_000).contains(&self.max_events_per_session)
            || !(self.decoded_limit_bytes..=1_073_741_824).contains(&self.max_project_bytes)
        {
            return Err(Error::Invalid("invalid directory or resource limits"));
        }
        Keyring::new(self).map_err(Error::Invalid)?;
        Ok(())
    }
}
