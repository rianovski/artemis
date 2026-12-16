use std::{collections::BTreeMap, net::SocketAddr, path::PathBuf};

use serde::Deserialize;

use super::{ConfigError, valid_secret_env, validate_url};

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TraceConfig {
    pub exporter_url: url::Url,
    pub exporter_token_env: Option<String>,
    pub exporter_ca_file: Option<PathBuf>,
    pub spool_dir: Option<PathBuf>,
    pub grpc_bind: Option<SocketAddr>,
    #[serde(default)]
    pub allow_remote_ingress: bool,
    #[serde(default)]
    pub allow_insecure_http: bool,
    #[serde(default = "all_traces")]
    pub head_sample_ppm: u32,
    pub tail: Option<TailSampling>,
    #[serde(default)]
    pub filter: TraceFilter,
    #[serde(default)]
    pub resource: ResourceProcessor,
    #[serde(default)]
    pub limits: TraceLimits,
}

fn all_traces() -> u32 {
    1_000_000
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct TraceFilter {
    pub include_services: Vec<String>,
    pub drop_span_names: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct ResourceProcessor {
    pub set: BTreeMap<String, String>,
    pub remove: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct TailSampling {
    pub decision_wait_ms: u64,
    pub decision_ttl_ms: u64,
    pub max_traces: usize,
    pub sample_errors: bool,
    pub min_duration_ms: Option<u64>,
    pub fallback_sample_ppm: u32,
}

impl Default for TailSampling {
    fn default() -> Self {
        Self {
            decision_wait_ms: 2_000,
            decision_ttl_ms: 30_000,
            max_traces: 2_048,
            sample_errors: true,
            min_duration_ms: None,
            fallback_sample_ppm: 0,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct TraceLimits {
    pub max_request_bytes: usize,
    pub max_inflight_requests: usize,
    pub request_timeout_ms: u64,
    pub queue_items: usize,
    pub queue_bytes: usize,
    pub export_timeout_ms: u64,
    pub export_attempts: usize,
    pub retry_backoff_ms: u64,
    pub retry_max_delay_ms: u64,
}

impl Default for TraceLimits {
    fn default() -> Self {
        Self {
            max_request_bytes: 262_144,
            max_inflight_requests: 4,
            request_timeout_ms: 2_000,
            queue_items: 256,
            queue_bytes: 4_194_304,
            export_timeout_ms: 2_000,
            export_attempts: 3,
            retry_backoff_ms: 100,
            retry_max_delay_ms: 1_000,
        }
    }
}

impl TraceConfig {
    pub(super) fn validate(&self, http_bind: SocketAddr) -> Result<(), ConfigError> {
        self.validate_pipeline()?;
        if (!http_bind.ip().is_loopback() && !self.allow_remote_ingress)
            || self.grpc_bind.is_some_and(|addr| {
                addr.port() == 0
                    || addr.ip().is_multicast()
                    || matches!(addr.ip(), std::net::IpAddr::V4(ip) if ip.is_broadcast())
                    || addr.port() == http_bind.port()
                    || (!addr.ip().is_loopback() && !self.allow_remote_ingress)
            })
        {
            return Err(ConfigError::Traces);
        }
        Ok(())
    }

    pub fn validate_pipeline(&self) -> Result<(), ConfigError> {
        validate_url(&self.exporter_url, self.allow_insecure_http)
            .map_err(|_| ConfigError::Traces)?;
        if self
            .spool_dir
            .as_ref()
            .is_some_and(|path| path.as_os_str().is_empty() || !cfg!(unix))
            || self
                .exporter_token_env
                .as_deref()
                .is_some_and(|name| !valid_secret_env(name))
            || self
                .exporter_ca_file
                .as_ref()
                .is_some_and(|path| path.as_os_str().is_empty())
            || ((self.exporter_token_env.is_some() || self.exporter_ca_file.is_some())
                && self.exporter_url.scheme() != "https")
            || self.head_sample_ppm > all_traces()
        {
            return Err(ConfigError::Traces);
        }
        let limits = &self.limits;
        if !(256..=1_048_576).contains(&limits.max_request_bytes)
            || !(1..=32).contains(&limits.max_inflight_requests)
            || !(100..=30_000).contains(&limits.request_timeout_ms)
            || !(1..=8192).contains(&limits.queue_items)
            || !(limits.max_request_bytes..=67_108_864).contains(&limits.queue_bytes)
            || !(100..=30_000).contains(&limits.export_timeout_ms)
            || !(1..=5).contains(&limits.export_attempts)
            || !(1..=30_000).contains(&limits.retry_max_delay_ms)
            || !(1..=limits.retry_max_delay_ms).contains(&limits.retry_backoff_ms)
        {
            return Err(ConfigError::Traces);
        }
        if self.tail.as_ref().is_some_and(|tail| {
            !(50..=60_000).contains(&tail.decision_wait_ms)
                || !(50..=600_000).contains(&tail.decision_ttl_ms)
                || !(1..=65_536).contains(&tail.max_traces)
                || tail
                    .min_duration_ms
                    .is_some_and(|ms| !(1..=600_000).contains(&ms))
                || tail.fallback_sample_ppm > all_traces()
        }) {
            return Err(ConfigError::Traces);
        }
        let filter = &self.filter;
        let resource = &self.resource;
        if filter.include_services.len() + filter.drop_span_names.len() > 128
            || filter
                .include_services
                .iter()
                .chain(&filter.drop_span_names)
                .any(|name| name.is_empty() || name.len() > 1024)
            || resource.set.len() + resource.remove.len() > 32
            || resource
                .set
                .keys()
                .chain(&resource.remove)
                .any(|key| key.is_empty() || key.len() > 256)
            || resource.set.values().any(|value| value.len() > 4096)
            || resource
                .remove
                .iter()
                .any(|key| resource.set.contains_key(key))
        {
            return Err(ConfigError::Traces);
        }
        Ok(())
    }
}
