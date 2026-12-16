//! Threat detection on the agent's own process events: a fixed rule set run
//! on every exec in a pod, and a per-workload baseline of the binaries it
//! runs, learned for a while before "new binary" rules speak.
//!
//! A signal is counted in `artemis_threat_signals_total{namespace, workload,
//! rule, severity}` and, once per workload, rule and binary in ten minutes,
//! written as a log line (`source="artemis-threat"`) for the Security page's
//! signal list. Only binaries' paths leave the agent, never arguments: a
//! command line can hold a password.
//!
//! The baseline stays bounded (0.20.5): a CronJob's runs are one workload,
//! the CronJob (`cronjob_of`); a workload that ran nothing for two weeks is
//! forgotten; a node keeps at most `MAX_WORKLOADS` workloads (the one seen
//! longest ago goes first) and `MAX_TOTAL_BINARIES` binaries in all. Both
//! kinds of eviction are counted in `artemis_threat_baseline_evicted_total`.

use crate::labels;
use crate::model::Out;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};

pub struct Rule {
    pub id: &'static str,
    pub title: &'static str,
    pub severity: &'static str,
    /// Waits for the workload's baseline: what is normal for one app is a
    /// signal in another.
    pub baselined: bool,
}

/// Ids are stable: Artemis Insight keys exceptions on them.
pub const RULES: &[Rule] = &[
    Rule {
        id: "TD-001",
        title: "Interactive shell in a container",
        severity: "high",
        baselined: false,
    },
    Rule {
        id: "TD-002",
        title: "Shell started by an application",
        severity: "medium",
        baselined: true,
    },
    Rule {
        id: "TD-003",
        title: "Program run from a temporary directory",
        severity: "high",
        baselined: false,
    },
    Rule {
        id: "TD-004",
        title: "Network tool run in a container",
        severity: "medium",
        baselined: true,
    },
    Rule {
        id: "TD-005",
        title: "Package manager run in a container",
        severity: "medium",
        baselined: true,
    },
    Rule {
        id: "TD-006",
        title: "New program in a workload",
        severity: "low",
        baselined: true,
    },
    Rule {
        id: "TD-007",
        title: "Program run from memory",
        severity: "high",
        baselined: true,
    },
    Rule {
        id: "TD-008",
        title: "Known crypto-miner",
        severity: "critical",
        baselined: false,
    },
    Rule {
        id: "TD-009",
        title: "Cluster tool run in a container",
        severity: "medium",
        baselined: true,
    },
];

pub fn rule(id: &str) -> Option<&'static Rule> {
    RULES.iter().find(|r| r.id == id)
}

const SHELLS: &[&str] = &[
    "sh", "bash", "dash", "ash", "zsh", "ksh", "csh", "tcsh", "fish",
];
/// What starts a container's processes: a shell they start is the container
/// starting or `kubectl exec`, not the application.
const LAUNCHERS: &[&str] = &[
    "runc",
    "crun",
    "conmon",
    "containerd-shim",
    "containerd-shim-runc-v2",
    "tini",
    "dumb-init",
    "su-exec",
    "gosu",
    "env",
    "s6-svscan",
    "supervisord",
    "busybox",
    "timeout",
    "nice",
    "nohup",
    "sudo",
    "su",
    "setpriv",
    "catatonit",
];
const NETWORK_TOOLS: &[&str] = &[
    "curl", "wget", "nc", "ncat", "netcat", "socat", "nmap", "telnet", "tcpdump", "ssh", "scp",
];
const PACKAGE_MANAGERS: &[&str] = &[
    "apt", "apt-get", "dpkg", "yum", "dnf", "rpm", "apk", "zypper", "microdnf",
];
const MINERS: &[&str] = &[
    "xmrig",
    "xmr-stak",
    "minerd",
    "cpuminer",
    "ethminer",
    "t-rex",
    "nbminer",
    "lolminer",
    "nanominer",
    "cgminer",
    "bfgminer",
];
const CLUSTER_TOOLS: &[&str] = &["kubectl", "helm", "crictl", "ctr", "docker", "nerdctl"];
const TEMP_DIRS: &[&str] = &["/tmp/", "/var/tmp/", "/dev/shm/", "/run/user/"];

