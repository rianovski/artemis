//! Signatures on agent releases: the cluster image and the host packages.
//!
//! The private key stays with whoever publishes releases; `keys.txt` holds the
//! public ones and is built into the agent. A signature covers what is
//! released (`image`, `linux` or `windows`), its version and its digest, so
//! one release's signature is worth nothing on another.

use ring::signature::{Ed25519KeyPair, UnparsedPublicKey, ED25519};

/// The keys built into this binary.
pub const KEYS: &str = include_str!("../keys.txt");

/// What is signed.
pub fn message(kind: &str, version: &str, digest: &str) -> String {
    let digest = digest.trim_start_matches("sha256:").to_ascii_lowercase();
    format!("artemis release v1\n{kind}\n{version}\n{digest}\n")
}

fn keys(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .filter(|line| !line.is_empty())
}

/// Checks a release against the built-in keys. `Ok` when there are none:
/// then releases are not signed.
pub fn check(kind: &str, version: &str, digest: &str, signature: &str) -> Result<(), String> {
    check_with(KEYS, kind, version, digest, signature)
}

fn check_with(
    text: &str,
    kind: &str,
    version: &str,
    digest: &str,
    signature: &str,
) -> Result<(), String> {
    if keys(text).next().is_none() {
        return Ok(());
    }
    let hex = digest.trim_start_matches("sha256:");
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{version} is not named by its digest"));
    }
    if signature.is_empty() {
        return Err(format!("{version} is not signed"));
    }
    let bytes = decode(signature).ok_or_else(|| format!("{version}: unreadable signature"))?;
    let message = message(kind, version, digest);
    keys(text)
        .filter_map(decode)
        .any(|key| {
            UnparsedPublicKey::new(&ED25519, key)
                .verify(message.as_bytes(), &bytes)
                .is_ok()
        })
        .then_some(())
        .ok_or_else(|| format!("{version}: the signature is not from a key this agent trusts"))
}

/// Signs a release with a PKCS#8 private key.
pub fn sign(pkcs8: &[u8], kind: &str, version: &str, digest: &str) -> Result<String, String> {
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|e| format!("private key: {e}"))?;
    Ok(encode(
        pair.sign(message(kind, version, digest).as_bytes())
            .as_ref(),
    ))
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let word = chunk
            .iter()
            .enumerate()
            .fold(0u32, |word, (i, b)| word | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(word >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub fn decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim().trim_end_matches('=');
    let mut out = Vec::new();
    let (mut word, mut bits) = (0u32, 0);
    for c in text.bytes() {
        word = word << 6 | ALPHABET.iter().position(|a| *a == c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((word >> bits) as u8);
            word &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::{rand::SystemRandom, signature::KeyPair};

    fn pair() -> (Vec<u8>, String) {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let public = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        (
            pkcs8.as_ref().to_vec(),
            encode(public.public_key().as_ref()),
        )
    }

    #[test]
    fn only_the_release_that_was_signed_passes() {
        let (private, public) = pair();
        let (other, next) = pair();
        let keys = format!("# old and next\n{public}\n{next} # next\n");
        let digest = "ab".repeat(32);
        let good = sign(&private, "linux", "v1.2.3", &digest).unwrap();
        let check = |keys: &str, kind: &str, version: &str, digest: &str, signature: &str| {
            check_with(keys, kind, version, digest, signature)
        };
        assert_eq!(check(&keys, "linux", "v1.2.3", &digest, &good), Ok(()));
        let named = format!("sha256:{}", digest.to_uppercase());
        assert_eq!(check(&keys, "linux", "v1.2.3", &named, &good), Ok(()));
        let by_next = sign(&other, "linux", "v1.2.3", &digest).unwrap();
        assert_eq!(check(&keys, "linux", "v1.2.3", &digest, &by_next), Ok(()));

        assert!(check(&keys, "windows", "v1.2.3", &digest, &good).is_err());
        assert!(check(&keys, "linux", "v1.2.4", &digest, &good).is_err());
        assert!(check(&keys, "linux", "v1.2.3", &"ac".repeat(32), &good).is_err());
        assert!(check(&keys, "linux", "v1.2.3", "", &good).is_err());
        for bad in ["", "????", "AAAA"] {
            assert!(check(&keys, "linux", "v1.2.3", &digest, bad).is_err());
        }
        assert!(check(&next, "linux", "v1.2.3", &digest, &good).is_err());
    }

    #[test]
    fn without_a_key_nothing_is_checked() {
        assert_eq!(check_with("# none\n\n", "linux", "v1", "", ""), Ok(()));
    }

    #[test]
    fn a_key_that_cannot_be_read_does_not_turn_checking_off() {
        assert!(check_with("not a key", "linux", "v1", &"ab".repeat(32), "AAAA").is_err());
    }

    #[test]
    fn the_built_in_keys_are_keys() {
        for key in keys(KEYS) {
            assert_eq!(decode(key).map(|key| key.len()), Some(32), "{key}");
        }
    }

    #[test]
    fn base64_round_trips() {
        for (text, bytes) in [
            ("", &b""[..]),
            ("Zg==", b"f"),
            ("Zm8=", b"fo"),
            ("Zm9v", b"foo"),
        ] {
            assert_eq!(encode(bytes), text);
            assert_eq!(decode(text).unwrap(), bytes);
        }
        assert_eq!(decode("Zm9*"), None);
    }
}
