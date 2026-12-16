//! Live processes, as Datadog's process list shows them: per node, the
//! processes using the most CPU and the most memory, read from the host's
//! `/proc` once per cycle. Gauges with bounded cardinality: at most `top` by
//! CPU plus `top` by memory per node. Arguments are masked with the log
//! redaction rules before they become a label.

use crate::kube::Pod;
use crate::labels;
use crate::model::Out;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// USER_HZ, as in /proc/stat.
const USER_HZ: f64 = 100.0;
/// Longest command label; the rest is cut.
const MAX_COMMAND: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub pid: u32,
    pub comm: String,
    pub ticks: u64,
    pub threads: u64,
    pub start_ticks: u64,
    pub rss_pages: u64,
}

/// Parses /proc/<pid>/stat. The command name sits in parentheses and may
/// itself hold spaces and parentheses, so fields are counted from the last ')'.
pub fn parse_stat(s: &str) -> Option<Sample> {
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    let pid = s[..open].trim().parse().ok()?;
    let comm = s[open + 1..close].to_string();
    let f: Vec<&str> = s[close + 1..].split_whitespace().collect();
    let n = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok());
    Some(Sample {
        pid,
        comm,
        ticks: n(11)? + n(12)?,
        threads: n(17)?,
        start_ticks: n(19)?,
        rss_pages: n(21)?,
    })
}

/// The real UID from /proc/<pid>/status.
fn uid_of(proc_root: &Path, pid: u32) -> Option<u32> {
    let status = std::fs::read_to_string(proc_root.join(pid.to_string()).join("status")).ok()?;
    status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// UID to user name from the host's /etc/passwd.
pub fn parse_passwd(s: &str) -> HashMap<u32, String> {
    s.lines()
        .filter_map(|l| {
            let mut f = l.split(':');
            let name = f.next()?;
            let uid = f.nth(1)?.parse().ok()?;
            Some((uid, name.to_string()))
        })
        .collect()
}

/// The full command line, space-joined, masked and cut.
fn command_of(proc_root: &Path, pid: u32, rules: &[crate::logs::Rule]) -> String {
    let raw = std::fs::read(proc_root.join(pid.to_string()).join("cmdline")).unwrap_or_default();
    let joined = raw
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    let masked = crate::logs::redact(rules, &joined);
    match masked.char_indices().nth(MAX_COMMAND) {
        Some((i, _)) => format!("{}…", &masked[..i]),
        None => masked,
    }
}

/// The pids to report: the `top` busiest by CPU and the `top` largest by
/// memory, CPU first. `cpu` is per pid, in percent of one core.
pub fn select(samples: &[Sample], cpu: &HashMap<u32, f64>, top: usize) -> Vec<u32> {
    let mut by_cpu: Vec<&Sample> = samples
        .iter()
        .filter(|s| cpu.get(&s.pid).copied().unwrap_or(0.0) > 0.0)
        .collect();
    by_cpu.sort_by(|a, b| {
        cpu[&b.pid]
            .partial_cmp(&cpu[&a.pid])
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.pid.cmp(&b.pid))
    });
    let mut by_mem: Vec<&Sample> = samples.iter().filter(|s| s.rss_pages > 0).collect();
    by_mem.sort_by(|a, b| b.rss_pages.cmp(&a.rss_pages).then(a.pid.cmp(&b.pid)));
    let mut out = Vec::new();
    for s in by_cpu.iter().take(top).chain(by_mem.iter().take(top)) {
        if !out.contains(&s.pid) {
            out.push(s.pid);
        }
    }
    out
}

pub struct Processes {
    proc_root: PathBuf,
    passwd: PathBuf,
    top: usize,
    page_size: f64,
    rules: Vec<crate::logs::Rule>,
    last: HashMap<u32, u64>,
    last_at: Option<Instant>,
    users: HashMap<u32, String>,
    users_read: Option<Instant>,
}

impl Processes {
    pub fn new(host_root: &Path, proc_root: &Path, top: usize) -> Processes {
        Processes {
            proc_root: proc_root.to_path_buf(),
            passwd: host_root.join("etc/passwd"),
            top,
            // 4 KiB on every architecture the agent ships for.
            page_size: 4096.0,
            rules: crate::logs::rules(),
            last: HashMap::new(),
            last_at: None,
            users: HashMap::new(),
            users_read: None,
        }
    }

