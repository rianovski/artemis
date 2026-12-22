//! Sending to the hub: OTLP/HTTP protobuf, gzip, mTLS with the collector
//! certificate the current agent uses (Secret `unified-collector-tls`).
//!
//! Metrics are not queued to disk. The hub turns them into Prometheus series
//! that show only the latest value, so a replayed old sample would overwrite
//! a newer one. A failed batch is retried once on the next cycle, then
//! dropped and counted.

use flate2::{write::GzEncoder, Compression};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

pub struct TlsFiles {
    pub ca: PathBuf,
    pub cert: Option<PathBuf>,
    pub key: Option<PathBuf>,
}

fn read_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    let pem = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    rustls_pemfile::certs(&mut pem.as_slice())
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn read_key(path: &Path) -> Result<PrivateKeyDer<'static>, String> {
    let pem = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    rustls_pemfile::private_key(&mut pem.as_slice())
        .map_err(|e| format!("{}: {e}", path.display()))?
        .ok_or_else(|| format!("{}: no private key", path.display()))
}

/// The cryptography of every TLS connection. The hybrid post-quantum key
/// exchange X25519MLKEM768 is offered first; a peer that does not know it
/// picks X25519 or a NIST curve from the same hello.
pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// A rustls client config trusting `ca`, presenting the client pair when one
/// is given.
pub fn tls_config(files: &TlsFiles) -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in read_certs(&files.ca)? {
        roots
            .add(cert)
            .map_err(|e| format!("{}: {e}", files.ca.display()))?;
    }
    let provider = provider();
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots);
    let config = match (&files.cert, &files.key) {
        (Some(cert), Some(key)) => builder
            .with_client_auth_cert(read_certs(cert)?, read_key(key)?)
            .map_err(|e| e.to_string())?,
        _ => builder.with_no_client_auth(),
    };
    Ok(Arc::new(config))
}

pub fn agent(tls: Arc<rustls::ClientConfig>, timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .tls_config(tls)
        .timeout(timeout)
        .build()
}

pub fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::with_capacity(bytes.len() / 6), Compression::fast());
    enc.write_all(bytes).expect("writing to memory");
    enc.finish().expect("writing to memory")
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Stats {
    pub sent_batches: u64,
    pub failed_batches: u64,
    pub dropped_batches: u64,
    pub sent_bytes: u64,
}

pub struct Exporter {
    url: String,
    files: TlsFiles,
    agent: ureq::Agent,
    loaded: Instant,
    cert_mtime: Option<SystemTime>,
    pending: Option<Vec<u8>>,
    content_type: &'static str,
    /// Prometheus remote write: snappy, and the protocol's version header.
    remote_write: bool,
    pub stats: Stats,
}

const RELOAD: Duration = Duration::from_secs(300);

fn mtime(path: &Option<PathBuf>) -> Option<SystemTime> {
    path.as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
}

impl Exporter {
    /// `path` is the OTLP signal path under the endpoint (`/v1/metrics`,
    /// `/v1/logs`, `/v1/traces`).
    pub fn new(endpoint: &str, path: &str, files: TlsFiles) -> Result<Exporter, String> {
        let agent = agent(tls_config(&files)?, Duration::from_secs(20));
        let cert_mtime = mtime(&files.cert);
        Ok(Exporter {
            url: format!("{}{path}", endpoint.trim_end_matches('/')),
            files,
            agent,
            loaded: Instant::now(),
            cert_mtime,
            pending: None,
            content_type: "application/x-protobuf",
            remote_write: false,
            stats: Stats::default(),
        })
    }

