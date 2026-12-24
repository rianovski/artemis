//! Runtime security without Tetragon (phase 7): process exec, fork and exit
//! from the agent's own eBPF program (`bpf/process.bpf.c`), turned into what
//! today's Tetragon gives the hub:
//!
//! - `tetragon_events_total{type}` per event, with `namespace` and `workload`
//!   on Kubernetes (Tetragon's `metrics-label-filter`) and `binary` on a VM
//!   (its default filter, where the pod labels are empty);
//! - the event lines the logs pipeline sends (`event=… binary=…`), after
//!   Tetragon's export rules: on Kubernetes nothing from the host or from
//!   `kube-system`/`cilium`, and at most 1000 events a minute;
//! - the health series the dashboards read: perf events received and lost,
//!   events the rate limit dropped, the process table's size, errors.
//!
//! As in Tetragon's process cache, a process's binary is the path its last
//! exec was given (`/bin/sh`, `/proc/self/fd/6`), a forked child takes its
//! parent's binary and pod, and processes already running when the agent
//! starts are read from /proc.

// Only the Linux build loads the probe; elsewhere the table is test-only.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use crate::kube::Pod;
use crate::labels;
use crate::model::Out;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;

/// Tetragon's `process-cache-size`.
const MAX_PROCESSES: usize = 65536;
/// Tetragon's `export-rate-limit`: events per minute.
const EXPORT_PER_MINUTE: f64 = 1000.0;
/// Lines waiting for the logs thread; more are counted as dropped.
const MAX_PENDING_LINES: usize = 20000;
/// Namespaces today's Kubernetes `export-denylist` leaves out ("" = host).
const DENIED_NAMESPACES: [&str; 3] = ["", "cilium", "kube-system"];

pub enum Event {
    Exec { tgid: u32, binary: String },
    Fork { tgid: u32, parent: u32 },
    Exit { tgid: u32 },
}

/// One exported event, as the logs pipeline writes it.
pub struct Line {
    pub event: &'static str,
    pub binary: String,
    pub namespace: String,
    pub pod: String,
}

#[derive(Clone, Default, Debug, PartialEq)]
struct PodRef {
    namespace: String,
    name: String,
    workload: String,
    cgroup_uid: String,
}

#[derive(Clone, Default)]
struct Process {
    binary: String,
    pod: Option<PodRef>,
    /// A container's exec probe (or its child): counted, not exported, as
    /// Tetragon's `health_check` export filter does.
    probe: bool,
    /// The web server that started it, directly or through a shell.
    origin: String,
}

/// Tetragon's exec-probe match: the probe command's first word is the
/// binary (or its base name, when not a path) and the rest its arguments.
/// Without the arguments (the process is gone) the binary alone decides.
fn is_exec_probe(binary: &str, args: Option<&str>, probes: &[Vec<String>]) -> bool {
    probes.iter().any(|cmd| {
        let first = &cmd[0];
        let same = if first.starts_with('/') {
            first == binary
        } else {
            binary.rsplit('/').next() == Some(first.as_str())
        };
        same && args.is_none_or(|a| a == cmd[1..].join(" "))
    })
}

/// A process's arguments after argv[0], space-joined.
fn args_of(proc_root: &Path, tgid: u32) -> Option<String> {
    let raw = std::fs::read(proc_root.join(tgid.to_string()).join("cmdline")).ok()?;
    if raw.is_empty() {
        return None;
    }
    let mut parts = raw
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned());
    parts.next();
    Some(parts.collect::<Vec<_>>().join(" "))
}

/// Tetragon's workload name: a ReplicaSet's Deployment (its name without
/// the hash), a CronJob's run (a Job named `<cronjob>-<minutes>`) its
/// CronJob, any other owner's name, else the pod's own name.
pub(crate) fn workload(pod: &Pod) -> String {
    let Some((kind, name)) = pod.owners.first() else {
        return pod.name.clone();
    };
    if kind == "ReplicaSet" {
        if let Some((base, hash)) = name.rsplit_once('-') {
            if (5..=10).contains(&hash.len())
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            {
                return base.to_string();
            }
        }
    }
    if kind == "Job" {
        if let Some(cronjob) = crate::threat::cronjob_of(name) {
            return cronjob.to_string();
        }
    }
    name.clone()
}

