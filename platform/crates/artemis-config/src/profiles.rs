use std::{collections::BTreeSet, path::PathBuf};

use serde::Deserialize;
use url::{Host, Url};

use super::{ConfigError, valid_secret_env, validate_url};

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProfilesConfig {
    pub exporter_url: Url,
    pub exporter_token_env: String,
    pub exporter_ca_file: Option<PathBuf>,
    #[serde(default)]
    pub allow_local_http: bool,
    pub target: Vec<ProfileTarget>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProfileTarget {
    pub socket: PathBuf,
    pub kind: ProfileKind,
    pub service_name: String,
    pub interval_secs: u64,
    pub capture_timeout_secs: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ProfileKind {
    Cpu,
    OffCpu,
}

impl ProfileKind {
    pub fn sample_type(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::OffCpu => "off_cpu",
        }
    }

    pub fn profile_name(self) -> &'static str {
        match self {
            Self::Cpu => "ebpf_cpu",
            Self::OffCpu => "ebpf_off_cpu",
        }
    }
}

impl ProfilesConfig {
    pub fn validate(&self) -> Result<(), ConfigError> {
        validate_url(&self.exporter_url, false).map_err(|_| ConfigError::Profiles)?;
        let http = self.exporter_url.scheme() == "http";
        let loopback_ip = match self.exporter_url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        };
        if !cfg!(unix)
            || self.exporter_url.path() != "/api/v1/profiles"
            || !valid_secret_env(&self.exporter_token_env)
            || (http && (!self.allow_local_http || !loopback_ip || self.exporter_ca_file.is_some()))
            || self
                .exporter_ca_file
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
            || !(1..=4).contains(&self.target.len())
        {
            return Err(ConfigError::Profiles);
        }
        let mut sockets = BTreeSet::new();
        for target in &self.target {
            let socket = target.socket.as_os_str().as_encoded_bytes();
            if !target.socket.is_absolute()
                || socket.len() > 103
                || socket.contains(&0)
                || !sockets.insert(&target.socket)
                || target.service_name.is_empty()
                || target.service_name.len() > 128
                || target.service_name.chars().any(char::is_control)
                || !(2..=3600).contains(&target.interval_secs)
                || !(1..=310).contains(&target.capture_timeout_secs)
                || target.capture_timeout_secs >= target.interval_secs
            {
                return Err(ConfigError::Profiles);
            }
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::AgentConfig;

    #[test]
    fn restricts_profile_sockets_and_plaintext_credentials() {
        let baseline = include_str!("../../../configs/agent.profiles.toml");
        assert!(AgentConfig::parse(baseline).is_ok());
        for (from, to) in [
            ("allow_local_http = true", "allow_local_http = false"),
            ("http://127.0.0.1:", "http://localhost:"),
            ("http://127.0.0.1:", "http://192.0.2.1:"),
            ("/api/v1/profiles\"", "/api/v1/profiles?name=spoofed\""),
            ("/run/artemis-profile/cpu.sock", "relative.sock"),
            ("interval_secs = 30", "interval_secs = 12"),
        ] {
            assert!(
                matches!(
                    AgentConfig::parse(&baseline.replace(from, to)),
                    Err(ConfigError::Profiles)
                ),
                "{from}"
            );
        }
    }
}
