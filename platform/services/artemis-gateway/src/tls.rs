use std::io;

use artemis_config::GatewayTls;
pub use artemis_protocol::tls::Listener;

pub fn load(config: &GatewayTls) -> io::Result<Listener> {
    let cert = artemis_config::read_config(&config.cert_file)
        .map_err(|_| io::Error::other("gateway TLS certificate file unreadable"))?;
    let key = zeroize::Zeroizing::new(
        artemis_config::read_config(&config.key_file)
            .map_err(|_| io::Error::other("gateway TLS key file unreadable"))?,
    );
    artemis_protocol::tls::load(cert.as_bytes(), key.as_bytes(), config.max_connections)
        .map_err(|error| io::Error::other(error.to_string().replace("TLS", "gateway TLS")))
}