/// Token bucket of `EXPORT_PER_MINUTE`, full at start.
struct Limiter {
    tokens: f64,
    at: f64,
}

impl Limiter {
    fn allow(&mut self, now_s: f64) -> bool {
        let rate = EXPORT_PER_MINUTE / 60.0;
        self.tokens = (self.tokens + (now_s - self.at).max(0.0) * rate).min(EXPORT_PER_MINUTE);
        self.at = now_s;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

pub struct Table {
    vm: bool,
    processes: HashMap<u32, Process>,
    /// (type, namespace, workload, binary) → events.
    counts: BTreeMap<(&'static str, String, String, String), u64>,
    received: u64,
    lost: u64,
    rate_limited: u64,
    dropped_lines: u64,
    errors: BTreeMap<&'static str, u64>,
    limiter: Limiter,
    lines: VecDeque<Line>,
    /// Threat rules on execs in pods, or on a VM the host's; `None` when off.
    pub threat: Option<crate::threat::Detector>,
    /// The VM's name, the workload of its signals.
    pub host: String,
}

impl Table {
    pub fn new(vm: bool) -> Table {
        Table {
            vm,
            processes: HashMap::new(),
            counts: BTreeMap::new(),
            received: 0,
            lost: 0,
            rate_limited: 0,
            dropped_lines: 0,
            errors: BTreeMap::new(),
            limiter: Limiter {
                tokens: EXPORT_PER_MINUTE,
                at: now_s(),
            },
            lines: VecDeque::new(),
            threat: None,
            host: String::new(),
        }
    }

    /// The processes running now, as Tetragon's procfs walk at start.
    pub fn scan(&mut self, proc_root: &Path, pods: &[Pod]) {
        let by_uid = by_uid(pods);
        let Ok(dir) = std::fs::read_dir(proc_root) else {
            return;
        };
        for entry in dir.flatten() {
            let Some(tgid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            if self.processes.len() >= MAX_PROCESSES {
                break;
            }
            let binary = std::fs::read_link(entry.path().join("exe"))
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let pod = pod_of(proc_root, tgid, &by_uid);
            self.processes.insert(
                tgid,
                Process {
                    binary,
                    pod,
                    probe: false,
                    origin: String::new(),
                },
            );
        }
    }

    /// Processes with no pod yet (seen before the pod list was known, or
    /// forked from one) get theirs from their cgroup once pods change.
    pub fn resolve_pods(&mut self, proc_root: &Path, by_uid: &HashMap<&str, &Pod>) {
        if self.vm {
            return;
        }
        for (tgid, p) in self.processes.iter_mut() {
            if p.pod.is_none() {
                p.pod = pod_of(proc_root, *tgid, by_uid);
            }
        }
    }

    pub fn lost(&mut self, n: u64) {
        self.lost += n;
    }

    pub fn handle(&mut self, event: Event, proc_root: &Path, by_uid: &HashMap<&str, &Pod>) {
        self.received += 1;
        match event {
            Event::Fork { tgid, parent } => {
                if !self.vm {
                    // A parent seen before its pod was known: it is alive now.
                    if let Some(pp) = self.processes.get_mut(&parent) {
                        if pp.pod.is_none() {
                            pp.pod = pod_of(proc_root, parent, by_uid);
                        }
                    }
                }
                let p = match self.processes.get(&parent) {
                    Some(p) => p.clone(),
                    None => {
                        *self.errors.entry("process_parent_unknown").or_default() += 1;
                        Process {
                            binary: std::fs::read_link(
                                proc_root.join(parent.to_string()).join("exe"),
                            )
                            .map(|p| p.display().to_string())
                            .unwrap_or_default(),
                            pod: pod_of(proc_root, parent, by_uid),
                            probe: false,
                            origin: String::new(),
                        }
                    }
                };
                let p = if p.pod.is_none() && !self.vm {
                    Process {
                        pod: pod_of(proc_root, tgid, by_uid),
                        ..p
                    }
                } else {
                    p
                };
                self.insert(tgid, p);
            }
            Event::Exec { tgid, binary } => {
                // The pod as the process's cgroup says now: a container's
                // first process joins its cgroup after it was forked.
                let pod = pod_of(proc_root, tgid, by_uid)
                    .or_else(|| self.processes.get(&tgid).and_then(|p| p.pod.clone()));
                let probe = self.processes.get(&tgid).is_some_and(|p| p.probe)
                    || pod
                        .as_ref()
                        .and_then(|r| by_uid.get(r.cgroup_uid.as_str()))
                        .is_some_and(|pod| {
                            !pod.exec_probes.is_empty()
                                && is_exec_probe(
                                    &binary,
                                    args_of(proc_root, tgid).as_deref(),
                                    &pod.exec_probes,
                                )
                        });
                let (parent, origin) = self
                    .processes
                    .get(&tgid)
                    .map(|p| {
                        let origin = crate::threat::origin_of(&p.binary, &p.origin);
                        (p.binary.clone(), origin)
                    })
                    .unwrap_or_default();
                let p = Process {
                    binary,
                    pod,
                    probe,
                    origin,
                };
                let (namespace, workload, pod_name) = match &p.pod {
                    _ if self.vm => ("", self.host.as_str(), ""),
                    Some(pod) => (
                        pod.namespace.as_str(),
                        pod.workload.as_str(),
                        pod.name.as_str(),
                    ),
                    None => ("", "", ""),
                };
                if let (Some(d), false, false) =
                    (self.threat.as_mut(), p.probe, workload.is_empty())
                {
                    if self.vm
                        || !DENIED_NAMESPACES.contains(&namespace) && crate::system::sent(namespace)
                    {
                        let name = p.binary.rsplit('/').next().unwrap_or("");
                        // Arguments are read only where a rule needs them (a
                        // shell, a program that prints files).
                        let args = crate::threat::needs_args(name)
                            .then(|| args_of(proc_root, tgid))
                            .flatten()
                            .map(|a| a.split_whitespace().map(str::to_string).collect());
                        d.exec(
                            &crate::threat::Exec {
                                namespace,
                                workload,
                                pod: pod_name,
                                binary: &p.binary,
                                parent: &parent,
                                args,
                                origin: &p.origin,
                                host: self.vm,
                            },
                            now_s(),
                        );
                    }
                }
                self.record("PROCESS_EXEC", &p);
                self.insert(tgid, p);
            }
            Event::Exit { tgid } => {
                let p = match self.processes.remove(&tgid) {
                    Some(p) => p,
                    None => {
                        *self.errors.entry("process_info_missing").or_default() += 1;
                        Process::default()
                    }
                };
                self.record("PROCESS_EXIT", &p);
            }
        }
    }

    fn insert(&mut self, tgid: u32, p: Process) {
        if self.processes.len() >= MAX_PROCESSES && !self.processes.contains_key(&tgid) {
            *self.errors.entry("process_cache_full").or_default() += 1;
            return;
        }
        self.processes.insert(tgid, p);
    }

    fn record(&mut self, kind: &'static str, p: &Process) {
        let (namespace, name, workload) = p
            .pod
            .as_ref()
            .map(|r| (r.namespace.clone(), r.name.clone(), r.workload.clone()))
            .unwrap_or_default();
        if !self.vm && !crate::system::sent(&namespace) {
            return;
        }
        let key = if self.vm {
            (kind, String::new(), String::new(), p.binary.clone())
        } else {
            (kind, namespace.clone(), workload, String::new())
        };
        *self.counts.entry(key).or_default() += 1;
        if !self.vm && (p.probe || DENIED_NAMESPACES.contains(&namespace.as_str())) {
            return;
        }
        if !self.limiter.allow(now_s()) {
            self.rate_limited += 1;
            return;
        }
        if self.lines.len() >= MAX_PENDING_LINES {
            self.dropped_lines += 1;
            return;
        }
        self.lines.push_back(Line {
            event: if kind == "PROCESS_EXEC" {
                "process_exec"
            } else {
                "process_exit"
            },
            binary: p.binary.clone(),
            namespace,
            pod: name,
        });
    }

    /// A scan the network flows found (`flows::Scan`), as a signal of the pod,
    /// or on a VM of the host or its Docker container.
    pub fn scanned(&mut self, scan: &crate::flows::Scan, pods: &[Pod], proc_root: &Path) {
        let Some((owner, name)) = scan.local.split_once('/') else {
            return;
        };
        let owned = (!self.vm)
            .then(|| pods.iter().find(|p| p.namespace == owner && p.name == name))
            .flatten()
            .map(workload);
        let (namespace, workload, pod) = match &owned {
            Some(w) => (owner, w.as_str(), name),
            None if self.vm => ("", self.host.as_str(), ""),
            None => return,
        };
        if self.threat.is_none() || !self.vm && DENIED_NAMESPACES.contains(&namespace) {
            return;
        }
        let known = self.processes.get(&scan.tgid);
        let binary = known.map(|p| p.binary.clone()).unwrap_or_else(|| {
            std::fs::read_link(proc_root.join(scan.tgid.to_string()).join("exe"))
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "unknown".into())
        });
        let origin = known.map(|p| p.origin.clone()).unwrap_or_default();
        if let Some(d) = self.threat.as_mut() {
            d.scan(
                &crate::threat::Exec {
                    namespace,
                    workload,
                    pod,
                    binary: &binary,
                    parent: "",
                    args: None,
                    origin: &origin,
                    host: self.vm,
                },
                now_s(),
            );
        }
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    /// The web servers running now whose workload's data is sent.
    pub fn web_servers(&self) -> Vec<crate::threat::WebServer> {
        self.processes
            .iter()
            .filter(|(_, p)| crate::threat::serves_scripts(&p.binary))
            .filter_map(|(pid, p)| {
                let pod = p.pod.clone().unwrap_or_default();
                let sent = self.vm
                    || !DENIED_NAMESPACES.contains(&pod.namespace.as_str())
                        && crate::system::sent(&pod.namespace);
                sent.then(|| crate::threat::WebServer {
                    pid: *pid,
                    binary: p.binary.clone(),
                    namespace: if self.vm {
                        String::new()
                    } else {
                        pod.namespace
                    },
                    workload: if self.vm {
                        self.host.clone()
                    } else {
                        pod.workload
                    },
                    pod: if self.vm { String::new() } else { pod.name },
                })
            })
            .collect()
    }

    /// The exported events since the last call, oldest first.
    pub fn drain_lines(&mut self) -> Vec<Line> {
        self.lines.drain(..).collect()
    }

    /// Today's Tetragon series, under its `component` label.
    pub fn collect(&self, out: &mut Out) {
        for ((kind, namespace, workload, binary), n) in &self.counts {
            let mut l = labels!("component" => "tetragon", "type" => *kind);
            for (k, v) in [
                ("namespace", namespace),
                ("workload", workload),
                ("binary", binary),
            ] {
                if !v.is_empty() {
                    l.push((k, v.clone()));
                }
            }
            out.counter("tetragon_events_total", l, *n as f64);
        }
        if let Some(d) = &self.threat {
            d.collect(out, now_s());
        }
        let c = || labels!("component" => "tetragon");
        out.counter(
            "tetragon_observer_ringbuf_events_received_total",
            c(),
            self.received as f64,
        );
        out.counter(
            "tetragon_observer_ringbuf_events_lost_total",
            c(),
            self.lost as f64,
        );
        out.counter(
            "tetragon_export_ratelimit_events_dropped_total",
            c(),
            self.rate_limited as f64,
        );
        out.gauge(
            "tetragon_process_cache_size",
            c(),
            self.processes.len() as f64,
        );
        let mut errors = self.errors.clone();
        errors.entry("export_queue_full").or_insert(0);
        *errors.get_mut("export_queue_full").unwrap() += self.dropped_lines;
        for (error, n) in errors {
            out.counter(
                "tetragon_errors_total",
                labels!("component" => "tetragon", "error" => error),
                n as f64,
            );
        }
    }
}

pub(crate) fn now_s() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn by_uid(pods: &[Pod]) -> HashMap<&str, &Pod> {
    pods.iter().map(|p| (p.cgroup_uid.as_str(), p)).collect()
}

/// The pod a process belongs to, from its cgroup path (`…pod<uid>…`).
fn pod_of(proc_root: &Path, tgid: u32, by_uid: &HashMap<&str, &Pod>) -> Option<PodRef> {
    let cg = std::fs::read_to_string(proc_root.join(tgid.to_string()).join("cgroup")).ok()?;
    for line in cg.lines() {
        for part in line.rsplit(':').next().unwrap_or("").split('/') {
            if let Some(uid) = crate::cgroup::pod_uid(part) {
                if let Some(p) = by_uid.get(uid.as_str()) {
                    return Some(PodRef {
                        namespace: p.namespace.clone(),
                        name: p.name.clone(),
                        workload: workload(p),
                        cgroup_uid: p.cgroup_uid.clone(),
                    });
                }
            }
        }
    }
    None
}

/// A field's offset in a tracepoint format file.
fn format_offset(format: &str, field: &str) -> Option<u32> {
    format.lines().find_map(|l| {
        let (decl, rest) = l.trim().strip_prefix("field:")?.split_once(';')?;
        if decl.rsplit(' ').next()? != field {
            return None;
        }
        rest.trim()
            .strip_prefix("offset:")?
            .split(';')
            .next()?
            .parse()
            .ok()
    })
}

/// Loads the eBPF program and reads its events on a thread; Linux only.
#[cfg(target_os = "linux")]
pub mod probe {
    use super::{by_uid, Event, Table};
    use crate::kube::Pod;
    use aya::maps::PerfEventArray;
    use aya::programs::{KProbe, TracePoint};
    use aya::Ebpf;
    use std::os::fd::AsRawFd;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    static OBJECT: &[u8] = aya::include_bytes_aligned!("../../../bpf/process.bpf.o");

    /// Where sched_process_exec's `filename` field sits on this kernel.
    fn filename_offset() -> Option<u32> {
        ["/sys/kernel/tracing", "/sys/kernel/debug/tracing"]
            .iter()
            .find_map(|t| {
                std::fs::read_to_string(format!("{t}/events/sched/sched_process_exec/format")).ok()
            })
            .and_then(|f| super::format_offset(&f, "filename"))
    }

    /// `struct event` in bpf/process.bpf.c.
    pub(super) fn decode(data: &[u8]) -> Option<Event> {
        if data.len() < 24 {
            return None;
        }
        let u32_at = |i: usize| u32::from_ne_bytes(data[i..i + 4].try_into().unwrap());
        let (kind, tgid, parent, len) = (u32_at(8), u32_at(12), u32_at(16), u32_at(20) as usize);
        match kind {
            1 => {
                let path = data.get(24..24 + len.min(data.len().saturating_sub(24)))?;
                Some(Event::Exec {
                    tgid,
                    binary: String::from_utf8_lossy(path).into_owned(),
                })
            }
            2 => Some(Event::Fork { tgid, parent }),
            3 => Some(Event::Exit { tgid }),
            _ => None,
        }
    }

    /// Starts the probe; the table is shared with the metrics and logs.
    pub fn start(
        proc_root: PathBuf,
        pods: Arc<Mutex<Vec<Pod>>>,
        vm: bool,
    ) -> Result<Arc<Mutex<Table>>, String> {
        crate::flows::probe::raise_memlock();
        let mut bpf = Ebpf::load(OBJECT).map_err(|e| format!("loading eBPF: {e:?}"))?;
        let offset = filename_offset().ok_or("no sched_process_exec format")?;
        let mut config: aya::maps::Array<_, u32> = bpf
            .map_mut("process_config")
            .ok_or("no process config map")?
            .try_into()
            .map_err(|e| format!("process config: {e}"))?;
        config
            .set(0, offset, 0)
            .map_err(|e| format!("process config: {e}"))?;
        for (name, cat, ev) in [
            ("on_exec", "sched", "sched_process_exec"),
            ("on_exit", "sched", "sched_process_exit"),
        ] {
            let p: &mut TracePoint = bpf
                .program_mut(name)
                .ok_or(format!("no program {name}"))?
                .try_into()
                .map_err(|e| format!("{name}: {e}"))?;
            p.load().map_err(|e| format!("{name}: {e}"))?;
            p.attach(cat, ev).map_err(|e| format!("{name}: {e:?}"))?;
        }
        let p: &mut KProbe = bpf
            .program_mut("on_new_task")
            .ok_or("no program on_new_task")?
            .try_into()
            .map_err(|e| format!("on_new_task: {e}"))?;
        p.load().map_err(|e| format!("on_new_task: {e}"))?;
        p.attach("wake_up_new_task", 0)
            .map_err(|e| format!("on_new_task: {e:?}"))?;
        let mut events = PerfEventArray::try_from(
            bpf.take_map("process_events")
                .ok_or("no process event map")?,
        )
        .map_err(|e| e.to_string())?;
        let mut buffers = Vec::new();
        for cpu in aya::util::online_cpus().map_err(|(_, e)| e.to_string())? {
            // 16 pages (64 KiB) per CPU: about 230 exec records.
            buffers.push(
                events
                    .open(cpu, Some(16))
                    .map_err(|e| format!("process perf buffer: {e}"))?,
            );
        }
        let table = Arc::new(Mutex::new(Table::new(vm)));
        {
            let current = pods.lock().map(|p| p.clone()).unwrap_or_default();
            if let Ok(mut t) = table.lock() {
                t.scan(&proc_root, &current);
            }
        }
        let shared = Arc::clone(&table);
        std::thread::Builder::new()
            .name("runtime".into())
            .spawn(move || {
                // The program stays attached while `bpf` lives.
                let _bpf = bpf;
                let mut pollfds: Vec<_> = buffers
                    .iter()
                    .map(|b| libc::pollfd {
                        fd: b.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    })
                    .collect();
                let mut samples: Vec<_> = (0..16)
                    .map(|_| bytes::BytesMut::with_capacity(320))
                    .collect();
                let mut current: Vec<Pod> = Vec::new();
                let mut refreshed = Instant::now() - Duration::from_secs(10);
                loop {
                    if !buffers.iter().any(|b| b.readable()) {
                        // SAFETY: pollfds holds descriptors owned by buffers,
                        // which live as long as this loop.
                        unsafe {
                            libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, 200)
                        };
                    }
                    let mut changed = false;
                    if refreshed.elapsed() > Duration::from_secs(1) {
                        if let Ok(p) = pods.lock() {
                            changed = p.len() != current.len()
                                || p.iter()
                                    .zip(&current)
                                    .any(|(a, b)| a.cgroup_uid != b.cgroup_uid);
                            current.clone_from(&p);
                        }
                        refreshed = Instant::now();
                    }
                    let uids = by_uid(&current);
                    if changed {
                        if let Ok(mut t) = shared.lock() {
                            t.resolve_pods(&proc_root, &uids);
                        }
                    }
                    let mut batch = Vec::new();
                    let mut lost = 0u64;
                    for buffer in &mut buffers {
                        if !buffer.readable() {
                            continue;
                        }
                        if let Ok(ev) = buffer.read_events(&mut samples) {
                            lost += ev.lost as u64;
                            for data in samples.iter().take(ev.read) {
                                if let Some(e) = decode(data) {
                                    let at = u64::from_ne_bytes(data[0..8].try_into().unwrap());
                                    batch.push((at, e));
                                }
                            }
                        }
                    }
                    if batch.is_empty() && lost == 0 {
                        continue;
                    }
                    // Per-CPU buffers: put a fork before its child's exec
                    // and exit by kernel time.
                    batch.sort_by_key(|(at, _)| *at);
                    if let Ok(mut t) = shared.lock() {
                        t.lost(lost);
                        for (_, e) in batch {
                            t.handle(e, &proc_root, &uids);
                        }
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pod() -> Pod {
        Pod {
            namespace: "artemis-demo".into(),
            name: "orders-66676bcc6b-x1".into(),
            cgroup_uid: "3a6c2aeb-d466-4370-a663-2269b141d744".into(),
            owners: vec![("ReplicaSet".into(), "orders-66676bcc6b".into())],
            ..Default::default()
        }
    }

    fn proc_root(name: &str, pids: &[(u32, &str)]) -> std::path::PathBuf {
        let root =
            std::env::temp_dir().join(format!("artemis-runtime-{name}-{}", std::process::id()));
        for (pid, cg) in pids {
            std::fs::create_dir_all(root.join(pid.to_string())).unwrap();
            std::fs::write(root.join(pid.to_string()).join("cgroup"), cg).unwrap();
        }
        root
    }

    const POD_CG: &str = "0::/kubepods/pod3a6c2aeb-d466-4370-a663-2269b141d744/c1\n";

    #[test]
    fn exec_fork_exit_count_like_tetragon() {
        let root = proc_root("k8s", &[(10, POD_CG)]);
        let pods = vec![pod()];
        let uids = by_uid(&pods);
        let mut t = Table::new(false);
        t.handle(
            Event::Exec {
                tgid: 10,
                binary: "/bin/sh".into(),
            },
            &root,
            &uids,
        );
        // The child is gone before the agent reads /proc: it keeps the parent's.
        t.handle(
            Event::Fork {
                tgid: 11,
                parent: 10,
            },
            &root,
            &uids,
        );
        t.handle(Event::Exit { tgid: 11 }, &root, &uids);
        t.handle(Event::Exit { tgid: 10 }, &root, &uids);
        let lines = t.drain_lines();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1].event, "process_exit");
        assert_eq!(lines[1].binary, "/bin/sh");
        assert_eq!(lines[1].pod, "orders-66676bcc6b-x1");
        let mut out = Out::default();
        t.collect(&mut out);
        let ev = &out.families["tetragon_events_total"].points;
        assert!(ev.iter().any(|(l, v)| *v == 2.0
            && l.iter().any(|(k, v)| *k == "workload" && v == "orders")
            && l.iter().any(|(k, v)| *k == "type" && v == "PROCESS_EXIT")));
        assert_eq!(t.processes.len(), 0);
    }

    #[test]
    fn host_processes_are_counted_not_exported_on_kubernetes() {
        let root = proc_root("host", &[(20, "0::/system.slice/x.service\n")]);
        let mut t = Table::new(false);
        t.handle(
            Event::Exec {
                tgid: 20,
                binary: "/usr/sbin/iptables".into(),
            },
            &root,
            &HashMap::new(),
        );
        assert!(t.drain_lines().is_empty());
        let mut out = Out::default();
        t.collect(&mut out);
        assert_eq!(out.families["tetragon_events_total"].points.len(), 1);
    }

    #[test]
    fn vm_labels_binary_and_exports_everything_within_the_rate() {
        let root = proc_root("vm", &[]);
        let mut t = Table::new(true);
        for i in 0..1200 {
            t.handle(
                Event::Exec {
                    tgid: 1000 + i,
                    binary: "/usr/bin/true".into(),
                },
                &root,
                &HashMap::new(),
            );
        }
        assert_eq!(t.drain_lines().len(), 1000);
        assert_eq!(t.rate_limited, 200);
        let mut out = Out::default();
        t.collect(&mut out);
        let (l, v) = &out.families["tetragon_events_total"].points[0];
        assert_eq!(*v, 1200.0);
        assert!(l
            .iter()
            .any(|(k, v)| *k == "binary" && v == "/usr/bin/true"));
    }

    #[test]
    fn a_web_shell_on_a_host_is_a_signal_of_the_host() {
        let root = proc_root("webshell", &[]);
        let mut t = Table::new(true);
        t.host = "vm-1".into();
        t.threat = Some(crate::threat::Detector::new(0.0));
        let none = HashMap::new();
        let exec = |t: &mut Table, tgid, binary: &str| {
            let binary = binary.into();
            t.handle(Event::Exec { tgid, binary }, &root, &none);
        };
        let fork = |t: &mut Table, tgid, parent| {
            t.handle(Event::Fork { tgid, parent }, &root, &none);
        };
        exec(&mut t, 10, "/usr/sbin/httpd");
        fork(&mut t, 11, 10);
        exec(&mut t, 11, "/bin/sh");
        fork(&mut t, 12, 11);
        exec(&mut t, 12, "/usr/bin/whoami");
        // An administrator's session next to it.
        exec(&mut t, 20, "/bin/bash");
        fork(&mut t, 21, 20);
        exec(&mut t, 21, "/usr/bin/whoami");
        let found = t.threat.as_mut().unwrap().drain();
        let binaries: Vec<_> = found.iter().map(|s| s.binary.as_str()).collect();
        assert_eq!(binaries, vec!["/bin/sh", "/usr/bin/whoami"]);
        assert!(found
            .iter()
            .all(|s| s.rule == "TD-010" && s.workload == "vm-1" && s.namespace.is_empty()));
    }

    #[test]
    fn reads_the_filename_offset_from_the_format() {
        let el9 = "\tfield:int common_pid;\toffset:4;\tsize:4;\tsigned:1;\n\tfield:unsigned char common_preempt_lazy_count;\toffset:8;\tsize:1;\tsigned:0;\n\n\tfield:__data_loc char[] filename;\toffset:12;\tsize:4;\tsigned:1;\n";
        assert_eq!(format_offset(el9, "filename"), Some(12));
        let plain = "\tfield:__data_loc char[] filename;\toffset:8;\tsize:4;\tsigned:1;\n";
        assert_eq!(format_offset(plain, "filename"), Some(8));
        assert_eq!(format_offset(plain, "pid"), None);
    }

    #[test]
    fn processes_seen_before_their_pod_get_it_later() {
        let root = proc_root("late", &[(40, POD_CG)]);
        let mut t = Table::new(false);
        t.scan(&root, &[]);
        let pods = vec![pod()];
        t.resolve_pods(&root, &by_uid(&pods));
        t.handle(Event::Exit { tgid: 40 }, &root, &by_uid(&pods));
        assert_eq!(t.drain_lines().len(), 1);
    }

    #[test]
    fn exec_probes_are_counted_not_exported() {
        let root = proc_root("probe", &[(50, POD_CG), (51, POD_CG)]);
        let mut pod = pod();
        pod.exec_probes = vec![vec!["pg_isready".into(), "-U".into(), "demo".into()]];
        let pods = vec![pod];
        let uids = by_uid(&pods);
        let mut t = Table::new(false);
        for (tgid, binary) in [
            (50, "/usr/local/bin/pg_isready"),
            (51, "/usr/local/bin/psql"),
        ] {
            t.handle(
                Event::Exec {
                    tgid,
                    binary: binary.into(),
                },
                &root,
                &uids,
            );
            t.handle(Event::Exit { tgid }, &root, &uids);
        }
        let lines = t.drain_lines();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| l.binary == "/usr/local/bin/psql"));
        assert_eq!(t.counts.values().sum::<u64>(), 4);
        assert!(is_exec_probe(
            "/bin/pg_isready",
            Some("-U demo"),
            &pods[0].exec_probes
        ));
        assert!(!is_exec_probe(
            "/bin/pg_isready",
            Some("-U other"),
            &pods[0].exec_probes
        ));
    }

    #[test]
    fn a_fork_finds_its_parents_pod_while_the_parent_lives() {
        let root = proc_root("parent", &[(60, POD_CG)]);
        let mut t = Table::new(false);
        t.scan(&root, &[]);
        let pods = vec![pod()];
        let uids = by_uid(&pods);
        t.handle(
            Event::Fork {
                tgid: 61,
                parent: 60,
            },
            &root,
            &uids,
        );
        t.handle(Event::Exit { tgid: 61 }, &root, &uids);
        assert_eq!(t.drain_lines().len(), 1);
    }

    #[test]
    fn workload_names_follow_tetragon() {
        assert_eq!(workload(&pod()), "orders");
        let mut ds = pod();
        ds.owners = vec![("DaemonSet".into(), "unified-agent".into())];
        assert_eq!(workload(&ds), "unified-agent");
        ds.owners.clear();
        assert_eq!(workload(&ds), "orders-66676bcc6b-x1");
        // Every run of a CronJob is the CronJob; a Job of its own keeps its name.
        let mut run = pod();
        run.owners = vec![("Job".into(), "report-daily-29955077".into())];
        assert_eq!(workload(&run), "report-daily");
        run.owners = vec![("Job".into(), "db-migrate-v2".into())];
        assert_eq!(workload(&run), "db-migrate-v2");
        // Only a Job's name is read this way.
        run.owners = vec![("StatefulSet".into(), "kafka-20241201".into())];
        assert_eq!(workload(&run), "kafka-20241201");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn decodes_the_kernel_record() {
        let mut d = vec![0u8; 24];
        d[8..12].copy_from_slice(&1u32.to_ne_bytes());
        d[12..16].copy_from_slice(&7u32.to_ne_bytes());
        d[20..24].copy_from_slice(&7u32.to_ne_bytes());
        d.extend_from_slice(b"/bin/sh\0");
        match probe::decode(&d) {
            Some(Event::Exec { tgid, binary }) => {
                assert_eq!((tgid, binary.as_str()), (7, "/bin/sh"))
            }
            _ => panic!(),
        }
    }
}
