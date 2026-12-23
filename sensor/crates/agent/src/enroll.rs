//! `artemis-sensor enroll` and `renew`: the certificate a cluster's agents use.
//!
//! `enroll` is a Helm hook: it creates the key here, sends a CSR with a one-time
//! token, and stores the answer in the Secret the agents mount. The key never
//! leaves the cluster. `renew` is a CronJob: it proves the current certificate
//! with a CSR signed by the same key, so it needs no token. The agents reload
//! the Secret by themselves.

use crate::identity::{Algorithm, Identity};
use crate::kube::Kube;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `renew` leaves a certificate with more than this alone.
const RENEW_BEFORE: i64 = 30 * 86_400;

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = u32::from(chunk[0]) << 16
            | u32::from(*chunk.get(1).unwrap_or(&0)) << 8
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub(crate) fn unbase64(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut n) = (0u32, 0u32);
    for byte in text
        .bytes()
        .filter(|b| *b != b'=' && !b.is_ascii_whitespace())
    {
        let value = B64
            .iter()
            .position(|c| *c == byte)
            .ok_or("invalid base64")?;
        bits = bits << 6 | value as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n & 255) as u8);
        }
    }
    Ok(out)
}

pub(crate) fn pem(label: &str, der: &[u8]) -> String {
    let body = base64(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in body.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap_or_default());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

pub(crate) fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match content.len() {
        n if n < 128 => out.push(n as u8),
        n if n < 256 => out.extend([0x81, n as u8]),
        n => out.extend([0x82, (n >> 8) as u8, n as u8]),
    }
    out.extend_from_slice(content);
    out
}

/// The PEM of `identity`'s certificate request.
fn csr(identity: &Identity) -> Result<String, String> {
    Ok(pem("CERTIFICATE REQUEST", &identity.csr()?))
}

/// `collector.key` for a new identity: its key, then the keys database
/// passwords are sealed to (dbseal.rs). Going over to ML-DSA those stay the
/// ones in `old`, so saved passwords still open.
fn key_file(algorithm: Algorithm, pkcs8: &[u8], old: Option<&str>) -> Result<String, String> {
    let key = pem("PRIVATE KEY", pkcs8);
    if algorithm == Algorithm::P256 {
        return Ok(key + &crate::dbseal::new_kem_pem()?);
    }
    let kept = old.and_then(|pem| crate::dbseal::secret_key(pem).ok());
    let kem = match old.and_then(crate::dbseal::kem_pem) {
        Some(kem) => kem,
        None => crate::dbseal::new_kem_pem()?,
    };
    Ok(key + &crate::dbseal::p256_pem(kept)? + &kem)
}

pub(crate) fn public_agent() -> ureq::Agent {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(crate::export::provider())
        .with_safe_default_protocol_versions()
        .map(|builder| builder.with_root_certificates(roots).with_no_client_auth())
        .expect("the default protocol versions");
    crate::export::agent(Arc::new(config), Duration::from_secs(30))
}

struct Issued {
    certificate: String,
    trust_bundle: String,
}

/// Posts to the enrollment route, retrying what may pass. A refusal is final.
fn post(url: &str, body: &Value) -> Result<Issued, String> {
    let agent = public_agent();
    let mut last = String::new();
    for attempt in 0..5 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(5 << attempt));
        }
        match agent.post(url).send_json(body) {
            Ok(response) => {
                let answer: Value = response.into_json().map_err(|e| e.to_string())?;
                let field = |name: &str| answer[name].as_str().unwrap_or_default().to_string();
                let issued = Issued {
                    certificate: field("certificate"),
                    trust_bundle: field("trust_bundle"),
                };
                if issued.certificate.is_empty() {
                    return Err("the answer holds no certificate".into());
                }
                return Ok(issued);
            }
            Err(ureq::Error::Status(403, _)) => {
                return Err(
                    "the token was refused: it may be used, expired, revoked or made for another cluster, or ARTEMIS_IDENTITY asks for an ML-DSA certificate that Artemis Insight does not issue (ARTEMIS_ENROLL_ML_DSA). Create a new one on the Observability Agents tab".into(),
                );
            }
            Err(ureq::Error::Status(code, _)) if code < 500 && code != 429 && code != 404 => {
                return Err(format!("{url} answered {code}"));
            }
            Err(e) => last = e.to_string(),
        }
        eprintln!("attempt {} failed: {last}", attempt + 1);
    }
    Err(format!(
        "cannot reach {url}: {last}. Open port 443 from the cluster's nodes"
    ))
}

