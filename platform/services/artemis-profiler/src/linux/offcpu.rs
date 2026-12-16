use std::{
    os::fd::{BorrowedFd, OwnedFd},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

use aya::{
    Btf, EbpfLoader,
    maps::{Array, HashMap, PerCpuArray, StackTraceMap},
    programs::BtfTracePoint,
};
use serde_json::{Map, Value, json};

use super::{
    Error, alive, capability_bits, capture_ready, check_capture_active, drop_capture_privileges,
    process_usage, small_file, stack_profile, text, wait_capture,
};

pub(super) struct Capture<'a> {
    pub(super) pid: i32,
    pub(super) process: &'a Path,
    pub(super) pidfd: &'a OwnedFd,
    pub(super) start_ticks: u64,
    pub(super) cgroup: &'a str,
    pub(super) config: [u64; 4],
    pub(super) kernel: Value,
    pub(super) object: &'a Path,
    pub(super) max_rows: u32,
    pub(super) stack_entries: u32,
    pub(super) max_pending: u32,
    pub(super) sample_ppm: u32,
    pub(super) duration: u64,
    pub(super) run_start: Instant,
    pub(super) cancelled: &'a AtomicBool,
    pub(super) notify_ready: bool,
    pub(super) pprof: bool,
    pub(super) peer: Option<BorrowedFd<'a>>,
}

const COUNTERS: [&str; 12] = [
    "scheduler_switches",
    "eligible",
    "sampled_out",
    "recorded",
    "start_drops",
    "completed",
    "aggregation_drops",
    "user_stack_failures",
    "kernel_stack_failures",
    "namespace_misses",
    "correlation_drops",
    "next_pid_failures",
];

