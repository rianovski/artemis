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
//!
//! Version 2 is hybrid: the secret is also agreed with ML-KEM-768 (FIPS 203),
//! so a box recorded today does not open for a quantum computer that breaks
//! P-256 later, nor when only ML-KEM turns out weak. HKDF takes the ECDH
//! secret || the ML-KEM secret, the salt also covers the ML-KEM ciphertext and
//! public key, and the info is `artemis-dbm-v2`. Artemis Insight seals this way
//! once the agent has announced its ML-KEM key; boxes of version 1 still open.
//!
//! The ML-KEM key is random, never derived from the P-256 key (breaking that
//! one would then give both). It is a second PEM block in `collector.key`,
//! which every reader of the first block skips: the file is already mounted
//! where it is needed, so an image update is enough here too.

use aws_lc_rs::kem::{Ciphertext, DecapsulationKey, ML_KEM_768};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::hkdf::{Salt, HKDF_SHA256};
use ring::rand::{SecureRandom, SystemRandom};
#[cfg(test)]
use serde_json::json;
use serde_json::Value;

const INFO: &[u8] = b"artemis-dbm-v1";
const INFO_HYBRID: &[u8] = b"artemis-dbm-v2";

const KEM_BEGIN: &str = "-----BEGIN ARTEMIS ML-KEM-768 KEY-----";
const KEM_END: &str = "-----END ARTEMIS ML-KEM-768 KEY-----";
/// Where FIPS 203 keeps the public key inside the decapsulation key.
const KEM_PUBLIC: std::ops::Range<usize> = 1152..2336;

/// The ML-KEM-768 key passwords are sealed to, beside the certificate's key.
pub struct KemKey {
    key: DecapsulationKey,
    public: Vec<u8>,
}

impl KemKey {
    fn from_bytes(bytes: &[u8]) -> Result<KemKey, String> {
        let key = DecapsulationKey::new(&ML_KEM_768, bytes)
            .map_err(|e| format!("the ML-KEM key cannot be read: {e}"))?;
        Ok(KemKey {
            key,
            public: bytes[KEM_PUBLIC].to_vec(),
        })
    }

    /// The key in `collector.key`, or None when there is none yet.
    pub fn from_pem(pem: &str) -> Result<Option<KemKey>, String> {
        let Some((_, rest)) = pem.split_once(KEM_BEGIN) else {
            return Ok(None);
        };
        let (body, _) = rest
            .split_once(KEM_END)
            .ok_or("the ML-KEM key is cut short")?;
        KemKey::from_bytes(&unb64(body)?).map(Some)
    }

    /// The public key in base64, as Artemis Insight is told it.
    pub fn announced(&self) -> String {
        crate::enroll::base64(&self.public)
    }
}

/// A new random ML-KEM-768 key as the PEM block `KemKey::from_pem` reads.
pub fn new_kem_pem() -> Result<String, String> {
    let key = DecapsulationKey::generate(&ML_KEM_768)
        .and_then(|k| k.key_bytes())
        .map_err(|_| "making an ML-KEM key failed")?;
    let body = crate::enroll::base64(key.as_ref());
    let mut out = format!("{KEM_BEGIN}\n");
    for line in body.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap_or_default());
        out.push('\n');
    }
    out.push_str(KEM_END);
    out.push('\n');
    Ok(out)
}

/// What this cluster opens boxes with.
pub struct Keys {
    pub p256: SecretKey,
    /// None until the certificate renewal has added it to `collector.key`.
    pub kem: Option<KemKey>,
}

impl Keys {
    pub fn from_pem(pem: &str) -> Result<Keys, String> {
        Ok(Keys {
            p256: secret_key(pem)?,
            kem: KemKey::from_pem(pem)?,
        })
    }
}

const P256_BEGIN: &str = "-----BEGIN ARTEMIS P-256 SEAL KEY-----";
const P256_END: &str = "-----END ARTEMIS P-256 SEAL KEY-----";