/// The Common Name of the first certificate in a PEM.
fn common_name(certificate: &str) -> Option<String> {
    let first = rustls_pemfile::certs(&mut certificate.as_bytes())
        .next()?
        .ok()?;
    let (_, parsed) = x509_parser::parse_x509_certificate(first.as_ref()).ok()?;
    let name = parsed.subject().iter_common_name().next()?.as_str().ok()?;
    Some(name.to_string())
}

/// The seconds until the first certificate in a PEM expires.
fn seconds_left(certificate: &str) -> Result<i64, String> {
    let first = rustls_pemfile::certs(&mut certificate.as_bytes())
        .next()
        .ok_or("no certificate")?
        .map_err(|e| e.to_string())?;
    let (_, parsed) =
        x509_parser::parse_x509_certificate(first.as_ref()).map_err(|e| e.to_string())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs() as i64;
    Ok(parsed.validity().not_after.timestamp() - now)
}

pub(crate) fn env(name: &str) -> Result<String, String> {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => Ok(value.trim().to_string()),
        _ => Err(format!("{name} is not set")),
    }
}

/// A field of a Secret, decoded.
pub(crate) fn field(secret: &Value, name: &str) -> Option<String> {
    let decoded = unbase64(secret["data"][name].as_str()?).ok()?;
    String::from_utf8(decoded).ok()
}

/// Where a certificate is kept: the cluster's Secret, or files on a host.
pub enum Store {
    Secret {
        kube: Kube,
        namespace: String,
        name: String,
    },
    /// `collector.crt`, `collector.key` and `trust-bundle.crt` in a directory
    /// (a VM or Windows host, phase 18).
    Dir(std::path::PathBuf),
}

/// What `Store::read` found; `version` is the Secret's resourceVersion.
struct Stored {
    files: std::collections::BTreeMap<String, String>,
    version: Option<String>,
}

/// `collector.key` with an ML-KEM key added, or None when it has one or was
/// not made by `enroll` (which writes PKCS#8).
fn with_kem_key(key: &str) -> Result<Option<String>, String> {
    let enrolled = matches!(
        rustls_pemfile::private_key(&mut key.as_bytes()).map_err(|e| e.to_string())?,
        Some(rustls_pki_types::PrivateKeyDer::Pkcs8(_))
    );
    if !enrolled || crate::dbseal::KemKey::from_pem(key)?.is_some() {
        return Ok(None);
    }
    Ok(Some(format!(
        "{}\n{}",
        key.trim_end(),
        crate::dbseal::new_kem_pem()?
    )))
}

const FILES: [&str; 3] = ["collector.crt", "collector.key", "trust-bundle.crt"];