    /// An in-cluster endpoint over plain HTTP (the hub's own components reach
    /// Loki and the trace pipeline inside their namespace, without the edge's
    /// client certificate). `url` is complete, signal path included.
    pub fn plain(url: &str) -> Exporter {
        Exporter {
            url: url.to_string(),
            files: TlsFiles {
                ca: PathBuf::new(),
                cert: None,
                key: None,
            },
            agent: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(20))
                .build(),
            loaded: Instant::now(),
            cert_mtime: None,
            pending: None,
            content_type: "application/x-protobuf",
            remote_write: false,
            stats: Stats::default(),
        }
    }

    /// Connect's unary protobuf (`application/proto`) instead of OTLP's.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn content_type(mut self, content_type: &'static str) -> Exporter {
        self.content_type = content_type;
        self
    }

    /// Prometheus remote write 2.0 instead of OTLP: snappy-compressed bodies.
    pub fn remote_write(mut self) -> Exporter {
        self.remote_write = true;
        self.content_type = "application/x-protobuf;proto=io.prometheus.write.v2.Request";
        self
    }

    /// Re-reads the certificate when its file changed, so a rotated Secret
    /// needs no restart.
    fn reload(&mut self) {
        if self.loaded.elapsed() < RELOAD {
            return;
        }
        self.loaded = Instant::now();
        let now = mtime(&self.files.cert);
        if now == self.cert_mtime {
            return;
        }
        match tls_config(&self.files) {
            Ok(tls) => {
                self.agent = agent(tls, Duration::from_secs(20));
                self.cert_mtime = now;
            }
            Err(e) => eprintln!(
                "{{\"level\":\"warn\",\"msg\":\"certificate reload failed\",\"err\":{:?}}}",
                e
            ),
        }
    }

    pub fn post(&mut self, body: &[u8]) -> Result<(), String> {
        self.reload();
        self.post_now(body)
    }

    fn post_now(&self, body: &[u8]) -> Result<(), String> {
        let request = self
            .agent
            .post(&self.url)
            .set("Content-Type", self.content_type);
        let request = if self.remote_write {
            request
                .set("Content-Encoding", "snappy")
                .set("X-Prometheus-Remote-Write-Version", "2.0.0")
        } else {
            request.set("Content-Encoding", "gzip")
        };
        request.send_bytes(body).map(|_| ()).map_err(|e| match e {
            ureq::Error::Status(code, _) => format!("hub answered {code}"),
            other => other.to_string(),
        })
    }

    /// Sends this cycle's batch (compressed protobuf), after one retry of the
    /// previous cycle's failed batch.
    pub fn send(&mut self, body: Vec<u8>) -> Result<(), String> {
        self.reload();
        if let Some(old) = self.pending.take() {
            match self.post_now(&old) {
                Ok(()) => self.stats.sent_batches += 1,
                Err(_) => self.stats.dropped_batches += 1,
            }
        }
        match self.post_now(&body) {
            Ok(()) => {
                self.stats.sent_batches += 1;
                self.stats.sent_bytes += body.len() as u64;
                Ok(())
            }
            Err(e) => {
                self.stats.failed_batches += 1;
                if !rejected(&e) {
                    self.pending = Some(body);
                }
                Err(e)
            }
        }
    }
}

/// Whether a send error is the hub refusing the payload (4xx other than
/// 408 and 429), so it must not be retried.
pub fn rejected(err: &str) -> bool {
    err.strip_prefix("hub answered ")
        .and_then(|c| c.parse::<u16>().ok())
        .is_some_and(|c| (400..500).contains(&c) && c != 408 && c != 429)
}

/// Posts a buffer of encoded batches that piles up between rounds (the
/// hub's RUM and mobile intakes). The buffer is emptied once the hub took it
/// or refused it; it stays for the next round only when it did not arrive.
/// A refused buffer is never resent: it would be refused again every round
/// (lines too old for Loki, say), hold the buffer at its bound, and so turn
/// away every new line behind it.
pub fn flush(exporter: &mut Exporter, buf: &mut Vec<u8>, what: &str) {
    if buf.is_empty() {
        return;
    }
    match exporter.post(&gzip(buf)) {
        Ok(()) => buf.clear(),
        Err(e) if rejected(&e) => {
            buf.clear();
            crate::log::warn(
                &format!("{what} refused by the hub; not resent"),
                &[("err", &e)],
            );
        }
        Err(e) => crate::log::warn(&format!("sending {what} failed"), &[("err", &e)]),
    }
}

/// A bounded directory of payloads that could not be sent, oldest first.
/// Used for logs, where a late line is still worth having (unlike metrics).
pub struct Spool {
    dir: PathBuf,
    max_bytes: u64,
    max_age: Option<std::time::Duration>,
    pub dropped: u64,
}

impl Spool {
    pub fn new(dir: PathBuf, max_bytes: u64) -> Spool {
        let _ = std::fs::create_dir_all(&dir);
        Spool {
            dir,
            max_bytes,
            max_age: None,
            dropped: 0,
        }
    }

    /// Payloads older than `age` are dropped instead of sent: the store
    /// behind the hub refuses them anyway, and resending them only fills
    /// its rate limit.
    pub fn with_max_age(mut self, age: std::time::Duration) -> Spool {
        self.max_age = Some(age);
        self
    }

