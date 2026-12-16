use std::{collections::BTreeSet, path::PathBuf};

use serde::Deserialize;

use super::{ConfigError, valid_secret_env, validate_url};

#[derive(Debug, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LogsConfig {
    pub exporter_url: url::Url,
    pub exporter_token_env: Option<String>,
    pub exporter_ca_file: Option<PathBuf>,
    pub spool_dir: Option<PathBuf>,
    #[serde(default)]
    pub allow_insecure_http: bool,
    #[serde(default)]
    pub limits: LogLimits,
    #[serde(default)]
    pub file: Vec<FileLogSource>,
    #[serde(default)]
    pub journal: Vec<JournalLogSource>,
    pub kubernetes: Option<KubernetesLogs>,
    #[serde(default)]
    pub ebpf: Vec<EbpfLogSource>,
}

#[derive(Debug, Deserialize, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct LogLimits {
    pub max_line_bytes: usize,
    pub batch_records: usize,
    pub poll_interval_ms: u64,
}

impl Default for LogLimits {
    fn default() -> Self {
        Self {
            max_line_bytes: 8192,
            batch_records: 32,
            poll_interval_ms: 250,
        }
    }
}

#[derive(Debug, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FileLogSource {
    pub path: PathBuf,
    pub name: String,
    #[serde(default)]
    pub from_beginning: bool,
    #[serde(default)]
    pub format: LogFormat,
    pub include: Option<String>,
    pub exclude: Option<String>,
    #[serde(default)]
    pub json_attributes: Vec<String>,
}

#[derive(Debug, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct JournalLogSource {
    pub unit: String,
    pub name: String,
    #[serde(default)]
    pub from_beginning: bool,
    pub include: Option<String>,
    pub exclude: Option<String>,
}

#[derive(Debug, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EbpfLogSource {
    pub socket: PathBuf,
    pub service_name: String,
    pub kind: EbpfLogKind,
    pub interval_secs: u64,
    pub capture_timeout_secs: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EbpfLogKind {
    Process,
    TcpConnect,
    NetworkIo,
    Dns,
}

impl EbpfLogKind {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Process => "ebpf_process_events",
            Self::TcpConnect => "ebpf_tcp_connect",
            Self::NetworkIo => "ebpf_network_io",
            Self::Dns => "ebpf_dns_udp",
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct KubernetesLogs {
    pub root: PathBuf,
    pub namespaces: Vec<String>,
    pub node_name_env: Option<String>,
    pub max_files: usize,
    pub discovery_interval_ms: u64,
    pub from_beginning: bool,
    pub include: Option<String>,
    pub exclude: Option<String>,
}

impl Default for KubernetesLogs {
    fn default() -> Self {
        Self {
            root: "/var/log/pods".into(),
            namespaces: Vec::new(),
            node_name_env: None,
            max_files: 128,
            discovery_interval_ms: 5_000,
            from_beginning: true,
            include: None,
            exclude: None,
        }
    }
}

pub fn kubernetes_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value.split('.').all(|part| {
            let valid_end = |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
            part.as_bytes().first().is_some_and(valid_end)
                && part.as_bytes().last().is_some_and(valid_end)
                && part.bytes().all(|byte| valid_end(&byte) || byte == b'-')
        })
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Text,
    Json,
    Cri,
}

impl LogsConfig {
    pub fn source_slots(&self) -> usize {
        self.ebpf_start_slot() + self.ebpf.len()
    }

    pub fn ebpf_start_slot(&self) -> usize {
        self.file.len()
            + self.journal.len()
            + self
                .kubernetes
                .as_ref()
                .map_or(0, |source| source.max_files)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_url(&self.exporter_url, self.allow_insecure_http)
            .map_err(|_| ConfigError::Logs)?;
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
        {
            return Err(ConfigError::Logs);
        }
        let limits = &self.limits;
        if !(64..=32_768).contains(&limits.max_line_bytes)
            || !(1..=64).contains(&limits.batch_records)
            || limits.max_line_bytes * limits.batch_records > 262_144
            || !(100..=10_000).contains(&limits.poll_interval_ms)
            || self.file.len() + self.journal.len() > 8
            || self.source_slots() == 0
            || (!cfg!(target_os = "linux") && !self.journal.is_empty())
            || self.ebpf.len() > 4
            || (!self.ebpf.is_empty() && (!cfg!(unix) || limits.max_line_bytes < 1024))
        {
            return Err(ConfigError::Logs);
        }
        if let Some(source) = &self.kubernetes {
            let mut namespaces = BTreeSet::new();
            if !cfg!(target_os = "linux")
                || limits.max_line_bytes < 16_512
                || !source.root.is_absolute()
                || source
                    .root
                    .components()
                    .any(|part| part == std::path::Component::ParentDir)
                || !(1..=240).contains(&source.max_files)
                || !(250..=60_000).contains(&source.discovery_interval_ms)
                || source
                    .node_name_env
                    .as_deref()
                    .is_some_and(|name| !valid_secret_env(name))
                || source.namespaces.len() > 128
                || source.namespaces.iter().any(|name| {
                    name.len() > 63
                        || name.contains('.')
                        || !kubernetes_name(name)
                        || !namespaces.insert(name)
                })
                || source
                    .include
                    .iter()
                    .chain(source.exclude.iter())
                    .any(|value| value.is_empty() || value.len() > 256)
            {
                return Err(ConfigError::Logs);
            }
        }
        let mut names = BTreeSet::new();
        for source in &self.file {
            if !source.path.is_absolute()
                || source.name.is_empty()
                || source.name.len() > 128
                || !names.insert(&source.name)
                || source
                    .include
                    .iter()
                    .chain(source.exclude.iter())
                    .any(|value| value.is_empty() || value.len() > 256)
                || (source.format != LogFormat::Json && !source.json_attributes.is_empty())
                || (source.format == LogFormat::Cri && limits.max_line_bytes < 16_512)
                || source.json_attributes.len() > 8
            {
                return Err(ConfigError::Logs);
            }
            let mut fields = BTreeSet::new();
            if source
                .json_attributes
                .iter()
                .any(|field| field.is_empty() || field.len() > 64 || !fields.insert(field))
            {
                return Err(ConfigError::Logs);
            }
        }
        for source in &self.journal {
            if source.name.is_empty()
                || source.name.len() > 128
                || !names.insert(&source.name)
                || source.unit.len() > 128
                || !source.unit.ends_with(".service")
                || !source
                    .unit
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                || !source.unit.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'@')
                })
                || source
                    .include
                    .iter()
                    .chain(source.exclude.iter())
                    .any(|value| value.is_empty() || value.len() > 256)
            {
                return Err(ConfigError::Logs);
            }
        }
        let mut sockets = BTreeSet::new();
        for source in &self.ebpf {
            let socket = source.socket.as_os_str().as_encoded_bytes();
            if !source.socket.is_absolute()
                || socket.len() > 103
                || socket.contains(&0)
                || !sockets.insert(&source.socket)
                || source.service_name.is_empty()
                || source.service_name.len() > 128
                || source.service_name.chars().any(char::is_control)
                || !(2..=3600).contains(&source.interval_secs)
                || !(1..=310).contains(&source.capture_timeout_secs)
                || source.capture_timeout_secs >= source.interval_secs
            {
                return Err(ConfigError::Logs);
            }
        }
        Ok(())
    }
}
