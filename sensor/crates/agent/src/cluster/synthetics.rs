//! Synthetic checks with blackbox_exporter's metrics: HTTP probes (status,
//! phase timings, body check, redirects, TLS details) and TCP/TLS connects,
//! defined in a JSON file the way today's blackbox.yaml and Alloy targets
//! are. Every series carries probe, probe_module, probe_target and
//! component="synthetics".

use crate::labels;
use crate::model::{Labels, Out};
use regex::Regex;
use rustls::pki_types::ServerName;
use serde::Deserialize;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Deserialize, Clone)]
pub struct Module {
    pub prober: String,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: f64,
    #[serde(default)]
    pub valid_status_codes: Vec<u16>,
    #[serde(default = "yes")]
    pub follow_redirects: bool,
    #[serde(default)]
    pub fail_if_body_not_matches: Vec<String>,
    #[serde(default)]
    pub tls: bool,
}

fn default_timeout() -> f64 {
    10.0
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize, Clone)]
pub struct Target {
    pub name: String,
    pub address: String,
    pub module: String,
}

#[derive(Debug, Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    pub modules: HashMap<String, Module>,
    #[serde(default)]
    pub targets: Vec<Target>,
}

fn fnv32a(s: &str) -> u32 {
    let mut h: u32 = 0x811c9dc5;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    h
}

fn tls_config() -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut c = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    c.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(c)
}

/// Go's `pkix.Name.String()`: attributes in reverse order, comma-separated.
fn name_string(name: &x509_parser::x509::X509Name) -> String {
    let mut parts = Vec::new();
    for rdn in name.iter().collect::<Vec<_>>().into_iter().rev() {
        for attr in rdn.iter() {
            let key = match attr.attr_type().to_id_string().as_str() {
                "2.5.4.3" => "CN",
                "2.5.4.6" => "C",
                "2.5.4.7" => "L",
                "2.5.4.8" => "ST",
                "2.5.4.9" => "STREET",
                "2.5.4.10" => "O",
                "2.5.4.11" => "OU",
                "2.5.4.5" => "SERIALNUMBER",
                "2.5.4.17" => "POSTALCODE",
                _ => continue,
            };
            let value = attr
                .as_str()
                .unwrap_or_default()
                .replace('\\', "\\\\")
                .replace(',', "\\,")
                .replace('+', "\\+");
            parts.push(format!("{key}={value}"));
        }
    }
    parts.join(",")
}

#[derive(Default)]
struct Tls {
    version: String,
    earliest_expiry: Option<f64>,
    leaf: Option<(String, String, String, String)>, // fingerprint, subject, issuer, SANs
}