    pub fn collect(&mut self, pods: &[Pod], out: &mut Out) {
        if self.users_read.is_none_or(|t| t.elapsed().as_secs() > 600) {
            self.users = std::fs::read_to_string(&self.passwd)
                .map(|s| parse_passwd(&s))
                .unwrap_or_default();
            self.users_read = Some(Instant::now());
        }
        let boot = std::fs::read_to_string(self.proc_root.join("stat"))
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("btime "))
                    .and_then(|v| v.trim().parse::<f64>().ok())
            })
            .unwrap_or(0.0);
        let Ok(dir) = std::fs::read_dir(&self.proc_root) else {
            return;
        };
        let samples: Vec<Sample> = dir
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            .filter_map(|pid| {
                let s = std::fs::read_to_string(self.proc_root.join(pid.to_string()).join("stat"));
                parse_stat(&s.ok()?)
            })
            .collect();
        let now = Instant::now();
        let elapsed = self.last_at.map(|t| now.duration_since(t).as_secs_f64());
        let mut cpu = HashMap::new();
        if let Some(elapsed) = elapsed.filter(|e| *e > 0.0) {
            for s in &samples {
                if let Some(before) = self.last.get(&s.pid) {
                    let used = s.ticks.saturating_sub(*before) as f64 / USER_HZ;
                    cpu.insert(s.pid, used / elapsed * 100.0);
                }
            }
        }
        self.last = samples.iter().map(|s| (s.pid, s.ticks)).collect();
        self.last_at = Some(now);

        out.gauge("artemis_process_count", labels!(), samples.len() as f64);
        let by_uid: HashMap<&str, &Pod> = pods.iter().map(|p| (p.cgroup_uid.as_str(), p)).collect();
        let by_pid: HashMap<u32, &Sample> = samples.iter().map(|s| (s.pid, s)).collect();
        for pid in select(&samples, &cpu, self.top) {
            let s = by_pid[&pid];
            let user = uid_of(&self.proc_root, pid)
                .map(|u| self.users.get(&u).cloned().unwrap_or_else(|| u.to_string()))
                .unwrap_or_default();
            let (namespace, pod) = crate::flows::pod_of_process(&self.proc_root, pid, &by_uid)
                .and_then(|p| {
                    p.split_once('/')
                        .map(|(n, p)| (n.to_string(), p.to_string()))
                })
                .unwrap_or_default();
            if !crate::system::sent(&namespace) {
                continue;
            }
            let mut command = command_of(&self.proc_root, pid, &self.rules);
            if command.is_empty() {
                command = format!("[{}]", s.comm);
            }
            let l = labels!(
                "pid" => pid,
                "comm" => s.comm,
                "command" => command,
                "user" => user,
                "namespace" => namespace,
                "pod" => pod,
            );
            out.gauge(
                "artemis_process_cpu_percent",
                l.clone(),
                cpu.get(&pid).copied().unwrap_or(0.0),
            );
            out.gauge(
                "artemis_process_memory_rss_bytes",
                l.clone(),
                s.rss_pages as f64 * self.page_size,
            );
            out.gauge("artemis_process_threads", l.clone(), s.threads as f64);
            out.gauge(
                "artemis_process_start_time_seconds",
                l,
                boot + s.start_ticks as f64 / USER_HZ,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_with_spaces_and_parens_in_the_name() {
        let line = "4242 (my (odd) proc) S 1 4242 4242 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 7 0 12345 1000000 300 18446744073709551615";
        let s = parse_stat(line).unwrap();
        assert_eq!(s.pid, 4242);
        assert_eq!(s.comm, "my (odd) proc");
        assert_eq!(s.ticks, 300);
        assert_eq!(s.threads, 7);
        assert_eq!(s.start_ticks, 12345);
        assert_eq!(s.rss_pages, 300);
    }

    #[test]
    fn passwd_names_uids() {
        let users = parse_passwd(
            "root:x:0:0:root:/root:/bin/bash\nnobody:x:65534:65534::/:/sbin/nologin\n",
        );
        assert_eq!(users[&0], "root");
        assert_eq!(users[&65534], "nobody");
    }

    #[test]
    fn top_by_cpu_then_memory_without_repeats() {
        let s = |pid, rss| Sample {
            pid,
            comm: String::new(),
            ticks: 0,
            threads: 1,
            start_ticks: 0,
            rss_pages: rss,
        };
        let samples = vec![s(1, 10), s(2, 500), s(3, 20), s(4, 0)];
        let cpu = HashMap::from([(1, 90.0), (3, 5.0), (4, 0.0)]);
        assert_eq!(select(&samples, &cpu, 1), vec![1, 2]);
        assert_eq!(select(&samples, &cpu, 2), vec![1, 3, 2]);
        assert_eq!(select(&samples, &HashMap::new(), 2), vec![2, 3]);
    }

    #[test]
    fn credentials_in_arguments_are_masked() {
        let dir = std::env::temp_dir().join(format!("artemis-proc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("7")).unwrap();
        std::fs::write(
            dir.join("7/cmdline"),
            b"mysql\0--password=hunter2\0-h\0db\0",
        )
        .unwrap();
        let cmd = command_of(&dir, 7, &crate::logs::rules());
        assert!(!cmd.contains("hunter2"), "{cmd}");
        assert!(cmd.starts_with("mysql --password="));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