/// Whether the rules read the command line of this binary (by base name).
pub fn needs_args(name: &str) -> bool {
    SHELLS.contains(&name)
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The CronJob a Job's name says started it. The CronJob controller names
/// each run `<cronjob>-<scheduled time in minutes>` (8 digits until the
/// year 2160), and Tetragon reads a workload's name the same way. With each
/// run its own workload, a CronJob was always learning and the baseline grew
/// by one entry per run.
pub fn cronjob_of(job: &str) -> Option<&str> {
    let (cronjob, minutes) = job.rsplit_once('-')?;
    (!cronjob.is_empty() && minutes.len() >= 8 && minutes.bytes().all(|b| b.is_ascii_digit()))
        .then_some(cronjob)
}

/// One exec in a pod, as the rules see it.
pub struct Exec<'a> {
    pub namespace: &'a str,
    pub workload: &'a str,
    pub pod: &'a str,
    pub binary: &'a str,
    /// The binary the process ran before this exec (its parent's after a fork).
    pub parent: &'a str,
    /// The command line's words after the binary, when still readable.
    pub args: Option<Vec<String>>,
}

/// The rules an exec matches, before the baseline decides on the baselined ones.
pub fn matches(e: &Exec) -> Vec<&'static str> {
    let name = base(e.binary);
    let parent = base(e.parent);
    let mut out = Vec::new();
    let shell = SHELLS.contains(&name);
    let launched = e.parent.is_empty()
        || LAUNCHERS
            .iter()
            .any(|l| parent == *l || parent.starts_with("containerd-shim"));
    if shell {
        // `kubectl exec -it … sh`: a bare shell from the runtime. A script or
        // `sh -c` is a container starting.
        let bare = e
            .args
            .as_ref()
            .is_some_and(|a| a.iter().all(|w| w.starts_with('-') && !w.starts_with("-c")));
        if launched && bare {
            out.push("TD-001");
        } else if !launched && !SHELLS.contains(&parent) {
            out.push("TD-002");
        }
    }
    if TEMP_DIRS.iter().any(|d| e.binary.starts_with(d)) {
        out.push("TD-003");
    }
    if NETWORK_TOOLS.contains(&name) {
        out.push("TD-004");
    }
    if PACKAGE_MANAGERS.contains(&name) {
        out.push("TD-005");
    }
    if (e.binary.starts_with("/proc/") && e.binary.contains("/fd/"))
        || e.binary.starts_with("memfd:")
        || e.binary.contains("(deleted)")
    {
        // runc re-executes itself from a memory file while it sets up a container.
        if !LAUNCHERS.contains(&parent) {
            out.push("TD-007");
        }
    }
    if MINERS.contains(&name.to_ascii_lowercase().as_str()) {
        out.push("TD-008");
    }
    if CLUSTER_TOOLS.contains(&name) {
        out.push("TD-009");
    }
    out
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Default)]
struct Learned {
    first_seen: f64,
    /// When the workload last ran something. A file written before 0.20.5
    /// has none: it reads as 0 and is set to the time the file is loaded.
    #[serde(default)]
    last_seen: f64,
    binaries: BTreeSet<String>,
}

/// Binaries one workload is allowed before "new" stops meaning anything.
const MAX_BINARIES: usize = 512;
/// Binaries the whole baseline holds; past it nothing more is learned.
const MAX_TOTAL_BINARIES: usize = 65_536;
/// A workload that ran nothing for this long is forgotten (its pods are gone).
pub const FORGET_S: f64 = 14.0 * 86_400.0;
/// Workloads one node keeps; past it the one seen longest ago is evicted.
pub const MAX_WORKLOADS: usize = 4096;
/// The same workload, rule and binary writes one line per this many seconds.
const REPEAT_S: f64 = 600.0;
/// Workload, rule and binary keys kept for that repeat check.
const MAX_LINE_KEYS: usize = 20_000;
/// Lines waiting for the logs thread.
const MAX_PENDING: usize = 2000;
/// A workload's `last_seen` alone makes the file worth writing once an hour:
/// forgetting goes by weeks.
const SEEN_WRITE_S: f64 = 3600.0;

