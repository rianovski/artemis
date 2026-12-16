use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub fn hash_token(token: &[u8]) -> Option<[u8; 32]> {
    if !(32..=256).contains(&token.len()) || !token.iter().all(|b| (0x21..=0x7e).contains(b)) {
        return None;
    }
    Some(Sha256::digest(token).into())
}

pub fn decode_verifier(source: &str) -> Option<[u8; 32]> {
    if source.len() != 64 {
        return None;
    }
    let mut result = [0; 32];
    for (i, chunk) in source.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let high = (chunk[0] as char).to_digit(16)?;
        let low = (chunk[1] as char).to_digit(16)?;
        result[i] = ((high << 4) | low) as u8;
    }
    Some(result)
}

pub fn matches(verifier: &[u8; 32], digest: &[u8; 32]) -> bool {
    bool::from(verifier.ct_eq(digest))
}
pub fn encode_verifier(digest: &[u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn bearer(source: &str) -> Option<&str> {
    let (scheme, rest) = source.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = rest.trim_start_matches(' ');
    hash_token(token.as_bytes())?;
    Some(token)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Read,
    Write,
    ReadWrite,
}
impl Access {
    pub fn can_read(self) -> bool {
        matches!(self, Self::Read | Self::ReadWrite)
    }
    pub fn can_write(self) -> bool {
        matches!(self, Self::Write | Self::ReadWrite)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credential {
    pub tenant: String,
    pub token_sha256: String,
    pub access: Access,
}

struct Key {
    tenant: String,
    verifier: [u8; 32],
    access: Access,
}
pub struct Keyring {
    keys: Vec<Key>,
}

impl Keyring {
    pub fn new(credentials: &[Credential]) -> Result<Self, &'static str> {
        if credentials.is_empty() || credentials.len() > 128 {
            return Err("configure 1..128 credentials");
        }
        let mut keys: Vec<Key> = Vec::new();
        for credential in credentials {
            if credential.tenant.is_empty()
                || credential.tenant.len() > 64
                || !credential
                    .tenant
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            {
                return Err("invalid credential tenant");
            }
            let verifier =
                decode_verifier(&credential.token_sha256).ok_or("invalid token verifier")?;
            if keys.iter().any(|key| matches(&key.verifier, &verifier)) {
                return Err("duplicate token verifier");
            }
            keys.push(Key {
                tenant: credential.tenant.clone(),
                verifier,
                access: credential.access,
            });
        }
        Ok(Self { keys })
    }

    pub fn authenticate(&self, authorization: &str) -> Option<(&str, Access)> {
        let digest = hash_token(bearer(authorization)?.as_bytes())?;
        let mut found = None;
        for key in &self.keys {
            if matches(&key.verifier, &digest) {
                found = Some((key.tenant.as_str(), key.access));
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bearer_case_spaces_roles_and_duplicate_verifiers() {
        let token = "a".repeat(43);
        let credential = Credential {
            tenant: "alpha".into(),
            token_sha256: encode_verifier(&hash_token(token.as_bytes()).unwrap()),
            access: Access::Read,
        };
        let keyring = Keyring::new(std::slice::from_ref(&credential)).unwrap();
        assert_eq!(
            keyring.authenticate(&format!("bEaReR   {token}")),
            Some(("alpha", Access::Read))
        );
        assert!(keyring.authenticate(&format!("Basic {token}")).is_none());
        assert!(keyring.authenticate(&format!("Bearer {token} ")).is_none());
        assert!(keyring.authenticate(&format!("Bearer\t{token}")).is_none());
        assert!(
            keyring
                .authenticate(&format!("Bearer {}", "b".repeat(43)))
                .is_none()
        );
        assert!(Keyring::new(&[credential.clone(), credential]).is_err());
        assert!(Access::Read.can_read());
        assert!(!Access::Read.can_write());
        assert!(Access::Write.can_write());
        assert!(!Access::Write.can_read());
    }
}
