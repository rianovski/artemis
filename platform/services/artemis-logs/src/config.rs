use std::{
    collections::BTreeSet,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use artemis_auth::{Credential, Keyring};
use artemis_config::{ConfigError, LoggingConfig};
use serde::Deserialize;

use crate::{engine::Limits, otlp::Projection};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Read(#[from] ConfigError),
    #[error("invalid logs configuration: {0}")]
    Invalid(&'static str),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub bind: SocketAddr,
    pub grpc_bind: SocketAddr,
    pub admin_bind: SocketAddr,
    pub allow_remote_ingress: bool,
    pub allow_remote_admin: bool,
    pub data_dir: PathBuf,
    pub max_inflight_requests: usize,
    pub max_tenant_requests: usize,
    pub body_timeout_ms: u64,
    pub shutdown_timeout_secs: u64,
    pub retention_secs: u64,
    pub maintenance_interval_secs: u64,
    pub logging: LoggingConfig,
    pub limits: Limits,
    pub otlp: Projection,
    /// Loki behaviour that differs by version or is added at ingest.
    pub loki_compat: crate::compat::LokiCompat,
    pub credentials: Vec<Credential>,
    /// SHA-256 (hex) of the token that may change the runtime settings
    /// (`PUT /settings` on the admin listener); without it they are
    /// read-only.
    pub admin_token_sha256: Option<String>,
    pub cluster: crate::cluster::ClusterConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: ([127, 0, 0, 1], 9013).into(),
            grpc_bind: ([127, 0, 0, 1], 4319).into(),
            admin_bind: ([127, 0, 0, 1], 9014).into(),
            allow_remote_ingress: false,
            allow_remote_admin: false,
            data_dir: "data/logs".into(),
            max_inflight_requests: 4,
            max_tenant_requests: 2,
            body_timeout_ms: 2_000,
            shutdown_timeout_secs: 15,
            retention_secs: 604_800,
            maintenance_interval_secs: 60,
            logging: LoggingConfig::default(),
            limits: Limits::default(),
            otlp: Projection::default(),
            loki_compat: crate::compat::LokiCompat::default(),
            credentials: Vec::new(),
            admin_token_sha256: None,
            cluster: crate::cluster::ClusterConfig::default(),
        }
    }
}

impl Config {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, Error> {
        let source = artemis_config::read_config(path)?;
        let config: Self = toml::from_str(&source).map_err(ConfigError::Parse)?;
        config.validate()?;
        Ok(config)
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
    pub fn admin_verifier(&self) -> Result<Option<[u8; 32]>, Error> {
        self.admin_token_sha256
            .as_deref()
            .map(|hex| {
                artemis_auth::decode_verifier(hex)
                    .ok_or(Error::Invalid("invalid admin_token_sha256"))
            })
            .transpose()
    }

    pub fn validate(&self) -> Result<(), Error> {
        self.loki_compat.validate().map_err(Error::Invalid)?;
        let listeners = [
            (self.bind, self.allow_remote_ingress),
            (self.grpc_bind, self.allow_remote_ingress),
            (self.admin_bind, self.allow_remote_admin),
        ];
        for (address, allow_remote) in listeners {
            if address.port() == 0
                || address.ip().is_multicast()
                || matches!(address.ip(), std::net::IpAddr::V4(ip) if ip.is_broadcast())
                || (!address.ip().is_loopback() && !allow_remote)
            {
                return Err(Error::Invalid(
                    "listener requires a valid port and explicit remote opt-in",
                ));
            }
        }
        if listeners
            .iter()
            .map(|(address, _)| address.port())
            .collect::<BTreeSet<_>>()
            .len()
            != 3
            || self.data_dir.as_os_str().is_empty()
            || self.tenants().len() > 32
            || !(1..=1024).contains(&self.max_inflight_requests)
            || !(1..=self.max_inflight_requests).contains(&self.max_tenant_requests)
            || !(100..=30_000).contains(&self.body_timeout_ms)
            || !(1..=300).contains(&self.shutdown_timeout_secs)
            || !(60..=31_536_000).contains(&self.retention_secs)
            || !(1..=3600).contains(&self.maintenance_interval_secs)
        {
            return Err(Error::Invalid("listener, tenant count or resource bounds"));
        }
        Keyring::new(&self.credentials).map_err(Error::Invalid)?;
        self.admin_verifier()?;
        self.cluster.validate().map_err(Error::Invalid)?;
        self.limits
            .validate()
            .map_err(|_| Error::Invalid("storage limits"))?;
        self.otlp
            .validate()
            .map_err(|_| Error::Invalid("OTLP projection"))?;
        Ok(())
    }
}
