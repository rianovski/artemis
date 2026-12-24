//! Network flows from the agent's own eBPF program (`bpf/flows.bpf.c`),
//! replacing Pixie's conn_stats (phase 3). Every 30 s the agent reads the
//! per-socket counters, attributes the local end to a pod (the process's
//! cgroup) and the remote end to a pod or service (cluster-wide IP maps), and
//! sends Pixie's byte and active-connection series, plus TCP retransmits.
//! TCP direction changes are diagnostic exchanges, not protocol requests;
//! Pixie still supplies request latency until protocol decoding is implemented.
//!
//! No address leaves the agent: a remote end that is neither a pod nor a
//! service is "external" (public address) or "unresolved" (private).

// Only the Linux build loads the probe; elsewhere the fold is test-only.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::kube::Pod;
use crate::labels;
use crate::model::Out;
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::path::Path;

/// The eBPF map's size (`max_entries` in bpf/flows.bpf.c).
pub const MAX_SOCKETS: usize = 32768;

/// One socket as the eBPF map holds it (`struct flow`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RawFlow {
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub retransmits: u64,
    pub opened_ns: u64,
    pub closed_ns: u64,
    pub requests: u64,
    pub latency_ns: u64,
    pub mark_ns: u64,
    pub tgid: u32,
    pub family: u16,
    pub lport: u16,
    pub rport: u16,
    pub role: u8,
    pub phase: u8,
    pub laddr: [u8; 16],
    pub raddr: [u8; 16],
    pub http_enabled: u8,
    pub protocol: u8,
    pub attempts: u8,
    /// 1 when the socket's connect ended SYN_SENT to CLOSE (refused, timed
    /// out, unreachable); a socket fails to connect at most once.
    pub connect_failed: u8,
}

impl RawFlow {
    fn ip(&self, addr: [u8; 16]) -> Option<IpAddr> {
        match self.family {
            2 => Some(IpAddr::from([addr[0], addr[1], addr[2], addr[3]])),
            10 => {
                let v6 = std::net::Ipv6Addr::from(addr);
                Some(
                    v6.to_ipv4_mapped()
                        .map(IpAddr::V4)
                        .unwrap_or(IpAddr::V6(v6)),
                )
            }
            _ => None,
        }
    }

    pub fn remote_ip(&self) -> Option<IpAddr> {
        self.ip(self.raddr)
    }

    pub fn local_ip(&self) -> Option<IpAddr> {
        self.ip(self.laddr)
    }
}

/// Where remote addresses point: pod IPs to "ns/pod", service cluster IPs
/// to "ns/service".
#[derive(Default)]
pub struct IpMap {
    pub pods: HashMap<IpAddr, String>,
    pub services: HashMap<IpAddr, String>,
    /// "namespace/pod" to the names of the Services that select it
    /// (`artemis_service_backend`).
    pub backends: HashMap<String, Vec<String>>,
}

/// The fields of a pod the IP map needs; the rest of the list is skipped
/// while decoding, so a large cluster costs little memory.
#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct PodRef {
    metadata: ObjectRef,
    spec: PodSpecRef,
    status: PodStatusRef,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct ObjectRef {
    namespace: String,
    name: String,
    labels: BTreeMap<String, String>,
}

#[derive(serde::Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct PodSpecRef {
    host_network: bool,
}

#[derive(serde::Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct PodStatusRef {
    #[serde(rename = "podIPs")]
    pod_ips: Vec<PodIp>,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct PodIp {
    ip: String,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
pub struct ServiceRef {
    metadata: ObjectRef,
    spec: ServiceSpecRef,
}

#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct ServiceSpecRef {
    #[serde(rename = "clusterIPs")]
    cluster_ips: Vec<String>,
    selector: BTreeMap<String, String>,
}

impl IpMap {
    pub fn from_lists(pods: &[PodRef], services: &[ServiceRef]) -> IpMap {
        let mut m = IpMap::default();
        let pods: Vec<_> = pods.iter().filter(|p| !p.spec.host_network).collect();
        let ips = |p: &PodRef| -> Vec<IpAddr> {
            p.status
                .pod_ips
                .iter()
                .filter_map(|ip| ip.ip.parse().ok())
                .collect()
        };
        for p in &pods {
            let name = format!("{}/{}", p.metadata.namespace, p.metadata.name);
            for ip in ips(p) {
                m.pods.insert(ip, name.clone());
            }
        }
        let mut services: Vec<_> = services.iter().collect();
        services.sort_by(|a, b| {
            (&a.metadata.namespace, &a.metadata.name)
                .cmp(&(&b.metadata.namespace, &b.metadata.name))
        });
        for s in services {
            let name = format!("{}/{}", s.metadata.namespace, s.metadata.name);
            for ip in s.spec.cluster_ips.iter().filter_map(|ip| ip.parse().ok()) {
                m.services.insert(ip, name.clone());
            }
            // After service DNAT a socket can name the endpoint pod IP. Keep
            // both names, as Pixie's pod/service lookups do for that address.
            if s.spec.selector.is_empty() {
                continue;
            }
            for p in &pods {
                if p.metadata.namespace != s.metadata.namespace
                    || !s
                        .spec
                        .selector
                        .iter()
                        .all(|(key, value)| p.metadata.labels.get(key) == Some(value))
                {
                    continue;
                }
                for ip in ips(p) {
                    m.services.entry(ip).or_insert_with(|| name.clone());
                }
                m.backends
                    .entry(format!("{}/{}", p.metadata.namespace, p.metadata.name))
                    .or_default()
                    .push(s.metadata.name.clone());
            }
        }
        m
    }
}

