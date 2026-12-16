pub fn check(address: std::net::SocketAddr) -> std::io::Result<()> {
    artemis_protocol::http_readiness_probe(address)
}