pub(super) fn capture(mut options: Capture<'_>) -> Result<(), Error> {
    let btf = Btf::from_sys_fs()
        .map_err(|error| format!("off-CPU capture requires readable kernel BTF: {error}"))?;
    let mut bpf = EbpfLoader::new()
        .btf(&btf)
        .map_max_entries("COUNTS", options.max_rows)
        .map_max_entries("PENDING", options.max_pending)
        .map_max_entries("STACKS", options.stack_entries)
        .load(&small_file(options.object, 1_048_576)?)?;
    let [namespace_tgid, namespace_dev, namespace_ino, kernel_stacks] = options.config;
    let settings = [
        namespace_tgid,
        namespace_dev,
        namespace_ino,
        kernel_stacks,
        u64::from(options.sample_ppm),
    ];
    Array::<_, [u64; 5]>::try_from(bpf.map_mut("SETTINGS").ok_or("missing SETTINGS map")?)?
        .set(0, &settings, 0)?;
    let program: &mut BtfTracePoint = bpf
        .program_mut("offcpu_switch")
        .ok_or("missing offcpu_switch program")?
        .try_into()?;
    program
        .load("sched_switch", &btf)
        .map_err(|error| format!("could not load the typed sched_switch probe: {error}"))?;
    if options.cancelled.load(Ordering::Acquire) || !alive(options.pidfd)? {
        return Err("capture cancelled or target exited before attach".into());
    }
    let mut profile = options
        .pprof
        .then(|| stack_profile::Builder::new(stack_profile::Kind::OffCpu, options.process))
        .transpose()?;
    let started = Instant::now();
    let link = program.attach()?;
    drop_capture_privileges()?;
    options.kernel["preflight_only"] = json!(false);
    options.kernel["load_attach_tested"] = json!(true);
    options.kernel["attachment"] = json!("tp_btf/sched_switch");
    if options.notify_ready {
        capture_ready(options.run_start)?;
    }
    wait_capture(
        options.pidfd,
        options.cancelled,
        started,
        options.duration,
        options.peer,
    )?;
    program.detach(link)?;
    let elapsed = started.elapsed().as_nanos();
    check_capture_active(options.cancelled, options.peer)?;
    if !alive(options.pidfd)?
        || artemis_profiler::start_ticks(&text(options.process.join("stat"))?)?
            != options.start_ticks
    {
        return Err("target identity changed; capture discarded".into());
    }
    if let Some(profile) = &mut profile {
        profile.resolve_mappings();
    }
    let counts =
        HashMap::<_, [u8; 44], [u64; 2]>::try_from(bpf.map("COUNTS").ok_or("missing COUNTS map")?)?;
    let pending =
        HashMap::<_, u32, [u8; 56]>::try_from(bpf.map("PENDING").ok_or("missing PENDING map")?)?;
    let stacks = StackTraceMap::try_from(bpf.map("STACKS").ok_or("missing STACKS map")?)?;
    let stats = PerCpuArray::<_, u64>::try_from(bpf.map("STATS").ok_or("missing STATS map")?)?;
    let counters: Vec<u64> = (0..COUNTERS.len() as u32)
        .map(|index| {
            stats
                .get(&index, 0)
                .map(|values| values.iter().copied().sum())
        })
        .collect::<Result<_, _>>()?;
    let mut pending_at_stop = 0u64;
    for key in pending.keys().take(options.max_pending as usize + 1) {
        key?;
        pending_at_stop += 1;
    }
    if pending_at_stop > u64::from(options.max_pending) {
        return Err("pending thread budget exceeded".into());
    }
    let mut rows = Vec::new();
    let mut intervals = 0u64;
    let mut nanos = 0u64;
    for (index, entry) in counts
        .iter()
        .take(options.max_rows as usize + 1)
        .enumerate()
    {
        if index >= options.max_rows as usize {
            return Err("aggregation row budget exceeded".into());
        }
        let (key, [count, duration]) = entry?;
        let number =
            |offset| u32::from_ne_bytes(key[offset..offset + 4].try_into().expect("fixed key ABI"));
        if u64::from(number(8)) != namespace_tgid || !matches!(number(40), 1 | 2) {
            return Err("kernel target or state mismatch; capture discarded".into());
        }
        let frames = |id: u32| -> Result<Vec<u64>, Error> {
            if (id as i32) < 0 {
                return Ok(Vec::new());
            }
            Ok(stacks
                .get(&id, 0)?
                .frames()
                .iter()
                .map(|frame| frame.ip)
                .collect())
        };
        let comm = &key[24..40];
        let length = comm
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(comm.len());
        intervals = intervals
            .checked_add(count)
            .ok_or("interval count overflow")?;
        nanos = nanos.checked_add(duration).ok_or("duration overflow")?;
        let name = String::from_utf8_lossy(&comm[..length]);
        let state = if number(40) == 1 {
            "interruptible"
        } else {
            "uninterruptible"
        };
        let user = frames(number(16))?;
        let kernel = frames(number(20))?;
        if let Some(profile) = &mut profile {
            profile.add(
                stack_profile::Thread {
                    host_pid: number(0),
                    host_tid: number(4),
                    pid: number(8),
                    tid: number(12),
                    name: &name,
                },
                &kernel,
                &user,
                count,
                Some((duration, state)),
            )?;
            continue;
        }
        rows.push(json!({
            "host_tgid":number(0), "host_tid":number(4), "namespace_tgid":number(8),
            "namespace_tid":number(12), "comm":name, "state":state,
            "intervals":count, "off_cpu_ns":duration, "user_stack_id":number(16) as i32,
            "kernel_stack_id":number(20) as i32, "user_frames":user, "kernel_frames":kernel,
        }));
    }
    if counters[1] != counters[2] + counters[3] + counters[4]
        || counters[3] != counters[5] + counters[10] + pending_at_stop
        || counters[5] != intervals + counters[6]
    {
        return Err("kernel interval accounting mismatch".into());
    }
    let incomplete = [4, 6, 7, 8, 10, 11]
        .into_iter()
        .any(|index| counters[index] > 0);
    if let Some(profile) = profile {
        return profile.finish(elapsed, incomplete, options.cancelled, options.peer);
    }
    let counters: Map<_, _> = COUNTERS
        .into_iter()
        .zip(counters)
        .map(|(key, count)| (key.into(), json!(count)))
        .collect();
    let (cpu_ns, peak_rss) = process_usage()?;
    let output = serde_json::to_vec(&json!({
        "schema_version":1,"kind":"ebpf_offcpu_diagnostic","pid":options.pid,
        "namespace_tgid":namespace_tgid,"namespace_dev":namespace_dev,"namespace_ino":namespace_ino,
        "process_start_ticks":options.start_ticks,"cgroup":options.cgroup,
        "elapsed_ns":elapsed,"kernel":options.kernel,"requested_sample_ppm":options.sample_ppm,
        "collector_uid":rustix::process::getuid().as_raw(),"collector_gid":rustix::process::getgid().as_raw(),
        "collector_cap_eff":capability_bits()?,"sampled_intervals":intervals,"off_cpu_ns":nanos,
        "process_cpu_ns_before_output":cpu_ns,"process_peak_rss_bytes_before_output":peak_rss,
        "pending_at_stop":pending_at_stop,"counters":counters,"incomplete":incomplete,"symbolized":false,
        "map_limits":{"count_rows":options.max_rows,"stack_entries":options.stack_entries,"pending_threads":options.max_pending},
        "rows":rows,
    }))?;
    if output.len() > 33_554_432 {
        return Err("diagnostic output exceeds 32 MiB budget".into());
    }
    if options.cancelled.load(Ordering::Acquire) {
        return Err("capture cancelled; capture discarded".into());
    }
    println!("{}", String::from_utf8(output)?);
    Ok(())
}