impl Store {
    /// The Secret in a cluster; the certificate directory on a host.
    pub fn from_env() -> Result<Store, String> {
        if is_host() {
            return Ok(Store::Dir(std::path::PathBuf::from(
                std::env::var("ARTEMIS_CERTS")
                    .ok()
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| default_certs().into()),
            )));
        }
        Ok(Store::Secret {
            namespace: env("POD_NAMESPACE")?,
            name: env("ARTEMIS_TLS_SECRET")?,
            kube: Kube::in_cluster()?,
        })
    }

    fn describe(&self) -> String {
        match self {
            Store::Secret {
                namespace, name, ..
            } => format!("{namespace}/{name}"),
            Store::Dir(dir) => dir.display().to_string(),
        }
    }

    /// The stored files, or None when there is no certificate yet.
    fn read(&self) -> Result<Option<Stored>, String> {
        match self {
            Store::Secret {
                kube,
                namespace,
                name,
            } => Ok(kube.secret(namespace, name)?.map(|secret| Stored {
                files: FILES
                    .iter()
                    .filter_map(|f| field(&secret, f).map(|v| (f.to_string(), v)))
                    .collect(),
                version: secret["metadata"]["resourceVersion"]
                    .as_str()
                    .map(str::to_string),
            })),
            Store::Dir(dir) => {
                let found: std::collections::BTreeMap<String, String> = FILES
                    .iter()
                    .filter_map(|f| {
                        std::fs::read_to_string(dir.join(f))
                            .ok()
                            .map(|v| (f.to_string(), v))
                    })
                    .collect();
                Ok((!found.is_empty()).then_some(Stored {
                    files: found,
                    version: None,
                }))
            }
        }
    }

    /// Adds the ML-KEM key to an enrolled `collector.key` that has none (made
    /// before agent 0.22), so database passwords can be sealed hybrid
    /// (dbseal.rs). A key issued by hand is left alone: whoever keeps it may
    /// put its file back, and the passwords sealed to it would be lost.
    fn add_kem_key(&self, stored: &Stored) -> Result<bool, String> {
        let Some(key) = stored.files.get("collector.key") else {
            return Ok(false);
        };
        let Some(text) = with_kem_key(key)? else {
            return Ok(false);
        };
        match self {
            Store::Secret {
                kube,
                namespace,
                name,
            } => {
                // Refused when the Secret changed since it was read: an
                // enrollment may have just stored a new key.
                let version = stored.version.as_deref().ok_or("no resourceVersion")?;
                kube.patch(
                    &format!("/api/v1/namespaces/{namespace}/secrets/{name}"),
                    "application/merge-patch+json",
                    &json!({"metadata": {"resourceVersion": version}, "stringData": {"collector.key": text}}),
                )?;
            }
            Store::Dir(dir) => write_private(&dir.join("collector.key"), &text)?,
        }
        Ok(true)
    }

    /// `add_kem_key`, where a failure only means it is tried again next time.
    fn try_kem_key(&self, stored: &Stored) {
        match self.add_kem_key(stored) {
            Ok(true) => println!("added a post-quantum key for database passwords"),
            Ok(false) => {}
            Err(e) => eprintln!("adding the post-quantum key for database passwords failed: {e}"),
        }
    }

    fn write(&self, data: &Value, exists: bool) -> Result<(), String> {
        match self {
            Store::Secret {
                kube,
                namespace,
                name,
            } => kube.store_secret(namespace, name, data, exists),
            Store::Dir(dir) => {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                for (file, value) in data.as_object().into_iter().flatten() {
                    let Some(text) = value.as_str() else { continue };
                    write_private(&dir.join(file), text)?;
                }
                Ok(())
            }
        }
    }
}

/// A host install (`ARTEMIS_PLATFORM` vm or windows), not a cluster.
pub fn is_host() -> bool {
    cfg!(windows)
        || matches!(
            std::env::var("ARTEMIS_PLATFORM").as_deref(),
            Ok("vm" | "windows")
        )
}

pub fn default_certs() -> &'static str {
    if cfg!(windows) {
        r"C:\ProgramData\Artemis\certs"
    } else {
        "/etc/artemis-sensor/certs"
    }
}

