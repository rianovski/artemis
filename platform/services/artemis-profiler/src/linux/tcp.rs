use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::fd::{BorrowedFd, OwnedFd},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use aya::{
    Btf, EbpfLoader,
    maps::{Array, HashMap, MapData, RingBuf},
    programs::BtfTracePoint,
};
use serde::Serialize;
use serde_json::{Value, json};

use super::{
    Error, alive, capability_bits, capture_ready, drop_capture_privileges, process_usage, ring,
    small_file,
};

pub(super) struct Capture<'a> {
    pub(super) pid: i32,
    pub(super) process: &'a Path,
    pub(super) pidfd: &'a OwnedFd,
    pub(super) start_ticks: u64,
    pub(super) cgroup: &'a str,
    pub(super) identity: [u64; 3],
    pub(super) kernel: Value,
    pub(super) object: &'a Path,
    pub(super) cgroup_scope: bool,
    pub(super) ring_bytes: u32,
    pub(super) max_events: usize,
    pub(super) max_pending: u32,
    pub(super) sample_ppm: u32,
    pub(super) duration: u64,
    pub(super) run_start: Instant,
    pub(super) cancelled: &'a AtomicBool,
    pub(super) notify_ready: bool,
    pub(super) peer: Option<BorrowedFd<'a>>,
}

const COUNTERS: [&str; 9] = [
    "starts",
    "sampled_out",
    "read_failures",
    "pending_drops",
    "established",
    "closed_before_established",
    "emitted",
    "ring_drops",
    "namespace_misses",
];

#[derive(Serialize)]
struct Connection {
    start_monotonic_ns: u64,
    duration_ns: u64,
    cgroup_id: u64,
    host_tgid: u32,
    host_tid: u32,
    namespace_tgid: u32,
    namespace_tid: u32,
    destination_ip: IpAddr,
    destination_port: u16,
    outcome: &'static str,
}

struct Connections {
    rows: Vec<Connection>,
    userspace_drops: u64,
    namespace_tgid: u64,
    cgroup_id: u64,
    max_events: usize,
}

impl Connections {
    fn drain(&mut self, ring: &mut RingBuf<&MapData>, limit: usize) -> Result<usize, Error> {
        let mut count = 0;
        while count < limit {
            let Some(item) = ring.next() else {
                break;
            };
            let value: &[u8; 64] = (&*item)
                .try_into()
                .map_err(|_| "invalid TCP connection event wire size")?;
            let word = |offset| {
                u32::from_ne_bytes(
                    value[offset..offset + 4]
                        .try_into()
                        .expect("fixed event ABI"),
                )
            };
            let namespace_tgid = word(32);
            let cgroup_id = u64::from_ne_bytes(value[16..24].try_into()?);
            if (self.cgroup_id == 0 && u64::from(namespace_tgid) != self.namespace_tgid)
                || (self.cgroup_id != 0 && cgroup_id != self.cgroup_id)
            {
                return Err("TCP connection scope mismatch".into());
            }
            if self.rows.len() < self.max_events {
                let address = match u16::from_ne_bytes(value[58..60].try_into()?) {
                    2 => IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(&value[40..44])?)),
                    10 => IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&value[40..56])?)),
                    _ => return Err("unknown TCP address family".into()),
                };
                let outcome = match word(60) {
                    1 => "established",
                    7 => "closed_before_established",
                    _ => return Err("unknown TCP connection outcome".into()),
                };
                self.rows.push(Connection {
                    start_monotonic_ns: u64::from_ne_bytes(value[..8].try_into()?),
                    duration_ns: u64::from_ne_bytes(value[8..16].try_into()?),
                    cgroup_id,
                    host_tgid: word(24),
                    host_tid: word(28),
                    namespace_tgid,
                    namespace_tid: word(36),
                    destination_ip: address,
                    destination_port: u16::from_ne_bytes(value[56..58].try_into()?),
                    outcome,
                });
            } else {
                self.userspace_drops += 1;
            }
            count += 1;
        }
        Ok(count)
    }
}

