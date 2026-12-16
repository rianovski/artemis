use std::{
    collections::{BTreeMap, BTreeSet},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
};

use serde::Deserialize;

use crate::{ConfigError, read_config, valid_secret_env, validate_url};

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GatewayConfig {
    pub bind: SocketAddr,
    pub admin_bind: SocketAddr,
    pub allow_remote_ingress: bool,
    pub allow_remote_admin: bool,
    pub allow_insecure_http: bool,
    pub shutdown_timeout_secs: u64,
    pub audit_log: bool,
    pub tls: Option<GatewayTls>,
    pub logging: crate::LoggingConfig,
    pub limits: GatewayLimits,
    pub tenants: Vec<GatewayTenant>,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 4318)),
            admin_bind: SocketAddr::from(([127, 0, 0, 1], 8081)),
            allow_remote_ingress: false,
            allow_remote_admin: false,
            allow_insecure_http: false,
            shutdown_timeout_secs: 15,
            audit_log: true,
            tls: None,
            limits: GatewayLimits::default(),
            tenants: Vec::new(),
            logging: crate::LoggingConfig::default(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayTls {
    pub cert_file: PathBuf,
    pub key_file: PathBuf,
    #[serde(default = "default_tls_connections")]
    pub max_connections: usize,
}

fn default_tls_connections() -> usize {
    128
}
#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GatewayLimits {
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
    pub max_inflight_requests: usize,
    pub body_timeout_ms: u64,
    pub response_timeout_ms: u64,
    pub upstream_timeout_ms: u64,
    pub export_attempts: usize,
    pub retry_backoff_ms: u64,
    pub retry_max_delay_ms: u64,
}

impl Default for GatewayLimits {
    fn default() -> Self {
        Self {
            max_request_bytes: 262_144,
            max_response_bytes: 65_536,
            max_inflight_requests: 64,
            body_timeout_ms: 2_000,
            response_timeout_ms: 15_000,
            upstream_timeout_ms: 2_000,
            export_attempts: 3,
            retry_backoff_ms: 100,
            retry_max_delay_ms: 2_000,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayTenant {
    pub id: String,
    pub token_sha256: String,
    #[serde(default)]
    pub upstream_token_env: Option<String>,
    pub routes: BTreeMap<String, url::Url>,
    #[serde(default = "default_rate")]
    pub requests_per_second: u32,
    #[serde(default = "default_rate")]
    pub burst: u32,
    #[serde(default = "default_inflight")]
    pub max_inflight_requests: usize,
    #[serde(default = "default_queue")]
    pub queue_items: usize,
    #[serde(default = "default_bytes")]
    pub queue_bytes: usize,
}

fn default_rate() -> u32 {
    100
}
fn default_inflight() -> usize {
    8
}
fn default_queue() -> usize {
    16
}
fn default_bytes() -> usize {
    2_097_152
}

impl GatewayConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::parse(&read_config(path)?)
    }

    pub fn parse(source: &str) -> Result<Self, ConfigError> {
        if source.len() > crate::MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge);
        }
        let config: Self = toml::from_str(source).map_err(ConfigError::Parse)?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        for (address, allow_remote) in [
            (self.bind, self.allow_remote_ingress),
            (self.admin_bind, self.allow_remote_admin),
        ] {
            if address.port() == 0
                || address.ip().is_multicast()
                || matches!(address.ip(),IpAddr::V4(ip) if ip.is_broadcast())
            {
                return Err(ConfigError::Gateway("invalid gateway listener address"));
            }
            if !address.ip().is_loopback() && !allow_remote {
                return Err(ConfigError::Gateway(
                    "remote gateway listener needs an explicit ingress/admin opt-in",
                ));
            }
        }
        let l = &self.limits;
        if self.bind.port() == self.admin_bind.port()
            || self.tls.as_ref().is_some_and(|tls| {
                tls.cert_file.as_os_str().is_empty()
                    || tls.key_file.as_os_str().is_empty()
                    || tls.cert_file == tls.key_file
                    || !(1..=4096).contains(&tls.max_connections)
            })
            || !(1..=300).contains(&self.shutdown_timeout_secs)
            || !(256..=1_048_576).contains(&l.max_request_bytes)
            || !(256..=4_194_304).contains(&l.max_response_bytes)
            || !(1..=256).contains(&l.max_inflight_requests)
            || !(100..=30_000).contains(&l.body_timeout_ms)
            || !(100..=120_000).contains(&l.response_timeout_ms)
            || !(100..=30_000).contains(&l.upstream_timeout_ms)
            || !(1..=5).contains(&l.export_attempts)
            || !(1..=5_000).contains(&l.retry_backoff_ms)
            || !(1..=30_000).contains(&l.retry_max_delay_ms)
            || l.retry_backoff_ms > l.retry_max_delay_ms
            || self.tenants.is_empty()
            || self.tenants.len() > 32
        {
            return Err(ConfigError::Gateway(
                "invalid gateway resource limits or tenant count",
            ));
        }
        let mut ids = BTreeSet::new();
        let mut hashes = BTreeSet::new();
        for tenant in &self.tenants {
            if tenant.id.is_empty()
                || tenant.id.len() > 64
                || !tenant.id.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_')
                })
                || !ids.insert(&tenant.id)
                || tenant.token_sha256.len() != 64
                || !tenant.token_sha256.bytes().all(|b| b.is_ascii_hexdigit())
                || !hashes.insert(tenant.token_sha256.to_ascii_lowercase())
                || tenant
                    .upstream_token_env
                    .as_ref()
                    .is_some_and(|name| !valid_secret_env(name))
                || tenant.routes.is_empty()
                || tenant.routes.len() > 8
                || !(1..=1_000_000).contains(&tenant.requests_per_second)
                || !(1..=1_000_000).contains(&tenant.burst)
                || !(1..=128).contains(&tenant.max_inflight_requests)
                || !(1..=1024).contains(&tenant.queue_items)
                || tenant.queue_bytes < l.max_request_bytes
                || tenant.queue_bytes > 67_108_864
            {
                return Err(ConfigError::Gateway(
                    "invalid or duplicate gateway tenant, credential verifier, routes, or limits",
                ));
            }
            for (path, url) in &tenant.routes {
                if !matches!(
                    path.as_str(),
                    "/v1/metrics" | "/v1/traces" | "/v1/logs" | "/api/v1/write"
                ) {
                    return Err(ConfigError::Gateway(
                        "gateway routes only standard OTLP and remote-write HTTP POST paths",
                    ));
                }
                validate_url(url, self.allow_insecure_http)?;
            }
        }
        if self
            .tenants
            .iter()
            .map(|tenant| tenant.max_inflight_requests)
            .sum::<usize>()
            > l.max_inflight_requests
        {
            return Err(ConfigError::Gateway(
                "sum of tenant inflight budgets must fit the global budget to reserve tenant capacity",
            ));
        }
        Ok(())
    }
}
