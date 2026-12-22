use std::{
    io::Read,
    time::{Duration, SystemTime},
};

use prost::Message;
use reqwest::{Client, Response, StatusCode};

pub const PROTOBUF: &str = "application/x-protobuf";
pub const MAX_EBPF_CAPTURE_BYTES: usize = 128 * 1024;
pub const MAX_EBPF_CAPTURE_ROWS: usize = 63;

pub mod otlp_metrics;
pub mod otlp_traces;
pub mod pprof;
pub mod remote_write;
pub mod timestamp;
#[cfg(feature = "server-tls")]
pub mod tls;

pub fn http_readiness_probe(mut address: std::net::SocketAddr) -> std::io::Result<()> {
    use std::{
        io::{BufRead, BufReader, Write},
        net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpStream},
    };
    if address.ip().is_unspecified() {
        address.set_ip(match address.ip() {
            IpAddr::V4(_) => Ipv4Addr::LOCALHOST.into(),
            IpAddr::V6(_) => Ipv6Addr::LOCALHOST.into(),
        });
    }
    let timeout = Some(Duration::from_secs(1));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(1))?;
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)?;
    write!(
        stream,
        "GET /readyz HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut status = String::new();
    BufReader::new(stream).take(256).read_line(&mut status)?;
    if status.starts_with("HTTP/1.1 200 ") {
        Ok(())
    } else {
        Err(std::io::Error::other(
            "readiness probe did not return HTTP 200",
        ))
    }
}

// Wire-compatible subset of google.rpc.Status; details are not emitted.
#[derive(Clone, PartialEq, Message)]
pub struct RpcStatus {
    #[prost(int32, tag = "1")]
    pub code: i32,
    #[prost(string, tag = "2")]
    pub message: String,
}

/// The cryptography of every TLS connection. The hybrid post-quantum key
/// exchange X25519MLKEM768 is offered first; a peer that does not know it
/// picks X25519 or a NIST curve from the same hello.
pub fn crypto_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::aws_lc_rs::default_provider()
}

/// Makes [`crypto_provider`] the process default, which reqwest reads when a
/// client is built. Without it reqwest uses ring, which has no post-quantum
/// key exchange. Calling it again changes nothing.
pub fn install_crypto_provider() {
    let _ = crypto_provider().install_default();
}

pub fn verified_client(timeout_ms: u64) -> Result<Client, reqwest::Error> {
    verified_client_builder(timeout_ms).build()
}

pub fn verified_client_builder(timeout_ms: u64) -> reqwest::ClientBuilder {
    install_crypto_provider();
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_millis(timeout_ms))
        .timeout(Duration::from_millis(timeout_ms))
        .pool_max_idle_per_host(1)
}

pub fn decompress(
    bytes: &[u8],
    encoding: Option<&str>,
    limit: usize,
) -> Result<Vec<u8>, &'static str> {
    let result = match encoding {
        None | Some("identity") => bytes.to_vec(),
        Some("gzip") => {
            let mut output = Vec::new();
            flate2::read::MultiGzDecoder::new(bytes)
                .take((limit + 1) as u64)
                .read_to_end(&mut output)
                .map_err(|_| "invalid gzip body")?;
            output
        }
        _ => return Err("unsupported content encoding"),
    };
    if result.len() > limit {
        return Err("body exceeds byte limit");
    }
    Ok(result)
}

pub async fn response_bytes(mut response: Response, limit: usize) -> Result<Vec<u8>, &'static str> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err("response exceeds byte limit");
    }
    let encoding = response
        .headers()
        .get("content-encoding")
        .map(|value| value.to_str().map(str::to_owned))
        .transpose()
        .map_err(|_| "invalid encoding header")?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "response transport error")?
    {
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err("response exceeds byte limit");
        }
        bytes.extend_from_slice(&chunk);
    }
    decompress(&bytes, encoding.as_deref(), limit)
}

pub fn retryable(status: StatusCode) -> bool {
    matches!(status.as_u16(), 429 | 502 | 503 | 504)
}

pub fn retry_after(value: &str) -> Option<Duration> {
    value
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
        .or_else(|| {
            httpdate::parse_http_date(value)
                .ok()
                .map(|date| date.duration_since(SystemTime::now()).unwrap_or_default())
        })
}

pub fn retry_delay(
    header: Option<&str>,
    base_ms: u64,
    maximum_ms: u64,
    attempt: usize,
) -> Option<Duration> {
    let retry_after = header.and_then(retry_after);
    let delay = retry_after.unwrap_or_else(|| {
        let base = base_ms
            .saturating_mul(1_u64 << attempt.min(10))
            .min(maximum_ms);
        Duration::from_millis(
            base.saturating_add(fastrand::u64(0..=base / 2))
                .min(maximum_ms),
        )
    });
    (delay <= Duration::from_millis(maximum_ms)).then_some(delay)
}
