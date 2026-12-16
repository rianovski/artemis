use std::{
    collections::BTreeSet,
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use aya::{
    EbpfLoader,
    maps::{Array, HashMap, StackTraceMap},
    programs::perf_event::{
        PerfEvent, PerfEventConfig, PerfEventScope, SamplePolicy, SoftwareEvent,
    },
    util::online_cpus,
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    process::{Pid, PidfdFlags, pidfd_open},
};
use serde_json::json;

mod dns;
mod executable;
mod network_io;
mod offcpu;
mod process_events;
mod ring;
mod stack_profile;
mod tcp;

type Error = Box<dyn std::error::Error>;

fn small_file(path: impl AsRef<Path>, limit: u64) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("file exceeds profiler input budget".into());
    }
    Ok(bytes)
}

fn text(path: impl AsRef<Path>) -> Result<String, Error> {
    Ok(String::from_utf8(small_file(path, 65_536)?)?)
}

fn alive(fd: &OwnedFd) -> Result<bool, Error> {
    let mut descriptors = [PollFd::new(fd, PollFlags::IN)];
    Ok(poll(&mut descriptors, Some(&Timespec::default()))? == 0)
}

fn capability_bits() -> Result<u64, Error> {
    let status = text("/proc/self/status")?;
    let value = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:\t"))
        .ok_or("missing effective capabilities")?;
    Ok(u64::from_str_radix(value.trim(), 16)?)
}

