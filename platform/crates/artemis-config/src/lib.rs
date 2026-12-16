use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use thiserror::Error;

pub const MAX_CONFIG_BYTES: usize = 65_536;

pub mod gateway;
mod logs;
mod metric_rules;
mod profiles;
mod relabel;
mod traces;
pub use gateway::{GatewayConfig, GatewayLimits, GatewayTenant, GatewayTls};
pub use logs::{
    EbpfLogKind, EbpfLogSource, FileLogSource, JournalLogSource, KubernetesLogs, LogFormat,
    LogLimits, LogsConfig, kubernetes_name,
};
pub use metric_rules::{MetricReducer, MetricRule};
pub use profiles::{ProfileKind, ProfileTarget, ProfilesConfig};
pub use relabel::MetricRelabel;
pub use traces::{TailSampling, TraceConfig};

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    pub server: ServerConfig,
    pub logging: LoggingConfig,
    pub metrics: Option<MetricsConfig>,
    pub logs: Option<LogsConfig>,
    pub traces: Option<TraceConfig>,
    pub profiles: Option<ProfilesConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    pub bind: SocketAddr,
    pub shutdown_timeout_secs: u64,
    pub allow_remote_metrics: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 8080)),
            shutdown_timeout_secs: 10,
            allow_remote_metrics: false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MetricsConfig {
    pub exporter_url: url::Url,
    pub grpc_bind: Option<SocketAddr>,
    #[serde(default)]
    pub exporter_protocol: MetricsProtocol,
    #[serde(default)]
    pub exporter_token_env: Option<String>,
    #[serde(default)]
    pub exporter_ca_file: Option<PathBuf>,
    #[serde(default)]
    pub allow_insecure_http: bool,
    #[serde(default)]
    pub spool_dir: Option<PathBuf>,
    #[serde(default)]
    pub limits: PipelineLimits,
    #[serde(default)]
    pub filter: MetricFilter,
    #[serde(default)]
    pub process: Vec<MetricRule>,
    #[serde(default)]
    pub scrape: Vec<ScrapeTarget>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MetricsProtocol {
    #[default]
    OtlpHttp,
    PrometheusRemoteWrite,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct PipelineLimits {
    pub max_request_bytes: usize,
    pub max_inflight_requests: usize,
    pub request_timeout_ms: u64,
    pub queue_items: usize,
    pub queue_bytes: usize,
    pub batch_samples: usize,
    pub batch_bytes: usize,
    pub flush_interval_ms: u64,
    pub max_active_series: usize,
    pub max_series_bytes: usize,
    pub series_ttl_secs: u64,
    pub export_timeout_ms: u64,
    pub export_attempts: usize,
    pub retry_backoff_ms: u64,
    pub retry_max_delay_ms: u64,
}

impl Default for PipelineLimits {
    fn default() -> Self {
        Self {
            max_request_bytes: 262_144,
            max_inflight_requests: 4,
            request_timeout_ms: 2_000,
            queue_items: 32,
            queue_bytes: 4_194_304,
            batch_samples: 1_024,
            batch_bytes: 262_144,
            flush_interval_ms: 1_000,
            max_active_series: 2_048,
            max_series_bytes: 2_097_152,
            series_ttl_secs: 300,
            export_timeout_ms: 2_000,
            export_attempts: 3,
            retry_backoff_ms: 100,
            retry_max_delay_ms: 5_000,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct MetricFilter {
    pub include_names: Vec<String>,
    pub drop_names: Vec<String>,
    pub required_labels: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ScrapeTarget {
    pub url: url::Url,
    pub job: String,
    #[serde(default = "default_scrape_interval")]
    pub interval_ms: u64,
    #[serde(default)]
    pub metric_relabel_configs: Vec<MetricRelabel>,
}

fn default_scrape_interval() -> u64 {
    15_000
}

impl MetricsConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        let fail = || ConfigError::Metrics;
        let l = &self.limits;
        if !(256..=1_048_576).contains(&l.max_request_bytes)
            || !(1..=32).contains(&l.max_inflight_requests)
            || !(100..=30_000).contains(&l.request_timeout_ms)
            || !(1..=1_024).contains(&l.queue_items)
            || !(256..=67_108_864).contains(&l.queue_bytes)
            || !(1..=10_000).contains(&l.batch_samples)
            || !(256..=1_048_576).contains(&l.batch_bytes)
            || l.max_request_bytes > l.batch_bytes
            || l.batch_bytes > l.queue_bytes
            || !(10..=60_000).contains(&l.flush_interval_ms)
            || !(1..=100_000).contains(&l.max_active_series)
            || !(256..=67_108_864).contains(&l.max_series_bytes)
            || !(1..=86_400).contains(&l.series_ttl_secs)
            || !(100..=30_000).contains(&l.export_timeout_ms)
            || !(1..=5).contains(&l.export_attempts)
            || !(1..=5_000).contains(&l.retry_backoff_ms)
            || !(1..=30_000).contains(&l.retry_max_delay_ms)
            || l.retry_backoff_ms > l.retry_max_delay_ms
            || self.scrape.len() > 16
            || self
                .spool_dir
                .as_ref()
                .is_some_and(|path| path.as_os_str().is_empty())
            || (self.exporter_protocol == MetricsProtocol::PrometheusRemoteWrite
                && (self.scrape.is_empty() || self.grpc_bind.is_some()))
        {
            return Err(fail());
        }
        validate_url(&self.exporter_url, self.allow_insecure_http)?;
        if self
            .exporter_token_env
            .as_ref()
            .is_some_and(|name| !valid_secret_env(name))
            || self
                .exporter_ca_file
                .as_ref()
                .is_some_and(|path| path.as_os_str().is_empty())
            || ((self.exporter_token_env.is_some() || self.exporter_ca_file.is_some())
                && self.exporter_url.scheme() != "https")
        {
            return Err(fail());
        }
        for target in &self.scrape {
            validate_url(&target.url, self.allow_insecure_http)?;
            if target.job.is_empty()
                || target.job.len() > 128
                || !(100..=3_600_000).contains(&target.interval_ms)
                || target.metric_relabel_configs.len() > 16
            {
                return Err(fail());
            }
        }
        if self.filter.include_names.len() + self.filter.drop_names.len() > 256
            || self.filter.required_labels.len() > 32
            || self
                .filter
                .include_names
                .iter()
                .chain(&self.filter.drop_names)
                .any(|name| name.is_empty() || name.len() > 256)
            || self
                .filter
                .required_labels
                .iter()
                .any(|(key, value)| key.is_empty() || key.len() > 256 || value.len() > 256)
        {
            return Err(fail());
        }
        metric_rules::validate(&self.process)
    }
}

fn valid_secret_env(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.as_bytes()[0].is_ascii_digit()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

fn validate_url(url: &url::Url, allow_insecure_http: bool) -> Result<(), ConfigError> {
    let loopback = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.query().is_some()
        || !(url.scheme() == "https"
            || (url.scheme() == "http" && (loopback || allow_insecure_http)))
    {
        return Err(ConfigError::MetricsUrl);
    }
    Ok(())
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LoggingConfig {
    pub level: LogLevel,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("{0}")]
    Gateway(&'static str),
    #[error("cannot read configuration: {0}")]
    Io(#[from] std::io::Error),
    #[error("configuration exceeds the 65536-byte limit")]
    TooLarge,
    #[error("configuration must be UTF-8")]
    Encoding,
    // TOML errors can include source lines; do not print input in operational logs.
    #[error("invalid TOML configuration or unknown field")]
    Parse(#[source] toml::de::Error),
    #[error("server.bind must use a nonzero port")]
    ZeroPort,
    #[error("server.bind must not be a multicast or broadcast address")]
    InvalidAddress,
    #[error("server.shutdown_timeout_secs must be between 1 and 300")]
    ShutdownTimeout,
    #[error("invalid metrics limits, filter, or scrape configuration")]
    Metrics,
    #[error(
        "metrics URLs require HTTPS (or explicit local HTTP), without credentials, query, or fragment"
    )]
    MetricsUrl,
    #[error("invalid log exporter, source, or resource limits")]
    Logs,
    #[error("invalid agent trace exporter, listener, processor, or resource limits")]
    Traces,
    #[error("invalid agent profile exporter, socket target, or capture limits")]
    Profiles,
    #[error(
        "non-loopback metrics ingress requires server.allow_remote_metrics = true; use only on a trusted development network"
    )]
    RemoteMetrics,
}

impl AgentConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::parse(&read_config(path)?)
    }

    pub fn read(reader: impl Read) -> Result<Self, ConfigError> {
        Self::parse(&read_config_contents(reader)?)
    }

    pub fn parse(source: &str) -> Result<Self, ConfigError> {
        if source.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::TooLarge);
        }
        let config: Self = toml::from_str(source).map_err(ConfigError::Parse)?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_agent(self)
    }
}