pub struct Signal {
    pub rule: &'static str,
    pub severity: &'static str,
    pub namespace: String,
    pub workload: String,
    pub pod: String,
    pub binary: String,
    pub parent: String,
}

impl Signal {
    pub fn line(&self) -> String {
        format!(
            "event=threat rule={} severity={} binary={} parent={} namespace={} workload={} pod={}",
            self.rule,
            self.severity,
            self.binary,
            if self.parent.is_empty() {
                "-"
            } else {
                &self.parent
            },
            self.namespace,
            self.workload,
            self.pod
        )
    }
}

pub struct Detector {
    learn_s: f64,
    forget_s: f64,
    max_workloads: usize,
    baseline: HashMap<(String, String), Learned>,
    /// Binaries in the whole baseline.
    binaries: usize,
    counts: BTreeMap<(String, String, &'static str), u64>,
    last_line: HashMap<(String, String, &'static str, String), f64>,
    lines_pruned_at: f64,
    pending: VecDeque<Signal>,
    pub dropped: u64,
    evicted_idle: u64,
    evicted_full: u64,
    path: Option<PathBuf>,
    dirty: bool,
    saved_at: f64,
}

impl Detector {
    pub fn new(learn_s: f64) -> Detector {
        Detector {
            learn_s,
            forget_s: FORGET_S,
            max_workloads: MAX_WORKLOADS,
            baseline: HashMap::new(),
            binaries: 0,
            counts: BTreeMap::new(),
            last_line: HashMap::new(),
            lines_pruned_at: 0.0,
            pending: VecDeque::new(),
            dropped: 0,
            evicted_idle: 0,
            evicted_full: 0,
            path: None,
            dirty: false,
            saved_at: 0.0,
        }
    }

    /// Bounds other than `FORGET_S` and `MAX_WORKLOADS`
    /// (`ARTEMIS_THREAT_FORGET_DAYS`, `ARTEMIS_THREAT_MAX_WORKLOADS`).
    pub fn limits(&mut self, forget_s: f64, max_workloads: usize) {
        self.forget_s = forget_s;
        self.max_workloads = max_workloads.max(1);
    }

    /// Keeps the baseline in `path` across restarts. A file from before
    /// 0.20.5 names every CronJob run on its own: the runs are merged into
    /// their CronJob, which keeps what they learned and the earliest
    /// `first_seen`, so a CronJob that ran for a week is watched at once.
    pub fn persist(&mut self, path: &Path, now: f64) {
        self.path = Some(path.to_path_buf());
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let Ok(entries) = serde_json::from_slice::<Vec<(String, String, Learned)>>(&bytes) else {
            return;
        };
        let read = entries.len();
        // Written back at once, or every restart would read "now" again and
        // a workload that never returns would never be forgotten.
        let mut unseen = false;
        for (namespace, workload, mut l) in entries {
            if l.last_seen <= 0.0 {
                l.last_seen = now;
                unseen = true;
            }
            let workload = cronjob_of(&workload)
                .map(str::to_string)
                .unwrap_or(workload);
            match self.baseline.entry((namespace, workload)) {
                Entry::Vacant(v) => {
                    v.insert(l);
                }
                Entry::Occupied(mut o) => {
                    let have = o.get_mut();
                    have.first_seen = have.first_seen.min(l.first_seen);
                    have.last_seen = have.last_seen.max(l.last_seen);
                    for b in l.binaries {
                        if have.binaries.len() >= MAX_BINARIES {
                            break;
                        }
                        have.binaries.insert(b);
                    }
                }
            }
        }
        self.shrink(self.max_workloads);
        self.binaries = self.baseline.values().map(|l| l.binaries.len()).sum();
        self.dirty = unseen || self.baseline.len() != read;
    }

    /// Forgets what is due, then writes the baseline when it changed: at most
    /// every five minutes.
    pub fn save_due(&mut self, now: f64) {
        if now - self.saved_at >= 300.0 {
            self.prune(now);
            self.save();
            self.saved_at = now;
        }
    }

    /// Forgets the workloads that ran nothing for `forget_s`, and the repeat
    /// keys older than ten minutes.
    pub fn prune(&mut self, now: f64) {
        let idle: Vec<(String, String)> = self
            .baseline
            .iter()
            .filter(|(_, l)| now - l.last_seen >= self.forget_s)
            .map(|(k, _)| k.clone())
            .collect();
        for key in &idle {
            self.remove(key);
        }
        self.evicted_idle += idle.len() as u64;
        self.last_line.retain(|_, at| now - *at < REPEAT_S);
        self.lines_pruned_at = now;
    }

    /// Drops a workload with its signal counts: a counter that stops is
    /// stale to the store, and one that comes back starts again from zero.
    fn remove(&mut self, key: &(String, String)) {
        let Some(l) = self.baseline.remove(key) else {
            return;
        };
        self.binaries = self.binaries.saturating_sub(l.binaries.len());
        let mut count = (key.0.clone(), key.1.clone(), "");
        for r in RULES {
            count.2 = r.id;
            self.counts.remove(&count);
        }
        self.dirty = true;
    }

    /// Evicts the workloads seen longest ago until `keep` are left.
    fn shrink(&mut self, keep: usize) {
        if self.baseline.len() <= keep {
            return;
        }
        let mut by_age: Vec<(f64, (String, String))> = self
            .baseline
            .iter()
            .map(|(k, l)| (l.last_seen, k.clone()))
            .collect();
        by_age.sort_by(|a, b| a.0.total_cmp(&b.0));
        let excess = by_age.len() - keep;
        for (_, key) in by_age.into_iter().take(excess) {
            self.remove(&key);
            self.evicted_full += 1;
        }
    }

    pub fn save(&mut self) {
        let (Some(path), true) = (&self.path, self.dirty) else {
            return;
        };
        let entries: Vec<(&String, &String, &Learned)> =
            self.baseline.iter().map(|((n, w), l)| (n, w, l)).collect();
        if let Ok(bytes) = serde_json::to_vec(&entries) {
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, path).is_ok() {
                self.dirty = false;
            }
        }
    }

    /// Runs the rules on one exec at `now` (seconds).
    pub fn exec(&mut self, e: &Exec, now: f64) {
        if e.workload.is_empty() {
            return;
        }
        let key = (e.namespace.to_string(), e.workload.to_string());
        let fresh = !self.baseline.contains_key(&key);
        if fresh && self.baseline.len() >= self.max_workloads {
            // The one seen longest ago: a scan, but only for a workload new
            // to a full node.
            let oldest = self
                .baseline
                .iter()
                .min_by(|a, b| a.1.last_seen.total_cmp(&b.1.last_seen))
                .map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                self.remove(&oldest);
                self.evicted_full += 1;
            }
        }
        let learned = self.baseline.entry(key.clone()).or_insert_with(|| Learned {
            first_seen: now,
            last_seen: now,
            binaries: BTreeSet::new(),
        });
        if fresh || now - learned.last_seen >= SEEN_WRITE_S {
            self.dirty = true;
        }
        learned.last_seen = now;
        let learning = now - learned.first_seen < self.learn_s;
        let known = learned.binaries.contains(e.binary);
        if !known && learned.binaries.len() < MAX_BINARIES && self.binaries < MAX_TOTAL_BINARIES {
            learned.binaries.insert(e.binary.to_string());
            self.binaries += 1;
            self.dirty = true;
        }
        let mut fired = matches(e);
        if !learning && !known && fired.is_empty() {
            fired.push("TD-006");
        }
        for id in fired {
            let Some(r) = rule(id) else { continue };
            // A baselined rule is quiet while learning and for a binary the
            // workload already ran.
            if r.baselined && (learning || known) {
                continue;
            }
            *self
                .counts
                .entry((key.0.clone(), key.1.clone(), r.id))
                .or_default() += 1;
            let line_key = (key.0.clone(), key.1.clone(), r.id, e.binary.to_string());
            match self.last_line.get(&line_key) {
                Some(at) if now - at < REPEAT_S => continue,
                None if self.last_line.len() >= MAX_LINE_KEYS => {
                    // Full: forget keys older than ten minutes, at most once
                    // a minute; while it stays full, the line is dropped (the
                    // signal is still counted).
                    if now - self.lines_pruned_at >= 60.0 {
                        self.last_line.retain(|_, at| now - *at < REPEAT_S);
                        self.lines_pruned_at = now;
                    }
                    if self.last_line.len() >= MAX_LINE_KEYS {
                        self.dropped += 1;
                        continue;
                    }
                }
                _ => {}
            }
            self.last_line.insert(line_key, now);
            if self.pending.len() >= MAX_PENDING {
                self.dropped += 1;
                continue;
            }
            self.pending.push_back(Signal {
                rule: r.id,
                severity: r.severity,
                namespace: key.0.clone(),
                workload: key.1.clone(),
                pod: e.pod.to_string(),
                binary: e.binary.to_string(),
                parent: e.parent.to_string(),
            });
        }
    }

