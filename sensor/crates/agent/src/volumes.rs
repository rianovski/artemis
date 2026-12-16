//! Persistent volume usage, from this node's kubelet: `kubelet_volume_stats_*`
//! per mounted PVC (capacity, available, used, inodes), which nothing else on
//! the node can read without the pod-to-claim mapping the kubelet holds. The
//! agent's service account already has `nodes/metrics`.
//!
//! The kubelet's serving certificate is self-signed on most clusters (AKS
//! among them), so it is not verified: the request only goes to this node's
//! own kubelet, at the host address the pod was given.

use crate::model::{Labels, Out};
use crate::scrape;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const PREFIX: &str = "kubelet_volume_stats_";
const KUBELET_PORT: u16 = 10250;
const TOKEN: &str = "/var/run/secrets/kubernetes.io/serviceaccount/token";
/// Labels kept from the kubelet's series; the agent adds cluster and node.
const KEEP: [&str; 2] = ["namespace", "persistentvolumeclaim"];

#[derive(Debug)]
struct OwnKubelet(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for OwnKubelet {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

pub struct Kubelet {
    url: String,
    token: PathBuf,
    agent: ureq::Agent,
}

impl Kubelet {
    /// The kubelet on this node, when running in a cluster with a host address.
    pub fn local() -> Option<Kubelet> {
        std::env::var("KUBERNETES_SERVICE_HOST").ok()?;
        let ip = std::env::var("HOST_IP").ok().filter(|v| !v.is_empty())?;
        let host = if ip.contains(':') {
            format!("[{ip}]")
        } else {
            ip
        };
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_safe_default_protocol_versions()
            .ok()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(OwnKubelet(provider)))
            .with_no_client_auth();
        Some(Kubelet {
            url: format!("https://{host}:{KUBELET_PORT}/metrics"),
            token: PathBuf::from(TOKEN),
            agent: crate::export::agent(Arc::new(tls), Duration::from_secs(10)),
        })
    }

    /// Reads the volume series into `out`; returns whether the kubelet answered.
    pub fn collect(&self, out: &mut Out) -> bool {
        let Ok(token) = std::fs::read_to_string(&self.token) else {
            return false;
        };
        let body = self
            .agent
            .get(&self.url)
            .set("Authorization", &format!("Bearer {}", token.trim()))
            .set("Accept", "text/plain;version=0.0.4")
            .call()
            .ok()
            .and_then(|r| r.into_string().ok());
        let Some(text) = body else {
            return false;
        };
        emit(&text, out);
        true
    }
}

fn emit(text: &str, out: &mut Out) {
    for line in text.lines().filter(|l| l.starts_with(PREFIX)) {
        let Some((name, labels, value)) = scrape::parse_line(line) else {
            continue;
        };
        let kept: Labels = KEEP
            .iter()
            .filter_map(|k| {
                labels
                    .iter()
                    .find(|(n, _)| n == k)
                    .map(|(_, v)| (*k, v.clone()))
            })
            .collect();
        if kept.len() == KEEP.len() {
            out.gauge(name, kept, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_volume_series_with_their_claim() {
        let text = "# HELP kubelet_volume_stats_used_bytes x\n\
            kubelet_volume_stats_used_bytes{namespace=\"db\",persistentvolumeclaim=\"data-pg-0\",extra=\"x\"} 1024\n\
            kubelet_volume_stats_capacity_bytes{namespace=\"db\",persistentvolumeclaim=\"data-pg-0\"} 4096\n\
            kubelet_volume_stats_inodes{namespace=\"db\"} 9\n\
            kubelet_running_pods 12\n";
        let mut out = Out::default();
        emit(text, &mut out);
        let got: Vec<(String, Labels, f64)> = out
            .families
            .iter()
            .flat_map(|(n, f)| {
                f.points
                    .iter()
                    .map(move |(l, v)| (n.clone(), l.clone(), *v))
            })
            .collect();
        let claim = vec![
            ("namespace", "db".to_string()),
            ("persistentvolumeclaim", "data-pg-0".to_string()),
        ];
        assert_eq!(
            got,
            [
                (
                    "kubelet_volume_stats_capacity_bytes".to_string(),
                    claim.clone(),
                    4096.0
                ),
                ("kubelet_volume_stats_used_bytes".to_string(), claim, 1024.0),
            ]
        );
    }
}
