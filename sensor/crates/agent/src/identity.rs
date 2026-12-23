//! The key of the agent's certificate, which names its cluster in TLS and
//! signs what the agent sends Artemis Insight (enroll.rs, control.rs).
//!
//! ECDSA P-256 is the default. `ARTEMIS_IDENTITY=ml-dsa-65` enrolls with the
//! post-quantum ML-DSA-65 (FIPS 204) instead. That needs Artemis Insight with
//! `ARTEMIS_ENROLL_ML_DSA=on`, a hub edge that verifies such certificates
//! (nginx: OpenSSL 3.5 or newer, TLS 1.3), and the same of everything else that
//! presents `collector.crt` (Alloy 1.22 or newer).

use crate::enroll::der;
use aws_lc_rs::signature::{PqdsaKeyPair, ML_DSA_65_SIGNING};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Algorithm {
    P256,
    MlDsa65,
}

impl Algorithm {
    /// What `ARTEMIS_IDENTITY` asks for.
    pub fn from_env() -> Result<Algorithm, String> {
        Algorithm::parse(&std::env::var("ARTEMIS_IDENTITY").unwrap_or_default())
    }

    fn parse(name: &str) -> Result<Algorithm, String> {
        match name.trim().to_ascii_lowercase().as_str() {
            "" | "p256" => Ok(Algorithm::P256),
            "ml-dsa-65" => Ok(Algorithm::MlDsa65),
            other => Err(format!(
                "ARTEMIS_IDENTITY is p256 or ml-dsa-65, not {other:?}"
            )),
        }
    }
}

pub enum Identity {
    P256(EcdsaKeyPair),
    MlDsa65(PqdsaKeyPair),
}

const SEC1_P256: [u8; 21] = [
    0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48,
    0xce, 0x3d, 0x03, 0x01, 0x07,
];
const ECDSA_SHA256: [u8; 12] = [
    0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02,
];
/// id-ml-dsa-65, which names both the key and its signatures (RFC 9881).
const ML_DSA_65: [u8; 13] = [
    0x30, 0x0b, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x12,
];

