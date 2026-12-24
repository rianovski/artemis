use std::{
    collections::BTreeSet,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use artemis_auth::{Credential, Keyring};
use artemis_config::{ConfigError, LoggingConfig};
use serde::Deserialize;
use thiserror::Error;

use crate::engine::Limits;

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Read(#[from] ConfigError),
    #[error("invalid metrics configuration: {0}")]
    Invalid(&'static str),
    #[error("invalid metrics configuration: {0}")]
    Otlp(String),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub bind: SocketAddr,
    pub grpc_bind: Option<SocketAddr>,
    pub admin_bind: SocketAddr,
    pub allow_remote_ingress: bool,
    pub allow_remote_admin: bool,
    pub data_dir: PathBuf,
    pub max_inflight_requests: usize,
    pub max_tenant_requests: usize,
    /// Queries this store evaluates at once; admitted ones past it wait their
    /// turn. 0, the default, takes one per CPU (3 to 32). A querier has no
    /// such queue: its queries mostly wait on the ingesters.
    pub max_running_queries: usize,
    /// Largest remote-write body after decompression; the engine writes it
    /// as several batches. Defaults to `limits.max_batch_bytes`.
    pub max_write_bytes: Option<usize>,
    pub body_timeout_ms: u64,
    pub shutdown_timeout_secs: u64,
    pub retention_secs: u64,
    pub maintenance_interval_secs: u64,
    pub logging: LoggingConfig,
    pub limits: Limits,
    pub cache: crate::cache::Limits,
    pub credentials: Vec<Credential>,
    /// SHA-256 (hex) of the token that may change the runtime settings
    /// (`PUT /settings` on the admin listener); without it they are
    /// read-only.
    pub admin_token_sha256: Option<String>,
    /// Query semantics: `prometheus` (default) or `victoriametrics`, which
    /// drops NaN points and computes rate/increase without extrapolation.
    pub dialect: crate::query::Dialect,
    /// OTLP metrics projection (`[otlp]`).
    pub otlp: crate::otlp::OtlpConfig,
    /// Per-query budgets (`[query]`).
    pub query: crate::query::QueryLimits,
    /// Reads reaching before this store's history go to the legacy store.
    pub history_fallback: crate::fallback::FallbackConfig,
    /// Sharding role and ring (`[cluster]`).
    pub cluster: crate::cluster::ClusterConfig,
}

impl Config {
    /// `max_running_queries`, or what the machine is good for.
    pub fn running_queries(&self) -> usize {
        match self.max_running_queries {
            // More at once answer fewer a second and hold more memory; a third
            // on a small machine uses the time others wait for the disk.
            0 => std::thread::available_parallelism().map_or(3, |cpus| cpus.get().clamp(3, 32)),
            set => set,
        }
    }

    /// The decoded remote-write body limit.
    pub fn write_bytes(&self) -> usize {
        self.max_write_bytes.unwrap_or(self.limits.max_batch_bytes)
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: ([127, 0, 0, 1], 9009).into(),
            grpc_bind: None,
            admin_bind: ([127, 0, 0, 1], 9010).into(),
            allow_remote_ingress: false,
            allow_remote_admin: false,
            data_dir: "data/metrics".into(),
            max_inflight_requests: 8,
            max_tenant_requests: 2,
            max_running_queries: 0,
            max_write_bytes: None,
            body_timeout_ms: 2_000,
            shutdown_timeout_secs: 15,
            retention_secs: 604_800,
            maintenance_interval_secs: 60,
            logging: LoggingConfig::default(),
            limits: Limits::default(),
            cache: crate::cache::Limits::default(),
            credentials: vec![],
            admin_token_sha256: None,
            dialect: crate::query::Dialect::default(),
            otlp: crate::otlp::OtlpConfig::default(),
            query: crate::query::QueryLimits::default(),
            history_fallback: crate::fallback::FallbackConfig::default(),
            cluster: crate::cluster::ClusterConfig::default(),
        }
    }
}

impl Config {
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
    pub fn tenants(&self) -> Vec<String> {
        self.credentials
            .iter()
            .map(|key| key.tenant.clone())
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
        self.otlp.validate().map_err(Error::Otlp)?;
        self.history_fallback.validate().map_err(Error::Invalid)?;
        self.cluster.validate().map_err(Error::Invalid)?;
        for (address, allow_remote) in [
            (self.bind, self.allow_remote_ingress),
            (self.admin_bind, self.allow_remote_admin),
        ]
        .into_iter()
        .chain(self.grpc_bind.map(|bind| (bind, self.allow_remote_ingress)))
        {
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
        if self.bind.port() == self.admin_bind.port()
            || self.grpc_bind.is_some_and(|bind| {
                bind.port() == self.bind.port() || bind.port() == self.admin_bind.port()
            })
            || self.data_dir.as_os_str().is_empty()
            || self.tenants().len() > 32
            || !(1..=1024).contains(&self.max_inflight_requests)
            || !(1..=self.max_inflight_requests).contains(&self.max_tenant_requests)
            || self.max_running_queries > 1024
            || self
                .max_write_bytes
                .is_some_and(|bytes| !(self.limits.max_batch_bytes..=268_435_456).contains(&bytes))
            || !(100..=30_000).contains(&self.body_timeout_ms)
            || !(1..=300).contains(&self.shutdown_timeout_secs)
            || !(60..=31_536_000).contains(&self.retention_secs)
            || !(1..=3_600).contains(&self.maintenance_interval_secs)
        {
            return Err(Error::Invalid(
                "invalid data directory, tenant count or resource limits",
            ));
        }
        Keyring::new(&self.credentials).map_err(Error::Invalid)?;
        self.admin_verifier()?;
        if !self.query.valid() {
            return Err(Error::Invalid("invalid query limits"));
        }
        if !self.cache.valid() {
            return Err(Error::Invalid("invalid query cache limits"));
        }
        self.limits
            .validate()
            .map_err(|_| Error::Invalid("invalid engine limits"))?;
        if self.limits.max_wal_bytes < self.limits.max_batch_bytes as u64 + 308 {
            return Err(Error::Invalid("WAL must fit a record envelope"));
        }
        Ok(())
    }
}