/// Writes a file only its owner reads, replacing it whole (written aside,
/// then renamed, so an agent never reads half a key).
pub fn write_private(path: &std::path::Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut f = options
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::io::Write::write_all(&mut f, text.as_bytes())
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    drop(f);
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// This host's name, as the VM package names it (no domain).
pub fn host_name() -> String {
    let name = std::env::var("ARTEMIS_HOST_NAME")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .or_else(|| {
            std::fs::read_to_string("/proc/sys/kernel/hostname")
                .ok()
                .map(|h| h.trim().to_string())
        })
        .unwrap_or_default();
    name.split('.').next().unwrap_or_default().to_lowercase()
}

pub fn enroll() -> Result<(), String> {
    let store = Store::from_env()?;
    let place = store.describe();
    let existing = store.read()?;
    let token = std::env::var("ARTEMIS_ENROLL_TOKEN").unwrap_or_default();
    // A certificate left from another name is replaced when a token was given.
    // Without one it stays: a certificate issued by hand has its own name.
    let other_cluster = !token.trim().is_empty()
        && existing
            .as_ref()
            .and_then(|stored| stored.files.get("collector.crt"))
            .and_then(|c| common_name(c))
            .is_some_and(|cn| {
                cn != format!(
                    "unified-agent-{}",
                    env("ARTEMIS_CLUSTER").unwrap_or_default()
                )
            });
    let algorithm = Algorithm::from_env()?;
    // A certificate with the other kind of key is replaced on the same terms.
    let other_key = existing
        .as_ref()
        .and_then(|stored| stored.files.get("collector.key"))
        .and_then(|key| Identity::from_pem(key).ok())
        .is_some_and(|key| key.algorithm() != algorithm);
    if other_key && token.trim().is_empty() {
        println!(
            "{place} keeps its certificate: changing ARTEMIS_IDENTITY needs an enrollment token"
        );
    }
    if other_cluster {
        println!("{place} holds a certificate of another cluster; enrolling again");
    } else if other_key && !token.trim().is_empty() {
        println!("enrolling again for a {algorithm:?} certificate");
    } else if let Some(stored) = &existing {
        match stored.files.get("collector.crt").map(|c| seconds_left(c)) {
            Some(Ok(left)) if left > 0 => {
                println!(
                    "{place} holds a certificate valid for {} more days",
                    left / 86_400
                );
                store.try_kem_key(stored);
                return Ok(());
            }
            _ => println!("{place} holds no valid certificate; enrolling again"),
        }
    }
    if token.trim().is_empty() {
        return Err(format!(
            "{place} holds no certificate and no enrollment token was given. Create a token on the Observability Agents tab"
        ));
    }
    let cluster = env("ARTEMIS_CLUSTER")?;
    let (identity, pkcs8) = Identity::generate(algorithm)?;
    let mut request = json!({"token": token.trim(), "cluster": cluster, "csr": csr(&identity)?});
    if is_host() {
        request["host"] = json!(host_name());
    }
    let issued = post(&format!("{}/agent/enroll", enroll_url()), &request)?;
    // Another cluster's passwords are none of this one's.
    let old = existing
        .as_ref()
        .filter(|_| !other_cluster)
        .and_then(|stored| stored.files.get("collector.key"))
        .map(String::as_str);
    let data = json!({
        "collector.crt": issued.certificate,
        "collector.key": key_file(algorithm, &pkcs8, old)?,
        "trust-bundle.crt": issued.trust_bundle,
    });
    store.write(&data, existing.is_some())?;
    println!("enrolled {cluster}; the certificate is in {place}");
    Ok(())
}

/// The gateway's base address (`https://<domain>`).
pub fn enroll_url() -> String {
    std::env::var("ARTEMIS_ENROLL_URL")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            let endpoint = std::env::var("ARTEMIS_ENDPOINT")
                .unwrap_or_else(|_| "https://platform.example.com/agent/otlp".into());
            endpoint
                .trim_end_matches('/')
                .trim_end_matches("/agent/otlp")
                .to_string()
        })
}

pub fn renew() -> Result<(), String> {
    renew_in(&Store::from_env()?).map(|message| println!("{message}"))
}