pub fn read_config(path: impl AsRef<Path>) -> Result<String, ConfigError> {
    read_config_contents(File::open(path)?)
}

fn read_config_contents(reader: impl Read) -> Result<String, ConfigError> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_CONFIG_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(ConfigError::TooLarge);
    }
    String::from_utf8(bytes).map_err(|_| ConfigError::Encoding)
}

fn validate_agent(config: &AgentConfig) -> Result<(), ConfigError> {
    if config.server.bind.port() == 0 {
        return Err(ConfigError::ZeroPort);
    }
    let address = config.server.bind.ip();
    if address.is_multicast() || matches!(address, std::net::IpAddr::V4(ip) if ip.is_broadcast()) {
        return Err(ConfigError::InvalidAddress);
    }
    if !(1..=300).contains(&config.server.shutdown_timeout_secs) {
        return Err(ConfigError::ShutdownTimeout);
    }
    if let Some(metrics) = &config.metrics {
        metrics.validate()?;
        if (!address.is_loopback()
            || metrics
                .grpc_bind
                .is_some_and(|addr| !addr.ip().is_loopback()))
            && !config.server.allow_remote_metrics
        {
            return Err(ConfigError::RemoteMetrics);
        }
        if metrics.grpc_bind.is_some_and(|bind| {
            bind.port() == 0
                || bind.ip().is_multicast()
                || matches!(bind.ip(), std::net::IpAddr::V4(ip) if ip.is_broadcast())
                || bind.port() == config.server.bind.port()
                || config
                    .traces
                    .as_ref()
                    .and_then(|traces| traces.grpc_bind)
                    .is_some_and(|traces| traces != bind && traces.port() == bind.port())
        }) {
            return Err(ConfigError::Metrics);
        }
    }
    if let Some(logs) = &config.logs {
        logs.validate()?;
    }
    if let Some(traces) = &config.traces {
        traces.validate(config.server.bind)?;
    }
    if let Some(profiles) = &config.profiles {
        profiles.validate()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_loopback_and_bounded() {
        let config = AgentConfig::parse("").unwrap();
        assert!(config.server.bind.ip().is_loopback());
        assert_eq!(config.server.bind.port(), 8080);
        assert_eq!(config.server.shutdown_timeout_secs, 10);
        assert_eq!(config.logging.level, LogLevel::Info);
    }

    #[test]
    fn unknown_fields_are_rejected_at_each_level() {
        for source in [
            "typo = true",
            "[server]\nport = 1234",
            "[logging]\nverbose = true",
        ] {
            assert!(matches!(
                AgentConfig::parse(source),
                Err(ConfigError::Parse(_))
            ));
        }
    }

    #[test]
    fn rejects_invalid_and_unbounded_settings() {
        for source in [
            "[server]\nbind = '127.0.0.1:0'",
            "[server]\nbind = 'localhost:8080'",
            "[server]\nbind = '224.0.0.1:8080'",
            "[server]\nbind = '255.255.255.255:8080'",
            "[server]\nshutdown_timeout_secs = 0",
            "[server]\nshutdown_timeout_secs = 301",
            "[logging]\nlevel = 'verbose'",
        ] {
            assert!(AgentConfig::parse(source).is_err(), "accepted {source}");
        }
    }

    #[test]
    fn accepts_ipv6_and_boundary_timeouts() {
        for seconds in [1, 300] {
            let source =
                format!("[server]\nbind = '[::1]:8081'\nshutdown_timeout_secs = {seconds}");
            assert!(AgentConfig::parse(&source).is_ok());
        }
    }

    #[test]
    fn metrics_grpc_listener_can_share_the_trace_endpoint() {
        let metrics = "[metrics]\nexporter_url = 'http://127.0.0.1:9009/v1/metrics'\n";
        let traces = "[traces]\nexporter_url = 'http://127.0.0.1:9011/v1/traces'\ngrpc_bind = '127.0.0.1:4317'\n";
        let shared = format!("{metrics}grpc_bind = '127.0.0.1:4317'\n{traces}");
        assert!(AgentConfig::parse(&shared).is_ok());
        assert!(
            AgentConfig::parse(&format!("{metrics}grpc_bind = '127.0.0.1:14317'\n{traces}"))
                .is_ok()
        );
        for address in [
            "0.0.0.0:4317",
            "127.0.0.1:0",
            "127.0.0.1:8080",
            "127.0.0.2:4317",
        ] {
            assert!(
                AgentConfig::parse(&format!("{metrics}grpc_bind = '{address}'\n{traces}")).is_err(),
                "accepted {address}"
            );
        }
        assert!(AgentConfig::parse(&format!(
            "{metrics}grpc_bind = '127.0.0.1:4317'\nexporter_protocol = 'prometheus_remote_write'\n\
             [[metrics.scrape]]\nurl = 'http://127.0.0.1:9090/metrics'\njob = 'test'"
        )).is_err());
    }

    #[test]
    fn limits_input_before_parsing() {
        assert!(matches!(
            AgentConfig::parse(&"x".repeat(MAX_CONFIG_BYTES + 1)),
            Err(ConfigError::TooLarge)
        ));
    }

    #[test]
    fn parser_errors_do_not_echo_config_values() {
        let error = AgentConfig::parse("secret = 'do-not-log-me'").unwrap_err();
        assert!(!error.to_string().contains("do-not-log-me"));
    }

    #[test]
    fn checked_in_configs_are_valid() {
        AgentConfig::parse(include_str!("../../../configs/agent.toml")).unwrap();
        AgentConfig::parse(include_str!("../../../configs/agent.docker.toml")).unwrap();
        AgentConfig::parse(include_str!("../../../configs/agent.metrics.toml")).unwrap();
        AgentConfig::parse(include_str!("../../../configs/agent.logs.toml")).unwrap();
        AgentConfig::parse(include_str!("../../../configs/agent.traces.toml")).unwrap();
        AgentConfig::parse(include_str!("../../../tests/compatibility/agent.toml")).unwrap();
    }

    #[test]
    fn log_sources_require_bounded_files_and_verified_credential_transport() {
        assert!(AgentConfig::parse("").unwrap().logs.is_none());
        let config = include_str!("../../../configs/agent.logs.toml");
        for invalid in [
            config.replace("https://", "http://"),
            config.replace("8192", "16384"),
            config.replace("/var/log/application/events.jsonl", "relative.jsonl"),
            config.replace("\"request_id\"", "\"level\""),
        ] {
            assert!(matches!(
                AgentConfig::parse(&invalid),
                Err(ConfigError::Logs)
            ));
        }
    }

    #[test]
    fn metrics_is_opt_in_and_validates_urls_and_remote_ingress() {
        assert!(AgentConfig::parse("").unwrap().metrics.is_none());
        for url in [
            "http://example.com/v1/metrics",
            "ftp://localhost/test",
            "https://user:secret@example.com/v1/metrics",
            "https://example.com/v1/metrics?token=secret",
            "https://example.com/v1/metrics#fragment",
        ] {
            assert!(AgentConfig::parse(&format!("[metrics]\nexporter_url='{url}'")).is_err());
        }
        assert!(
            AgentConfig::parse("[metrics]\nexporter_url='https://example.com/v1/metrics'").is_ok()
        );
        assert!(AgentConfig::parse("[server]\nbind='0.0.0.0:8080'\n[metrics]\nexporter_url='http://127.0.0.1:4318/v1/metrics'").is_err());
        assert!(AgentConfig::parse("[server]\nbind='0.0.0.0:8080'\nallow_remote_metrics=true\n[metrics]\nexporter_url='http://collector:4318/v1/metrics'\nallow_insecure_http=true").is_ok());
    }

    #[test]
    fn metrics_rejects_inconsistent_or_unbounded_resource_settings() {
        for limits in [
            "queue_items=0",
            "queue_bytes=128",
            "batch_bytes=256",
            "max_inflight_requests=0",
            "export_attempts=0",
            "export_attempts=6",
            "retry_backoff_ms=5001",
            "max_active_series=0",
            "series_ttl_secs=0",
            "request_timeout_ms=0",
        ] {
            let source = format!(
                "[metrics]\nexporter_url='http://127.0.0.1:4318/v1/metrics'\n[metrics.limits]\n{limits}"
            );
            assert!(AgentConfig::parse(&source).is_err(), "accepted {limits}");
        }
    }
}