    fn expired(&self, path: &std::path::Path) -> bool {
        let Some(age) = self.max_age else {
            return false;
        };
        let Some(spooled) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<u128>().ok())
        else {
            return true;
        };
        let now = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        now.saturating_sub(spooled) > age.as_nanos()
    }

    fn entries(&self) -> Vec<(PathBuf, u64)> {
        let mut v: Vec<(PathBuf, u64)> = std::fs::read_dir(&self.dir)
            .map(|d| {
                d.flatten()
                    .filter_map(|e| Some((e.path(), e.metadata().ok()?.len())))
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    pub fn bytes(&self) -> u64 {
        self.entries().iter().map(|(_, n)| n).sum()
    }

    /// Keeps a payload; the oldest go first when the spool is full.
    pub fn push(&mut self, body: &[u8]) {
        let mut entries = self.entries();
        let mut total: u64 = entries.iter().map(|(_, n)| n).sum();
        while total + body.len() as u64 > self.max_bytes && !entries.is_empty() {
            let (path, n) = entries.remove(0);
            let _ = std::fs::remove_file(path);
            total -= n;
            self.dropped += 1;
        }
        let name = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let _ = std::fs::write(self.dir.join(format!("{name:024}.gz")), body);
    }

    /// Sends spooled payloads oldest first until one fails or `max` went.
    pub fn drain(&mut self, exporter: &mut Exporter, max: usize) {
        for (path, _) in self.entries().into_iter().take(max) {
            if self.expired(&path) {
                let _ = std::fs::remove_file(path);
                self.dropped += 1;
                continue;
            }
            let Ok(body) = std::fs::read(&path) else {
                continue;
            };
            match exporter.post(&body) {
                Ok(()) => {}
                Err(e) if rejected(&e) => {}
                Err(_) => return,
            }
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod rejected_tests {
    #[test]
    fn only_refusals_are_not_retried() {
        assert!(super::rejected("hub answered 400"));
        assert!(super::rejected("hub answered 413"));
        assert!(!super::rejected("hub answered 429"));
        assert!(!super::rejected("hub answered 503"));
        assert!(!super::rejected("connection refused"));
    }

    /// Answers every request with `status`, counting them.
    fn hub(status: u16) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/otlp/v1/logs", listener.local_addr().unwrap());
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut seen = Vec::new();
                let mut chunk = [0u8; 4096];
                // Headers, then the body by its Content-Length.
                loop {
                    let n = stream.read(&mut chunk).unwrap();
                    seen.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&seen).to_string();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let len = text[..end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if seen.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        });
        (url, hits)
    }

    #[test]
    fn a_refused_buffer_is_dropped_not_resent() {
        let (url, hits) = hub(400);
        let mut exporter = super::Exporter::plain(&url);
        let mut buf = b"old lines".to_vec();
        super::flush(&mut exporter, &mut buf, "mobile logs");
        assert!(buf.is_empty(), "a 400 empties the buffer");
        super::flush(&mut exporter, &mut buf, "mobile logs");
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "nothing is sent again"
        );
    }

    #[test]
    fn a_buffer_that_did_not_arrive_waits_for_the_next_round() {
        for status in [429, 503] {
            let (url, _) = hub(status);
            let mut exporter = super::Exporter::plain(&url);
            let mut buf = b"lines".to_vec();
            super::flush(&mut exporter, &mut buf, "mobile logs");
            assert_eq!(buf, b"lines", "{status} keeps the buffer");
        }
        let (url, _) = hub(204);
        let mut exporter = super::Exporter::plain(&url);
        let mut buf = b"lines".to_vec();
        super::flush(&mut exporter, &mut buf, "mobile logs");
        assert!(buf.is_empty(), "a success empties it");
    }

    #[test]
    fn expired_payloads_are_dropped_not_sent() {
        let dir = std::env::temp_dir().join(format!("artemis-spool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let spool = super::Spool::new(dir.clone(), 1 << 20)
            .with_max_age(std::time::Duration::from_secs(3600));
        let old = dir.join(format!("{:024}.gz", 1_000_000_000u128));
        assert!(spool.expired(&old));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        assert!(!spool.expired(&dir.join(format!("{now:024}.gz"))));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod key_exchange_tests {
    use super::*;

    /// The key exchange our agent, presenting its client certificate, gets
    /// from a hub built on `hub`.
    fn negotiated(hub: rustls::crypto::CryptoProvider, dir: &Path) -> rustls::NamedGroup {
        let signed = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let (cert, key) = (dir.join("tls.crt"), dir.join("tls.key"));
        std::fs::write(&cert, signed.cert.pem()).unwrap();
        std::fs::write(&key, signed.signing_key.serialize_pem()).unwrap();
        let client = tls_config(&TlsFiles {
            ca: cert.clone(),
            cert: Some(cert.clone()),
            key: Some(key.clone()),
        })
        .unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(signed.cert.der().clone()).unwrap();
        let hub = Arc::new(hub);
        let clients = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::clone(&hub),
        )
        .build()
        .unwrap();
        let server = rustls::ServerConfig::builder_with_provider(hub)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_client_cert_verifier(clients)
            .with_single_cert(read_certs(&cert).unwrap(), read_key(&key).unwrap())
            .unwrap();
        let name = "localhost".try_into().unwrap();
        let mut client = rustls::ClientConnection::new(client, name).unwrap();
        let mut server = rustls::ServerConnection::new(Arc::new(server)).unwrap();
        while client.is_handshaking() || server.is_handshaking() {
            let mut wire = Vec::new();
            client.write_tls(&mut wire).unwrap();
            server.read_tls(&mut wire.as_slice()).unwrap();
            server.process_new_packets().unwrap();
            wire.clear();
            server.write_tls(&mut wire).unwrap();
            client.read_tls(&mut wire.as_slice()).unwrap();
            client.process_new_packets().unwrap();
        }
        assert!(server.peer_certificates().is_some());
        client.negotiated_key_exchange_group().unwrap().name()
    }

    #[test]
    fn key_exchange_is_post_quantum_and_older_hubs_still_answer() {
        let dir = std::env::temp_dir().join(format!("artemis-kx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let new_hub = negotiated(Arc::unwrap_or_clone(provider()), &dir);
        let old_hub = negotiated(rustls::crypto::ring::default_provider(), &dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(new_hub, rustls::NamedGroup::X25519MLKEM768);
        assert_eq!(old_hub, rustls::NamedGroup::X25519);
    }
}
