use std::{
    os::fd::{BorrowedFd, OwnedFd},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use aya::{
    Btf, EbpfLoader,
    maps::{Array, PerCpuArray},
    programs::FExit,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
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
    pub(super) duration: u64,
    pub(super) run_start: Instant,
    pub(super) cancelled: &'a AtomicBool,
    pub(super) notify_ready: bool,
    pub(super) peer: Option<BorrowedFd<'a>>,
}

pub(super) fn capture(mut options: Capture<'_>) -> Result<(), Error> {
    let group = options
        .cgroup_scope
        .then(|| ring::cgroup_file(options.cgroup))
        .transpose()?;
    let settings = ring::scope_settings(options.identity, group.as_ref(), options.start_ticks)?;
    let [namespace_tgid, namespace_dev, namespace_ino, cgroup_id, ..] = settings;
    let btf = Btf::from_sys_fs()
        .map_err(|error| format!("network I/O capture requires readable kernel BTF: {error}"))?;
    let mut bpf = EbpfLoader::new()
        .btf(&btf)
        .load(&small_file(options.object, 1_048_576)?)?;
    let mut links = Vec::new();
    for (name, hook) in [
        ("io_ipv4_send", "inet_sendmsg"),
        ("io_ipv4_receive", "inet_recvmsg"),
        ("io_ipv6_send", "inet6_sendmsg"),
        ("io_ipv6_receive", "inet6_recvmsg"),
    ] {
        let program: &mut FExit = bpf
            .program_mut(name)
            .ok_or("missing I/O probe")?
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
    let started = Instant::now();
    drop_capture_privileges()?;
    if options.notify_ready {
        capture_ready(options.run_start)?;
    }
    let mut fds = [PollFd::new(options.pidfd, PollFlags::IN)];
    while started.elapsed() < Duration::from_secs(options.duration) {
        super::check_capture_active(options.cancelled, options.peer)?;
        match poll(
            &mut fds,
            Some(&Timespec {
                tv_sec: 0,
                tv_nsec: 20_000_000,
            }),
        ) {
            Ok(0) | Err(rustix::io::Errno::INTR) => {}
            Ok(_) => break,
            Err(error) => return Err(error.into()),
        }
    }
    drop(links);
    let elapsed = started.elapsed().as_nanos();
    let target_exited = ring::target_exited(options.pidfd, options.process, options.start_ticks)?;
    let totals =
        PerCpuArray::<_, [u64; 3]>::try_from(bpf.map("TOTALS").ok_or("missing TOTALS map")?)?;
    let mut rows = Vec::with_capacity(8);
    for (family_index, family) in ["ipv4", "ipv6"].into_iter().enumerate() {
        for (protocol_index, protocol) in ["tcp", "udp"].into_iter().enumerate() {
            for (direction_index, direction) in ["send", "receive"].into_iter().enumerate() {
                let index = (family_index * 4 + protocol_index * 2 + direction_index) as u32;
                let mut total = [0; 3];
                for cpu in totals.get(&index, 0)?.iter() {
                    for (value, count) in total.iter_mut().zip(cpu) {
                        *value += count;
                    }
                }
                let [bytes, successful_calls, failed_calls] = total;
                rows.push(
                    json!({"socket_family":family,"protocol":protocol,"direction":direction,
                    "bytes":bytes,"successful_calls":successful_calls,"failed_calls":failed_calls}),
                );
            }
        }
    }
    options.kernel["preflight_only"] = json!(false);
    options.kernel["load_attach_tested"] = json!(true);
    options.kernel["attachment"] = json!("fexit/inet{,6}_{sendmsg,recvmsg}");
    let (cpu_ns, peak_rss) = process_usage()?;
    let output = json!({
        "schema_version":1,"kind":"ebpf_network_io","pid":options.pid,"target_exited":target_exited,
        "process_start_ticks":options.start_ticks,"namespace_tgid":namespace_tgid,"namespace_dev":namespace_dev,
        "namespace_ino":namespace_ino,"scope_cgroup_id":(cgroup_id != 0).then_some(cgroup_id),"cgroup":options.cgroup,
        "elapsed_ns":elapsed,"kernel":options.kernel,"collector_uid":rustix::process::getuid().as_raw(),
        "collector_gid":rustix::process::getgid().as_raw(),"collector_cap_eff":capability_bits()?,
        "process_cpu_ns_before_output":cpu_ns,"process_peak_rss_bytes_before_output":peak_rss,
        "rows":rows,
    });
    ring::write_output(output, options.cancelled, options.peer)
}