fn wait_capture(
    pidfd: &OwnedFd,
    cancelled: &AtomicBool,
    started: Instant,
    duration: u64,
    peer: Option<BorrowedFd<'_>>,
) -> Result<(), Error> {
    while started.elapsed() < Duration::from_secs(duration) {
        check_capture_active(cancelled, peer)?;
        if !alive(pidfd)? {
            return Err("target exited during capture; capture discarded".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

fn check_capture_active(cancelled: &AtomicBool, peer: Option<BorrowedFd<'_>>) -> Result<(), Error> {
    if cancelled.load(Ordering::Acquire) {
        return Err("capture cancelled; capture discarded".into());
    }
    if let Some(peer) = peer {
        let mut descriptors = [PollFd::new(&peer, PollFlags::RDHUP)];
        if poll(&mut descriptors, Some(&Timespec::default()))? != 0 {
            return Err("capture client disconnected; capture discarded".into());
        }
    }
    Ok(())
}

fn activated_peer(stdin: BorrowedFd<'_>) -> Result<BorrowedFd<'_>, Error> {
    use rustix::{
        fs::fstat,
        net::{AddressFamily, SocketType, getpeername, sockopt::socket_type},
    };

    let failure = "--socket-activated requires the same connected Unix stream on stdin and stdout";
    if socket_type(stdin).ok() != Some(SocketType::STREAM)
        || !getpeername(stdin)
            .ok()
            .flatten()
            .is_some_and(|address| address.address_family() == AddressFamily::UNIX)
    {
        return Err(failure.into());
    }
    let input = fstat(stdin)?;
    let output = fstat(std::io::stdout())?;
    if (input.st_dev, input.st_ino) != (output.st_dev, output.st_ino) {
        return Err(failure.into());
    }
    Ok(stdin)
}

fn capture_ready(run_start: Instant) -> Result<(), Error> {
    eprintln!(
        "{}",
        json!({"event":"capture_ready","uid":rustix::process::getuid().as_raw(),"cap_eff":capability_bits()?,"setup_wall_ns":run_start.elapsed().as_nanos()})
    );
    std::io::stderr().flush()?;
    Ok(())
}

fn process_usage() -> Result<(i128, u64), Error> {
    let memory = text("/proc/self/status")?;
    let peak_rss = memory
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.split_whitespace().next())
        .and_then(|value| value.parse::<u64>().ok())
        .and_then(|value| value.checked_mul(1024))
        .ok_or("missing process peak RSS")?;
    let cpu = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
    let cpu_ns = i128::from(cpu.tv_sec) * 1_000_000_000 + i128::from(cpu.tv_nsec);
    Ok((cpu_ns, peak_rss))
}

fn drop_capture_privileges() -> Result<(), Error> {
    use rustix::thread::{CapabilitySet, CapabilitySets, Gid, Uid};
    if std::fs::read_dir("/proc/self/task")?.count() != 1 {
        return Err("privilege drop requires the single-threaded collector".into());
    }
    rustix::thread::set_no_new_privs(true)?;
    if rustix::process::getuid().is_root() {
        rustix::thread::set_thread_groups(&[])?;
        let gid = Gid::from_raw(65532);
        let uid = Uid::from_raw(65532);
        rustix::thread::set_thread_res_gid(gid, gid, gid)?;
        rustix::thread::set_thread_res_uid(uid, uid, uid)?;
    }
    rustix::thread::set_capabilities(
        None,
        CapabilitySets {
            effective: CapabilitySet::empty(),
            permitted: CapabilitySet::empty(),
            inheritable: CapabilitySet::empty(),
        },
    )?;
    if capability_bits()? != 0
        || rustix::process::getuid().is_root()
        || rustix::process::geteuid().is_root()
    {
        return Err("collector privilege drop was not effective".into());
    }
    Ok(())
}

fn preflight() -> Result<serde_json::Value, Error> {
    let caps = capability_bits()?;
    let pidfd = pidfd_open(
        Pid::from_raw(std::process::id() as i32).ok_or("invalid own PID")?,
        PidfdFlags::empty(),
    );
    Ok(json!({
        "platform":"linux", "kernel":text("/proc/sys/kernel/osrelease")?.trim(),
        "btf_readable":File::open("/sys/kernel/btf/vmlinux").is_ok(),
        "cap_bpf":caps & (1 << 39) != 0, "cap_perfmon":caps & (1 << 38) != 0,
        "pidfd_available":pidfd.is_ok(), "preflight_only":true,
        "load_attach_tested":false,
        "perf_event_paranoid":text("/proc/sys/kernel/perf_event_paranoid")?.trim(),
        "unprivileged_bpf_disabled":text("/proc/sys/kernel/unprivileged_bpf_disabled")?.trim(),
    }))
}

pub fn run(args: Vec<String>) -> Result<(), Error> {
    let run_start = Instant::now();
    if args == ["--check-kernel"] {
        println!("{}", preflight()?);
        return Ok(());
    }
    let mut pid = None;
    let mut expected_start_ticks = None;
    let mut expected_cgroup = None;
    let mut frequency = 49u64;
    let mut duration = 5u64;
    let mut object: Option<PathBuf> = None;
    let mut off_cpu = false;
    let mut process_events = false;
    let mut process_cgroup = false;
    let mut tcp_connect = false;
    let mut tcp_cgroup = false;
    let mut network_io = false;
    let mut network_cgroup = false;
    let mut dns_events = false;
    let mut dns_cgroup = false;
    let mut dns_port = 53u16;
    let mut dns_max_age_ms = 5000u32;
    let mut dns_max_pending = 4096u32;
    let mut tcp_sample_ppm = 1_000_000u32;
    let mut tcp_max_pending = 4096u32;
    let mut ring_bytes = 262_144u32;
    let mut max_events = 4_096usize;
    let mut sample_ppm = 1_000_000u32;
    let mut max_pending = 4096u32;
    let mut kernel_stacks = false;
    let mut pprof = false;
    let mut socket_activated = false;
    let mut notify_ready = false;
    let mut max_rows = 4096u32;
    let mut stack_entries = 8192u32;
    let mut seen = BTreeSet::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if !seen.insert(arg.clone()) {
            return Err("repeated profiler argument".into());
        }
        match arg.as_str() {
            "--pid" => {
                pid = Some(
                    args.next()
                        .ok_or("--pid requires a number")?
                        .parse::<i32>()?,
                )
            }
            "--expect-start-ticks" => {
                expected_start_ticks = Some(
                    args.next()
                        .ok_or("--expect-start-ticks requires a number")?
                        .parse::<u64>()?,
                );
            }
            "--expect-cgroup" => {
                expected_cgroup = Some(args.next().ok_or("--expect-cgroup requires a path")?);
            }
            "--frequency" => frequency = args.next().ok_or("--frequency requires Hz")?.parse()?,
            "--duration" => duration = args.next().ok_or("--duration requires seconds")?.parse()?,
            "--object" => object = Some(args.next().ok_or("--object requires a path")?.into()),
            "--off-cpu" => off_cpu = true,
            "--process-events" => process_events = true,
            "--process-cgroup" => process_cgroup = true,
            "--tcp-connect" => tcp_connect = true,
            "--tcp-cgroup" => tcp_cgroup = true,
            "--network-io" => network_io = true,
            "--network-cgroup" => network_cgroup = true,
            "--dns" => dns_events = true,
            "--dns-cgroup" => dns_cgroup = true,
            "--dns-port" => {
                dns_port = args.next().ok_or("--dns-port requires a number")?.parse()?;
            }
            "--dns-max-age-ms" => {
                dns_max_age_ms = args
                    .next()
                    .ok_or("--dns-max-age-ms requires a number")?
                    .parse()?;
            }
            "--max-pending-dns" => {
                dns_max_pending = args
                    .next()
                    .ok_or("--max-pending-dns requires a number")?
                    .parse()?;
            }
            "--tcp-sample-ppm" => {
                tcp_sample_ppm = args
                    .next()
                    .ok_or("--tcp-sample-ppm requires a number")?
                    .parse()?;
            }
            "--max-pending-connections" => {
                tcp_max_pending = args
                    .next()
                    .ok_or("--max-pending-connections requires a number")?
                    .parse()?;
            }
            "--ring-bytes" => {
                ring_bytes = args
                    .next()
                    .ok_or("--ring-bytes requires a number")?
                    .parse()?
            }
            "--max-events" => {
                max_events = args
                    .next()
                    .ok_or("--max-events requires a number")?
                    .parse()?
            }
            "--off-cpu-sample-ppm" => {
                sample_ppm = args
                    .next()
                    .ok_or("--off-cpu-sample-ppm requires a number")?
                    .parse()?
            }
            "--max-pending-threads" => {
                max_pending = args
                    .next()
                    .ok_or("--max-pending-threads requires a number")?
                    .parse()?
            }
            "--kernel-stacks" => kernel_stacks = true,
            "--pprof" => pprof = true,
            "--socket-activated" => socket_activated = true,
            "--notify-ready" => notify_ready = true,
            "--max-rows" => {
                max_rows = args.next().ok_or("--max-rows requires a number")?.parse()?
            }
            "--stack-entries" => {
                stack_entries = args
                    .next()
                    .ok_or("--stack-entries requires a number")?
                    .parse()?
            }
            _ => return Err("unknown argument; use --help".into()),
        }
    }
    let pid = pid
        .filter(|pid| *pid > 0)
        .ok_or("a positive --pid is required")?;
    if !(1..=1000).contains(&frequency) || !(1..=300).contains(&duration) {
        return Err("frequency requires 1..1000 Hz and duration 1..300 seconds".into());
    }
    if !(1..=4096).contains(&max_rows) || !(64..=8192).contains(&stack_entries) {
        return Err("map budgets require 1..4096 count rows and 64..8192 stack entries".into());
    }
    if off_cpu {
        if seen.contains("--frequency")
            || !(1..=1_000_000).contains(&sample_ppm)
            || !(1..=4096).contains(&max_pending)
        {
            return Err(
                "off-CPU capture takes 1..1000000 sampling ppm and 1..4096 pending threads".into(),
            );
        }
    } else if seen.contains("--off-cpu-sample-ppm") || seen.contains("--max-pending-threads") {
        return Err("off-CPU sampling and pending budgets require --off-cpu".into());
    }
    if [off_cpu, process_events, tcp_connect, network_io, dns_events]
        .into_iter()
        .filter(|mode| *mode)
        .count()
        > 1
    {
        return Err("select only one profiler mode".into());
    }
    if (process_events || tcp_connect || network_io || dns_events)
        && [
            "--frequency",
            "--kernel-stacks",
            "--max-rows",
            "--stack-entries",
        ]
        .into_iter()
        .any(|arg| seen.contains(arg))
    {
        return Err("event and network capture do not accept stack or frequency options".into());
    }
    if pprof && (process_events || tcp_connect || network_io || dns_events) {
        return Err("--pprof requires CPU or off-CPU stack capture".into());
    }
    let event_mode = process_events || tcp_connect || network_io || dns_events;
    if socket_activated && (expected_start_ticks.is_none() || (!pprof && !event_mode)) {
        return Err(
            "--socket-activated requires --expect-start-ticks and a supported output mode".into(),
        );
    }
    if socket_activated && (process_events || tcp_connect || dns_events) {
        if !seen.contains("--max-events") {
            max_events = artemis_protocol::MAX_EBPF_CAPTURE_ROWS;
        }
        if max_events > artemis_protocol::MAX_EBPF_CAPTURE_ROWS {
            return Err(
                "socket event capture requires --max-events within the agent frame limit".into(),
            );
        }
    }
    let stdin = std::io::stdin();
    let peer = socket_activated
        .then(|| activated_peer(stdin.as_fd()))
        .transpose()?;
    if process_events || tcp_connect || dns_events {
        if !(16_384..=4_194_304).contains(&ring_bytes)
            || !ring_bytes.is_power_of_two()
            || !(1..=65_536).contains(&max_events)
        {
            return Err("ring capture requires a power-of-two ring size of 16 KiB..4 MiB and 1..65536 events".into());
        }
    } else if seen.contains("--ring-bytes") || seen.contains("--max-events") {
        return Err("ring budgets require --process-events, --tcp-connect or --dns".into());
    }
    if process_cgroup && !process_events {
        return Err("--process-cgroup requires --process-events".into());
    }
    if network_cgroup && !network_io {
        return Err("--network-cgroup requires --network-io".into());
    }
    if dns_events {
        if dns_port == 0
            || !(1..=60_000).contains(&dns_max_age_ms)
            || !(1..=4096).contains(&dns_max_pending)
        {
            return Err("DNS capture requires a positive port, 1..60000 ms response age and 1..4096 pending queries".into());
        }
    } else if [
        "--dns-cgroup",
        "--dns-port",
        "--dns-max-age-ms",
        "--max-pending-dns",
    ]
    .into_iter()
    .any(|arg| seen.contains(arg))
    {
        return Err("DNS cgroup, port, age and pending budgets require --dns".into());
    }
    if tcp_connect {
        if !(1..=1_000_000).contains(&tcp_sample_ppm) || !(1..=4096).contains(&tcp_max_pending) {
            return Err(
                "TCP capture takes 1..1000000 sampling ppm and 1..4096 pending connections".into(),
            );
        }
    } else if tcp_cgroup
        || seen.contains("--tcp-sample-ppm")
        || seen.contains("--max-pending-connections")
    {
        return Err("TCP cgroup, sampling and pending budgets require --tcp-connect".into());
    }
    let object = object.unwrap_or_else(|| {
        PathBuf::from(if process_events {
            "/usr/lib/artemis/process.bpf.o"
        } else if tcp_connect {
            "/usr/lib/artemis/tcp.bpf.o"
        } else if network_io {
            "/usr/lib/artemis/network-io.bpf.o"
        } else if dns_events {
            "/usr/lib/artemis/dns.bpf.o"
        } else if off_cpu {
            "/usr/lib/artemis/offcpu.bpf.o"
        } else {
            "/usr/lib/artemis/cpu.bpf.o"
        })
    });
    let cancelled = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(signal, Arc::clone(&cancelled))?;
    }
    check_capture_active(&cancelled, peer)?;
    let pidfd = pidfd_open(
        Pid::from_raw(pid).ok_or("invalid target PID")?,
        PidfdFlags::empty(),
    )?;
    let process = PathBuf::from(format!("/proc/{pid}"));
    if !artemis_profiler::zero_time_namespace(&text("/proc/self/timens_offsets")?) {
        return Err("nonzero or unavailable time namespace offsets are unsupported".into());
    }
    let stat = text(process.join("stat"))?;
    let start_ticks = artemis_profiler::start_ticks(&stat)?;
    if expected_start_ticks.is_some_and(|expected| start_ticks != expected) {
        return Err("target start ticks differ from the configured process identity".into());
    }
    let status = text(process.join("status"))?;
    let namespace_tgid = status
        .lines()
        .find_map(|line| line.strip_prefix("NStgid:"))
        .and_then(|value| value.split_whitespace().next_back())
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or("missing target PID namespace identity")?;
    let namespace = File::open(process.join("ns/pid"))?;
    let ns = namespace.metadata()?;
    let config = [
        u64::from(namespace_tgid),
        ns.dev(),
        ns.ino(),
        u64::from(kernel_stacks),
    ];
    let cgroup = text(process.join("cgroup"))?;
    if expected_cgroup.as_deref().is_some_and(|expected| {
        !cgroup
            .lines()
            .any(|line| line.strip_prefix("0::") == Some(expected))
    }) {
        return Err("target is outside the configured cgroup v2 path".into());
    }
    let mut kernel = preflight()?;
    if kernel["cap_bpf"] != true || kernel["cap_perfmon"] != true {
        return Err("capture requires CAP_BPF and CAP_PERFMON; kernel policy is unchanged".into());
    }
    if rustix::process::getuid().is_root()
        && capability_bits()? & ((1 << 6) | (1 << 7)) != ((1 << 6) | (1 << 7))
    {
        return Err("root bootstrap requires CAP_SETGID and CAP_SETUID to drop privileges".into());
    }
    if off_cpu {
        return offcpu::capture(offcpu::Capture {
            pid,
            process: &process,
            pidfd: &pidfd,
            start_ticks,
            cgroup: &cgroup,
            config,
            kernel,
            object: &object,
            max_rows,
            stack_entries,
            max_pending,
            sample_ppm,
            duration,
            run_start,
            cancelled: &cancelled,
            notify_ready,
            pprof,
            peer,
        });
    }
    if process_events {
        return process_events::capture(process_events::Capture {
            pid,
            process: &process,
            pidfd: &pidfd,
            start_ticks,
            cgroup: &cgroup,
            identity: [u64::from(namespace_tgid), ns.dev(), ns.ino()],
            kernel,
            object: &object,
            cgroup_scope: process_cgroup,
            ring_bytes,
            max_events,
            duration,
            run_start,
            cancelled: &cancelled,
            notify_ready,
            peer,
        });
    }
    if tcp_connect {
        return tcp::capture(tcp::Capture {
            pid,
            process: &process,
            pidfd: &pidfd,
            start_ticks,
            cgroup: &cgroup,
            identity: [u64::from(namespace_tgid), ns.dev(), ns.ino()],
            kernel,
            object: &object,
            cgroup_scope: tcp_cgroup,
            ring_bytes,
            max_events,
            max_pending: tcp_max_pending,
            sample_ppm: tcp_sample_ppm,
            duration,
            run_start,
            cancelled: &cancelled,
            notify_ready,
            peer,
        });
    }
    if network_io {
        return network_io::capture(network_io::Capture {
            pid,
            process: &process,
            pidfd: &pidfd,
            start_ticks,
            cgroup: &cgroup,
            identity: [u64::from(namespace_tgid), ns.dev(), ns.ino()],
            kernel,
            object: &object,
            cgroup_scope: network_cgroup,
            duration,
            run_start,
            cancelled: &cancelled,
            notify_ready,
            peer,
        });
    }
    if dns_events {
        return dns::capture(dns::Capture {
            pid,
            process: &process,
            pidfd: &pidfd,
            start_ticks,
            cgroup: &cgroup,
            identity: [u64::from(namespace_tgid), ns.dev(), ns.ino()],
            kernel,
            object: &object,
            cgroup_scope: dns_cgroup,
            ring_bytes,
            max_events,
            max_pending: dns_max_pending,
            port: dns_port,
            max_age_ms: dns_max_age_ms,
            duration,
            run_start,
            cancelled: &cancelled,
            notify_ready,
            peer,
        });
    }
    let mut bpf = EbpfLoader::new()
        .map_max_entries("COUNTS", max_rows)
        .map_max_entries("STACKS", stack_entries)
        .load(&small_file(object, 1_048_576)?)?;
    Array::<_, [u64; 4]>::try_from(bpf.map_mut("SETTINGS").ok_or("missing SETTINGS map")?)?
        .set(0, &config, 0)?;
    let cpus = online_cpus().map_err(|(_, error)| error)?;
    if cpus.is_empty() || cpus.len() > 256 {
        return Err("online CPU count exceeds 1..256 budget".into());
    }
    let program: &mut PerfEvent = bpf
        .program_mut("sample_cpu")
        .ok_or("missing sample_cpu program")?
        .try_into()?;
    program.load()?;
    if cancelled.load(Ordering::Acquire) {
        return Err("capture cancelled; capture discarded".into());
    }
    if !alive(&pidfd)? {
        return Err("target exited before attach; capture discarded".into());
    }
    let mut profile = pprof
        .then(|| stack_profile::Builder::new(stack_profile::Kind::Cpu { frequency }, &process))
        .transpose()?;
    let started = Instant::now();
    let mut links = Vec::new();
    for cpu in &cpus {
        links.push(program.attach(
            PerfEventConfig::Software(SoftwareEvent::CpuClock),
            PerfEventScope::AllProcessesOneCpu { cpu: *cpu },
            SamplePolicy::Frequency(frequency),
            false,
        )?);
    }
    drop_capture_privileges()?;
    kernel["load_attach_tested"] = json!(true);
    kernel["preflight_only"] = json!(false);
    if notify_ready {
        capture_ready(run_start)?;
    }
    wait_capture(&pidfd, &cancelled, started, duration, peer)?;
    for link in links {
        program.detach(link)?;
    }
    let elapsed = started.elapsed().as_nanos();
    check_capture_active(&cancelled, peer)?;
    if !alive(&pidfd)?
        || artemis_profiler::start_ticks(&text(process.join("stat"))?)? != start_ticks
    {
        return Err("target identity changed; capture discarded".into());
    }
    if let Some(profile) = &mut profile {
        profile.resolve_mappings();
    }
    let counts =
        HashMap::<_, [u8; 40], u64>::try_from(bpf.map("COUNTS").ok_or("missing COUNTS map")?)?;
    let stacks = StackTraceMap::try_from(bpf.map("STACKS").ok_or("missing STACKS map")?)?;
    let stats = Array::<_, u64>::try_from(bpf.map("STATS").ok_or("missing STATS map")?)?;
    let mut rows = Vec::new();
    let mut total = 0u64;
    for (index, entry) in counts.iter().take(max_rows as usize + 1).enumerate() {
        if index >= max_rows as usize {
            return Err("aggregation row budget exceeded".into());
        }
        let (key, count) = entry?;
        let number =
            |offset| u32::from_ne_bytes(key[offset..offset + 4].try_into().expect("fixed key ABI"));
        if number(8) != namespace_tgid {
            return Err("kernel target mismatch; capture discarded".into());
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
        let comm = &key[24..];
        let comm = &comm[..comm
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(comm.len())];
        total = total.checked_add(count).ok_or("sample count overflow")?;
        let name = String::from_utf8_lossy(comm);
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
                None,
            )?;
        } else {
            rows.push(json!({"host_tgid":number(0),"host_tid":number(4),"namespace_tgid":number(8),"namespace_tid":number(12),"comm":name,"samples":count,"user_stack_id":number(16) as i32,"kernel_stack_id":number(20) as i32,"user_frames":user,"kernel_frames":kernel}));
        }
    }
    let counters: Vec<_> = (0..7)
        .map(|index| stats.get(&index, 0))
        .collect::<Result<_, _>>()?;
    if counters[1] != total + counters[5] {
        return Err("kernel sample accounting mismatch".into());
    }
    let incomplete = counters[3..=5].iter().any(|count| *count > 0);
    if let Some(profile) = profile {
        return profile.finish(elapsed, incomplete, &cancelled, peer);
    }
    let (cpu_ns, peak_rss) = process_usage()?;
    let output = serde_json::to_vec(
        &json!({"schema_version":1,"kind":"ebpf_cpu_diagnostic","pid":pid,"namespace_tgid":namespace_tgid,"namespace_dev":ns.dev(),"namespace_ino":ns.ino(),"process_start_ticks":start_ticks,"clock_ticks_per_second":rustix::param::clock_ticks_per_second(),"cgroup":cgroup,"requested_frequency_hz":frequency,"elapsed_ns":elapsed,"online_cpus":cpus,"kernel":kernel,"collector_uid":rustix::process::getuid().as_raw(),"collector_gid":rustix::process::getgid().as_raw(),"collector_cap_eff":capability_bits()?,"process_cpu_ns_before_output":cpu_ns,"process_peak_rss_bytes_before_output":peak_rss,"sampled_events":total,"map_limits":{"count_rows":max_rows,"stack_entries":stack_entries},"incomplete":incomplete,"counters":{"interrupts":counters[0],"matched":counters[1],"user_stack_failures":counters[3],"kernel_stack_failures":counters[4],"aggregation_drops":counters[5],"namespace_misses":counters[6]},"rows":rows,"symbolized":false}),
    )?;
    if output.len() > 33_554_432 {
        return Err("diagnostic output exceeds 32 MiB budget".into());
    }
    if cancelled.load(Ordering::Acquire) {
        return Err("capture cancelled; capture discarded".into());
    }
    println!("{}", String::from_utf8(output)?);
    Ok(())
}