impl Identity {
    /// A new key and its PKCS#8 form.
    pub fn generate(algorithm: Algorithm) -> Result<(Identity, Vec<u8>), String> {
        let pkcs8 = match algorithm {
            Algorithm::P256 => {
                EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &SystemRandom::new())
                    .map_err(|e| e.to_string())?
                    .as_ref()
                    .to_vec()
            }
            Algorithm::MlDsa65 => PqdsaKeyPair::generate(&ML_DSA_65_SIGNING)
                .and_then(|k| k.to_pkcs8v1())
                .map_err(|e| e.to_string())?
                .as_ref()
                .to_vec(),
        };
        Ok((Identity::from_pkcs8(&pkcs8)?, pkcs8))
    }

    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Identity, String> {
        if let Ok(key) = PqdsaKeyPair::from_pkcs8(&ML_DSA_65_SIGNING, pkcs8) {
            return Ok(Identity::MlDsa65(key));
        }
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8, &SystemRandom::new())
            .map(Identity::P256)
            .map_err(|e| format!("the key is neither P-256 nor ML-DSA-65: {e}"))
    }

    /// The first private key in `collector.key`: PKCS#8, or SEC1 ("EC PRIVATE
    /// KEY"), the form a hand-issued certificate's key comes in.
    pub fn from_pem(pem: &str) -> Result<Identity, String> {
        match rustls_pemfile::private_key(&mut pem.as_bytes()).map_err(|e| e.to_string())? {
            Some(rustls_pki_types::PrivateKeyDer::Pkcs8(k)) => {
                Identity::from_pkcs8(k.secret_pkcs8_der())
            }
            Some(rustls_pki_types::PrivateKeyDer::Sec1(k)) => Identity::from_pkcs8(&der(
                0x30,
                &[
                    &[0x02, 0x01, 0x00][..],
                    &SEC1_P256,
                    &der(0x04, k.secret_sec1_der()),
                ]
                .concat(),
            )),
            _ => Err("the key is neither PKCS#8 nor SEC1".into()),
        }
    }

    pub fn algorithm(&self) -> Algorithm {
        match self {
            Identity::P256(_) => Algorithm::P256,
            Identity::MlDsa65(_) => Algorithm::MlDsa65,
        }
    }

    /// ECDSA with SHA-256 in ASN.1, or pure ML-DSA with an empty context.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, String> {
        match self {
            Identity::P256(key) => key
                .sign(&SystemRandom::new(), message)
                .map(|s| s.as_ref().to_vec())
                .map_err(|e| e.to_string()),
            Identity::MlDsa65(key) => {
                let mut signature = vec![0; key.algorithm().signature_len()];
                let len = key
                    .sign(message, &mut signature)
                    .map_err(|e| e.to_string())?;
                signature.truncate(len);
                Ok(signature)
            }
        }
    }

    /// A PKCS#10 request (DER) with an empty subject: Artemis Insight takes only
    /// the public key.
    pub fn csr(&self) -> Result<Vec<u8>, String> {
        let bits = |bytes: &[u8]| der(0x03, &[&[0u8][..], bytes].concat());
        let (key_algorithm, signature_algorithm, public) = match self {
            Identity::P256(key) => (&SEC1_P256[..], &ECDSA_SHA256[..], key.public_key().as_ref()),
            Identity::MlDsa65(key) => (
                &ML_DSA_65[..],
                &ML_DSA_65[..],
                aws_lc_rs::signature::KeyPair::public_key(key).as_ref(),
            ),
        };
        let spki = der(0x30, &[key_algorithm, &bits(public)].concat());
        let info = der(
            0x30,
            &[&[0x02, 0x01, 0x00, 0x30, 0x00][..], &spki, &[0xa0, 0x00]].concat(),
        );
        let signature = self.sign(&info)?;
        Ok(der(
            0x30,
            &[&info[..], signature_algorithm, &bits(&signature)].concat(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_algorithm_is_p256_unless_asked() {
        assert_eq!(Algorithm::parse(""), Ok(Algorithm::P256));
        assert_eq!(Algorithm::parse("P256"), Ok(Algorithm::P256));
        assert_eq!(Algorithm::parse(" ML-DSA-65 "), Ok(Algorithm::MlDsa65));
        assert!(Algorithm::parse("ml-dsa").is_err());
    }

    #[test]
    fn each_algorithm_reads_back_and_signs() {
        for algorithm in [Algorithm::P256, Algorithm::MlDsa65] {
            let (made, pkcs8) = Identity::generate(algorithm).unwrap();
            let pem = crate::enroll::pem("PRIVATE KEY", &pkcs8);
            let key = Identity::from_pem(&pem).unwrap();
            assert_eq!(key.algorithm(), algorithm);
            assert_eq!(
                made.csr().unwrap().len() / 100,
                key.csr().unwrap().len() / 100
            );
            let signature = key.sign(b"payload").unwrap();
            let verified = match &made {
                Identity::P256(k) => ring::signature::UnparsedPublicKey::new(
                    &ring::signature::ECDSA_P256_SHA256_ASN1,
                    k.public_key().as_ref(),
                )
                .verify(b"payload", &signature)
                .is_ok(),
                Identity::MlDsa65(k) => aws_lc_rs::signature::UnparsedPublicKey::new(
                    &aws_lc_rs::signature::ML_DSA_65,
                    aws_lc_rs::signature::KeyPair::public_key(k).as_ref(),
                )
                .verify(b"payload", &signature)
                .is_ok(),
            };
            assert!(verified, "{algorithm:?}");
        }
    }

    #[test]
    fn signs_with_a_sec1_key() {
        // A throwaway key from `openssl ecparam -name prime256v1 -genkey -noout`,
        // the form a hand-issued certificate's key comes in.
        let sec1 = "-----BEGIN EC PRIVATE KEY-----\nMHcCAQEEIE5cUMvbbMDDv5TP7WqBvKz0YMm6mSa6np49ECW8AX/4oAoGCCqGSM49\nAwEHoUQDQgAEIxPdVaCnGp2LEifOG4pPxq8Lu95Yblcd3oza3SPtiWdbiRx2hG5U\nT+dBetTskbTO+M5uTsPleDN4ow64qGGu0Q==\n-----END EC PRIVATE KEY-----\n";
        let Identity::P256(key) = Identity::from_pem(sec1).expect("a SEC1 key") else {
            panic!("not P-256");
        };
        let public = ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_ASN1,
            key.public_key().as_ref().to_vec(),
        );
        let signature = Identity::P256(key).sign(b"payload").unwrap();
        assert!(public.verify(b"payload", &signature).is_ok());
    }
}
