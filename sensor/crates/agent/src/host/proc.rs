//! Collectors that read /proc files.

use super::{read, read_f64, Host};
use crate::labels;
use crate::model::Out;
use std::collections::BTreeMap;

/// USER_HZ: /proc/stat counts in hundredths of a second on every Linux
/// architecture the agent runs on.
const USER_HZ: f64 = 100.0;
const CPU_MODES: [&str; 8] = [
    "user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal",
];

pub fn cpu(h: &Host, out: &mut Out) -> Result<(), String> {
    let stat = read(&h.proc.join("stat"))?;
    for line in stat
        .lines()
        .filter(|l| l.starts_with("cpu") && !l.starts_with("cpu "))
    {
        let mut fields = line.split_whitespace();
        let cpu = fields
            .next()
            .unwrap_or("cpu")
            .trim_start_matches("cpu")
            .to_string();
        let fields: Vec<&str> = fields.collect();
        for (mode, value) in CPU_MODES.iter().zip(fields.iter()) {
            let v: f64 = value.parse().unwrap_or(0.0);
            out.counter(
                "node_cpu_seconds_total",
                labels!("cpu" => cpu, "mode" => mode),
                v / USER_HZ,
            );
        }
        for (i, mode) in [(8, "user"), (9, "nice")] {
            if let Some(v) = fields.get(i).and_then(|v| v.parse::<f64>().ok()) {
                out.counter(
                    "node_cpu_guest_seconds_total",
                    labels!("cpu" => cpu, "mode" => mode),
                    v / USER_HZ,
                );
            }
        }
    }
    Ok(())
}

pub fn stat(h: &Host, out: &mut Out) -> Result<(), String> {
    let stat = read(&h.proc.join("stat"))?;
    for line in stat.lines() {
        let mut f = line.split_whitespace();
        let (Some(key), Some(value)) = (f.next(), f.next()) else {
            continue;
        };
        let v: f64 = value.parse().unwrap_or(0.0);
        match key {
            "btime" => out.gauge("node_boot_time_seconds", labels!(), v),
            "ctxt" => out.counter("node_context_switches_total", labels!(), v),
            "processes" => out.counter("node_forks_total", labels!(), v),
            "intr" => out.counter("node_intr_total", labels!(), v),
            "procs_running" => out.gauge("node_procs_running", labels!(), v),
            "procs_blocked" => out.gauge("node_procs_blocked", labels!(), v),
            _ => {}
        }
    }
    Ok(())
}

pub fn loadavg(h: &Host, out: &mut Out) -> Result<(), String> {
    let s = read(&h.proc.join("loadavg"))?;
    let v: Vec<f64> = s
        .split_whitespace()
        .take(3)
        .filter_map(|x| x.parse().ok())
        .collect();
    if v.len() != 3 {
        return Err("unexpected /proc/loadavg".into());
    }
    out.gauge("node_load1", labels!(), v[0]);
    out.gauge("node_load5", labels!(), v[1]);
    out.gauge("node_load15", labels!(), v[2]);
    Ok(())
}

/// /proc/meminfo with node_exporter's naming: `Active(anon)` becomes
/// `Active_anon`, kB values become `_bytes`, counts keep their name.
pub fn meminfo(h: &Host, out: &mut Out) -> Result<(), String> {
    let s = read(&h.proc.join("meminfo"))?;
    for line in s.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let Some(value) = parts.next().and_then(|v| v.parse::<f64>().ok()) else {
            continue;
        };
        let key = key.replace('(', "_").replace(')', "");
        match parts.next() {
            Some("kB") => out.gauge(
                format!("node_memory_{key}_bytes"),
                labels!(),
                value * 1024.0,
            ),
            _ => out.gauge(format!("node_memory_{key}"), labels!(), value),
        }
    }
    Ok(())
}

/// node_exporter's default vmstat fields: `^(oom_kill|pgpg|pswp|pg.*fault).*`.
fn vmstat_field(name: &str) -> bool {
    name.starts_with("oom_kill")
        || name.starts_with("pgpg")
        || name.starts_with("pswp")
        || (name.starts_with("pg") && name.contains("fault"))
}

pub fn vmstat(h: &Host, out: &mut Out) -> Result<(), String> {
    let s = read(&h.proc.join("vmstat"))?;
    for line in s.lines() {
        let mut f = line.split_whitespace();
        let (Some(k), Some(v)) = (f.next(), f.next()) else {
            continue;
        };
        if vmstat_field(k) {
            out.gauge(
                format!("node_vmstat_{k}"),
                labels!(),
                v.parse().unwrap_or(0.0),
            );
        }
    }
    Ok(())
}

pub fn filefd(h: &Host, out: &mut Out) -> Result<(), String> {
    let s = read(&h.proc.join("sys/fs/file-nr"))?;
    let v: Vec<f64> = s
        .split_whitespace()
        .filter_map(|x| x.parse().ok())
        .collect();
    if v.len() < 3 {
        return Err("unexpected file-nr".into());
    }
    out.gauge("node_filefd_allocated", labels!(), v[0]);
    out.gauge("node_filefd_maximum", labels!(), v[2]);
    Ok(())
}

pub fn entropy(h: &Host, out: &mut Out) -> Result<(), String> {
    let random = h.proc.join("sys/kernel/random");
    let avail = read_f64(&random.join("entropy_avail")).ok_or("no entropy_avail")?;
    out.gauge("node_entropy_available_bits", labels!(), avail);
    if let Some(pool) = read_f64(&random.join("poolsize")) {
        out.gauge("node_entropy_pool_size_bits", labels!(), pool);
    }
    Ok(())
}

