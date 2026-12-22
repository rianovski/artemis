use std::{
    future::{Ready, ready},
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use axum_server::{
    Handle,
    accept::Accept,
    tls_rustls::{RustlsAcceptor, RustlsConfig},
};
use rustls::{
    ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    sync::{OwnedSemaphorePermit, Semaphore, watch},
};

pub struct Listener {
    config: RustlsConfig,
    max_connections: usize,
}

pub fn load(cert_pem: &[u8], key_pem: &[u8], max_connections: usize) -> io::Result<Listener> {
    if cert_pem.len() > 65_536 || key_pem.len() > 65_536 || !(1..=4096).contains(&max_connections) {
        return Err(io::Error::other(
            "TLS material or connection limit out of bounds",
        ));
    }
    let chain = CertificateDer::pem_slice_iter(cert_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| io::Error::other("invalid TLS certificate PEM"))?;
    let key = PrivateKeyDer::from_pem_slice(key_pem)
        .map_err(|_| io::Error::other("invalid TLS private key PEM"))?;
    let mut server = ServerConfig::builder_with_provider(Arc::new(crate::crypto_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|_| io::Error::other("invalid TLS protocols"))?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .map_err(|_| io::Error::other("TLS certificate and key are invalid or mismatched"))?;
    server.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Listener {
        config: RustlsConfig::from_config(Arc::new(server)),
        max_connections,
    })
}

impl Listener {
    pub async fn serve(
        self,
        listener: std::net::TcpListener,
        router: axum::Router,
        mut stop: watch::Receiver<bool>,
        timeout: Duration,
    ) -> io::Result<()> {
        let handle = Handle::new();
        let acceptor = RustlsAcceptor::new(self.config)
            .handshake_timeout(timeout)
            .acceptor(ConnectionLimit(Arc::new(Semaphore::new(
                self.max_connections,
            ))));
        let mut server = axum_server::from_tcp(listener)?
            .acceptor(acceptor)
            .handle(handle.clone())
            .http1_only();
        server
            .http_builder()
            .http1()
            .timer(hyper_util::rt::TokioTimer::new())
            .header_read_timeout(timeout);
        let server = server.serve(router.into_make_service());
        tokio::pin!(server);
        tokio::select! {
            result = &mut server => result,
            _ = stop.changed() => {
                handle.graceful_shutdown(None);
                server.await
            }
        }
    }
}

#[derive(Clone)]
struct ConnectionLimit(Arc<Semaphore>);

impl<S> Accept<TcpStream, S> for ConnectionLimit {
    type Stream = LimitedStream;
    type Service = S;
    type Future = Ready<io::Result<(LimitedStream, S)>>;

    fn accept(&self, stream: TcpStream, service: S) -> Self::Future {
        ready(
            self.0
                .clone()
                .try_acquire_owned()
                .map(|permit| {
                    (
                        LimitedStream {
                            stream,
                            _permit: permit,
                        },
                        service,
                    )
                })
                .map_err(|_| io::Error::other("TLS connection limit exhausted")),
        )
    }
}

struct LimitedStream {
    stream: TcpStream,
    _permit: OwnedSemaphorePermit,
}

impl AsyncRead for LimitedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buffer)
    }
}

impl AsyncWrite for LimitedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, bytes)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unbounded_material_connections_and_invalid_pem() {
        for max_connections in [0, 4097, usize::MAX] {
            assert!(load(b"", b"", max_connections).is_err());
        }
        assert!(load(&vec![b' '; 65_537], b"", 1).is_err());
        assert!(load(b"", &vec![b' '; 65_537], 1).is_err());
        assert!(load(b"not a certificate", b"not a private key", 1).is_err());
    }

    /// The key exchange a client built on `provider` gets from our listener.
    fn negotiated(provider: rustls::crypto::CryptoProvider) -> rustls::NamedGroup {
        let signed = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let listener = load(
            signed.cert.pem().as_bytes(),
            signed.signing_key.serialize_pem().as_bytes(),
            1,
        )
        .unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(signed.cert.der().clone()).unwrap();
        let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let name = "localhost".try_into().unwrap();
        let mut client = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
        let mut server = rustls::ServerConnection::new(listener.config.get_inner()).unwrap();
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
        server.negotiated_key_exchange_group().unwrap().name()
    }

    #[test]
    fn key_exchange_is_post_quantum_and_older_clients_still_connect() {
        assert_eq!(
            negotiated(crate::crypto_provider()),
            rustls::NamedGroup::X25519MLKEM768
        );
        assert_eq!(
            negotiated(rustls::crypto::ring::default_provider()),
            rustls::NamedGroup::X25519
        );
    }
}