fn inspect(conn: &rustls::ClientConnection) -> Tls {
    let mut t = Tls {
        version: match conn.protocol_version() {
            Some(rustls::ProtocolVersion::TLSv1_3) => "TLS 1.3".into(),
            Some(rustls::ProtocolVersion::TLSv1_2) => "TLS 1.2".into(),
            Some(v) => format!("{v:?}"),
            None => String::new(),
        },
        ..Default::default()
    };
    for (i, der) in conn
        .peer_certificates()
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        let Ok((_, cert)) = x509_parser::parse_x509_certificate(der.as_ref()) else {
            continue;
        };
        let not_after = cert.validity().not_after.timestamp() as f64;
        t.earliest_expiry = Some(
            t.earliest_expiry
                .map_or(not_after, |e: f64| e.min(not_after)),
        );
        if i == 0 {
            let fp = ring::digest::digest(&ring::digest::SHA256, der.as_ref());
            let hex: String = fp.as_ref().iter().map(|b| format!("{b:02x}")).collect();
            let sans = cert
                .subject_alternative_name()
                .ok()
                .flatten()
                .map(|s| {
                    s.value
                        .general_names
                        .iter()
                        .filter_map(|n| match n {
                            x509_parser::extensions::GeneralName::DNSName(d) => Some(d.to_string()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            t.leaf = Some((
                hex,
                name_string(cert.subject()),
                name_string(cert.issuer()),
                sans,
            ));
        }
    }
    t
}

struct Resolved {
    addr: SocketAddr,
    dns: f64,
}

fn resolve(host: &str, port: u16) -> Result<Resolved, String> {
    let t = Instant::now();
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .collect();
    // preferred_ip_protocol: ip4, falling back to IPv6.
    let addr = addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or(addrs.first())
        .copied()
        .ok_or("no address")?;
    Ok(Resolved {
        addr,
        dns: t.elapsed().as_secs_f64(),
    })
}

trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

#[derive(Default)]
struct HttpResult {
    status: u16,
    content_length: f64,
    body_len: usize,
    body: Vec<u8>,
    location: Option<String>,
    phases: [f64; 5], // resolve, connect, tls, processing, transfer
    tls: Option<Tls>,
    addr: Option<SocketAddr>,
}

fn split_url(url: &str) -> Option<(bool, String, u16, String)> {
    let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else {
        (false, url.strip_prefix("http://")?)
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if p.bytes().all(|b| b.is_ascii_digit()) => (h.to_string(), p.parse().ok()?),
        _ => (authority.to_string(), if https { 443 } else { 80 }),
    };
    Some((https, host, port, path))
}

fn http_once(
    url: &str,
    deadline: Instant,
    tls: &Arc<rustls::ClientConfig>,
) -> Result<HttpResult, String> {
    let (https, host, port, path) = split_url(url).ok_or("bad URL")?;
    let mut r = HttpResult::default();
    let resolved = resolve(&host, port)?;
    r.phases[0] = resolved.dns;
    r.addr = Some(resolved.addr);
    let left = || {
        deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1))
    };
    let t = Instant::now();
    let tcp = TcpStream::connect_timeout(&resolved.addr, left()).map_err(|e| e.to_string())?;
    tcp.set_read_timeout(Some(left())).ok();
    tcp.set_write_timeout(Some(left())).ok();
    r.phases[1] = t.elapsed().as_secs_f64();
    let mut stream: Box<dyn Stream> = if https {
        let t = Instant::now();
        let name = ServerName::try_from(host.clone()).map_err(|e| e.to_string())?;
        let mut conn =
            rustls::ClientConnection::new(Arc::clone(tls), name).map_err(|e| e.to_string())?;
        let mut tcp = tcp;
        while conn.is_handshaking() {
            conn.complete_io(&mut tcp).map_err(|e| e.to_string())?;
        }
        r.phases[2] = t.elapsed().as_secs_f64();
        r.tls = Some(inspect(&conn));
        Box::new(rustls::StreamOwned::new(conn, tcp))
    } else {
        Box::new(tcp)
    };
    let t = Instant::now();
    write!(stream, "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: Blackbox Exporter/artemis\r\nAccept: */*\r\nConnection: close\r\n\r\n").map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| e.to_string())?;
    r.phases[3] = t.elapsed().as_secs_f64();
    let t = Instant::now();
    r.status = line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or("no status line")?;
    let mut chunked = false;
    r.content_length = -1.0;
    loop {
        line.clear();
        if reader.read_line(&mut line).map_err(|e| e.to_string())? == 0 || line == "\r\n" {
            break;
        }
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        match k.as_str() {
            "content-length" => r.content_length = v.parse().unwrap_or(-1.0),
            "transfer-encoding" => chunked = v.eq_ignore_ascii_case("chunked"),
            "location" => r.location = Some(v.to_string()),
            _ => {}
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            line.clear();
            reader.read_line(&mut line).map_err(|e| e.to_string())?;
            let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or("0"), 16)
                .unwrap_or(0);
            if size == 0 {
                break;
            }
            let mut chunk = vec![0; size];
            reader.read_exact(&mut chunk).map_err(|e| e.to_string())?;
            body.extend_from_slice(&chunk);
            line.clear();
            reader.read_line(&mut line).ok();
        }
    } else if r.content_length >= 0.0 {
        let mut chunk = vec![0; r.content_length as usize];
        reader.read_exact(&mut chunk).map_err(|e| e.to_string())?;
        body = chunk;
    } else {
        reader.take(16 << 20).read_to_end(&mut body).ok();
    }
    r.phases[4] = t.elapsed().as_secs_f64();
    r.body_len = body.len();
    r.body = body;
    Ok(r)
}

fn absolute(base: &str, location: &str) -> String {
    if location.starts_with("http://") || location.starts_with("https://") {
        return location.to_string();
    }
    let Some((https, host, port, _)) = split_url(base) else {
        return location.to_string();
    };
    let scheme = if https { "https" } else { "http" };
    format!(
        "{scheme}://{host}:{port}{}",
        if location.starts_with('/') {
            location.to_string()
        } else {
            format!("/{location}")
        }
    )
}

