use std::collections::BTreeSet;

use artemis_auth::{decode_verifier, hash_token, matches};
use serde::Deserialize;

use crate::{
    config::Config,
    model::{Platform, Scope},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub enum Permission {
    #[serde(rename = "rum:read")]
    RumRead,
    #[serde(rename = "replay:read")]
    ReplayRead,
    #[serde(rename = "privacy:erase")]
    PrivacyErase,
    #[serde(rename = "symbols:write")]
    SymbolsWrite,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub tenant: String,
    pub id: String,
    pub public_key_sha256: String,
    #[serde(default)]
    pub origins: Vec<String>,
    pub platforms: Vec<Platform>,
}

impl Project {
    pub fn scope(&self) -> Scope {
        Scope {
            tenant: self.tenant.clone(),
            project: self.id.clone(),
        }
    }

    pub fn allows_platform(&self, platform: Platform) -> bool {
        self.platforms.contains(&platform)
    }

    pub fn allows_origin(&self, origin: &str) -> bool {
        self.origins.iter().any(|allowed| allowed == origin)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderCredential {
    pub tenant: String,
    pub project: String,
    pub token_sha256: String,
    pub permissions: Vec<Permission>,
}

#[derive(Clone, Debug)]
pub struct ReaderIdentity {
    pub scope: Scope,
    pub permissions: Vec<Permission>,
}

impl ReaderIdentity {
    pub fn allows(&self, permission: Permission) -> bool {
        self.permissions.contains(&permission)
    }
}

pub struct Keyring {
    projects: Vec<([u8; 32], Project)>,
    readers: Vec<([u8; 32], ReaderIdentity)>,
}

impl Keyring {
    pub fn new(config: &Config) -> Result<Self, &'static str> {
        if config.projects.is_empty()
            || config.projects.len() > 128
            || config.credentials.is_empty()
            || config.credentials.len() > 128
        {
            return Err("configure 1..128 projects and private credentials");
        }
        let mut projects: Vec<([u8; 32], Project)> = Vec::new();
        let mut scopes = BTreeSet::new();
        let mut tenants = BTreeSet::new();
        for project in &config.projects {
            if !valid_id(&project.tenant)
                || !valid_id(&project.id)
                || !scopes.insert((project.tenant.clone(), project.id.clone()))
            {
                return Err("invalid or duplicate project scope");
            }
            tenants.insert(project.tenant.clone());
            if tenants.len() > 32 {
                return Err("too many tenants");
            }
            let verifier =
                decode_verifier(&project.public_key_sha256).ok_or("invalid public key verifier")?;
            if projects.iter().any(|(other, _)| matches(other, &verifier)) {
                return Err("duplicate public key verifier");
            }
            if project.platforms.is_empty()
                || project.platforms.len() > 5
                || project
                    .platforms
                    .iter()
                    .enumerate()
                    .any(|(index, platform)| project.platforms[..index].contains(platform))
            {
                return Err("invalid or duplicate project platforms");
            }
            if project.origins.len() > 32
                || (project.platforms.contains(&Platform::Web) && project.origins.is_empty())
            {
                return Err("web projects require 1..32 exact origins");
            }
            let mut origins = BTreeSet::new();
            for origin in &project.origins {
                if !valid_origin(origin) || !origins.insert(origin) {
                    return Err("invalid or duplicate web origin");
                }
            }
            projects.push((verifier, project.clone()));
        }
        let mut readers: Vec<([u8; 32], ReaderIdentity)> = Vec::new();
        for credential in &config.credentials {
            if !scopes.contains(&(credential.tenant.clone(), credential.project.clone())) {
                return Err("private credential references an unknown project");
            }
            let verifier = decode_verifier(&credential.token_sha256)
                .ok_or("invalid private token verifier")?;
            if projects.iter().any(|(other, _)| matches(other, &verifier))
                || readers.iter().any(|(other, _)| matches(other, &verifier))
            {
                return Err("duplicate credential verifier or public/private key reuse");
            }
            if credential.permissions.is_empty()
                || credential.permissions.len() > 4
                || credential
                    .permissions
                    .iter()
                    .copied()
                    .collect::<BTreeSet<_>>()
                    .len()
                    != credential.permissions.len()
            {
                return Err("invalid or duplicate private permissions");
            }
            readers.push((
                verifier,
                ReaderIdentity {
                    scope: Scope {
                        tenant: credential.tenant.clone(),
                        project: credential.project.clone(),
                    },
                    permissions: credential.permissions.clone(),
                },
            ));
        }
        Ok(Self { projects, readers })
    }

    pub fn project_key(&self, token: &str) -> Option<&Project> {
        let digest = hash_token(token.as_bytes())?;
        let mut found = None;
        for (verifier, project) in &self.projects {
            if matches(verifier, &digest) {
                found = Some(project);
            }
        }
        found
    }

    pub fn reader(&self, token: &str) -> Option<ReaderIdentity> {
        let digest = hash_token(token.as_bytes())?;
        let mut found = None;
        for (verifier, reader) in &self.readers {
            if matches(verifier, &digest) {
                found = Some(reader.clone());
            }
        }
        found
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn valid_origin(origin: &str) -> bool {
    if origin.len() > 2_048 {
        return false;
    }
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    let local = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    matches!(url.scheme(), "https" | "http")
        && (url.scheme() == "https" || local)
        && url.username().is_empty()
        && url.password().is_none()
        && !url.host_str().is_some_and(|host| host.contains('*'))
        && url.query().is_none()
        && url.fragment().is_none()
        && url.origin().ascii_serialization() == origin
}