/// Renews the certificate in `store` when it is within 30 days of expiry.
pub fn renew_in(store: &Store) -> Result<String, String> {
    let place = store.describe();
    let stored = store
        .read()?
        .ok_or_else(|| format!("{place} does not exist"))?;
    store.try_kem_key(&stored);
    let files = &stored.files;
    let certificate = files
        .get("collector.crt")
        .ok_or_else(|| format!("{place} holds no collector.crt"))?;
    let left = seconds_left(certificate)?;
    if left > RENEW_BEFORE {
        return Ok(format!(
            "the certificate has {} days left; nothing to do",
            left / 86_400
        ));
    }
    let key = files
        .get("collector.key")
        .ok_or_else(|| format!("{place} holds no collector.key"))?;
    // A key issued by hand before enrollment stays in use until a person
    // enrolls the cluster again.
    if !matches!(
        rustls_pemfile::private_key(&mut key.as_bytes()).map_err(|e| e.to_string())?,
        Some(rustls_pki_types::PrivateKeyDer::Pkcs8(_))
    ) {
        return Err("the key is not PKCS#8, so it cannot sign its own renewal".into());
    }
    let identity = Identity::from_pem(key)?;
    let issued = post(
        &format!("{}/agent/renew", enroll_url()),
        &json!({"certificate": certificate, "csr": csr(&identity)?}),
    )?;
    let data =
        json!({"collector.crt": issued.certificate, "trust-bundle.crt": issued.trust_bundle});
    store.write(&data, true)?;
    Ok(format!(
        "renewed; {} days left",
        seconds_left(&issued.certificate)? / 86_400
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips() {
        for text in ["", "f", "fo", "foo", "foob", "fooba", "foobar"] {
            assert_eq!(unbase64(&base64(text.as_bytes())).unwrap(), text.as_bytes());
        }
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert!(unbase64("a!b").is_err());
    }

    #[test]
    fn der_lengths() {
        assert_eq!(der(0x30, &[1, 2]), [0x30, 2, 1, 2]);
        assert_eq!(der(0x30, &[0; 200])[..3], [0x30, 0x81, 200]);
        assert_eq!(der(0x30, &[0; 300])[..4], [0x30, 0x82, 1, 44]);
    }

    #[test]
    fn csr_is_signed_by_the_key() {
        use ring::signature::{KeyPair, UnparsedPublicKey, ECDSA_P256_SHA256_ASN1};
        let (identity, _) = Identity::generate(Algorithm::P256).unwrap();
        let Identity::P256(pair) = &identity else {
            unreachable!()
        };
        let text = csr(&identity).unwrap();
        let body: String = text.lines().filter(|l| !l.starts_with("-----")).collect();
        let bytes = unbase64(&body).unwrap();
        // outer SEQUENCE { info SEQUENCE, algorithm, BIT STRING }
        let info_start = if bytes[1] & 0x80 != 0 {
            2 + usize::from(bytes[1] & 0x7f)
        } else {
            2
        };
        let inner = &bytes[info_start..];
        let (head, len) = if inner[1] & 0x80 != 0 {
            let n = usize::from(inner[1] & 0x7f);
            (
                2 + n,
                inner[2..2 + n]
                    .iter()
                    .fold(0usize, |a, b| a << 8 | usize::from(*b)),
            )
        } else {
            (2, usize::from(inner[1]))
        };
        let info = &inner[..head + len];
        let signature = &inner[head + len + 12 + 3..];
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, pair.public_key().as_ref())
            .verify(info, signature)
            .unwrap();
    }

    #[test]
    fn the_kem_key_is_added_once_and_only_to_an_enrolled_key() {
        let dir = std::env::temp_dir().join(format!("artemis-kem-{}", std::process::id()));
        let store = Store::Dir(dir.clone());
        let (_, pkcs8) = Identity::generate(Algorithm::P256).unwrap();
        let key = pem("PRIVATE KEY", &pkcs8);
        store.write(&json!({"collector.key": key}), false).unwrap();
        let stored = || store.read().unwrap().unwrap();
        assert!(store.add_kem_key(&stored()).unwrap());
        let text = stored().files["collector.key"].clone();
        assert!(text.starts_with(&key), "the first key is unchanged");
        assert!(!store.add_kem_key(&stored()).unwrap(), "added twice");
        assert_eq!(stored().files["collector.key"], text);
        std::fs::remove_dir_all(&dir).unwrap();
        // Everything that reads the certificate's key still finds it.
        assert!(Identity::from_pem(&text).is_ok());
        assert!(crate::dbseal::Keys::from_pem(&text).unwrap().kem.is_some());
        // Issued by hand (SEC1): left alone.
        let sec1 = pem("EC PRIVATE KEY", &[0x30, 0x00]);
        assert!(with_kem_key(&sec1).unwrap().is_none());
    }

    #[test]
    fn going_over_to_ml_dsa_keeps_the_keys_passwords_are_sealed_to() {
        let (_, p256) = Identity::generate(Algorithm::P256).unwrap();
        let old = key_file(Algorithm::P256, &p256, None).unwrap();
        let (_, mldsa) = Identity::generate(Algorithm::MlDsa65).unwrap();
        let new = key_file(Algorithm::MlDsa65, &mldsa, Some(&old)).unwrap();
        assert_eq!(
            Identity::from_pem(&new).unwrap().algorithm(),
            Algorithm::MlDsa65
        );
        let (a, b) = (
            crate::dbseal::Keys::from_pem(&old).unwrap(),
            crate::dbseal::Keys::from_pem(&new).unwrap(),
        );
        assert_eq!(a.p256.to_bytes(), b.p256.to_bytes());
        assert_eq!(a.kem.unwrap().announced(), b.kem.unwrap().announced());
        // Again to ML-DSA, and with nothing to keep.
        let again = key_file(Algorithm::MlDsa65, &mldsa, Some(&new)).unwrap();
        assert_eq!(again, new);
        let fresh = key_file(Algorithm::MlDsa65, &mldsa, None).unwrap();
        let fresh = crate::dbseal::Keys::from_pem(&fresh).unwrap();
        assert_ne!(a.p256.to_bytes(), fresh.p256.to_bytes());
        assert!(fresh.kem.is_some());
    }

    #[test]
    fn seconds_left_refuses_what_is_not_a_certificate() {
        assert!(seconds_left("not pem").is_err());
    }
}