    pub fn drain(&mut self) -> Vec<Signal> {
        self.pending.drain(..).collect()
    }

    pub fn collect(&self, out: &mut Out, now: f64) {
        for ((namespace, workload, id), n) in &self.counts {
            let sev = rule(id).map_or("low", |r| r.severity);
            out.counter(
                "artemis_threat_signals_total",
                labels!("namespace" => namespace, "workload" => workload, "rule" => *id, "severity" => sev),
                *n as f64,
            );
        }
        let learning = self
            .baseline
            .values()
            .filter(|l| now - l.first_seen < self.learn_s)
            .count();
        out.gauge(
            "artemis_threat_workloads",
            labels!("state" => "learning"),
            learning as f64,
        );
        out.gauge(
            "artemis_threat_workloads",
            labels!("state" => "watching"),
            (self.baseline.len() - learning) as f64,
        );
        out.counter(
            "artemis_threat_lines_dropped_total",
            labels!(),
            self.dropped as f64,
        );
        // "idle": ran nothing for `forget_s`; "full": the node's cap.
        for (reason, n) in [("idle", self.evicted_idle), ("full", self.evicted_full)] {
            out.counter(
                "artemis_threat_baseline_evicted_total",
                labels!("reason" => reason),
                n as f64,
            );
        }
        for r in RULES {
            out.gauge(
                "artemis_threat_rule_info",
                labels!("rule" => r.id, "title" => r.title, "severity" => r.severity),
                1.0,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exec<'a>(binary: &'a str, parent: &'a str, args: &[&str]) -> Exec<'a> {
        Exec {
            namespace: "shop",
            workload: "web",
            pod: "web-1",
            binary,
            parent,
            args: Some(args.iter().map(|s| s.to_string()).collect()),
        }
    }

    #[test]
    fn a_bare_shell_from_the_runtime_is_interactive_but_a_script_is_not() {
        assert_eq!(
            matches(&exec("/bin/sh", "/usr/bin/runc", &[])),
            vec!["TD-001"]
        );
        assert_eq!(matches(&exec("/bin/bash", "runc", &["-i"])), vec!["TD-001"]);
        assert!(matches(&exec("/bin/sh", "/usr/bin/runc", &["-c", "nginx"])).is_empty());
        assert!(matches(&exec("/bin/sh", "/usr/bin/runc", &["/entrypoint.sh"])).is_empty());
    }

    #[test]
    fn a_shell_from_an_application_is_its_own_rule() {
        assert_eq!(
            matches(&exec("/bin/sh", "/usr/bin/java", &["-c", "id"])),
            vec!["TD-002"]
        );
        assert!(matches(&exec("/bin/sh", "/bin/bash", &["-c", "x"])).is_empty());
    }

    #[test]
    fn paths_and_names_match_their_rules() {
        assert_eq!(matches(&exec("/tmp/x", "/app/server", &[])), vec!["TD-003"]);
        assert_eq!(
            matches(&exec("/usr/bin/curl", "/bin/sh", &[])),
            vec!["TD-004"]
        );
        assert_eq!(matches(&exec("/sbin/apk", "/bin/sh", &[])), vec!["TD-005"]);
        assert_eq!(
            matches(&exec("/proc/self/fd/3", "/app/server", &[])),
            vec!["TD-007"]
        );
        assert!(matches(&exec("/proc/self/fd/6", "runc", &[])).is_empty());
        assert_eq!(
            matches(&exec("/var/tmp/xmrig", "/bin/sh", &[])),
            vec!["TD-003", "TD-008"]
        );
        assert_eq!(
            matches(&exec("/usr/local/bin/kubectl", "/bin/sh", &[])),
            vec!["TD-009"]
        );
    }

    #[test]
    fn baselined_rules_wait_for_the_learning_window_and_fire_once_per_binary() {
        let mut d = Detector::new(100.0);
        d.exec(&exec("/usr/bin/curl", "/bin/sh", &[]), 0.0);
        assert!(d.drain().is_empty(), "learning");
        d.exec(&exec("/usr/bin/wget", "/bin/sh", &[]), 200.0);
        let s = d.drain();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].rule, "TD-004");
        d.exec(&exec("/usr/bin/wget", "/bin/sh", &[]), 300.0);
        assert!(d.drain().is_empty(), "known now");
        d.exec(&exec("/usr/bin/curl", "/bin/sh", &[]), 300.0);
        assert!(d.drain().is_empty(), "learned while learning");
    }

    #[test]
    fn a_new_binary_after_learning_is_reported_and_unbaselined_rules_always_fire() {
        let mut d = Detector::new(100.0);
        d.exec(&exec("/app/server", "runc", &[]), 0.0);
        d.exec(&exec("/app/worker", "/app/server", &[]), 150.0);
        assert_eq!(
            d.drain().iter().map(|s| s.rule).collect::<Vec<_>>(),
            vec!["TD-006"]
        );
        d.exec(&exec("/tmp/x", "/app/server", &[]), 1.0);
        d.exec(&exec("/tmp/x", "/app/server", &[]), 2.0);
        let s = d.drain();
        assert_eq!(s.len(), 1, "one line per ten minutes, both counted");
        assert_eq!(s[0].rule, "TD-003");
        let mut out = Out::default();
        d.collect(&mut out, 200.0);
        let points = &out.families["artemis_threat_signals_total"].points;
        let n: f64 = points
            .iter()
            .filter(|(l, _)| l.iter().any(|(k, v)| *k == "rule" && v == "TD-003"))
            .map(|(_, v)| *v)
            .sum();
        assert_eq!(n, 2.0);
    }

    #[test]
    fn the_baseline_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!("artemis-threat-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("baseline.json");
        let mut d = Detector::new(100.0);
        d.persist(&path, 0.0);
        d.exec(&exec("/usr/bin/curl", "/bin/sh", &[]), 0.0);
        d.save();
        let mut again = Detector::new(100.0);
        again.persist(&path, 500.0);
        again.exec(&exec("/usr/bin/curl", "/bin/sh", &[]), 500.0);
        assert!(again.drain().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn in_workload<'a>(workload: &'a str, binary: &'a str) -> Exec<'a> {
        Exec {
            namespace: "shop",
            workload,
            pod: "p",
            binary,
            parent: "/app/server",
            args: None,
        }
    }

    fn counter(out: &Out, name: &str, label: (&str, &str)) -> f64 {
        out.families.get(name).map_or(0.0, |f| {
            f.points
                .iter()
                .filter(|(l, _)| l.iter().any(|(k, v)| *k == label.0 && v == label.1))
                .map(|(_, v)| *v)
                .sum()
        })
    }

    #[test]
    fn a_cronjob_run_is_named_by_its_cronjob() {
        assert_eq!(cronjob_of("report-daily-29955077"), Some("report-daily"));
        assert_eq!(cronjob_of("a-b-1765780000"), Some("a-b"));
        assert_eq!(cronjob_of("db-migrate-v2"), None);
        assert_eq!(cronjob_of("short-1234567"), None, "fewer than 8 digits");
        assert_eq!(cronjob_of("-29955077"), None);
        assert_eq!(cronjob_of("29955077"), None);
        assert_eq!(cronjob_of("x-2995507a"), None);
    }

    #[test]
    fn a_workload_idle_for_two_weeks_is_forgotten_with_its_counts() {
        let day = 86_400.0;
        let mut d = Detector::new(100.0);
        d.exec(&in_workload("old", "/tmp/x"), 0.0);
        d.exec(&in_workload("busy", "/tmp/x"), 0.0);
        d.exec(&in_workload("busy", "/tmp/x"), 10.0 * day);
        d.save_due(15.0 * day);
        let mut out = Out::default();
        d.collect(&mut out, 15.0 * day);
        assert_eq!(
            counter(&out, "artemis_threat_workloads", ("state", "watching")),
            1.0
        );
        assert_eq!(
            counter(
                &out,
                "artemis_threat_baseline_evicted_total",
                ("reason", "idle")
            ),
            1.0
        );
        assert_eq!(
            counter(
                &out,
                "artemis_threat_baseline_evicted_total",
                ("reason", "full")
            ),
            0.0
        );
        assert_eq!(
            counter(&out, "artemis_threat_signals_total", ("workload", "old")),
            0.0
        );
        assert_eq!(
            counter(&out, "artemis_threat_signals_total", ("workload", "busy")),
            2.0
        );
        // Back after it was forgotten: it learns again.
        d.exec(&in_workload("old", "/usr/bin/curl"), 15.0 * day);
        let mut out = Out::default();
        d.collect(&mut out, 15.0 * day);
        assert_eq!(
            counter(&out, "artemis_threat_workloads", ("state", "learning")),
            1.0
        );
    }

    #[test]
    fn a_full_node_evicts_the_workload_seen_longest_ago() {
        let mut d = Detector::new(100.0);
        d.limits(FORGET_S, 2);
        d.exec(&in_workload("a", "/app/a"), 0.0);
        d.exec(&in_workload("b", "/tmp/b"), 10.0);
        d.exec(&in_workload("a", "/app/a"), 20.0);
        d.exec(&in_workload("c", "/app/c"), 30.0);
        assert!(d.baseline.contains_key(&("shop".into(), "a".into())));
        assert!(
            !d.baseline.contains_key(&("shop".into(), "b".into())),
            "seen longest ago"
        );
        assert!(d.baseline.contains_key(&("shop".into(), "c".into())));
        assert_eq!(d.binaries, 2);
        let mut out = Out::default();
        d.collect(&mut out, 30.0);
        assert_eq!(
            counter(
                &out,
                "artemis_threat_baseline_evicted_total",
                ("reason", "full")
            ),
            1.0
        );
        assert_eq!(
            counter(&out, "artemis_threat_signals_total", ("workload", "b")),
            0.0
        );
    }

    #[test]
    fn the_node_learns_no_more_than_its_total_of_binaries() {
        let mut d = Detector::new(100.0);
        let names: Vec<String> = (0..MAX_TOTAL_BINARIES / MAX_BINARIES)
            .map(|w| format!("w{w}"))
            .collect();
        let binaries: Vec<String> = (0..MAX_BINARIES).map(|b| format!("/app/{b}")).collect();
        for w in &names {
            for b in &binaries {
                d.exec(&in_workload(w, b), 0.0);
            }
        }
        assert_eq!(d.binaries, MAX_TOTAL_BINARIES);
        d.exec(&in_workload("one-more", "/app/x"), 0.0);
        assert_eq!(d.binaries, MAX_TOTAL_BINARIES);
        assert!(d.baseline[&("shop".into(), "one-more".into())]
            .binaries
            .is_empty());
        // Forgetting a workload frees its share.
        d.prune(FORGET_S);
        assert_eq!((d.binaries, d.baseline.len()), (0, 0));
    }

    #[test]
    fn a_file_from_before_merges_cronjob_runs_and_keeps_what_they_learned() {
        let dir = std::env::temp_dir().join(format!("artemis-threat-old-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("baseline.json");
        // 0.20.4 and older: no last_seen, one entry per run.
        std::fs::write(
            &path,
            r#"[["shop","report-29955000",{"first_seen":100.0,"binaries":["/usr/bin/dotnet"]}],
                ["shop","report-29955005",{"first_seen":50.0,"binaries":["/pause","/usr/bin/dotnet"]}],
                ["shop","web",{"first_seen":10.0,"binaries":["/app/web"]}]]"#,
        )
        .unwrap();
        let now = 1000.0;
        let mut d = Detector::new(100.0);
        d.persist(&path, now);
        assert_eq!(d.baseline.len(), 2);
        let report = &d.baseline[&("shop".into(), "report".into())];
        assert_eq!((report.first_seen, report.last_seen), (50.0, now));
        assert_eq!(report.binaries.len(), 2);
        assert_eq!(d.binaries, 3);
        // Watched at once: a known binary is quiet, a new one is reported.
        d.exec(&in_workload("report", "/usr/bin/dotnet"), now);
        assert!(d.drain().is_empty());
        d.exec(&in_workload("report", "/usr/bin/nc"), now);
        let s = d.drain();
        assert_eq!(s.iter().map(|s| s.rule).collect::<Vec<_>>(), vec!["TD-004"]);
        // Nothing is forgotten for two weeks after the upgrade.
        d.prune(now + FORGET_S - 1.0);
        assert_eq!(d.baseline.len(), 2);
        // The merged file is written back, with last_seen.
        d.save();
        let mut again = Detector::new(100.0);
        again.persist(&path, now + 5.0);
        assert_eq!(
            again.baseline[&("shop".into(), "web".into())].last_seen,
            now
        );
        assert!(!again.dirty, "read back as written");
        // A file with nothing to merge is still written back with last_seen.
        std::fs::write(
            &path,
            r#"[["shop","web",{"first_seen":10.0,"binaries":["/app/web"]}]]"#,
        )
        .unwrap();
        let mut plain = Detector::new(100.0);
        plain.persist(&path, now);
        assert!(plain.dirty);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_over_the_cap_keeps_the_workloads_seen_last() {
        let dir = std::env::temp_dir().join(format!("artemis-threat-cap-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("baseline.json");
        std::fs::write(
            &path,
            r#"[["shop","a",{"first_seen":1.0,"last_seen":10.0,"binaries":["/a"]}],
                ["shop","b",{"first_seen":1.0,"last_seen":30.0,"binaries":["/b"]}],
                ["shop","c",{"first_seen":1.0,"last_seen":20.0,"binaries":["/c","/d"]}]]"#,
        )
        .unwrap();
        let mut d = Detector::new(100.0);
        d.limits(FORGET_S, 2);
        d.persist(&path, 40.0);
        let mut kept: Vec<&str> = d.baseline.keys().map(|(_, w)| w.as_str()).collect();
        kept.sort_unstable();
        assert_eq!(kept, vec!["b", "c"]);
        assert_eq!((d.binaries, d.evicted_full), (3, 1));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn repeat_keys_stay_bounded() {
        let mut d = Detector::new(100.0);
        let binaries: Vec<String> = (0..=MAX_LINE_KEYS).map(|i| format!("/tmp/b{i}")).collect();
        for b in &binaries {
            d.exec(&in_workload("ci", b), 0.0);
        }
        assert_eq!(d.last_line.len(), MAX_LINE_KEYS);
        assert_eq!(d.dropped, 1 + (MAX_LINE_KEYS - MAX_PENDING) as u64);
        // Ten minutes on, the old keys go to make room.
        d.drain();
        d.exec(&in_workload("ci", "/tmp/late"), REPEAT_S + 1.0);
        assert_eq!(d.last_line.len(), 1);
        assert_eq!(d.drain().len(), 1);
        let mut out = Out::default();
        d.collect(&mut out, REPEAT_S + 1.0);
        // Every exec was counted, dropped line or not.
        assert_eq!(
            counter(&out, "artemis_threat_signals_total", ("rule", "TD-003")),
            (MAX_LINE_KEYS + 2) as f64
        );
    }

    #[test]
    fn the_line_names_no_arguments() {
        let s = Signal {
            rule: "TD-001",
            severity: "high",
            namespace: "a".into(),
            workload: "b".into(),
            pod: "c".into(),
            binary: "/bin/sh".into(),
            parent: String::new(),
        };
        assert_eq!(s.line(), "event=threat rule=TD-001 severity=high binary=/bin/sh parent=- namespace=a workload=b pod=c");
    }
}
