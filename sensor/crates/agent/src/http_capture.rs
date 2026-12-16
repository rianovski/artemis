//! In-memory protocol framing (HTTP/1, PostgreSQL, Redis, Kafka, MySQL, DNS,
//! AMQP) and
//! metric folding. Raw payloads never leave this module. Missing framing or
//! lost stream events invalidate pending requests.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::{
    amqp, dns,
    flows::{IpMap, RawFlow},
    http1, http2, kafka,
    kube::Pod,
    labels,
    model::Out,
    mysql, pgsql, redis,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
};

pub const HEADER_BYTES: usize = 144;
pub const CAPTURE_BYTES: usize = 4096;
/// About 0.5 KiB each while idle; a busy 8-CPU node tracks ~2,000.
const CONNECTION_LIMIT: usize = 8192;
/// Distinct completion keys per window.
const COMPLETION_LIMIT: usize = 10_000;
const EXPORTER_LIMIT: usize = 4096;

/// Ring pages per CPU: 16 MiB across the host, at most 2 MiB per CPU, which
/// rides out a burst of large scrape bodies on a small node.
pub fn perf_pages(cpus: usize, page_size: usize) -> usize {
    let pages = (16 * 1024 * 1024 / cpus.max(1) / page_size.max(1)).clamp(2, 512);
    1usize << (usize::BITS - 1 - pages.leading_zeros())
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Header {
    pub socket: u64,
    pub at_ns: u64,
    pub flow: RawFlow,
    pub total: u32,
    pub captured: u32,
    pub direction: u8,
    /// Three unused bytes, then `tid` (u32, little endian, 4-byte aligned at
    /// offset 140). Probes that predate it leave all seven zero.
    pub reserved: [u8; 7],
}

impl Header {
    /// Kernel thread id that made the call this event describes (0 if unknown).
    pub fn tid(&self) -> u32 {
        u32::from_le_bytes([
            self.reserved[3],
            self.reserved[4],
            self.reserved[5],
            self.reserved[6],
        ])
    }
}

pub fn decode(data: &[u8]) -> Option<(Header, &[u8])> {
    if data.len() < HEADER_BYTES {
        return None;
    }
    // SAFETY: repr(C), all fields are integers/byte arrays, and the slice
    // contains the entire header. Perf buffers need not be naturally aligned.
    let h = unsafe { std::ptr::read_unaligned(data.as_ptr().cast::<Header>()) };
    let n = h.captured as usize;
    let logical = HEADER_BYTES + n;
    // PERF_SAMPLE_RAW includes padding so its u32 size and payload end at
    // an eight-byte boundary. Padding is not part of the captured stream.
    let padded = (logical + 4).next_multiple_of(8) - 4;
    if h.direction > 2
        || n > CAPTURE_BYTES
        || n > h.total as usize
        || (data.len() != logical && data.len() != padded)
    {
        return None;
    }
    Some((h, &data[HEADER_BYTES..logical]))
}

/// Protocol numbers as the probe recognises them (`PROTO_*`).
pub const PROTO_HTTP: u8 = 1;
pub const PROTO_PGSQL: u8 = 2;
pub const PROTO_REDIS: u8 = 3;
pub const PROTO_KAFKA: u8 = 4;
pub const PROTO_MYSQL: u8 = 5;
pub const PROTO_DNS: u8 = 6;
pub const PROTO_AMQP: u8 = 7;
pub const PROTO_HTTP2: u8 = 8;
/// Names by protocol number; 0 is not recognised (or a probe that predates
/// recognition).
const PROTOCOLS: [&str; 9] = [
    "unknown", "http", "pgsql", "redis", "kafka", "mysql", "dns", "amqp", "http2",
];

enum Parser {
    Http(http1::Connection),
    Pgsql(pgsql::Connection),
    Redis(redis::Connection),
    Kafka(kafka::Connection),
    Mysql(mysql::Connection),
    Dns(dns::Connection),
    Amqp(amqp::Connection),
    Http2(http2::Connection),
}

macro_rules! each {
    ($parser:expr, $c:ident => $body:expr) => {
        match $parser {
            Parser::Http($c) => $body,
            Parser::Pgsql($c) => $body,
            Parser::Redis($c) => $body,
            Parser::Kafka($c) => $body,
            Parser::Mysql($c) => $body,
            Parser::Dns($c) => $body,
            Parser::Amqp($c) => $body,
            Parser::Http2($c) => $body,
        }
    };
}

impl Parser {
    fn new(protocol: u8) -> Self {
        match protocol {
            PROTO_PGSQL => Parser::Pgsql(Default::default()),
            PROTO_REDIS => Parser::Redis(Default::default()),
            PROTO_KAFKA => Parser::Kafka(Default::default()),
            PROTO_MYSQL => Parser::Mysql(Default::default()),
            PROTO_DNS => Parser::Dns(Default::default()),
            PROTO_AMQP => Parser::Amqp(Default::default()),
            PROTO_HTTP2 => Parser::Http2(Default::default()),
            // Probes that predate recognition capture HTTP only.
            _ => Parser::Http(Default::default()),
        }
    }

    fn desync(&mut self) {
        each!(self, c => c.desync())
    }

    fn close(&mut self, at: u64) -> Vec<http1::Completed> {
        each!(self, c => c.close(at))
    }

    fn push_capture(
        &mut self,
        request: bool,
        data: &[u8],
        missing: u64,
        at: u64,
    ) -> Result<Vec<http1::Completed>, http1::Error> {
        each!(self, c => c.push_capture(request, data, missing, at))
    }

    fn take_skipped(&mut self) -> [u64; 5] {
        each!(self, c => std::mem::take(&mut c.skipped))
    }

    fn known_body(&self, request: bool) -> Option<u64> {
        match self {
            Parser::Http(c) => c.known_body(request),
            Parser::Pgsql(c) => c.known_body(request),
            Parser::Redis(c) => c.known_body(request),
            Parser::Kafka(c) => c.known_body(request),
            Parser::Mysql(c) => c.known_body(request),
            Parser::Amqp(c) => c.known_body(request),
            Parser::Http2(c) => c.known_body(request),
            // Datagrams: nothing to skip.
            Parser::Dns(_) => None,
        }
    }
}

struct Tracked {
    parser: Parser,
    flow: RawFlow,
    /// Upgraded or past a parser limit: no longer framed, ignored until idle.
    ignored: bool,
    last: u64,
    tx: Option<u64>,
    rx: Option<u64>,
}
/// Completed requests folded by what the window reports them by: the
/// local process and both addresses, role, protocol and status. A busy node
/// completes far more requests than it has such keys.
struct Completion {
    flow: RawFlow,
    status: u16,
    count: u64,
    latency_ns: u64,
}
type CompletionKey = (u32, u16, [u8; 16], [u8; 16], u8, u8, u16);
type PairKey = (String, String, String, &'static str);

/// Tells the probe that a socket's sent (`true`) or received stream carries
/// only known body bytes up to a byte counter; 0 clears it.
pub type Skip = Box<dyn FnMut(u64, bool, u64) + Send>;

/// Bodies shorter than this are cheaper to capture than to announce.
const SKIP_MIN: u64 = 8192;

#[derive(Default)]
pub struct Engine {
    connections: HashMap<(u64, u64), Tracked>,
    completed: HashMap<CompletionKey, Completion>,
    failures: BTreeMap<&'static str, u64>,
    pub events: u64,
    pub lost: u64,
    pub invalid: u64,
    pub truncated: u64,
    pub limited: u64,
    pub matched: u64,
    pub body_skipped_bytes: u64,
    /// Events and captured bytes by protocol.
    by_protocol: [[u64; 2]; PROTOCOLS.len()],
    last_expiry: u64,
    huge_logged: bool,
    /// When a response without a request was last logged (once a minute).
    unmatched_logged_ns: u64,
    pub skip: Option<Skip>,
    /// Keep each request for a span (`ARTEMIS_SPANS`).
    pub spans_on: bool,
    spans: Vec<crate::spans::Event>,
    spans_dropped: u64,
    /// Ordinary spans left out by sampling, on purpose: not lost.
    spans_sampled: u64,
    /// State of the sampler's random numbers (xorshift).
    sample_state: u64,
    /// Processes seen exporting OTLP themselves: their spans are their own.
    exporters: HashSet<u32>,
    /// Processes in namespaces whose spans are not kept; cleared now and then,
    /// since process ids are reused.
    ignored: HashSet<u32>,
    /// Spans each process kept this window, so one busy process cannot take
    /// the whole window from the others.
    per_process: HashMap<u32, Quota>,
}

/// One process's share of a window: how many ordinary spans it offered, and
/// where in the window those it kept are.
#[derive(Default)]
struct Quota {
    seen: u64,
    kept: Vec<usize>,
}

pub struct Snapshot {
    /// This window's requests, for spans; the metrics never read them.
    pub spans: Vec<crate::spans::Event>,
    pub spans_dropped: u64,
    pub spans_sampled: u64,
    completed: Vec<Completion>,
    counters: [u64; 6],
    failures: BTreeMap<&'static str, u64>,
    connections: usize,
    body_skipped_bytes: u64,
    by_protocol: [[u64; 2]; PROTOCOLS.len()],
}

#[derive(Default)]
pub struct Metrics {
    previous_pairs: Vec<PairKey>,
    previous_statuses: Vec<(String, u16)>,
    previous_dns: Vec<(String, String)>,
    previous_dns_pods: Vec<String>,
}

/// DNS response code names; any other code shows as its number.
fn rcode_name(code: u16) -> String {
    match code {
        0 => "NOERROR",
        1 => "FORMERR",
        2 => "SERVFAIL",
        3 => "NXDOMAIN",
        4 => "NOTIMP",
        5 => "REFUSED",
        n => return n.to_string(),
    }
    .to_string()
}

impl Engine {
    pub fn failure(&mut self, reason: &'static str, count: u64) {
        *self.failures.entry(reason).or_default() += count;
    }

    /// Events were lost: every connection may have a gap, so nothing in
    /// flight can be matched, but each resumes at its next message.
    pub fn lose(&mut self, n: u64) {
        self.lost += n;
        for c in self.connections.values_mut() {
            c.parser.desync();
            c.tx = None;
            c.rx = None;
        }
    }

    pub fn push(&mut self, h: Header, payload: &[u8]) {
        self.events += 1;
        if let Some(n) = self.by_protocol.get_mut(h.flow.protocol as usize) {
            n[0] += 1;
            n[1] += h.captured as u64;
        }
        let key = (h.socket, h.flow.opened_ns);
        if h.at_ns.saturating_sub(self.last_expiry) > 1_000_000_000 {
            // A resolver opens a socket per query: DNS flows go quickly.
            let mut gone = Vec::new();
            self.connections.retain(|_, c| {
                let idle = if matches!(c.parser, Parser::Dns(_)) {
                    10_000_000_000
                } else {
                    120_000_000_000
                };
                let keep = h.at_ns.saturating_sub(c.last) < idle;
                if !keep && !c.ignored && matches!(c.parser, Parser::Dns(_)) {
                    // Queries still waiting on a socket that went quiet
                    // are timeouts.
                    gone.push((c.flow, c.parser.close(h.at_ns)));
                }
                keep
            });
            for (flow, done) in gone {
                self.record(flow, h.at_ns, 0, done);
            }
            self.last_expiry = h.at_ns;
        }
        if h.captured != h.total {
            self.truncated += 1;
        }
        if h.direction == 2 {
            if let Some(skip) = self.skip.as_mut() {
                skip(h.socket, true, 0);
                skip(h.socket, false, 0);
            }
            if let Some(mut c) = self.connections.remove(&key) {
                if !c.ignored {
                    let done = c.parser.close(h.at_ns);
                    self.record(h.flow, h.at_ns, 0, done);
                    self.skipped(&mut c);
                }
            }
            return;
        }
        if !self.connections.contains_key(&key) && self.connections.len() >= CONNECTION_LIMIT {
            self.limited += 1;
            *self.failures.entry("connection_limit").or_default() += 1;
            return;
        }
        let c = self.connections.entry(key).or_insert_with(|| Tracked {
            parser: Parser::new(h.flow.protocol),
            flow: h.flow,
            ignored: false,
            last: h.at_ns,
            tx: None,
            rx: None,
        });
        if c.ignored {
            c.last = h.at_ns;
            return;
        }
        // Per-CPU rings can deliver one socket's events slightly out of time
        // order. The stream offsets below are the integrity check; an
        // earlier timestamp alone is only counted.
        if h.at_ns < c.last {
            *self.failures.entry("time_order").or_default() += 1;
        }
        c.last = c.last.max(h.at_ns);
        let counter = if h.direction == 1 {
            h.flow.tx_bytes
        } else {
            h.flow.rx_bytes
        };
        let previous = if h.direction == 1 {
            &mut c.tx
        } else {
            &mut c.rx
        };
        let gap = previous.is_some_and(|p| counter.checked_sub(p) != Some(h.total as u64));
        *previous = Some(counter);
        if gap {
            self.invalid += 1;
            let reason = if h.direction == 1 {
                "byte_gap_sent"
            } else {
                "byte_gap_received"
            };
            *self.failures.entry(reason).or_default() += 1;
            c.parser.desync();
        }
        let request = (h.direction == 1) == (h.flow.role == 1);
        let missing = (h.total - h.captured) as u64;
        let result = c.parser.push_capture(request, payload, missing, h.at_ns);
        let skipped = c.parser.take_skipped();
        if skipped[3] > 0 && h.at_ns.saturating_sub(self.unmatched_logged_ns) > 60_000_000_000 {
            // Which process answers without a captured request: addresses
            // and byte counters only, never payload.
            self.unmatched_logged_ns = h.at_ns;
            crate::log::info(
                "HTTP response without a captured request",
                &[
                    ("tgid", &h.flow.tgid.to_string()),
                    ("lport", &h.flow.lport.to_string()),
                    ("rport", &h.flow.rport.to_string()),
                    ("role", &h.flow.role.to_string()),
                    ("direction", &h.direction.to_string()),
                    ("tx_bytes", &h.flow.tx_bytes.to_string()),
                    ("rx_bytes", &h.flow.rx_bytes.to_string()),
                ],
            );
        }
        if h.total > 64 << 20 && !self.huge_logged {
            self.huge_logged = true;
            crate::log::warn(
                "HTTP capture event larger than 64 MiB",
                &[
                    ("total", &h.total.to_string()),
                    ("captured", &h.captured.to_string()),
                    ("direction", &h.direction.to_string()),
                ],
            );
        }
        if let (Ok(_), Some(skip), Some(rest)) = (
            &result,
            self.skip.as_mut(),
            c.parser.known_body(request).filter(|n| *n >= SKIP_MIN),
        ) {
            skip(h.socket, h.direction == 1, counter + rest);
        }
        if let Err(error) = &result {
            c.ignored = true;
            c.parser = Parser::new(h.flow.protocol);
            self.invalid += 1;
            self.failure(
                match error {
                    http1::Error::Invalid => "framing",
                    http1::Error::Unsupported => "unsupported",
                    http1::Error::Limit => "parser_limit",
                },
                1,
            );
        }
        self.count_skipped(skipped);
        if let Ok(done) = result {
            self.body_skipped_bytes += missing;
            self.record(h.flow, h.at_ns, h.tid(), done);
        }
    }

    fn skipped(&mut self, c: &mut Tracked) {
        let n = c.parser.take_skipped();
        self.count_skipped(n);
    }

    fn count_skipped(&mut self, skipped: [u64; 5]) {
        for (reason, n) in http1::SKIP_REASONS.into_iter().zip(skipped) {
            if n > 0 {
                self.invalid += n;
                self.failure(reason, n);
            }
        }
    }

    /// Keeps a request for a span, unless its process exports for itself.
    fn keep_span(&mut self, flow: RawFlow, at: u64, tid: u32, result: &mut http1::Completed) {
        let Some(what) = result.what.take() else {
            return;
        };
        let port = if flow.role == 2 {
            flow.lport
        } else {
            flow.rport
        };
        if crate::spans::OTLP_PORTS.contains(&port) {
            if flow.role != 2 && self.exporters.len() < EXPORTER_LIMIT {
                self.exporters.insert(flow.tgid);
            }
            return;
        }
        if self.exporters.contains(&flow.tgid)
            || self.ignored.contains(&flow.tgid)
            || result.latency_ns == 0
            || !crate::spans::worth_a_span(&flow, &what)
        {
            return;
        }
        let event = crate::spans::Event {
            flow,
            at,
            latency_ns: result.latency_ns,
            status: result.status,
            what,
            tid,
            caller: 0,
        };
        // Failures and slow requests are always kept, in room of their own.
        if crate::spans::notable(flow.role == 2, result.status, result.latency_ns) {
            if self.spans.len() < crate::spans::WINDOW_LIMIT + crate::spans::NOTABLE_RESERVE {
                self.spans.push(event);
            } else {
                self.spans_dropped += 1;
            }
            return;
        }
        // An ordinary span: kept while there is room, then a process's kept
        // spans become a reservoir sample of all it offered this window, so a
        // burst is thinned evenly instead of losing its end.
        let random = self.next_random();
        let quota = self.per_process.entry(flow.tgid).or_default();
        quota.seen += 1;
        if self.spans.len() < crate::spans::WINDOW_LIMIT
            && quota.kept.len() < crate::spans::PROCESS_LIMIT
        {
            quota.kept.push(self.spans.len());
            self.spans.push(event);
            return;
        }
        self.spans_sampled += 1;
        if let Some(&slot) = quota.kept.get((random % quota.seen) as usize) {
            self.spans[slot] = event;
        }
    }

    fn next_random(&mut self) -> u64 {
        if self.sample_state == 0 {
            self.sample_state = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0x9E37_79B9_7F4A_7C15)
                | 1;
        }
        let mut x = self.sample_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.sample_state = x;
        x
    }

    fn record(&mut self, flow: RawFlow, at: u64, tid: u32, done: Vec<http1::Completed>) {
        for mut result in done {
            if self.spans_on {
                self.keep_span(flow, at, tid, &mut result);
            }
            let key = (
                flow.tgid,
                flow.family,
                flow.laddr,
                flow.raddr,
                flow.role,
                flow.protocol,
                result.status,
            );
            if self.completed.len() == COMPLETION_LIMIT && !self.completed.contains_key(&key) {
                self.limited += 1;
                *self.failures.entry("completion_limit").or_default() += 1;
                continue;
            }
            if !(result.status == dns::TIMED_OUT && flow.protocol == PROTO_DNS) {
                self.matched += 1;
            }
            let c = self.completed.entry(key).or_insert(Completion {
                flow,
                status: result.status,
                count: 0,
                latency_ns: 0,
            });
            c.count += 1;
            c.latency_ns = c.latency_ns.saturating_add(result.latency_ns);
        }
    }

    /// Stops keeping spans for these processes.
    pub fn ignore(&mut self, tgids: HashSet<u32>) {
        if self.ignored.len() + tgids.len() > EXPORTER_LIMIT {
            self.ignored.clear();
        }
        self.ignored.extend(tgids);
    }

    pub fn snapshot(&mut self) -> Snapshot {
        self.per_process.clear();
        let exporters = &self.exporters;
        self.spans.retain(|e| !exporters.contains(&e.flow.tgid));
        Snapshot {
            spans: std::mem::take(&mut self.spans),
            spans_dropped: self.spans_dropped,
            spans_sampled: self.spans_sampled,
            completed: std::mem::take(&mut self.completed).into_values().collect(),
            counters: [
                self.events,
                self.lost,
                self.invalid,
                self.truncated,
                self.limited,
                self.matched,
            ],
            failures: self.failures.clone(),
            connections: self.connections.len(),
            body_skipped_bytes: self.body_skipped_bytes,
            by_protocol: self.by_protocol,
        }
    }
}

impl Metrics {
    pub fn collect(
        &mut self,
        snapshot: Snapshot,
        ips: &IpMap,
        pods: &[Pod],
        proc_root: &Path,
        window: u64,
        out: &mut Out,
    ) {
        // Counts are reported per 30 seconds whatever the send interval, so the
        // metric names, and every query that reads them, stay the same.
        let scale = 30.0 / window.max(1) as f64;
        let mut pairs: BTreeMap<PairKey, (u64, u64)> = BTreeMap::new();
        let mut statuses: BTreeMap<(String, u16), (u64, u64)> = BTreeMap::new();
        // Pixie's connection requests leave Kafka out; it gets its own series.
        let mut kafka: BTreeMap<PairKey, (u64, u64)> = BTreeMap::new();
        let by_uid = pods.iter().map(|p| (p.cgroup_uid.as_str(), p)).collect();
        let mut owners = HashMap::new();
        let mut by_protocol = [0u64; PROTOCOLS.len()];
        // A pod's own DNS lookups: answers by response code, their latency,
        // and queries that never got an answer.
        let mut dns_codes: BTreeMap<(String, String), u64> = BTreeMap::new();
        let mut dns_latency: BTreeMap<String, (u64, u64)> = BTreeMap::new();
        let mut dns_timeouts: BTreeMap<String, u64> = BTreeMap::new();
        for c in snapshot.completed {
            let f = c.flow;
            let timeout = f.protocol == PROTO_DNS && c.status == dns::TIMED_OUT;
            if let (false, Some(n)) = (timeout, by_protocol.get_mut(f.protocol as usize)) {
                *n += c.count;
            }
            let local = f
                .local_ip()
                .and_then(|ip| ips.pods.get(&ip).cloned())
                .or_else(|| {
                    owners
                        .entry(f.tgid)
                        .or_insert_with(|| crate::flows::pod_of_process(proc_root, f.tgid, &by_uid))
                        .clone()
                });
            let Some(local) = local else { continue };
            if f.protocol == PROTO_DNS && f.role != 2 {
                if timeout {
                    *dns_timeouts.entry(local.clone()).or_default() += c.count;
                } else {
                    *dns_codes
                        .entry((local.clone(), rcode_name(c.status)))
                        .or_default() += c.count;
                    let p = dns_latency.entry(local.clone()).or_default();
                    p.0 += c.count;
                    p.1 = p.1.saturating_add(c.latency_ns);
                }
            }
            if timeout {
                continue;
            }
            // The HTTP contract includes local requests; only the network
            // flow contract drops loopback and same-pod connections. Other
            // protocols count as connection requests only.
            if f.role == 2 && matches!(f.protocol, 0 | PROTO_HTTP | PROTO_HTTP2) {
                let p = statuses.entry((local.clone(), c.status)).or_default();
                p.0 += c.count;
                p.1 = p.1.saturating_add(c.latency_ns);
            }
            let Some(remote) = f.remote_ip() else {
                continue;
            };
            if remote.is_loopback() {
                continue;
            }
            let rp = ips.pods.get(&remote).cloned().unwrap_or_default();
            let rs = ips.services.get(&remote).cloned().unwrap_or_else(|| {
                if !rp.is_empty() {
                    String::new()
                } else if crate::flows::private(&remote) {
                    "unresolved".into()
                } else {
                    "external".into()
                }
            });
            if rp == local {
                continue;
            }
            let key = (local, rp, rs, if f.role == 2 { "server" } else { "client" });
            let p = if f.protocol == PROTO_KAFKA {
                kafka.entry(key).or_default()
            } else {
                pairs.entry(key).or_default()
            };
            p.0 += c.count;
            p.1 = p.1.saturating_add(c.latency_ns);
        }
        let current_pairs = pairs.keys().cloned().collect();
        let current_statuses = statuses.keys().cloned().collect();
        // A series that disappears is reported once at zero, as above.
        let pods: BTreeSet<String> = dns_latency
            .keys()
            .chain(dns_timeouts.keys())
            .cloned()
            .collect();
        let current_dns_pods = pods.iter().cloned().collect();
        for pod in pods.into_iter().chain(self.previous_dns_pods.drain(..)) {
            dns_latency.entry(pod.clone()).or_default();
            dns_timeouts.entry(pod).or_default();
        }
        let current_dns: Vec<(String, String)> = dns_codes.keys().cloned().collect();
        for (pod, code) in self.previous_dns.drain(..) {
            dns_codes.entry((pod, code)).or_default();
        }
        for key in self.previous_pairs.drain(..) {
            pairs.entry(key).or_default();
        }
        for key in self.previous_statuses.drain(..) {
            statuses.entry(key).or_default();
        }
        // A namespace the cluster does not send (system, or left out by the
        // administrator's choice) sends none of these either.
        let sent = |pod: &str| crate::system::sent_pod(pod);
        pairs.retain(|(local, ..), _| sent(local));
        kafka.retain(|(local, ..), _| sent(local));
        statuses.retain(|(pod, _), _| sent(pod));
        dns_latency.retain(|pod, _| sent(pod));
        dns_timeouts.retain(|pod, _| sent(pod));
        dns_codes.retain(|(pod, _), _| sent(pod));
        for ((local, rp, rs, role), (count, latency)) in pairs {
            let ns = |s: &str| {
                s.split_once('/')
                    .map(|(ns, _)| ns.to_string())
                    .unwrap_or_default()
            };
            let l = labels!("component"=>"application-exporter", "artemis_collector"=>"ebpf-flows", "src_namespace"=>ns(&local), "src_pod"=>local, "remote_namespace"=>ns(&rp), "remote_pod"=>rp, "remote_service"=>rs, "role"=>role);
            out.gauge(
                "unified_pixie_conn_requests_30s",
                l.clone(),
                count as f64 * scale,
            );
            out.gauge(
                "unified_pixie_conn_latency_mean_seconds_30s",
                l,
                if count == 0 {
                    0.0
                } else {
                    latency as f64 / count as f64 / 1e9
                },
            );
        }
        for ((pod, status), (count, latency)) in statuses {
            let namespace = pod
                .split_once('/')
                .map(|(ns, _)| ns.to_string())
                .unwrap_or_default();
            let l = labels!("artemis_collector"=>"ebpf-flows", "namespace"=>namespace, "pod"=>pod, "http_status"=>status.to_string());
            out.gauge(
                "unified_pixie_http_requests_30s",
                l.clone(),
                count as f64 * scale,
            );
            out.gauge(
                "unified_pixie_http_latency_mean_seconds_30s",
                l,
                if count == 0 {
                    0.0
                } else {
                    latency as f64 / count as f64 / 1e9
                },
            );
        }
        for ((pod, code), count) in dns_codes {
            let namespace = pod
                .split_once('/')
                .map(|(ns, _)| ns.to_string())
                .unwrap_or_default();
            out.gauge(
                "unified_dns_requests_30s",
                labels!("artemis_collector"=>"ebpf-flows", "namespace"=>namespace, "pod"=>pod, "rcode"=>code),
                count as f64 * scale,
            );
        }
        for (pod, (count, latency)) in dns_latency {
            let namespace = pod
                .split_once('/')
                .map(|(ns, _)| ns.to_string())
                .unwrap_or_default();
            out.gauge(
                "unified_dns_latency_mean_seconds_30s",
                labels!("artemis_collector"=>"ebpf-flows", "namespace"=>namespace, "pod"=>pod),
                if count == 0 {
                    0.0
                } else {
                    latency as f64 / count as f64 / 1e9
                },
            );
        }
        for (pod, count) in dns_timeouts {
            let namespace = pod
                .split_once('/')
                .map(|(ns, _)| ns.to_string())
                .unwrap_or_default();
            out.gauge(
                "unified_dns_timeouts_30s",
                labels!("artemis_collector"=>"ebpf-flows", "namespace"=>namespace, "pod"=>pod),
                count as f64 * scale,
            );
        }
        for ((local, rp, rs, role), (count, latency)) in kafka {
            let ns = |s: &str| {
                s.split_once('/')
                    .map(|(ns, _)| ns.to_string())
                    .unwrap_or_default()
            };
            let l = labels!("component"=>"application-exporter", "artemis_collector"=>"ebpf-flows", "src_namespace"=>ns(&local), "src_pod"=>local, "remote_namespace"=>ns(&rp), "remote_pod"=>rp, "remote_service"=>rs, "role"=>role);
            out.gauge("artemis_kafka_requests_30s", l.clone(), count as f64 * scale);
            out.gauge(
                "artemis_kafka_latency_mean_seconds_30s",
                l,
                latency as f64 / count as f64 / 1e9,
            );
        }
        self.previous_pairs = current_pairs;
        self.previous_statuses = current_statuses;
        self.previous_dns_pods = current_dns_pods;
        self.previous_dns = current_dns;
        for (result, value) in [
            "received",
            "lost",
            "invalid",
            "truncated",
            "limited",
            "matched",
        ]
        .into_iter()
        .zip(snapshot.counters)
        {
            out.counter(
                "artemis_sensor_http_events_total",
                labels!("result"=>result),
                value as f64,
            );
        }
        for (protocol, n) in PROTOCOLS.into_iter().zip(by_protocol).skip(1) {
            out.gauge(
                "artemis_sensor_capture_requests_30s",
                labels!("protocol" => protocol),
                n as f64 * scale,
            );
        }
        for (protocol, [events, bytes]) in PROTOCOLS.into_iter().zip(snapshot.by_protocol) {
            out.counter(
                "artemis_sensor_capture_events_total",
                labels!("protocol" => protocol),
                events as f64,
            );
            out.counter(
                "artemis_sensor_capture_bytes_total",
                labels!("protocol" => protocol),
                bytes as f64,
            );
        }
        out.gauge(
            "artemis_sensor_http_connections",
            labels!(),
            snapshot.connections as f64,
        );
        out.counter(
            "artemis_sensor_http_body_skipped_bytes_total",
            labels!(),
            snapshot.body_skipped_bytes as f64,
        );
        for (reason, count) in snapshot.failures {
            out.counter(
                "artemis_sensor_http_failures_total",
                labels!("reason"=>reason),
                count as f64,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_thread_id_rides_in_the_reserved_bytes() {
        let mut h = Header::default();
        assert_eq!(h.tid(), 0);
        h.reserved[3..].copy_from_slice(&0x0102_0304u32.to_le_bytes());
        assert_eq!(h.tid(), 0x0102_0304);
    }

    #[test]
    fn perf_rings_are_power_of_two_and_bounded_across_host_sizes() {
        for cpus in [1, 4, 8, 16, 64, 128] {
            let pages = perf_pages(cpus, 4096);
            assert!(pages.is_power_of_two());
            assert!((2..=512).contains(&pages));
            assert!(pages * 4096 * cpus <= 16 * 1024 * 1024);
        }
        assert_eq!(perf_pages(4, 4096), 512);
    }
    #[test]
    fn event_abi_and_bad_lengths() {
        assert_eq!(std::mem::size_of::<Header>(), HEADER_BYTES);
        assert_eq!(std::mem::offset_of!(Header, captured), 132);
        assert!(decode(&[0; HEADER_BYTES - 1]).is_none());
        assert!(decode(&[0; HEADER_BYTES]).is_some());
        let mut data = vec![0; HEADER_BYTES];
        data[132..136].copy_from_slice(&5000u32.to_ne_bytes());
        assert!(decode(&data).is_none());
    }

    #[test]
    fn perf_padding_is_removed_at_every_alignment() {
        for n in 0..16usize {
            let logical = HEADER_BYTES + n;
            let padded = (logical + 4).next_multiple_of(8) - 4;
            let mut data = vec![0; padded];
            data[128..132].copy_from_slice(&(n as u32).to_ne_bytes());
            data[132..136].copy_from_slice(&(n as u32).to_ne_bytes());
            data[logical..].fill(255);
            assert_eq!(decode(&data).unwrap().1, vec![0; n]);
            data.extend_from_slice(&[0; 8]);
            assert!(decode(&data).is_none());
        }
    }

    fn event(send: bool, at: u64, data: &[u8], total: u64) -> Header {
        let mut f = RawFlow {
            role: 2,
            family: 2,
            opened_ns: 1,
            ..Default::default()
        };
        f.laddr[..4].copy_from_slice(&[10, 42, 0, 1]);
        f.raddr[..4].copy_from_slice(&[10, 42, 0, 2]);
        if send {
            f.tx_bytes = total;
        } else {
            f.rx_bytes = total;
        }
        Header {
            socket: 1,
            at_ns: at,
            flow: f,
            total: data.len() as u32,
            captured: data.len() as u32,
            direction: u8::from(send),
            ..Default::default()
        }
    }

    #[test]
    fn complete_server_responses_fold_to_both_contracts_and_idle_clears_counts() {
        let mut e = Engine::default();
        let req = b"GET /hidden HTTP/1.1\r\n\r\n";
        let resp = b"HTTP/1.1 500 Error\r\nContent-Length: 0\r\n\r\n";
        e.push(event(false, 10, req, req.len() as u64), req);
        e.push(event(true, 30, resp, resp.len() as u64), resp);
        let mut ips = IpMap::default();
        ips.pods
            .insert("10.42.0.1".parse().unwrap(), "app/orders".into());
        let mut out = Out::default();
        let mut metrics = Metrics::default();
        metrics.collect(
            e.snapshot(),
            &ips,
            &[],
            Path::new("/not-proc"),
            30,
            &mut out,
        );
        assert_eq!(
            out.families["unified_pixie_http_requests_30s"].points[0].1,
            1.0
        );
        assert_eq!(
            out.families["unified_pixie_conn_requests_30s"].points[0].1,
            1.0
        );
        assert!(out.families["unified_pixie_http_requests_30s"].points[0]
            .0
            .contains(&("http_status", "500".into())));
        let mut idle = Out::default();
        metrics.collect(
            e.snapshot(),
            &ips,
            &[],
            Path::new("/not-proc"),
            30,
            &mut idle,
        );
        assert_eq!(
            idle.families["unified_pixie_http_requests_30s"].points[0].1,
            0.0
        );
    }

    /// One DNS datagram from a pod's resolver socket (a client).
    fn dns_event(
        send: bool,
        at: u64,
        id: u16,
        rcode: u8,
        counters: &mut (u64, u64),
    ) -> (Header, Vec<u8>) {
        let mut m = id.to_be_bytes().to_vec();
        m.extend_from_slice(&[
            if send { 0x01 } else { 0x81 },
            0x80 | rcode,
            0,
            1,
            0,
            0,
            0,
            0,
            0,
            0,
        ]);
        m.extend_from_slice(b"\x07example\x03com\x00\x00\x01\x00\x01");
        let mut h = event(send, at, &m, 0);
        h.flow.role = 1;
        h.flow.protocol = PROTO_DNS;
        h.flow.raddr[..4].copy_from_slice(&[10, 96, 0, 10]);
        *(if send {
            &mut counters.0
        } else {
            &mut counters.1
        }) += m.len() as u64;
        h.flow.tx_bytes = counters.0;
        h.flow.rx_bytes = counters.1;
        (h, m)
    }

    #[test]
    fn dns_codes_latency_and_timeouts_fold_per_pod() {
        let mut counters = (0, 0);
        let mut e = Engine::default();
        let mut push = |e: &mut Engine, send, at, id, rcode| {
            let (h, m) = dns_event(send, at, id, rcode, &mut counters);
            e.push(h, &m);
        };
        push(&mut e, true, 1_000, 1, 0);
        push(&mut e, false, 3_000, 1, 0); // NOERROR after 2 us
        push(&mut e, true, 4_000, 2, 0);
        push(&mut e, false, 10_000, 2, 3); // NXDOMAIN after 6 us
        push(&mut e, true, 20_000, 3, 0); // never answered
                                          // The socket speaks again after the timeout window: query 3 is lost.
        push(&mut e, true, 6_000_000_000, 4, 0);
        // Another socket's event, long after, finds the first one idle: its
        // last query is a timeout too.
        let mut other = event(false, 20_000_000_000, b"GET / HTTP/1.1\r\n\r\n", 0);
        other.socket = 2;
        e.push(other, b"GET / HTTP/1.1\r\n\r\n");
        let mut ips = IpMap::default();
        ips.pods
            .insert("10.42.0.1".parse().unwrap(), "app/orders".into());
        let mut out = Out::default();
        let mut metrics = Metrics::default();
        metrics.collect(
            e.snapshot(),
            &ips,
            &[],
            Path::new("/not-proc"),
            30,
            &mut out,
        );
        let by_code = |name: &str| -> Vec<(String, f64)> {
            out.families[name]
                .points
                .iter()
                .map(|(l, v)| {
                    let get = |k: &str| {
                        l.iter()
                            .find(|(n, _)| *n == k)
                            .map(|(_, v)| v.clone())
                            .unwrap_or_default()
                    };
                    assert_eq!(get("pod"), "app/orders");
                    assert_eq!(get("namespace"), "app");
                    (get("rcode"), *v)
                })
                .collect()
        };
        assert_eq!(
            by_code("unified_dns_requests_30s"),
            [("NOERROR".to_string(), 1.0), ("NXDOMAIN".to_string(), 1.0)]
        );
        // Mean of 2 us and 6 us; timeouts are not part of it.
        let latency = by_code("unified_dns_latency_mean_seconds_30s");
        assert!((latency[0].1 - 4e-6).abs() < 1e-12, "{latency:?}");
        assert_eq!(by_code("unified_dns_timeouts_30s")[0].1, 2.0);
        // A timeout is no request: the capture count has the two answers.
        assert_eq!(
            out.families["artemis_sensor_capture_requests_30s"]
                .points
                .iter()
                .find(|(l, _)| l.iter().any(|(k, v)| *k == "protocol" && v == "dns"))
                .unwrap()
                .1,
            2.0
        );
        // Quiet next window: the series go to zero once, then stop.
        let mut idle = Out::default();
        metrics.collect(
            e.snapshot(),
            &ips,
            &[],
            Path::new("/not-proc"),
            30,
            &mut idle,
        );
        assert!(idle.families["unified_dns_requests_30s"]
            .points
            .iter()
            .all(|(_, v)| *v == 0.0));
        assert_eq!(idle.families["unified_dns_timeouts_30s"].points[0].1, 0.0);
        let mut gone = Out::default();
        metrics.collect(
            e.snapshot(),
            &ips,
            &[],
            Path::new("/not-proc"),
            30,
            &mut gone,
        );
        assert!(!gone.families.contains_key("unified_dns_requests_30s"));
    }

    #[test]
    fn missing_or_truncated_bytes_and_perf_loss_invalidate_pending_requests() {
        let req = b"GET / HTTP/1.1\r\n\r\n";
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        let mut e = Engine::default();
        e.push(event(false, 10, req, req.len() as u64), req);
        e.lose(2);
        e.push(event(true, 20, resp, resp.len() as u64), resp);
        assert_eq!(e.matched, 0);
        let mut h = event(false, 30, req, req.len() as u64);
        h.total += 1;
        e.push(h, req);
        assert_eq!(e.truncated, 1);
        assert_eq!(e.lost, 2);
        assert_eq!(e.matched, 0);
    }

    #[test]
    fn spans_are_kept_only_when_asked_and_not_for_an_exporter() {
        let mut e = Engine::default();
        let mut request = event(false, 10, b"GET /a?x=1 HTTP/1.1\r\nHost: h\r\n\r\n", 0);
        request.total = request.captured;
        let request_payload = b"GET /a?x=1 HTTP/1.1\r\nHost: h\r\n\r\n";
        let response_payload = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        let mut response = event(true, 20, response_payload, 0);
        response.total = response.captured;
        request.flow.rx_bytes = request.total as u64;
        response.flow.rx_bytes = request.total as u64;
        response.flow.tx_bytes = response.total as u64;
        e.push(request, request_payload);
        e.push(response, response_payload);
        assert!(e.snapshot().spans.is_empty(), "off by default");

        let mut e = Engine {
            spans_on: true,
            ..Default::default()
        };
        e.push(request, request_payload);
        e.push(response, response_payload);
        let spans = e.snapshot().spans;
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].what.op, "GET");
        assert_eq!(spans[0].what.target, "/a");
        assert_eq!(spans[0].status, 200);
        assert_eq!(spans[0].latency_ns, 10);

        // A client call to an OTLP port marks the whole process.
        let mut e = Engine {
            spans_on: true,
            ..Default::default()
        };
        e.push(request, request_payload);
        e.push(response, response_payload);
        let mut flow = request.flow;
        flow.role = 1;
        flow.rport = 4318;
        let mut done = http1::Completed {
            status: 200,
            latency_ns: 5,
            what: Some(http1::What::default()),
        };
        e.keep_span(flow, 30, 0, &mut done);
        assert!(e.snapshot().spans.is_empty());
    }

    #[test]
    fn a_busy_process_is_sampled_evenly_and_keeps_its_failures() {
        let mut e = Engine {
            spans_on: true,
            ..Default::default()
        };
        let request = event(false, 10, b"GET / HTTP/1.1\r\n\r\n", 0);
        let mut busy = request.flow;
        busy.tgid = 1;
        busy.role = 2;
        let mut quiet = busy;
        quiet.tgid = 2;
        let done = |status: u16, latency_ns: u64, n: usize| http1::Completed {
            status,
            latency_ns,
            what: Some(http1::What {
                op: "GET".into(),
                target: format!("/{n}"),
                ..http1::What::default()
            }),
        };
        let offered = crate::spans::PROCESS_LIMIT * 4;
        for n in 0..offered {
            e.keep_span(busy, 30, 0, &mut done(200, 5, n));
        }
        e.keep_span(busy, 30, 0, &mut done(503, 5, offered));
        e.keep_span(
            busy,
            30,
            0,
            &mut done(200, crate::spans::SLOW_NS, offered + 1),
        );
        e.keep_span(quiet, 30, 0, &mut done(200, 5, 0));
        let snapshot = e.snapshot();
        assert_eq!(snapshot.spans.len(), crate::spans::PROCESS_LIMIT + 3);
        assert_eq!(
            snapshot.spans_sampled,
            (offered - crate::spans::PROCESS_LIMIT) as u64
        );
        assert_eq!(snapshot.spans_dropped, 0, "sampling is not loss");
        assert!(
            snapshot.spans.iter().any(|s| s.status == 503),
            "a failure is kept"
        );
        assert!(
            snapshot
                .spans
                .iter()
                .any(|s| s.latency_ns == crate::spans::SLOW_NS),
            "a slow request is kept"
        );
        assert!(
            snapshot.spans.iter().any(|s| s.flow.tgid == 2),
            "another process keeps its share"
        );
        // The sample spans the whole burst, not only its start.
        let late = snapshot
            .spans
            .iter()
            .filter(|s| s.flow.tgid == 1 && s.status == 200 && s.latency_ns == 5)
            .filter(|s| s.what.target[1..].parse::<usize>().unwrap() >= offered / 2)
            .count();
        let share = late as f64 / crate::spans::PROCESS_LIMIT as f64;
        assert!(
            (0.4..0.6).contains(&share),
            "second half holds {share} of the sample"
        );

        e.keep_span(busy, 30, 0, &mut done(200, 5, 0));
        assert_eq!(e.snapshot().spans.len(), 1, "a new window starts over");
    }

    #[test]
    fn local_http_is_counted_without_creating_a_network_flow() {
        let mut e = Engine::default();
        let req = b"GET / HTTP/1.1\r\n\r\n";
        let resp = b"HTTP/1.1 204 No Content\r\n\r\n";
        let mut h = event(false, 10, req, req.len() as u64);
        h.flow.raddr[..4].copy_from_slice(&[127, 0, 0, 1]);
        e.push(h, req);
        let mut h = event(true, 20, resp, resp.len() as u64);
        h.flow.raddr[..4].copy_from_slice(&[127, 0, 0, 1]);
        e.push(h, resp);
        let mut ips = IpMap::default();
        ips.pods
            .insert("10.42.0.1".parse().unwrap(), "app/orders".into());
        let mut out = Out::default();
        Metrics::default().collect(
            e.snapshot(),
            &ips,
            &[],
            Path::new("/not-proc"),
            30,
            &mut out,
        );
        assert_eq!(
            out.families["unified_pixie_http_requests_30s"].points[0].1,
            1.0
        );
        assert!(!out.families.contains_key("unified_pixie_conn_requests_30s"));
    }

    #[test]
    fn a_busy_window_folds_completions_instead_of_dropping_them() {
        let mut e = Engine::default();
        let flow = event(false, 1, b"", 0).flow;
        let done = |status| {
            (0..15_000)
                .map(|_| http1::Completed {
                    status,
                    latency_ns: 2,
                    what: None,
                })
                .collect()
        };
        e.record(flow, 0, 0, done(200));
        e.record(flow, 0, 0, done(500));
        let s = e.snapshot();
        assert_eq!(
            (s.completed.len(), s.counters[4], s.counters[5]),
            (2, 0, 30_000)
        );
        assert!(s
            .completed
            .iter()
            .all(|c| c.count == 15_000 && c.latency_ns == 30_000));
    }

    #[test]
    fn snapshot_handoff_does_not_hold_up_ingestion_or_repeat_completions() {
        let engine = std::sync::Mutex::new(Engine::default());
        let req = b"GET / HTTP/1.1\r\n\r\n";
        let resp = b"HTTP/1.1 204 No Content\r\n\r\n";
        let first = {
            let mut e = engine.lock().unwrap();
            e.push(event(false, 10, req, req.len() as u64), req);
            e.push(event(true, 20, resp, resp.len() as u64), resp);
            e.snapshot()
        };
        let mut e = engine
            .try_lock()
            .expect("main owns a snapshot, not the ingestion lock");
        let mut request = event(false, 30, req, req.len() as u64);
        request.socket = 2;
        let mut response = event(true, 40, resp, resp.len() as u64);
        response.socket = 2;
        e.push(request, req);
        e.push(response, resp);
        let second = e.snapshot();
        assert_eq!(first.completed.len(), 1);
        assert_eq!(second.completed.len(), 1);
        assert_eq!(first.counters[5], 1);
        assert_eq!(second.counters[5], 2);
        assert!(e.snapshot().completed.is_empty());
    }

    #[test]
    fn a_large_known_body_is_announced_to_the_probe_and_cleared_on_close() {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&calls);
        let mut e = Engine {
            skip: Some(Box::new(move |s, sent, until| {
                seen.lock().unwrap().push((s, sent, until))
            })),
            ..Default::default()
        };
        let req = b"GET / HTTP/1.1\r\n\r\n";
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\nab";
        e.push(event(false, 10, req, req.len() as u64), req);
        e.push(event(true, 20, resp, resp.len() as u64), resp);
        // The rest of the body arrives as payload-free events.
        let mut h = event(true, 30, b"", resp.len() as u64 + 99_998);
        h.total = 99_998;
        e.push(h, b"");
        assert_eq!(e.matched, 1);
        let mut close = event(true, 40, b"", 0);
        close.direction = 2;
        e.push(close, b"");
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0], (1, true, resp.len() as u64 + 99_998));
        assert_eq!(&calls[1..], &[(1, true, 0), (1, false, 0)]);
    }
}