pub(super) fn capture(mut options: Capture<'_>) -> Result<(), Error> {
    let group = options
        .cgroup_scope
        .then(|| ring::cgroup_file(options.cgroup))
        .transpose()?;
    let scope = ring::scope_settings(options.identity, group.as_ref(), options.start_ticks)?;
    let [namespace_tgid, namespace_dev, namespace_ino, cgroup_id, ..] = scope;
    let mut settings = [0; 7];
    settings[..6].copy_from_slice(&scope);
    settings[6] = u64::from(options.sample_ppm);
    let btf = Btf::from_sys_fs()
        .map_err(|error| format!("TCP capture requires readable kernel BTF: {error}"))?;
    let mut bpf = EbpfLoader::new()
        .btf(&btf)
        .map_max_entries("EVENTS", options.ring_bytes)
        .map_max_entries("PENDING", options.max_pending)
        .load(&small_file(options.object, 1_048_576)?)?;
    let program: &mut BtfTracePoint = bpf
        .program_mut("tcp_state")
        .ok_or("missing tcp_state program")?
        .try_into()?;
    program.load("inet_sock_set_state", &btf)?;
    let link = program.attach()?;
    let link = program.take_link(link)?;
    if options.cancelled.load(Ordering::Acquire) || !alive(options.pidfd)? {
        return Err("capture cancelled or target exited before attach".into());
    }
    Array::<_, [u64; 7]>::try_from(bpf.map_mut("SETTINGS").ok_or("missing SETTINGS map")?)?
        .set(0, &settings, 0)?;
    let mut ring = RingBuf::try_from(bpf.map("EVENTS").ok_or("missing EVENTS ring")?)?;
    let started = Instant::now();
    drop_capture_privileges()?;
    if options.notify_ready {
        capture_ready(options.run_start)?;
    }
    let mut events = Connections {
        rows: Vec::new(),
        userspace_drops: 0,
        namespace_tgid,
        cgroup_id,
        max_events: options.max_events,
    };
    ring::wait(
        &mut ring,
        options.pidfd,
        options.cancelled,
        options.peer,
        started + Duration::from_secs(options.duration),
        |ring, limit| events.drain(ring, limit),
    )?;
    drop(link);
    let elapsed = started.elapsed().as_nanos();
    let target_exited = ring::target_exited(options.pidfd, options.process, options.start_ticks)?;
    events.drain(&mut ring, options.ring_bytes as usize / 64 + 1)?;
    let counters = ring::counters::<{ COUNTERS.len() }>(bpf.map("STATS"))?;
    let [
        starts,
        sampled_out,
        read_failures,
        pending_drops,
        established,
        closed,
        emitted,
        ring_drops,
        _,
    ] = counters;
    let map =
        HashMap::<_, u64, [u8; 64]>::try_from(bpf.map("PENDING").ok_or("missing PENDING map")?)?;
    let pending = map
        .keys()
        .try_fold(0u64, |count, key| key.map(|_| count + 1))?;
    if starts != sampled_out + read_failures + pending_drops + established + closed + pending
        || established + closed != emitted + ring_drops
        || emitted != events.rows.len() as u64 + events.userspace_drops
    {
        return Err("TCP connection accounting mismatch".into());
    }
    let incomplete = read_failures + pending_drops + ring_drops + events.userspace_drops > 0;
    options.kernel["preflight_only"] = json!(false);
    options.kernel["load_attach_tested"] = json!(true);
    options.kernel["attachment"] = json!("tp_btf/inet_sock_set_state");
    let (cpu_ns, peak_rss) = process_usage()?;
    let output = json!({
        "schema_version":1,"kind":"ebpf_tcp_connect","pid":options.pid,"target_exited":target_exited,
        "process_start_ticks":options.start_ticks,"namespace_tgid":namespace_tgid,"namespace_dev":namespace_dev,
        "namespace_ino":namespace_ino,"scope_cgroup_id":(cgroup_id != 0).then_some(cgroup_id),"cgroup":options.cgroup,
        "elapsed_ns":elapsed,"kernel":options.kernel,"collector_uid":rustix::process::getuid().as_raw(),
        "collector_gid":rustix::process::getgid().as_raw(),"collector_cap_eff":capability_bits()?,
        "process_cpu_ns_before_output":cpu_ns,"process_peak_rss_bytes_before_output":peak_rss,
        "limits":{"ring_bytes":options.ring_bytes,"max_events":options.max_events,"max_pending":options.max_pending,"sample_ppm":options.sample_ppm},
        "counters":ring::named_counts(COUNTERS, counters),"pending_at_stop":pending,
        "userspace_drops":events.userspace_drops,"incomplete":incomplete,"events":events.rows,
    });
    ring::write_output(output, options.cancelled, options.peer)
}
