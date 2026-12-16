use std::{
    os::fd::{BorrowedFd, OwnedFd},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use aya::{
    Btf, EbpfLoader,
    maps::{Array, MapData, RingBuf},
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
    pub(super) duration: u64,
    pub(super) run_start: Instant,
    pub(super) cancelled: &'a AtomicBool,
    pub(super) notify_ready: bool,
    pub(super) peer: Option<BorrowedFd<'a>>,
}

const COUNTERS: [&str; 7] = [
    "fork",
    "exec",
    "exit",
    "emitted",
    "ring_drops",
    "read_failures",
    "namespace_misses",
];

struct Events {
    rows: Vec<Event>,
    userspace_drops: u64,
    namespace_tgid: u64,
    cgroup_id: u64,
    max_events: usize,
}

#[derive(Serialize)]
struct Event {
    event: &'static str,
    monotonic_ns: u64,
    cgroup_id: u64,
    host_tgid: u32,
    host_tid: u32,
    namespace_tgid: u32,
    namespace_tid: u32,
    related_host_tid: Option<u32>,
    exit_status_raw: Option<i32>,
    cpu: u32,
    comm: String,
}

impl Events {
    fn drain(&mut self, ring: &mut RingBuf<&MapData>, limit: usize) -> Result<usize, Error> {
        let mut count = 0;
        while count < limit {
            let Some(item) = ring.next() else {
                break;
            };
            let value: &[u8; 64] = (&*item)
                .try_into()
                .map_err(|_| "invalid process event wire size")?;
            let word = |offset| {
                u32::from_ne_bytes(
                    value[offset..offset + 4]
                        .try_into()
                        .expect("fixed event ABI"),
                )
            };
            let cgroup_id = u64::from_ne_bytes(value[8..16].try_into()?);
            let namespace_tgid = word(28);
            if (self.cgroup_id == 0 && u64::from(namespace_tgid) != self.namespace_tgid)
                || (self.cgroup_id != 0 && cgroup_id != self.cgroup_id)
            {
                return Err("process event scope mismatch".into());
            }
            let event = match word(16) {
                0 => "fork",
                1 => "exec",
                2 => "exit",
                _ => return Err("unknown process event".into()),
            };
            if self.rows.len() < self.max_events {
                let comm = &value[48..];
                let length = comm
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(comm.len());
                self.rows.push(Event {
                    event,
                    monotonic_ns: u64::from_ne_bytes(value[..8].try_into()?),
                    cgroup_id,
                    host_tgid: word(20),
                    host_tid: word(24),
                    namespace_tgid,
                    namespace_tid: word(32),
                    related_host_tid: (event != "exit").then(|| word(36)),
                    exit_status_raw: (event == "exit").then(|| word(40) as i32),
                    cpu: word(44),
                    comm: String::from_utf8_lossy(&comm[..length]).into_owned(),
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
    let settings = ring::scope_settings(options.identity, group.as_ref(), options.start_ticks)?;
    let [namespace_tgid, namespace_dev, namespace_ino, cgroup_id, ..] = settings;
    let btf = Btf::from_sys_fs()
        .map_err(|error| format!("process events require readable kernel BTF: {error}"))?;
    let mut bpf = EbpfLoader::new()
        .btf(&btf)
        .map_max_entries("EVENTS", options.ring_bytes)
        .load(&small_file(options.object, 1_048_576)?)?;
    let mut links = Vec::new();
    for (name, hook) in [
        ("process_fork", "sched_process_fork"),
        ("process_exec", "sched_process_exec"),
        ("process_exit", "sched_process_exit"),
    ] {
        let program: &mut BtfTracePoint = bpf
            .program_mut(name)
            .ok_or("missing process tracepoint")?
            .try_into()?;
        program.load(hook, &btf)?;
        let link = program.attach()?;
        links.push(program.take_link(link)?);
    }
    if options.cancelled.load(Ordering::Acquire) || !alive(options.pidfd)? {
        return Err("capture cancelled or target exited before attach".into());
    }
    Array::<_, [u64; 6]>::try_from(bpf.map_mut("SETTINGS").ok_or("missing SETTINGS map")?)?
        .set(0, &settings, 0)?;
    let mut ring = RingBuf::try_from(bpf.map("EVENTS").ok_or("missing EVENTS ring")?)?;
    let started = Instant::now();
    drop_capture_privileges()?;
    if options.notify_ready {
        capture_ready(options.run_start)?;
    }
    let mut events = Events {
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
    drop(links);
    let elapsed = started.elapsed().as_nanos();
    let target_exited = ring::target_exited(options.pidfd, options.process, options.start_ticks)?;
    events.drain(&mut ring, options.ring_bytes as usize / 64 + 1)?;
    let counters = ring::counters::<{ COUNTERS.len() }>(bpf.map("STATS"))?;
    if counters[..3].iter().sum::<u64>() != counters[3] + counters[4] + counters[5]
        || counters[3] != events.rows.len() as u64 + events.userspace_drops
    {
        return Err("process ring accounting mismatch".into());
    }
    let incomplete = counters[4] > 0 || counters[5] > 0 || events.userspace_drops > 0;
    let counters = ring::named_counts(COUNTERS, counters);
    options.kernel["preflight_only"] = json!(false);
    options.kernel["load_attach_tested"] = json!(true);
    options.kernel["attachment"] = json!("tp_btf/sched_process_*");
    let (cpu_ns, peak_rss) = process_usage()?;
    let output = json!({
        "schema_version":1,"kind":"ebpf_process_events","pid":options.pid,"target_exited":target_exited,
        "process_start_ticks":options.start_ticks,"namespace_tgid":namespace_tgid,"namespace_dev":namespace_dev,
        "namespace_ino":namespace_ino,"scope_cgroup_id":(cgroup_id != 0).then_some(cgroup_id),"cgroup":options.cgroup,
        "elapsed_ns":elapsed,"kernel":options.kernel,"collector_uid":rustix::process::getuid().as_raw(),
        "collector_gid":rustix::process::getgid().as_raw(),"collector_cap_eff":capability_bits()?,
        "process_cpu_ns_before_output":cpu_ns,"process_peak_rss_bytes_before_output":peak_rss,
        "limits":{"ring_bytes":options.ring_bytes,"max_events":options.max_events},"counters":counters,
        "userspace_drops":events.userspace_drops,"incomplete":incomplete,"events":events.rows,
    });
    ring::write_output(output, options.cancelled, options.peer)
}
