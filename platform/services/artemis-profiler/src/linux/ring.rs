use std::{
    fs::File,
    io::Write,
    os::{
        fd::{BorrowedFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::{Component, Path},
    sync::atomic::AtomicBool,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use aya::maps::{Map, MapData, PerCpuArray, RingBuf};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde_json::{Map as JsonMap, Value, json};

use super::{Error, alive, check_capture_active, text};

pub(super) fn cgroup_file(source: &str) -> Result<File, Error> {
    let root = Path::new("/sys/fs/cgroup");
    if !root.join("cgroup.controllers").is_file() {
        return Err("cgroup scope requires a cgroup v2 mount".into());
    }
    let relative = source
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .ok_or("target has no cgroup v2 membership")?;
    let relative = Path::new(relative);
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("invalid cgroup path".into());
    }
    let file = File::open(root.join(relative))?;
    if !file.metadata()?.is_dir() {
        return Err("target cgroup path is not a directory".into());
    }
    Ok(file)
}

pub(super) fn scope_settings(
    identity: [u64; 3],
    group: Option<&File>,
    start_ticks: u64,
) -> Result<[u64; 6], Error> {
    let [tgid, dev, ino] = identity;
    let cgroup = match group {
        Some(file) => {
            let id = file.metadata()?.ino();
            if id == 0 {
                return Err("missing target cgroup identity".into());
            }
            id
        }
        None => 0,
    };
    let tick_hz = rustix::param::clock_ticks_per_second();
    if tick_hz == 0 || 1_000_000_000 % tick_hz != 0 {
        return Err("unsupported process start tick clock".into());
    }
    Ok([tgid, dev, ino, cgroup, start_ticks, 1_000_000_000 / tick_hz])
}

pub(super) fn wait(
    ring: &mut RingBuf<&MapData>,
    pidfd: &OwnedFd,
    cancelled: &AtomicBool,
    peer: Option<BorrowedFd<'_>>,
    deadline: Instant,
    mut drain: impl FnMut(&mut RingBuf<&MapData>, usize) -> Result<usize, Error>,
) -> Result<(), Error> {
    while Instant::now() < deadline {
        check_capture_active(cancelled, peer)?;
        if !alive(pidfd)? {
            break;
        }
        if drain(ring, 256)? < 256 {
            let mut fds = [
                PollFd::new(&*ring, PollFlags::IN),
                PollFd::new(pidfd, PollFlags::IN),
            ];
            match poll(
                &mut fds,
                Some(&Timespec {
                    tv_sec: 0,
                    tv_nsec: 20_000_000,
                }),
            ) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

pub(super) fn target_exited(
    pidfd: &OwnedFd,
    process: &Path,
    start_ticks: u64,
) -> Result<bool, Error> {
    let exited = !alive(pidfd)?;
    if !exited && artemis_profiler::start_ticks(&text(process.join("stat"))?)? != start_ticks {
        return Err("target identity changed; capture discarded".into());
    }
    Ok(exited)
}

pub(super) fn counters<const N: usize>(map: Option<&Map>) -> Result<[u64; N], Error> {
    let stats = PerCpuArray::<_, u64>::try_from(map.ok_or("missing STATS map")?)?;
    let mut counts = [0; N];
    for (index, count) in counts.iter_mut().enumerate() {
        *count = stats.get(&(index as u32), 0)?.iter().copied().sum();
    }
    Ok(counts)
}

pub(super) fn named_counts<const N: usize>(
    keys: [&str; N],
    counts: [u64; N],
) -> JsonMap<String, Value> {
    keys.into_iter()
        .zip(counts)
        .map(|(key, count)| (key.into(), json!(count)))
        .collect()
}

pub(super) fn write_output(
    mut output: Value,
    cancelled: &AtomicBool,
    peer: Option<BorrowedFd<'_>>,
) -> Result<(), Error> {
    check_capture_active(cancelled, peer)?;
    let limit = if peer.is_some() {
        let monotonic = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let monotonic_ns =
            u64::try_from(monotonic.tv_sec)? * 1_000_000_000 + u64::try_from(monotonic.tv_nsec)?;
        let unix_ns = u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())?;
        output["clock_monotonic_ns"] = json!(monotonic_ns);
        output["clock_unix_ns"] = json!(unix_ns);
        artemis_protocol::MAX_EBPF_CAPTURE_BYTES
    } else {
        33_554_433
    };
    let output = serde_json::to_vec(&output)?;
    if output.len() >= limit {
        return Err("capture output exceeds byte budget".into());
    }
    check_capture_active(cancelled, peer)?;
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&output)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}