/// The P-256 half as its own PEM block, for a certificate key that is not
/// P-256 (identity.rs). `key` is kept from the certificate replaced, so the
/// passwords sealed to it still open; without one it is new.
pub fn p256_pem(key: Option<SecretKey>) -> Result<String, String> {
    let key = match key {
        Some(key) => key,
        None => loop {
            let mut bytes = [0u8; 32];
            SystemRandom::new()
                .fill(&mut bytes)
                .map_err(|_| "no randomness")?;
            if let Ok(key) = SecretKey::from_slice(&bytes) {
                break key;
            }
        },
    };
    let body = crate::enroll::base64(&key.to_bytes());
    Ok(format!("{P256_BEGIN}\n{body}\n{P256_END}\n"))
}

/// The ML-KEM block of a `collector.key` as it stands, to carry it over.
pub fn kem_pem(pem: &str) -> Option<String> {
    let start = pem.find(KEM_BEGIN)?;
    let end = start + pem[start..].find(KEM_END)? + KEM_END.len();
    Some(format!("{}\n", &pem[start..end]))
}

/// The cluster's P-256 key from `collector.key`: its own block when there is
/// one, else the certificate's key (PKCS#8 or SEC1 PEM).
pub fn secret_key(pem: &str) -> Result<SecretKey, String> {
    if let Some((_, rest)) = pem.split_once(P256_BEGIN) {
        let (body, _) = rest
            .split_once(P256_END)
            .ok_or("the P-256 seal key is cut short")?;
        return SecretKey::from_slice(&unb64(body)?)
            .map_err(|_| "the P-256 seal key cannot be read".into());
    }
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

fn aead_key(shared: &[u8], salt: &[u8], info: &[u8]) -> Result<LessSafeKey, String> {
    let prk = Salt::new(HKDF_SHA256, salt).extract(shared);
    let info = [info];
    let okm = prk
        .expand(&info, &AES_256_GCM)
        .map_err(|_| "key derivation failed")?;
    Ok(LessSafeKey::new(UnboundKey::from(okm)))
}

/// Opens a box sealed to `keys` for `aad`.
pub fn open(sealed: &Value, keys: &Keys, aad: &str) -> Result<String, String> {
    let hybrid = match sealed["v"].as_u64() {
        Some(1) => false,
        Some(2) => true,
        _ => return Err("unknown sealed box version".into()),
    };
    let field = |name: &str| unb64(sealed[name].as_str().unwrap_or_default());
    let (epk, nonce, mut ct) = (field("epk")?, field("nonce")?, field("ct")?);
    let ephemeral =
        PublicKey::from_sec1_bytes(&epk).map_err(|_| "the sealed box's key is not on P-256")?;
    let agreed = p256::ecdh::diffie_hellman(keys.p256.to_nonzero_scalar(), ephemeral.as_affine());
    let recipient = keys.p256.public_key().to_encoded_point(false);
    let mut shared = agreed.raw_secret_bytes().to_vec();
    let mut salt = [&epk, recipient.as_bytes()].concat();
    if hybrid {
        let kem = keys.kem.as_ref().ok_or(
            "the sealed box needs this cluster's ML-KEM key, which is gone (re-enter the password in Artemis Insight)",
        )?;
        let kem_ct = field("kem")?;
        let secret = kem
            .key
            .decapsulate(Ciphertext::from(kem_ct.as_slice()))
            .map_err(|_| "the sealed box's ML-KEM part is malformed")?;
        shared.extend_from_slice(secret.as_ref());
        salt.extend_from_slice(&kem_ct);
        salt.extend_from_slice(&kem.public);
    }
    let aead = aead_key(&shared, &salt, if hybrid { INFO_HYBRID } else { INFO })?;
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
    let salt = [epk.as_bytes(), point.as_bytes()].concat();
    let aead = aead_key(shared.raw_secret_bytes(), &salt, INFO)?;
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

/// This cluster's public point (uncompressed SEC1), what Artemis Insight seals to.
pub fn public_point(key: &SecretKey) -> Vec<u8> {
    key.public_key().to_encoded_point(false).as_bytes().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Keys {
        keys(7)
    }

    fn keys(byte: u8) -> Keys {
        Keys {
            p256: SecretKey::from_slice(&[byte; 32]).unwrap(),
            kem: None,
        }
    }

    #[test]
    fn opens_what_it_seals_only_for_the_same_purpose() {
        let k = key();
        let sealed = seal("p@ss;word", &public_point(&k.p256), "c1/db1").unwrap();
        assert_eq!(open(&sealed, &k, "c1/db1").unwrap(), "p@ss;word");
        assert!(open(&sealed, &k, "c1/db2").is_err(), "another entry's box");
        assert!(
            open(&sealed, &keys(9), "c1/db1").is_err(),
            "another cluster's key"
        );
        let mut tampered = sealed.clone();
        tampered["v"] = json!(3);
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

    /// The same for a hybrid box, sealed to [7; 32] and the key in
    /// `dbseal_test_kem.pem`.
    #[test]
    fn opens_a_hybrid_box_sealed_by_core_api() {
        const AAD: &str = "demo-shop-dev/orders-db";
        let mut k = key();
        let sealed: Value = serde_json::from_str(GO_VECTOR_HYBRID).unwrap();
        let err = open(&sealed, &k, AAD).unwrap_err();
        assert!(err.contains("re-enter the password"), "{err}");
        k.kem = KemKey::from_pem(TEST_KEM).unwrap();
        assert_eq!(open(&sealed, &k, AAD).unwrap(), "s3cret;pw");
        assert!(open(&sealed, &k, "demo-shop-dev/other").is_err());
        // Both keys are needed: neither one alone opens it.
        let other = Keys {
            kem: KemKey::from_pem(TEST_KEM).unwrap(),
            ..keys(9)
        };
        assert!(open(&sealed, &other, AAD).is_err(), "another P-256 key");
        k.kem = KemKey::from_pem(&new_kem_pem().unwrap()).unwrap();
        assert!(open(&sealed, &k, AAD).is_err(), "another ML-KEM key");
        // Passed off as version 1, it does not open either.
        let mut downgraded = sealed.clone();
        downgraded["v"] = json!(1);
        k.kem = KemKey::from_pem(TEST_KEM).unwrap();
        assert!(open(&downgraded, &k, AAD).is_err());
    }

    const GO_VECTOR: &str = include_str!("dbseal_go_vector.json");
    const GO_VECTOR_HYBRID: &str = include_str!("dbseal_go_vector_hybrid.json");
    /// A key for this test only, made by `new_kem_pem`.
    const TEST_KEM: &str = include_str!("dbseal_test_kem.pem");

    #[test]
    fn the_announced_kem_key_belongs_to_the_stored_one() {
        let k = KemKey::from_pem(&new_kem_pem().unwrap()).unwrap().unwrap();
        let public = unb64(&k.announced()).unwrap();
        let (ct, sent) = aws_lc_rs::kem::EncapsulationKey::new(&ML_KEM_768, &public)
            .unwrap()
            .encapsulate()
            .unwrap();
        let got = k.key.decapsulate(ct).unwrap();
        assert_eq!(got.as_ref(), sent.as_ref());
        assert!(KemKey::from_pem("no key here").unwrap().is_none());
        assert!(KemKey::from_pem(KEM_BEGIN).is_err());
        assert!(KemKey::from_pem(&format!("{KEM_BEGIN}\nAAAA\n{KEM_END}\n")).is_err());
    }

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
        let k = Keys::from_pem(&pem).unwrap();
        assert!(k.kem.is_none());
        let sealed = seal("x", &public_point(&k.p256), "a").unwrap();
        assert_eq!(open(&sealed, &k, "a").unwrap(), "x");
        // With the ML-KEM block after it, the P-256 key reads as before.
        let both = Keys::from_pem(&(pem + &new_kem_pem().unwrap())).unwrap();
        assert!(both.kem.is_some());
        assert_eq!(open(&sealed, &both, "a").unwrap(), "x");
    }
}
