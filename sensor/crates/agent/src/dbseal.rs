//! Database passwords sealed to this cluster's key (managed databases, phase
//! 17.3d). Artemis Insight seals a password to the public key of the
//! cluster's agent certificate and keeps only the sealed form; only this
//! cluster's agents, holding `collector.key`, can open it.
//!
//! ECIES over P-256: an ephemeral key agrees a secret with the cluster's key
//! (ECDH), HKDF-SHA256 (salt = ephemeral point || cluster point, info
//! `artemis-dbm-v1`) derives an AES-256-GCM key, and the associated data binds
//! the box to what it is for, so a box copied to another entry does not open.
//! core-api's side is `artemis.SealForAgent` (Go, crypto/ecdh + crypto/hkdf).

use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::hkdf::{Salt, HKDF_SHA256};
#[cfg(test)]
use ring::rand::{SecureRandom, SystemRandom};
#[cfg(test)]
use serde_json::json;
use serde_json::Value;

const INFO: &[u8] = b"artemis-dbm-v1";

/// The cluster's key from `collector.key` (PKCS#8 or SEC1 PEM).
pub fn secret_key(pem: &str) -> Result<SecretKey, String> {
    match rustls_pemfile::private_key(&mut pem.as_bytes()).map_err(|e| e.to_string())? {
        Some(rustls_pki_types::PrivateKeyDer::Pkcs8(k)) => {
            use p256::pkcs8::DecodePrivateKey;
            SecretKey::from_pkcs8_der(k.secret_pkcs8_der())
                .map_err(|e| format!("the key is not P-256: {e}"))
        }
        Some(rustls_pki_types::PrivateKeyDer::Sec1(k)) => {
            SecretKey::from_sec1_der(k.secret_sec1_der())
                .map_err(|e| format!("the key is not P-256: {e}"))
        }
        _ => Err("the key is neither PKCS#8 nor SEC1".into()),
    }
}

#[cfg(test)]
fn b64(data: &[u8]) -> String {
    crate::enroll::base64(data)
}

fn unb64(text: &str) -> Result<Vec<u8>, String> {
    crate::enroll::unbase64(text).map_err(|_| "not base64".to_string())
}

fn aead_key(shared: &[u8], ephemeral: &[u8], recipient: &[u8]) -> Result<LessSafeKey, String> {
    let salt = [ephemeral, recipient].concat();
    let prk = Salt::new(HKDF_SHA256, &salt).extract(shared);
    let info = [INFO];
    let okm = prk
        .expand(&info, &AES_256_GCM)
        .map_err(|_| "key derivation failed")?;
    Ok(LessSafeKey::new(UnboundKey::from(okm)))
}

/// Opens a box sealed to `key` for `aad`.
pub fn open(sealed: &Value, key: &SecretKey, aad: &str) -> Result<String, String> {
    if sealed["v"].as_u64() != Some(1) {
        return Err("unknown sealed box version".into());
    }
    let field = |name: &str| unb64(sealed[name].as_str().unwrap_or_default());
    let (epk, nonce, mut ct) = (field("epk")?, field("nonce")?, field("ct")?);
    let ephemeral =
        PublicKey::from_sec1_bytes(&epk).map_err(|_| "the sealed box's key is not on P-256")?;
    let shared = p256::ecdh::diffie_hellman(key.to_nonzero_scalar(), ephemeral.as_affine());
    let recipient = key.public_key().to_encoded_point(false);
    let aead = aead_key(shared.raw_secret_bytes(), &epk, recipient.as_bytes())?;
    let nonce = Nonce::try_assume_unique_for_key(&nonce).map_err(|_| "bad nonce")?;
    let plain = aead
        .open_in_place(nonce, Aad::from(aad.as_bytes()), &mut ct)
        .map_err(|_| "the sealed box does not open with this cluster's key (re-enter the password in Artemis Insight)")?;
    String::from_utf8(plain.to_vec()).map_err(|_| "the sealed text is not UTF-8".into())
}

#[cfg(test)]
/// Seals `plain` to `recipient` (an uncompressed or compressed SEC1 point) for `aad`.
pub fn seal(plain: &str, recipient: &[u8], aad: &str) -> Result<Value, String> {
    let rng = SystemRandom::new();
    let recipient_key =
        PublicKey::from_sec1_bytes(recipient).map_err(|_| "the recipient is not a P-256 key")?;
    let ephemeral = loop {
        let mut bytes = [0u8; 32];
        rng.fill(&mut bytes).map_err(|_| "no randomness")?;
        if let Ok(k) = SecretKey::from_slice(&bytes) {
            break k;
        }
    };
    let epk = ephemeral.public_key().to_encoded_point(false);
    let shared =
        p256::ecdh::diffie_hellman(ephemeral.to_nonzero_scalar(), recipient_key.as_affine());
    let point = recipient_key.to_encoded_point(false);
    let aead = aead_key(shared.raw_secret_bytes(), epk.as_bytes(), point.as_bytes())?;
    let mut nonce = [0u8; 12];
    rng.fill(&mut nonce).map_err(|_| "no randomness")?;
    let mut data = plain.as_bytes().to_vec();
    aead.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(aad.as_bytes()),
        &mut data,
    )
    .map_err(|_| "sealing failed")?;
    Ok(json!({"v": 1, "epk": b64(epk.as_bytes()), "nonce": b64(&nonce), "ct": b64(&data)}))
}

#[cfg(test)]
/// This cluster's public point (uncompressed SEC1), what Artemis Insight seals to.
pub fn public_point(key: &SecretKey) -> Vec<u8> {
    key.public_key().to_encoded_point(false).as_bytes().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> SecretKey {
        SecretKey::from_slice(&[7u8; 32]).unwrap()
    }

    #[test]
    fn opens_what_it_seals_only_for_the_same_purpose() {
        let k = key();
        let sealed = seal("p@ss;word", &public_point(&k), "c1/db1").unwrap();
        assert_eq!(open(&sealed, &k, "c1/db1").unwrap(), "p@ss;word");
        assert!(open(&sealed, &k, "c1/db2").is_err(), "another entry's box");
        let other = SecretKey::from_slice(&[9u8; 32]).unwrap();
        assert!(
            open(&sealed, &other, "c1/db1").is_err(),
            "another cluster's key"
        );
        let mut tampered = sealed.clone();
        tampered["v"] = json!(2);
        assert!(open(&tampered, &k, "c1/db1").is_err());
    }

    /// A box sealed by core-api (Go: artemis.SealForAgent) to the key of
    /// [7; 32]: both sides must agree on every step.
    #[test]
    fn opens_a_box_sealed_by_core_api() {
        let sealed: Value = serde_json::from_str(GO_VECTOR).unwrap();
        assert_eq!(
            open(&sealed, &key(), "demo-shop-dev/orders-db").unwrap(),
            "s3cret;pw"
        );
    }

    const GO_VECTOR: &str = include_str!("dbseal_go_vector.json");

    #[test]
    fn reads_the_cluster_key_in_both_pem_forms() {
        let pkcs8 = ring::signature::EcdsaKeyPair::generate_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_ASN1_SIGNING,
            &SystemRandom::new(),
        )
        .unwrap();
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            b64(pkcs8.as_ref())
        );
        let k = secret_key(&pem).unwrap();
        let sealed = seal("x", &public_point(&k), "a").unwrap();
        assert_eq!(open(&sealed, &k, "a").unwrap(), "x");
    }
}