pub fn conntrack(h: &Host, out: &mut Out) -> Result<(), String> {
    let nf = h.proc.join("sys/net/netfilter");
    let entries = read_f64(&nf.join("nf_conntrack_count")).ok_or("conntrack not loaded")?;
    out.gauge("node_nf_conntrack_entries", labels!(), entries);
    if let Some(max) = read_f64(&nf.join("nf_conntrack_max")) {
        out.gauge("node_nf_conntrack_entries_limit", labels!(), max);
    }
    super::extra::conntrack_stat(h, out);
    Ok(())
}

/// `some`/`full` totals of /proc/pressure, in seconds. A kernel without PSI
/// (RHEL 8 and 9 boot with it off) has no such directory and no series, as
/// node_exporter does.
pub fn pressure(h: &Host, out: &mut Out) -> Result<(), String> {
    if !h.proc.join("pressure").is_dir() {
        return Ok(());
    }
    for (resource, some, full) in [
        ("cpu", "node_pressure_cpu_waiting_seconds_total", None),
        (
            "io",
            "node_pressure_io_waiting_seconds_total",
            Some("node_pressure_io_stalled_seconds_total"),
        ),
        (
            "memory",
            "node_pressure_memory_waiting_seconds_total",
            Some("node_pressure_memory_stalled_seconds_total"),
        ),
    ] {
        let s = read(&h.proc.join("pressure").join(resource))?;
        for line in s.lines() {
            let total = line
                .split_whitespace()
                .find_map(|f| f.strip_prefix("total="))
                .and_then(|t| t.parse::<f64>().ok());
            let Some(total) = total else { continue };
            if line.starts_with("some") {
                out.counter(some, labels!(), total / 1e6);
            } else if let (true, Some(name)) = (line.starts_with("full"), full) {
                out.counter(name, labels!(), total / 1e6);
            }
        }
    }
    Ok(())
}

pub fn schedstat(h: &Host, out: &mut Out) -> Result<(), String> {
    let s = read(&h.proc.join("schedstat"))?;
    for line in s.lines().filter(|l| l.starts_with("cpu")) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 10 {
            continue;
        }
        let cpu = f[0].trim_start_matches("cpu");
        let n = |i: usize| f[i].parse::<f64>().unwrap_or(0.0);
        out.counter(
            "node_schedstat_running_seconds_total",
            labels!("cpu" => cpu),
            n(7) / 1e9,
        );
        out.counter(
            "node_schedstat_waiting_seconds_total",
            labels!("cpu" => cpu),
            n(8) / 1e9,
        );
        out.counter(
            "node_schedstat_timeslices_total",
            labels!("cpu" => cpu),
            n(9),
        );
    }
    Ok(())
}

/// Process and thread counts by state, from every /proc/<pid>/stat and
/// /proc/<pid>/task/<tid>/stat.
pub fn processes(h: &Host, out: &mut Out) -> Result<(), String> {
    let mut states: BTreeMap<String, f64> = BTreeMap::new();
    let mut thread_states: BTreeMap<String, f64> = BTreeMap::new();
    let (mut pids, mut threads) = (0.0, 0.0);
    let dir = std::fs::read_dir(&h.proc).map_err(|e| e.to_string())?;
    let mut buf = String::new();
    for entry in dir.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        let base = h.proc.join(pid);
        let Some((state, nthreads)) = stat_state(&base.join("stat"), &mut buf) else {
            continue;
        };
        pids += 1.0;
        threads += nthreads;
        *states.entry(state).or_default() += 1.0;
        if let Ok(tasks) = std::fs::read_dir(base.join("task")) {
            for task in tasks.flatten() {
                if let Some((s, _)) = stat_state(&task.path().join("stat"), &mut buf) {
                    *thread_states.entry(s).or_default() += 1.0;
                }
            }
        }
    }
    out.gauge("node_processes_pids", labels!(), pids);
    out.gauge("node_processes_threads", labels!(), threads);
    for (state, n) in states {
        out.gauge("node_processes_state", labels!("state" => state), n);
    }
    for (state, n) in thread_states {
        out.gauge(
            "node_processes_threads_state",
            labels!("thread_state" => state),
            n,
        );
    }
    if let Some(v) = read_f64(&h.proc.join("sys/kernel/pid_max")) {
        out.gauge("node_processes_max_processes", labels!(), v);
    }
    if let Some(v) = read_f64(&h.proc.join("sys/kernel/threads-max")) {
        out.gauge("node_processes_max_threads", labels!(), v);
    }
    Ok(())
}

/// State letter and thread count from a stat file; the command name in
/// parentheses may itself contain spaces and parentheses.
fn stat_state(path: &std::path::Path, buf: &mut String) -> Option<(String, f64)> {
    use std::io::Read;
    buf.clear();
    std::fs::File::open(path).ok()?.read_to_string(buf).ok()?;
    let rest = &buf[buf.rfind(')')? + 1..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    Some((
        f.first()?.to_string(),
        f.get(17).and_then(|v| v.parse().ok()).unwrap_or(1.0),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vmstat_keeps_node_exporter_defaults() {
        for k in ["oom_kill", "pgpgin", "pswpout", "pgfault", "pgmajfault"] {
            assert!(vmstat_field(k), "{k}");
        }
        assert!(!vmstat_field("nr_free_pages"));
    }

    #[test]
    fn stat_state_handles_parentheses_in_names() {
        let dir = std::env::temp_dir().join(format!("artemis-stat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("stat");
        std::fs::write(
            &p,
            "42 (a (b) c) S 1 42 42 0 -1 4194560 1 0 0 0 0 0 0 0 20 0 7 0 100 0 0",
        )
        .unwrap();
        let mut buf = String::new();
        assert_eq!(stat_state(&p, &mut buf), Some(("S".into(), 7.0)));
        std::fs::remove_dir_all(dir).ok();
    }
}