fn tls_metrics(out: &mut Out, l: &Labels, t: &Tls) {
    let g = |out: &mut Out, name: &str, extra: Labels, v: f64| {
        let mut x = l.clone();
        x.extend(extra);
        out.gauge(name, x, v);
    };
    if let Some(e) = t.earliest_expiry {
        g(out, "probe_ssl_earliest_cert_expiry", labels!(), e);
        g(
            out,
            "probe_ssl_last_chain_expiry_timestamp_seconds",
            labels!(),
            e,
        );
    }
    if let Some((fp, subject, issuer, sans)) = &t.leaf {
        g(
            out,
            "probe_ssl_last_chain_info",
            labels!("fingerprint_sha256" => fp, "subject" => subject, "issuer" => issuer, "subjectalternative" => sans),
            1.0,
        );
    }
    if !t.version.is_empty() {
        g(
            out,
            "probe_tls_version_info",
            labels!("version" => t.version),
            1.0,
        );
    }
}

fn probe_http(
    t: &Target,
    m: &Module,
    cfg: &Arc<rustls::ClientConfig>,
    out: &mut Out,
    l: &Labels,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs_f64(m.timeout_seconds);
    let mut url = t.address.clone();
    let mut redirects = 0;
    let mut phases = [0.0; 5];
    let result = loop {
        match http_once(&url, deadline, cfg) {
            Ok(r) => {
                for (p, v) in phases.iter_mut().zip(r.phases) {
                    *p += v;
                }
                match (&r.location, m.follow_redirects, r.status) {
                    (Some(loc), true, 300..=399) if redirects < 10 => {
                        url = absolute(&url, loc);
                        redirects += 1;
                    }
                    _ => break Ok(r),
                }
            }
            Err(e) => break Err(e),
        }
    };
    let gauge = |out: &mut Out, name: &str, v: f64| out.gauge(name, l.clone(), v);
    gauge(out, "probe_dns_lookup_time_seconds", phases[0]);
    for (phase, v) in ["resolve", "connect", "tls", "processing", "transfer"]
        .iter()
        .zip(phases)
    {
        let mut x = l.clone();
        x.push(("phase", phase.to_string()));
        out.gauge("probe_http_duration_seconds", x, v);
    }
    gauge(out, "probe_http_redirects", redirects as f64);
    gauge(
        out,
        "probe_http_ssl",
        if url.starts_with("https://") {
            1.0
        } else {
            0.0
        },
    );
    let Ok(r) = result else {
        gauge(out, "probe_failed_due_to_regex", 0.0);
        gauge(out, "probe_http_status_code", 0.0);
        gauge(out, "probe_http_content_length", 0.0);
        gauge(out, "probe_http_uncompressed_body_length", 0.0);
        gauge(out, "probe_http_version", 0.0);
        return false;
    };
    if let Some(addr) = r.addr {
        gauge(
            out,
            "probe_ip_protocol",
            if addr.is_ipv4() { 4.0 } else { 6.0 },
        );
        gauge(
            out,
            "probe_ip_addr_hash",
            fnv32a(&addr.ip().to_string()) as f64,
        );
    }
    gauge(out, "probe_http_status_code", r.status as f64);
    gauge(out, "probe_http_content_length", r.content_length);
    gauge(
        out,
        "probe_http_uncompressed_body_length",
        r.body_len as f64,
    );
    gauge(out, "probe_http_version", 1.1);
    let status_ok = if m.valid_status_codes.is_empty() {
        (200..300).contains(&r.status)
    } else {
        m.valid_status_codes.contains(&r.status)
    };
    let body = String::from_utf8_lossy(&r.body);
    let regex_ok = m
        .fail_if_body_not_matches
        .iter()
        .all(|p| Regex::new(p).map(|re| re.is_match(&body)).unwrap_or(false));
    gauge(
        out,
        "probe_failed_due_to_regex",
        if status_ok && !regex_ok { 1.0 } else { 0.0 },
    );
    if let Some(t) = &r.tls {
        tls_metrics(out, l, t);
    }
    status_ok && regex_ok
}