pub(crate) fn private(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.octets()[0] == 100 && (64..128).contains(&v.octets()[1])
        }
        IpAddr::V6(v) => {
            v.is_loopback()
                || (v.segments()[0] & 0xfe00) == 0xfc00
                || (v.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Totals {
    opened_ns: u64,
    tx: u64,
    rx: u64,
    retrans: u64,
    connect_failed: u64,
    requests: u64,
    latency_ns: u64,
}

#[derive(Default)]
struct Pair {
    sent: f64,
    recv: f64,
    active: f64,
    retransmits: f64,
    connect_failed: f64,
    requests: f64,
    latency_ns: f64,
}

/// What the agent remembers between reads: each socket's last totals and
/// which pod each process belongs to.
#[derive(Default)]
pub struct State {
    last: HashMap<u64, Totals>,
    /// Private addresses each pod or host process failed to connect to
    /// lately, and when.
    failed: HashMap<String, HashMap<(IpAddr, u16), u64>>,
    /// Scans found since they were last taken.
    pub scans: Vec<Scan>,
}

/// A pod or host process that failed to connect to `SCAN_TARGETS` different
/// private addresses and ports within `SCAN_WINDOW_S`: it looks for what
/// answers. An application that lost its database retries one or two.
#[derive(Debug, PartialEq)]
pub struct Scan {
    /// `namespace/pod`, or `<host>/<process>` on a VM.
    pub local: String,
    pub tgid: u32,
}

const SCAN_TARGETS: usize = 20;
const SCAN_WINDOW_S: u64 = 300;
/// Sources kept at once.
const SCAN_SOURCES: usize = 2048;

impl State {
    fn connect_failed(&mut self, local: &str, tgid: u32, to: (IpAddr, u16), now_s: u64) {
        if !self.failed.contains_key(local) && self.failed.len() >= SCAN_SOURCES {
            return;
        }
        let targets = self.failed.entry(local.to_string()).or_default();
        targets.insert(to, now_s);
        targets.retain(|_, at| now_s.saturating_sub(*at) < SCAN_WINDOW_S);
        if targets.len() >= SCAN_TARGETS {
            self.failed.remove(local);
            self.scans.push(Scan {
                local: local.to_string(),
                tgid,
            });
        }
    }

    fn forget_failed(&mut self, now_s: u64) {
        self.failed.retain(|_, targets| {
            targets.retain(|_, at| now_s.saturating_sub(*at) < SCAN_WINDOW_S);
            !targets.is_empty()
        });
    }
}

/// The pod a process belongs to, from its cgroup path (`…pod<uid>…`).
pub(crate) fn pod_of_process(
    proc_root: &Path,
    tgid: u32,
    by_uid: &HashMap<&str, &Pod>,
) -> Option<String> {
    // The agent shares its own cgroup namespace, where its path reads `/`:
    // its pod comes from the downward API instead (hostPID: the ids match).
    if tgid == std::process::id() {
        let uid = std::env::var("POD_UID").ok()?;
        let p = by_uid.get(uid.as_str())?;
        return Some(format!("{}/{}", p.namespace, p.name));
    }
    let cg = std::fs::read_to_string(proc_root.join(tgid.to_string()).join("cgroup")).ok()?;
    for line in cg.lines() {
        for part in line.rsplit(':').next().unwrap_or("").split('/') {
            if let Some(uid) = crate::cgroup::pod_uid(part) {
                if let Some(p) = by_uid.get(uid.as_str()) {
                    return Some(format!("{}/{}", p.namespace, p.name));
                }
            }
            // A VM's Docker container: `docker-<id>.scope`, keyed by its ID.
            if let Some(p) = crate::cgroup::container_id(part).and_then(|id| by_uid.get(id)) {
                return Some(format!("{}/{}", p.namespace, p.name));
            }
        }
    }
    None
}

/// `<host>/<process name>` of a host process, for flows on a VM.
fn host_process(proc_root: &Path, host: &str, tgid: u32) -> Option<String> {
    let comm = std::fs::read_to_string(proc_root.join(tgid.to_string()).join("comm")).ok()?;
    let comm = comm.trim();
    (!comm.is_empty()).then(|| format!("{host}/{comm}"))
}

/// Folds one read of the socket maps into flow series. `entries` are
/// (socket key, counters), closed sockets before live ones: a key can
/// appear twice when a new socket took a closed one's address. The keys of
/// finished UDP flows are returned so the caller can delete them from the
/// live map; closed TCP sockets are already out of it.
#[cfg(test)]
pub fn fold(
    entries: &[(u64, RawFlow)],
    state: &mut State,
    ips: &IpMap,
    pods: &[Pod],
    proc_root: &Path,
    window: u64,
    out: &mut Out,
) -> Vec<u64> {
    fold_on(entries, state, ips, pods, proc_root, window, None, out)
}

/// [`fold`] on a VM (phase 18.4): a socket no pod owns is named
/// `<host>/<process>`, so the service map shows the host as the namespace
/// and its programs as the workloads.
#[allow(clippy::too_many_arguments)]
pub fn fold_on(
    entries: &[(u64, RawFlow)],
    state: &mut State,
    ips: &IpMap,
    pods: &[Pod],
    proc_root: &Path,
    window: u64,
    host: Option<&str>,
    out: &mut Out,
) -> Vec<u64> {
    // Counts are reported per 30 seconds whatever the send interval, so the
    // metric names, and every query that reads them, stay the same.
    let scale = 30.0 / window.max(1) as f64;
    let by_uid: HashMap<&str, &Pod> = pods.iter().map(|p| (p.cgroup_uid.as_str(), p)).collect();
    // A PID can exit or be reused between reads; keep this cache for one read.
    let mut owners = HashMap::new();
    let mut pairs: BTreeMap<(String, String, String, &'static str), Pair> = BTreeMap::new();
    let mut closed = Vec::new();
    let mut done = std::collections::HashSet::new();
    let mut seen = std::collections::HashSet::new();
    let now_s = crate::logs::now_ns() / 1_000_000_000;
    state.forget_failed(now_s);
    for (key, f) in entries {
        seen.insert(*key);
        let prev = state
            .last
            .get(key)
            .filter(|p| p.opened_ns == f.opened_ns)
            .copied()
            .unwrap_or_default();
        let now = Totals {
            opened_ns: f.opened_ns,
            tx: f.tx_bytes,
            rx: f.rx_bytes,
            retrans: f.retransmits,
            connect_failed: u64::from(f.connect_failed),
            requests: f.requests,
            latency_ns: f.latency_ns,
        };
        let udp = f.protocol == crate::http_capture::PROTO_DNS;
        let idle = state
            .last
            .insert(*key, now)
            .is_some_and(|p| p.opened_ns == now.opened_ns && p.tx == now.tx && p.rx == now.rx);
        // UDP has no close: a DNS flow that stopped moving is done.
        if udp && idle {
            closed.push(*key);
        }
        if f.closed_ns != 0 || (udp && idle) {
            done.insert(*key);
        } else {
            done.remove(key);
        }
        let Some(remote) = f.remote_ip() else {
            continue;
        };
        if remote.is_loopback() {
            continue;
        }
        // A closed socket can outlive its PID, which may now belong to a
        // different pod. Prefer the socket's endpoint over the current PID.
        let local = f
            .local_ip()
            .and_then(|ip| ips.pods.get(&ip).cloned())
            .or_else(|| {
                owners
                    .entry(f.tgid)
                    .or_insert_with(|| {
                        pod_of_process(proc_root, f.tgid, &by_uid)
                            .or_else(|| host.and_then(|h| host_process(proc_root, h, f.tgid)))
                    })
                    .clone()
            });
        let Some(local) = local else { continue };
        if !crate::system::sent_pod(&local) {
            continue;
        }
        let remote_pod = ips.pods.get(&remote).cloned().unwrap_or_default();
        let remote_service = ips.services.get(&remote).cloned().unwrap_or_else(|| {
            if !remote_pod.is_empty() {
                String::new()
            } else if private(&remote) {
                "unresolved".into()
            } else {
                "external".into()
            }
        });
        if remote_pod == local {
            continue;
        }
        // Pixie calls the end that did not open the connection "server";
        // a connection opened before the agent started is placed by its
        // ports (the lower one is the listener).
        let role = match f.role {
            1 => "client",
            2 => "server",
            _ if f.lport < f.rport => "server",
            _ => "client",
        };
        if role == "client" && now.connect_failed > prev.connect_failed && private(&remote) {
            state.connect_failed(&local, f.tgid, (remote, f.rport), now_s);
        }
        let pair = pairs
            .entry((local, remote_pod, remote_service, role))
            .or_default();
        pair.sent += now.tx.saturating_sub(prev.tx) as f64;
        pair.recv += now.rx.saturating_sub(prev.rx) as f64;
        pair.retransmits += now.retrans.saturating_sub(prev.retrans) as f64;
        pair.connect_failed += now.connect_failed.saturating_sub(prev.connect_failed) as f64;
        pair.requests += now.requests.saturating_sub(prev.requests) as f64;
        pair.latency_ns += now.latency_ns.saturating_sub(prev.latency_ns) as f64;
        if f.closed_ns == 0 && !udp {
            pair.active += 1.0;
        }
    }
    state
        .last
        .retain(|k, _| seen.contains(k) && !done.contains(k));
    let ns = |s: &str| {
        s.split_once('/')
            .map(|(n, _)| n.to_string())
            .unwrap_or_default()
    };
    // The 500 largest pairs, as the exporter keeps.
    let mut ranked: Vec<_> = pairs.into_iter().collect();
    ranked.sort_by(|a, b| (b.1.sent + b.1.recv).total_cmp(&(a.1.sent + a.1.recv)));
    ranked.truncate(500);
    for ((local, remote_pod, remote_service, role), p) in &ranked {
        let l = || {
            labels!(
                "component" => "application-exporter",
                "artemis_collector" => "ebpf-flows",
                "src_namespace" => ns(local),
                "src_pod" => local,
                "remote_namespace" => ns(remote_pod),
                "remote_pod" => remote_pod,
                "remote_service" => remote_service,
                "role" => role,
            )
        };
        out.gauge("unified_pixie_conn_bytes_sent_30s", l(), p.sent * scale);
        out.gauge("unified_pixie_conn_bytes_recv_30s", l(), p.recv * scale);
        out.gauge("unified_pixie_conn_active", l(), p.active);
        out.gauge(
            "unified_pixie_conn_retransmits_30s",
            l(),
            p.retransmits * scale,
        );
        out.gauge(
            "unified_pixie_conn_connect_failed_30s",
            l(),
            p.connect_failed * scale,
        );
        if p.requests > 0.0 {
            out.gauge("artemis_tcp_exchanges_30s", l(), p.requests * scale);
            out.gauge(
                "artemis_tcp_exchange_latency_mean_seconds_30s",
                l(),
                p.latency_ns / p.requests / 1e9,
            );
        }
    }
    out.gauge(
        "unified_pixie_flows_query_success",
        labels!("component" => "application-exporter", "artemis_collector" => "ebpf-flows"),
        1.0,
    );
    out.gauge(
        "unified_pixie_flows_pairs",
        labels!("component" => "application-exporter", "artemis_collector" => "ebpf-flows"),
        ranked.len() as f64,
    );
    closed
}

/// The file a `/proc/<pid>/maps` line maps, when it carries OpenSSL's
/// SSL_read/SSL_write: libssl itself, or Node.js, which links OpenSSL in and
/// exports its symbols. Other statically linked TLS (BoringSSL in Envoy, Go)
/// strips or renames them.
pub fn tls_library(line: &str) -> Option<&str> {
    let path = line.split_whitespace().nth(5)?;
    if !path.starts_with('/') {
        return None;
    }
    let name = path.rsplit('/').next()?;
    if security_agent(path) {
        return None;
    }
    (name.starts_with("libssl.so") || name == "node" || name == "nodejs").then_some(path)
}

/// Security agents' own files (Cortex XDR, Tanium) are left alone: a
/// breakpoint in their code can read as tampering to them.
pub fn security_agent(path: &str) -> bool {
    path.starts_with("/opt/traps/") || path.starts_with("/opt/Tanium/")
}

/// Loads and attaches the eBPF program; Linux only.
#[cfg(target_os = "linux")]
pub mod probe {
    use super::RawFlow;
    use aya::maps::HashMap as BpfHashMap;
    use aya::maps::PerfEventArray;
    use aya::programs::{KProbe, TracePoint, UProbe};
    use aya::Ebpf;
    use std::os::fd::AsRawFd;

    /// How long HTTP events wait to be put in time order (bpf_ktime_get_ns
    /// is CLOCK_MONOTONIC).
    const HOLD_NS: u64 = 20_000_000;
    /// Events held at most; past it the oldest go on regardless.
    const HELD_LIMIT: usize = 4096;

    fn monotonic_ns() -> u64 {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: ts is a valid timespec for the call to fill.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
    }
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };

    // SAFETY: RawFlow is repr(C) plain data matching `struct flow`.
    unsafe impl aya::Pod for RawFlow {}

    // The ELF parser needs the object aligned, which include_bytes! is not.
    static OBJECT: &[u8] = aya::include_bytes_aligned!("../../../bpf/flows.bpf.o");
    static BASE_OBJECT: &[u8] = aya::include_bytes_aligned!("../../../bpf/flows_base.bpf.o");

    /// The OpenSSL uprobes, by program and function.
    const TLS_PROBES: [(&str, &str); 10] = [
        ("on_ssl_handshake", "SSL_do_handshake"),
        ("on_ssl_handshake_return", "SSL_do_handshake"),
        ("on_ssl_write", "SSL_write"),
        ("on_ssl_write_return", "SSL_write"),
        ("on_ssl_write_ex", "SSL_write_ex"),
        ("on_ssl_write_ex_return", "SSL_write_ex"),
        ("on_ssl_read", "SSL_read"),
        ("on_ssl_read_return", "SSL_read"),
        ("on_ssl_read_ex", "SSL_read_ex"),
        ("on_ssl_read_ex_return", "SSL_read_ex"),
    ];

    /// Go's crypto/tls probes: entry, then the one put on each RET.
    const GO_PROBES: [(&str, &str); 2] = [
        ("on_go_tls_write", "on_go_tls_write_return"),
        ("on_go_tls_read", "on_go_tls_read_return"),
    ];

    /// Which processes and files the TLS probes were looked for in.
    #[derive(Default)]
    struct TlsAttach {
        ready: bool,
        pids: std::collections::HashSet<u32>,
        files: std::collections::HashSet<(u64, u64)>,
        /// Executables looked at for Go: apart from `files`, since one can
        /// also be an OpenSSL user (Node.js).
        programs: std::collections::HashSet<(u64, u64)>,
        attached: usize,
        scans: u32,
        last: Option<std::time::Instant>,
    }

    pub struct Probe {
        bpf: Ebpf,
        tls: TlsAttach,
        /// Keys of the closed sockets the last read returned.
        closed_read: Vec<[u64; 2]>,
        pub http: Arc<Mutex<crate::http_capture::Engine>>,
        pub http_active: bool,
        stop: Arc<AtomicBool>,
        reader: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(reader) = self.reader.take() {
                let _ = reader.join();
            }
        }
    }

    /// Kernels before 5.11 charge eBPF maps to RLIMIT_MEMLOCK, whose
    /// container default (64 KiB on Ubuntu 20.04's 5.4) fails the first map.
    /// Every eBPF loader calls it first: the runtime probe loads before this one.
    pub fn raise_memlock() {
        let unlimited = libc::rlimit {
            rlim_cur: libc::RLIM_INFINITY,
            rlim_max: libc::RLIM_INFINITY,
        };
        // SAFETY: setrlimit reads the struct passed by reference.
        if unsafe { libc::setrlimit(libc::RLIMIT_MEMLOCK, &unlimited) } != 0 {
            crate::log::warn(
                "memlock limit not raised",
                &[("err", &std::io::Error::last_os_error().to_string())],
            );
        }
    }

    impl Probe {
        pub fn load() -> Result<Probe, String> {
            raise_memlock();
            if std::env::var("ARTEMIS_HTTP").as_deref() == Ok("off") {
                return Self::load_inner(BASE_OBJECT, false);
            }
            match Self::load_inner(OBJECT, true) {
                Ok(probe) => Ok(probe),
                Err(error) => {
                    let mut lines = error.lines();
                    let first = lines
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(120)
                        .collect::<String>();
                    let last = lines.rev().take(5).collect::<Vec<_>>().join("; ");
                    let summary = format!("{first} … {last}");
                    crate::log::warn(
                        "HTTP capture unavailable; retaining TCP flows",
                        &[("err", &summary)],
                    );
                    Self::load_inner(BASE_OBJECT, false)
                }
            }
        }

        fn load_inner(object: &[u8], with_http: bool) -> Result<Probe, String> {
            let mut bpf = Ebpf::load(object).map_err(|e| format!("loading eBPF: {e:?}"))?;
            // A subset for debugging (`ARTEMIS_FLOWS_PROBES=on_sendmsg,...`).
            let only = std::env::var("ARTEMIS_FLOWS_PROBES").unwrap_or_default();
            let wanted = |n: &str| only.is_empty() || only.split(',').any(|o| o == n);
            // The IPv6 UDP functions are optional: a kernel without IPv6
            // has no udpv6_*.
            for (name, funcs) in [
                ("on_sendmsg", &["tcp_sendmsg"][..]),
                ("on_sendmsg_return", &["tcp_sendmsg"]),
                ("on_recvmsg", &["tcp_recvmsg"]),
                ("on_recvmsg_return", &["tcp_recvmsg"]),
                ("on_cleanup_rbuf", &["tcp_cleanup_rbuf"]),
                ("on_retransmit", &["tcp_retransmit_skb"]),
                ("on_udp_sendmsg", &["udp_sendmsg", "udpv6_sendmsg"]),
                ("on_udp_sendmsg_return", &["udp_sendmsg", "udpv6_sendmsg"]),
                ("on_udp_recvmsg", &["udp_recvmsg", "udpv6_recvmsg"]),
                ("on_udp_recvmsg_return", &["udp_recvmsg", "udpv6_recvmsg"]),
            ] {
                if !wanted(name) || (!with_http && name.starts_with("on_recvmsg")) {
                    continue;
                }
                let p: &mut KProbe = bpf
                    .program_mut(name)
                    .ok_or(format!("no program {name}"))?
                    .try_into()
                    .map_err(|e| format!("{name}: {e}"))?;
                p.load().map_err(|e| format!("{name}: {e}"))?;
                for func in funcs {
                    match p.attach(func, 0) {
                        Ok(_) => {}
                        Err(e) if func.starts_with("udpv6") => crate::log::warn(
                            "IPv6 DNS probe not attached",
                            &[("function", func), ("err", &format!("{e:?}"))],
                        ),
                        Err(e) => return Err(format!("{name}: {e:?}")),
                    }
                }
            }
            for (name, cat, ev) in [("on_set_state", "sock", "inet_sock_set_state")] {
                if !wanted(name) {
                    continue;
                }
                let p: &mut TracePoint = bpf
                    .program_mut(name)
                    .ok_or(format!("no program {name}"))?
                    .try_into()
                    .map_err(|e| format!("{name}: {e}"))?;
                p.load().map_err(|e| format!("{name}: {e}"))?;
                p.attach(cat, ev).map_err(|e| format!("{name}: {e:?}"))?;
            }
            let http = Arc::new(Mutex::new(crate::http_capture::Engine::default()));
            let stop = Arc::new(AtomicBool::new(false));
            if !with_http {
                return Ok(Probe {
                    bpf,
                    tls: TlsAttach::default(),
                    closed_read: Vec::new(),
                    http,
                    http_active: false,
                    stop,
                    reader: None,
                });
            }
            let mut events =
                PerfEventArray::try_from(bpf.take_map("http_events").ok_or("no HTTP event map")?)
                    .map_err(|e| e.to_string())?;
            let mut buffers = Vec::new();
            let cpus = aya::util::online_cpus().map_err(|(_, e)| e.to_string())?;
            // SAFETY: sysconf only reads the process's page-size setting.
            let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
            if page_size <= 0 {
                return Err("HTTP perf page size unavailable".into());
            }
            let pages = crate::http_capture::perf_pages(cpus.len(), page_size as usize);
            for cpu in cpus {
                buffers.push(
                    events
                        .open(cpu, Some(pages))
                        .map_err(|e| format!("HTTP perf buffer: {e}"))?,
                );
            }
            let mut skips: aya::maps::HashMap<_, u64, [u64; 2]> =
                aya::maps::HashMap::try_from(bpf.take_map("http_skip").ok_or("no HTTP skip map")?)
                    .map_err(|e| e.to_string())?;
            if let Ok(mut engine) = http.lock() {
                engine.skip = Some(Box::new(move |socket, sent, until| {
                    let mut v = skips.get(&socket, 0).unwrap_or([0, 0]);
                    v[usize::from(!sent)] = until;
                    let _ = if v == [0, 0] {
                        skips.remove(&socket)
                    } else {
                        skips.insert(socket, v, 0)
                    };
                }));
            }
            let (shared, stopped) = (Arc::clone(&http), Arc::clone(&stop));
            let reader = std::thread::Builder::new()
                .name("http-frames".into())
                .spawn(move || {
                    let mut pollfds: Vec<_> = buffers
                        .iter()
                        .map(|b| libc::pollfd {
                            fd: b.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        })
                        .collect();
                    let mut samples: Vec<_> = (0..8)
                        .map(|_| bytes::BytesMut::with_capacity(4240))
                        .collect();
                    // Events wait HOLD_NS before the engine sees them, so one
                    // emitted late on another CPU (a send is timed at entry,
                    // its event at return) still lands in time order.
                    let mut held: Vec<(crate::http_capture::Header, bytes::BytesMut)> = Vec::new();
                    while !stopped.load(Ordering::Relaxed) {
                        if !buffers.iter().any(|b| b.readable()) {
                            // SAFETY: pollfds owns valid descriptors through
                            // buffers, which stay alive for this entire loop.
                            let result = unsafe {
                                libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, 50)
                            };
                            if result < 0 {
                                if let Ok(mut engine) = shared.lock() {
                                    engine.lose(1);
                                }
                                std::thread::sleep(std::time::Duration::from_millis(10));
                                continue;
                            }
                        }
                        let mut batch = Vec::new();
                        let mut lost = 0u64;
                        let mut malformed = 0u64;
                        for buffer in &mut buffers {
                            if !buffer.readable() {
                                continue;
                            }
                            match buffer.read_events(&mut samples) {
                                Ok(events) => {
                                    lost += events.lost as u64;
                                    for data in samples.iter().take(events.read) {
                                        if let Some((header, payload)) =
                                            crate::http_capture::decode(data)
                                        {
                                            if batch.len() < 256 {
                                                batch
                                                    .push((header, bytes::BytesMut::from(payload)));
                                            } else {
                                                lost += 1;
                                            }
                                        } else {
                                            malformed += 1;
                                        }
                                    }
                                }
                                Err(_) => lost += 1,
                            }
                        }
                        held.append(&mut batch);
                        held.sort_by_key(|(h, _)| h.at_ns);
                        let cutoff = monotonic_ns().saturating_sub(HOLD_NS);
                        let mut ready = held.partition_point(|(h, _)| h.at_ns <= cutoff);
                        if held.len() - ready > HELD_LIMIT {
                            ready = held.len() - HELD_LIMIT;
                        }
                        let batch: Vec<_> = held.drain(..ready).collect();
                        if let Ok(mut engine) = shared.lock() {
                            if lost > 0 {
                                engine.failure("perf_loss", lost);
                                engine.lose(lost);
                            }
                            if malformed > 0 {
                                engine.failure("event_decode", malformed);
                                engine.invalid += malformed;
                                engine.lose(0);
                            }
                            for (header, payload) in batch {
                                engine.push(header, &payload);
                            }
                        }
                    }
                })
                .map_err(|e| e.to_string())?;
            // TLS is optional: without it HTTP capture still runs.
            let mut tls = TlsAttach::default();
            let go_names = GO_PROBES.iter().flat_map(|(a, b)| [*a, *b]);
            let names: Vec<&str> = TLS_PROBES.iter().map(|(n, _)| *n).chain(go_names).collect();
            tls.ready = names.iter().all(|name| {
                let loaded = bpf
                    .program_mut(name)
                    .ok_or_else(|| format!("no program {name}"))
                    .and_then(|p| <&mut UProbe>::try_from(p).map_err(|e| format!("{name}: {e}")))
                    .and_then(|p| p.load().map_err(|e| format!("{name}: {e}")));
                if let Err(e) = &loaded {
                    crate::log::warn("TLS capture unavailable", &[("err", e)]);
                }
                loaded.is_ok()
            });
            Ok(Probe {
                bpf,
                tls,
                closed_read: Vec::new(),
                http,
                http_active: true,
                stop,
                reader: Some(reader),
            })
        }

        /// Every socket in the map. Walking a hash map the kernel is
        /// changing can start over from the first key, so the walk is
        /// bounded by the map size and each key is kept once.
        /// Closed sockets first, then every live one. Walking a hash map
        /// the kernel is changing can start over from the first key, so
        /// each walk is bounded by the map size and each key is kept once.
        /// The closed ones read are deleted by `remove`.
        pub fn read(&mut self) -> Vec<(u64, RawFlow)> {
            let mut out = Vec::new();
            self.closed_read.clear();
            if let Some(Ok(m)) = self
                .bpf
                .map("closed_flows")
                .map(BpfHashMap::<_, [u64; 2], RawFlow>::try_from)
            {
                let mut seen = std::collections::HashMap::new();
                for (k, v) in m.iter().take(super::MAX_SOCKETS * 2).flatten() {
                    seen.insert(k, v);
                    if seen.len() >= super::MAX_SOCKETS {
                        break;
                    }
                }
                self.closed_read = seen.keys().copied().collect();
                out.extend(seen.into_iter().map(|([socket, _], v)| (socket, v)));
            }
            let Some(Ok(m)) = self
                .bpf
                .map("flows")
                .map(BpfHashMap::<_, u64, RawFlow>::try_from)
            else {
                return out;
            };
            let mut seen = std::collections::HashMap::new();
            for (k, v) in m.iter().take(super::MAX_SOCKETS * 2).flatten() {
                seen.insert(k, v);
                if seen.len() >= super::MAX_SOCKETS {
                    break;
                }
            }
            out.extend(seen);
            out
        }

        /// Attaches the OpenSSL probes to each libssl (or Node.js) a process
        /// maps, once per file: a uprobe on a file holds for every process
        /// that maps it. New processes are looked at every 10 s; every
        /// process again every 5 min, for a libssl loaded late (Python's
        /// `import ssl`).
        pub fn attach_tls(&mut self) {
            use std::os::unix::fs::MetadataExt;
            let tls = &mut self.tls;
            if !tls.ready || tls.last.is_some_and(|t| t.elapsed().as_secs() < 10) {
                return;
            }
            tls.last = Some(std::time::Instant::now());
            tls.scans += 1;
            if tls.scans.is_multiple_of(30) {
                tls.pids.clear();
            }
            let Ok(dir) = std::fs::read_dir("/proc") else {
                return;
            };
            let mut alive = std::collections::HashSet::new();
            for entry in dir.flatten() {
                let Some(pid) = entry
                    .file_name()
                    .to_str()
                    .and_then(|n| n.parse::<u32>().ok())
                else {
                    continue;
                };
                alive.insert(pid);
                if !tls.pids.insert(pid) {
                    continue;
                }
                let Ok(maps) = std::fs::read_to_string(format!("/proc/{pid}/maps")) else {
                    continue;
                };
                let mut libraries: Vec<&str> =
                    maps.lines().filter_map(super::tls_library).collect();
                libraries.dedup();
                // A Go program's own crypto/tls.
                let exe = format!("/proc/{pid}/exe");
                let file = std::fs::read_link(&exe).unwrap_or_default();
                if let (Ok(meta), false) = (
                    std::fs::metadata(&exe),
                    super::security_agent(&file.to_string_lossy()),
                ) {
                    if tls.programs.insert((meta.dev(), meta.ino())) {
                        if let Some(points) = crate::go_tls::find(std::path::Path::new(&exe)) {
                            let mut probes = 0;
                            for ((entry, ret), at) in GO_PROBES.iter().zip([&points.0, &points.1]) {
                                let offsets = std::iter::once((entry, at.entry))
                                    .chain(at.returns.iter().take(64).map(|r| (ret, *r)));
                                for (name, offset) in offsets {
                                    let Some(p) = self.bpf.program_mut(name) else {
                                        continue;
                                    };
                                    let Ok(p) = <&mut UProbe>::try_from(p) else {
                                        continue;
                                    };
                                    if p.attach(None, offset, &exe, None).is_ok() {
                                        probes += 1;
                                    }
                                }
                            }
                            if probes > 0 {
                                tls.attached += 1;
                            }
                            crate::log::info(
                                "Go TLS probed",
                                &[
                                    ("file", &file.to_string_lossy()),
                                    ("probes", &probes.to_string()),
                                ],
                            );
                        }
                    }
                }
                for library in libraries {
                    let path = format!("/proc/{pid}/root{library}");
                    let Ok(meta) = std::fs::metadata(&path) else {
                        continue;
                    };
                    if !tls.files.insert((meta.dev(), meta.ino())) {
                        continue;
                    }
                    let mut probes = 0;
                    for (name, function) in TLS_PROBES {
                        let Some(p) = self.bpf.program_mut(name) else {
                            continue;
                        };
                        let Ok(p) = <&mut UProbe>::try_from(p) else {
                            continue;
                        };
                        // OpenSSL before 1.1.1 has no _ex forms.
                        if p.attach(Some(function), 0, &path, None).is_ok() {
                            probes += 1;
                        }
                    }
                    if probes > 0 {
                        tls.attached += 1;
                    }
                    crate::log::info(
                        "TLS library probed",
                        &[("file", library), ("probes", &probes.to_string())],
                    );
                }
            }
            tls.pids.retain(|pid| alive.contains(pid));
        }

        /// Files the TLS probes are attached to.
        pub fn tls_libraries(&self) -> usize {
            self.tls.attached
        }

        /// Closed sockets the last read returned (they come first).
        pub fn closed_read_len(&self) -> usize {
            self.closed_read.len()
        }

        pub fn remove(&mut self, keys: &[u64]) {
            let closed = std::mem::take(&mut self.closed_read);
            if let Some(Ok(mut m)) = self
                .bpf
                .map_mut("closed_flows")
                .map(BpfHashMap::<_, [u64; 2], RawFlow>::try_from)
            {
                for k in &closed {
                    let _ = m.remove(k);
                }
            }
            let Some(map) = self.bpf.map_mut("flows") else {
                return;
            };
            let Ok(mut m) = BpfHashMap::<_, u64, RawFlow>::try_from(map) else {
                return;
            };
            for k in keys {
                let _ = m.remove(k);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tls_libraries_are_libssl_and_node() {
        let line = |path: &str| format!("7f00-7f10 r-xp 00000000 08:01 1234 {path}");
        assert_eq!(
            tls_library(&line("/usr/lib/x86_64-linux-gnu/libssl.so.3")),
            Some("/usr/lib/x86_64-linux-gnu/libssl.so.3")
        );
        assert_eq!(
            tls_library(&line("/usr/local/bin/node")),
            Some("/usr/local/bin/node")
        );
        assert_eq!(tls_library(&line("/usr/lib/libcrypto.so.3")), None);
        assert_eq!(tls_library(&line("/usr/bin/nodemon")), None);
        assert_eq!(tls_library("7f00-7f10 rw-p 00000000 00:00 0 [heap]"), None);
        assert_eq!(tls_library("7f00-7f10 rw-p 00000000 00:00 0"), None);
        assert_eq!(tls_library(&line("/opt/traps/lib/libssl.so.3")), None);
    }

    fn flow(tgid: u32, raddr: [u8; 4], tx: u64, role: u8) -> RawFlow {
        let mut r = [0u8; 16];
        r[..4].copy_from_slice(&raddr);
        RawFlow {
            tx_bytes: tx,
            rx_bytes: tx / 2,
            family: 2,
            tgid,
            raddr: r,
            role,
            lport: 40000,
            rport: 8080,
            ..Default::default()
        }
    }

    fn ip_owned_flow(tx: u64, opened_ns: u64) -> (IpMap, RawFlow) {
        let mut ips = IpMap::default();
        ips.pods
            .insert("10.42.0.1".parse().unwrap(), "app/orders-1".into());
        let mut f = flow(0, [8, 8, 8, 8], tx, 1);
        f.laddr[..4].copy_from_slice(&[10, 42, 0, 1]);
        f.opened_ns = opened_ns;
        (ips, f)
    }

    #[test]
    fn failed_connects_are_counted_once_per_pair_with_the_retransmit_labels() {
        let (ips, mut a) = ip_owned_flow(0, 1);
        a.connect_failed = 1;
        a.closed_ns = 5;
        let mut b = a;
        b.opened_ns = 2;
        let mut ok = a;
        ok.opened_ns = 3;
        ok.connect_failed = 0;
        let root = std::env::temp_dir().join("artemis-proc-not-present");
        let mut state = State::default();
        let mut out = Out::default();
        fold(
            &[(1, a), (2, b), (3, ok)],
            &mut state,
            &ips,
            &[],
            &root,
            30,
            &mut out,
        );
        let failed = &out.families["unified_pixie_conn_connect_failed_30s"].points;
        let retrans = &out.families["unified_pixie_conn_retransmits_30s"].points;
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].1, 2.0);
        assert_eq!(failed[0].0, retrans[0].0, "same labels as retransmits");
        // Scaled to 30 s like the other counts.
        let mut out = Out::default();
        fold(
            &[(1, a)],
            &mut State::default(),
            &ips,
            &[],
            &root,
            60,
            &mut out,
        );
        assert_eq!(
            out.families["unified_pixie_conn_connect_failed_30s"].points[0].1,
            0.5
        );
    }

    #[test]
    fn socket_reuse_starts_new_counters_and_closed_processes_keep_their_pod() {
        let (ips, f) = ip_owned_flow(1000, 1);
        let root = std::env::temp_dir().join("artemis-proc-not-present");
        let mut state = State::default();
        let mut out = Out::default();
        fold(&[(1, f)], &mut state, &ips, &[], &root, 30, &mut out);
        assert_eq!(
            out.families["unified_pixie_conn_bytes_sent_30s"].points[0].1,
            1000.0
        );
        let mut out = Out::default();
        let (_, reused) = ip_owned_flow(50, 2);
        fold(&[(1, reused)], &mut state, &ips, &[], &root, 30, &mut out);
        assert_eq!(
            out.families["unified_pixie_conn_bytes_sent_30s"].points[0].1,
            50.0
        );
    }

    #[test]
    fn vm_flows_name_the_host_process() {
        let root = std::env::temp_dir().join(format!("artemis-vm-flow-{}", std::process::id()));
        std::fs::create_dir_all(root.join("77")).unwrap();
        std::fs::write(root.join("77/cgroup"), "0::/system.slice/nginx.service\n").unwrap();
        std::fs::write(root.join("77/comm"), "nginx\n").unwrap();
        let f = flow(77, [10, 1, 2, 3], 300, 1);
        let mut out = Out::default();
        let ips = IpMap::default();
        fold_on(
            &[(1, f)],
            &mut State::default(),
            &ips,
            &[],
            &root,
            30,
            Some("web-01"),
            &mut out,
        );
        let p = &out.families["unified_pixie_conn_bytes_sent_30s"].points;
        assert_eq!(p.len(), 1);
        let l = format!("{:?}", p[0].0);
        assert!(
            l.contains("web-01/nginx") && l.contains("unresolved"),
            "{l}"
        );
        // Without a host (Kubernetes), a process no pod owns is not sent.
        let mut out = Out::default();
        fold(
            &[(1, f)],
            &mut State::default(),
            &ips,
            &[],
            &root,
            30,
            &mut out,
        );
        assert!(!out
            .families
            .contains_key("unified_pixie_conn_bytes_sent_30s"));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn socket_pod_wins_over_a_reused_pid() {
        let root = std::env::temp_dir().join(format!("artemis-reused-pid-{}", std::process::id()));
        std::fs::create_dir_all(root.join("42")).unwrap();
        std::fs::write(
            root.join("42/cgroup"),
            "0::/kubepods/pod3a6c2aeb-d466-4370-a663-2269b141d744/container\n",
        )
        .unwrap();
        let pod = Pod {
            namespace: "other".into(),
            name: "unrelated".into(),
            cgroup_uid: "3a6c2aeb-d466-4370-a663-2269b141d744".into(),
            ..Default::default()
        };
        let (ips, mut f) = ip_owned_flow(100, 1);
        f.tgid = 42;
        let mut out = Out::default();
        fold(
            &[(1, f)],
            &mut State::default(),
            &ips,
            &[pod],
            &root,
            30,
            &mut out,
        );
        assert!(out.families["unified_pixie_conn_bytes_sent_30s"].points[0]
            .0
            .contains(&("src_pod", "app/orders-1".into())));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tcp_exchanges_do_not_claim_to_be_protocol_requests() {
        let (ips, mut f) = ip_owned_flow(100, 1);
        f.requests = 2;
        f.latency_ns = 10_000_000;
        let mut out = Out::default();
        fold(
            &[(1, f)],
            &mut State::default(),
            &ips,
            &[],
            Path::new("/not-a-proc-root"),
            30,
            &mut out,
        );
        assert_eq!(out.families["artemis_tcp_exchanges_30s"].points[0].1, 2.0);
        assert_eq!(
            out.families["artemis_tcp_exchange_latency_mean_seconds_30s"].points[0].1,
            0.005
        );
        assert!(!out.families.contains_key("unified_pixie_conn_requests_30s"));
        assert!(!out
            .families
            .contains_key("unified_pixie_conn_latency_mean_seconds_30s"));
        assert!(out
            .families
            .values()
            .flat_map(|f| &f.points)
            .all(|(l, _)| l.contains(&("artemis_collector", "ebpf-flows".into()))));
    }

    #[test]
    fn raw_flow_matches_the_bpf_layout() {
        assert_eq!(std::mem::size_of::<RawFlow>(), 112);
        assert_eq!(std::mem::offset_of!(RawFlow, tgid), 64);
        assert_eq!(std::mem::offset_of!(RawFlow, raddr), 92);
        let f = RawFlow {
            family: 10,
            raddr: "::ffff:10.42.0.1"
                .parse::<std::net::Ipv6Addr>()
                .unwrap()
                .octets(),
            ..Default::default()
        };
        assert_eq!(f.remote_ip(), Some("10.42.0.1".parse().unwrap()));
    }

    #[test]
    fn endpoint_ips_keep_both_pod_and_service_names_without_crossing_namespaces() {
        let pod = serde_json::json!({"metadata": {"namespace": "app", "name": "orders-1", "labels": {"app": "orders"}}, "status": {"podIPs": [{"ip": "10.42.0.1"}]}});
        let unrelated = serde_json::json!({"metadata": {"namespace": "other", "name": "orders-2", "labels": {"app": "orders"}}, "status": {"podIPs": [{"ip": "10.42.0.2"}]}});
        let service = serde_json::json!({"metadata": {"namespace": "app", "name": "orders"}, "spec": {"selector": {"app": "orders"}, "clusterIPs": ["10.43.0.1"]}});
        let pods = [pod, unrelated].map(|p| serde_json::from_value(p).unwrap());
        let ips = IpMap::from_lists(&pods, &[serde_json::from_value(service).unwrap()]);
        let ip = "10.42.0.1".parse::<IpAddr>().unwrap();
        assert_eq!(ips.pods[&ip], "app/orders-1");
        assert_eq!(ips.services[&ip], "app/orders");
        assert!(!ips.services.contains_key(&"10.42.0.2".parse().unwrap()));
        assert_eq!(ips.services[&"10.43.0.1".parse().unwrap()], "app/orders");
    }

    #[test]
    fn many_failed_private_addresses_are_a_scan() {
        let root = std::env::temp_dir().join(format!("artemis-scan-{}", std::process::id()));
        std::fs::create_dir_all(root.join("42")).unwrap();
        std::fs::write(
            root.join("42/cgroup"),
            "0::/kubepods/pod3a6c2aeb-d466-4370-a663-2269b141d744/c1\n",
        )
        .unwrap();
        let pod = Pod {
            namespace: "app".into(),
            name: "orders-1".into(),
            cgroup_uid: "3a6c2aeb-d466-4370-a663-2269b141d744".into(),
            ..Default::default()
        };
        let failed = |n: u8, to: [u8; 4]| {
            let f = RawFlow {
                connect_failed: 1,
                closed_ns: 9,
                ..flow(42, to, 0, 1)
            };
            (u64::from(n), f)
        };
        let run = |entries: &[(u64, RawFlow)]| {
            let mut state = State::default();
            let pods = std::slice::from_ref(&pod);
            let (ips, mut out) = (IpMap::default(), Out::default());
            fold(entries, &mut state, &ips, pods, &root, 30, &mut out);
            state.scans
        };
        let sweep: Vec<_> = (0..25).map(|n| failed(n, [10, 9, 0, n + 1])).collect();
        let found = run(&sweep);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].local.as_str(), found[0].tgid),
            ("app/orders-1", 42)
        );
        // One dead database retried, and public addresses, are not a scan.
        let retries: Vec<_> = (0..40).map(|n| failed(n, [10, 9, 0, 1])).collect();
        assert!(run(&retries).is_empty());
        let public: Vec<_> = (0..40).map(|n| failed(n, [8, 8, 8, n + 1])).collect();
        assert!(run(&public).is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn flows_fold_by_pod_pair_with_deltas() {
        let root = std::env::temp_dir().join(format!("artemis-flows-{}", std::process::id()));
        std::fs::create_dir_all(root.join("42")).unwrap();
        std::fs::write(root.join("42/cgroup"), "0::/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod3a6c2aeb_d466_4370_a663_2269b141d744.slice/cri-containerd-x.scope\n").unwrap();
        let pod = Pod {
            namespace: "app".into(),
            name: "orders-1".into(),
            cgroup_uid: "3a6c2aeb-d466-4370-a663-2269b141d744".into(),
            ..Default::default()
        };
        let mut ips = IpMap::default();
        ips.services
            .insert("10.43.0.10".parse().unwrap(), "app/inventory".into());
        let mut state = State::default();
        let mut out = Out::default();
        fold(
            &[
                (1, flow(42, [10, 43, 0, 10], 100, 1)),
                (2, flow(42, [8, 8, 8, 8], 10, 1)),
            ],
            &mut state,
            &ips,
            std::slice::from_ref(&pod),
            &root,
            30,
            &mut out,
        );
        let sent = &out.families["unified_pixie_conn_bytes_sent_30s"].points;
        assert!(sent.iter().any(|(l, v)| *v == 100.0
            && l.contains(&("remote_service", "app/inventory".to_string()))
            && l.contains(&("src_pod", "app/orders-1".to_string()))));
        assert!(sent
            .iter()
            .any(|(l, _)| l.contains(&("remote_service", "external".to_string()))));
        // The next read counts only what is new.
        let mut out = Out::default();
        let closed = fold(
            &[(
                1,
                RawFlow {
                    closed_ns: 9,
                    ..flow(42, [10, 43, 0, 10], 150, 1)
                },
            )],
            &mut state,
            &ips,
            &[pod],
            &root,
            30,
            &mut out,
        );
        assert_eq!(
            out.families["unified_pixie_conn_bytes_sent_30s"].points[0].1,
            50.0
        );
        assert_eq!(out.families["unified_pixie_conn_active"].points[0].1, 0.0);
        // The probe already moved the closed socket out of the live map.
        assert!(closed.is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn a_closed_socket_and_its_reused_address_both_count() {
        let (ips, f) = ip_owned_flow(1000, 1);
        let root = std::env::temp_dir().join("artemis-proc-not-present");
        let mut state = State::default();
        fold(
            &[(1, f)],
            &mut state,
            &ips,
            &[],
            &root,
            30,
            &mut Out::default(),
        );
        // Before the next read the socket sent 500 more and closed, and a
        // new socket at the same address sent 70.
        let mut out = Out::default();
        let closed = RawFlow {
            tx_bytes: 1500,
            closed_ns: 5,
            ..f
        };
        let (_, reused) = ip_owned_flow(70, 2);
        fold(
            &[(1, closed), (1, reused)],
            &mut state,
            &ips,
            &[],
            &root,
            30,
            &mut out,
        );
        assert_eq!(
            out.families["unified_pixie_conn_bytes_sent_30s"].points[0].1,
            570.0
        );
        // The live socket keeps its place: the next read counts only its new bytes.
        let mut out = Out::default();
        let (_, later) = ip_owned_flow(100, 2);
        fold(&[(1, later)], &mut state, &ips, &[], &root, 30, &mut out);
        assert_eq!(
            out.families["unified_pixie_conn_bytes_sent_30s"].points[0].1,
            30.0
        );
    }
}