fn probe_tcp(
    t: &Target,
    m: &Module,
    cfg: &Arc<rustls::ClientConfig>,
    out: &mut Out,
    l: &Labels,
) -> bool {
    let gauge = |out: &mut Out, name: &str, v: f64| out.gauge(name, l.clone(), v);
    gauge(out, "probe_failed_due_to_regex", 0.0);
    let Some((host, port)) = t
        .address
        .rsplit_once(':')
        .and_then(|(h, p)| Some((h.to_string(), p.parse::<u16>().ok()?)))
    else {
        return false;
    };
    let Ok(resolved) = resolve(&host, port) else {
        return false;
    };
    gauge(out, "probe_dns_lookup_time_seconds", resolved.dns);
    gauge(
        out,
        "probe_ip_protocol",
        if resolved.addr.is_ipv4() { 4.0 } else { 6.0 },
    );
    gauge(
        out,
        "probe_ip_addr_hash",
        fnv32a(&resolved.addr.ip().to_string()) as f64,
    );
    let timeout = Duration::from_secs_f64(m.timeout_seconds);
    let Ok(mut tcp) = TcpStream::connect_timeout(&resolved.addr, timeout) else {
        return false;
    };
    if !m.tls {
        return true;
    }
    tcp.set_read_timeout(Some(timeout)).ok();
    tcp.set_write_timeout(Some(timeout)).ok();
    let Ok(name) = ServerName::try_from(host) else {
        return false;
    };
    let Ok(mut conn) = rustls::ClientConnection::new(Arc::clone(cfg), name) else {
        return false;
    };
    while conn.is_handshaking() {
        if conn.complete_io(&mut tcp).is_err() {
            return false;
        }
    }
    tls_metrics(out, l, &inspect(&conn));
    true
}

pub fn collect(cfg: &Config, project: &str, out: &mut Out) {
    let tls = tls_config();
    for t in &cfg.targets {
        let Some(m) = cfg.modules.get(&t.module) else {
            crate::log::warn(
                "unknown synthetics module",
                &[("target", &t.name), ("module", &t.module)],
            );
            continue;
        };
        let l: Labels = labels!("component" => "synthetics", "project" => project, "probe" => t.name, "probe_module" => t.module, "probe_target" => t.address);
        let started = Instant::now();
        let before = out.series();
        let ok = if m.prober == "http" {
            probe_http(t, m, &tls, out, &l)
        } else {
            probe_tcp(t, m, &tls, out, &l)
        };
        let took = started.elapsed().as_secs_f64();
        out.gauge("probe_success", l.clone(), if ok { 1.0 } else { 0.0 });
        out.gauge("probe_duration_seconds", l.clone(), took);
        let samples = (out.series() - before) as f64;
        out.gauge("up", l.clone(), 1.0);
        out.gauge("scrape_duration_seconds", l.clone(), took);
        for name in [
            "scrape_samples_scraped",
            "scrape_samples_post_metric_relabeling",
            "scrape_series_added",
        ] {
            out.gauge(name, l.clone(), samples);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_split_and_redirects_resolve() {
        assert_eq!(
            split_url("https://a.b/x?y=1"),
            Some((true, "a.b".into(), 443, "/x?y=1".into()))
        );
        assert_eq!(
            split_url("http://svc.ns.svc:8080/healthz"),
            Some((false, "svc.ns.svc".into(), 8080, "/healthz".into()))
        );
        assert_eq!(absolute("https://a.b/x", "/y"), "https://a.b:443/y");
    }

    #[test]
    fn fnv_matches_go() {
        // Go: fnv.New32a().Write([]byte("10.0.0.1")).Sum32()
        assert_eq!(fnv32a(""), 0x811c9dc5);
        assert_eq!(fnv32a("a"), 0xe40c292c);
    }

    #[test]
    fn config_parses_with_defaults() {
        let c: Config = serde_json::from_str(r#"{"modules": {"http_2xx": {"prober": "http"}, "tls_connect": {"prober": "tcp", "tls": true, "timeout_seconds": 5}},
            "targets": [{"name": "web", "address": "https://a.b/", "module": "http_2xx"}]}"#).unwrap();
        assert!(c.modules["http_2xx"].follow_redirects);
        assert_eq!(c.modules["tls_connect"].timeout_seconds, 5.0);
        assert_eq!(c.targets.len(), 1);
    }
}
