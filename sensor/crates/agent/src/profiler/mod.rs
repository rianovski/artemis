//! The CPU profiler (phase 7b) in place of today's `pyroscope.ebpf`.
//!
//! Every CPU is sampled 19 times a second while it runs a process
//! (`perf_event_open`, CPU clock). Each sample carries the kernel call chain
//! and a copy of the top of the user stack with the registers; the user stack
//! is unwound here, with each module's `.eh_frame` and frame pointers where
//! there is none (framehop), as `perf --call-graph dwarf` does. Names come
//! from the ELF symbol tables, Go's function table and `/proc/kallsyms`,
//! without demangling, as today. Every 15 seconds one pprof profile per
//! target goes to the same Pyroscope ingest, with today's labels:
//!
//! - Kubernetes: one target per container of this node's pods (the agent's
//!   own pod list), labelled as `modules::profile_targets` labels them;
//!   processes outside pods are not profiled, as today;
//! - VM: every process, `service_name="ebpf/vm/<executable>"`.
//!
//! Processes whose executable matches `exclude` (interpreters: Python, the
//! JVM, Node, BEAM, ...) are left to the Go profiler, which reads their own
//! frames; its keep rule names the same executables ([`INTERPRETERS`]).

// Started on Linux only; the rest is tested everywhere.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

pub mod pprof;
pub mod symbols;

#[cfg(target_os = "linux")]
pub mod perf;

use framehop::x86_64::{CacheX86_64, UnwindRegsX86_64, UnwinderX86_64};
use framehop::{ExplicitModuleSectionInfo, FrameAddress, Module, Unwinder};
use object::{Object, ObjectSection};
use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use symbols::{Bytes, ElfSymbols, Kallsyms, Mmap};

/// Samples per second per CPU, today's `sample_rate`.
pub const HZ: u64 = 19;
/// Executables whose own frames (Python, HotSpot, V8, BEAM, Ruby, PHP, Perl,
/// .NET) only the Go profiler reads: the default `ARTEMIS_PROFILER_EXCLUDE`.
/// A trailing `*` matches a prefix.
pub const INTERPRETERS: &str = "python*,pybin,java,node,beam.smp,ruby*,php*,perl,dotnet";
/// Today's collection interval.
pub const FLUSH: Duration = Duration::from_secs(15);
const MAX_FRAMES: usize = 128;
/// A process's modules are re-read at most this often, when a sample falls
/// outside them.
const REMAP: Duration = Duration::from_secs(10);
const FORGET: Duration = Duration::from_secs(120);
const UNKNOWN: &str = "[unknown]";

type Map = Arc<dyn Deref<Target = [u8]> + Send + Sync>;
type Labels = Vec<(String, String)>;
type Stacks = HashMap<Vec<Frame>, u64>;

/// One sample as the kernel recorded it.
pub struct Sample<'a> {
    pub pid: u32,
    /// Kernel frames, leaf first.
    pub kernel: &'a [u64],
    /// User registers (ip, sp, bp) and the stack copied from sp.
    pub user: Option<(u64, u64, u64)>,
    pub stack: &'a [u8],
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Frame {
    User(u32, u64),
    Kernel(u64),
    Unknown,
}

struct File {
    map: Arc<Mmap>,
    symbols: OnceLock<Option<ElfSymbols>>,
}

impl File {
    fn name(&self, svma: u64) -> Option<&str> {
        self.symbols
            .get_or_init(|| ElfSymbols::load(Arc::clone(&self.map)))
            .as_ref()
            .and_then(|s| s.name(svma))
    }
}

struct Mapping {
    start: u64,
    end: u64,
    file: u32,
    bias: u64,
}

struct Process {
    unwinder: UnwinderX86_64<Bytes>,
    maps: Vec<Mapping>,
    target: Option<u32>,
    mapped: Instant,
    seen: Instant,
}

#[derive(Default, Clone, Copy, Debug)]
pub struct Stats {
    pub samples: u64,
    pub lost: u64,
    pub unwind_errors: u64,
    pub pushed: u64,
    pub push_errors: u64,
}

pub struct Profiler {
    proc_root: PathBuf,
    vm: bool,
    exclude: Vec<String>,
    /// The agent's own container ID.
    own: Option<String>,
    /// Kubernetes: container ID → labels.
    containers: HashMap<String, Vec<(String, String)>>,
    targets: Vec<Vec<(String, String)>>,
    target_ids: HashMap<Vec<(String, String)>, u32>,
    files: Vec<Option<Arc<File>>>,
    file_ids: HashMap<(u64, u64), u32>,
    procs: HashMap<u32, Process>,
    cache: CacheX86_64,
    kallsyms: Arc<Kallsyms>,
    kallsyms_read: Option<Instant>,
    counts: HashMap<u32, HashMap<Vec<Frame>, u64>>,
    started: Instant,
    pub stats: Stats,
}

/// One flush: what the push needs, taken out of the profiler.
pub struct Batch {
    files: Vec<Option<Arc<File>>>,
    kallsyms: Arc<Kallsyms>,
    targets: Vec<(Labels, Stacks)>,
    duration: Duration,
}

impl Profiler {
    pub fn new(proc_root: &Path, vm: bool, exclude: Vec<String>) -> Profiler {
        Profiler {
            proc_root: proc_root.to_path_buf(),
            vm,
            exclude,
            own: None,
            containers: HashMap::new(),
            targets: Vec::new(),
            target_ids: HashMap::new(),
            files: Vec::new(),
            file_ids: HashMap::new(),
            procs: HashMap::new(),
            cache: CacheX86_64::new(),
            kallsyms: Arc::new(Kallsyms::default()),
            kallsyms_read: None,
            counts: HashMap::new(),
            started: Instant::now(),
            stats: Stats::default(),
        }
    }

    /// Kubernetes targets: container ID → labels (from the pod list).
    pub fn set_containers(
        &mut self,
        containers: HashMap<String, Vec<(String, String)>>,
        own: Option<String>,
    ) {
        if containers != self.containers || own != self.own {
            self.containers = containers;
            self.own = own;
            // Processes resolve their target again.
            for p in self.procs.values_mut() {
                p.target = None;
            }
        }
    }

    fn excluded(&self, name: &str) -> bool {
        self.exclude.iter().any(|e| match e.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => name == e,
        })
    }

    fn target_of(&mut self, pid: u32) -> Option<u32> {
        let dir = self.proc_root.join(pid.to_string());
        let exe = std::fs::read_link(dir.join("exe")).ok()?;
        let name = exe.file_name()?.to_string_lossy().into_owned();
        let name = name.trim_end_matches(" (deleted)").to_string();
        if self.excluded(&name) {
            return None;
        }
        let labels = if self.vm {
            vec![("service_name".to_string(), format!("ebpf/vm/{name}"))]
        } else {
            // The agent's own path reads `/` in its cgroup namespace.
            if pid == std::process::id() {
                self.containers.get(self.own.as_deref()?)?.clone()
            } else {
                let cg = std::fs::read_to_string(dir.join("cgroup")).ok()?;
                let id = cg.lines().find_map(|l| {
                    l.rsplit(':')
                        .next()?
                        .rsplit('/')
                        .find_map(crate::cgroup::container_id)
                })?;
                self.containers.get(id)?.clone()
            }
        };
        let next = self.targets.len() as u32;
        let id = *self.target_ids.entry(labels.clone()).or_insert(next);
        if id == next {
            self.targets.push(labels);
        }
        Some(id)
    }

    fn file(&mut self, pid: u32, dev: u64, ino: u64, path: &str, range: &str) -> Option<u32> {
        if let Some(id) = self.file_ids.get(&(dev, ino)) {
            if self.files[*id as usize].is_some() {
                return Some(*id);
            }
        }
        let dir = self.proc_root.join(pid.to_string());
        let map = Mmap::open(&dir.join("root").join(path.trim_start_matches('/')))
            .or_else(|_| Mmap::open(&dir.join("map_files").join(range)))
            .ok()?;
        if !map.starts_with(b"\x7fELF") {
            return None;
        }
        let file = Arc::new(File {
            map: Arc::new(map),
            symbols: OnceLock::new(),
        });
        let id = match self.files.iter().position(Option::is_none) {
            Some(free) => {
                self.files[free] = Some(file);
                free as u32
            }
            None => {
                self.files.push(Some(file));
                self.files.len() as u32 - 1
            }
        };
        self.file_ids.insert((dev, ino), id);
        Some(id)
    }

    /// Reads a process's executable mappings and builds its unwinder.
    fn map_process(&mut self, pid: u32) -> Process {
        let now = Instant::now();
        let mut p = Process {
            unwinder: UnwinderX86_64::new(),
            maps: Vec::new(),
            target: None,
            mapped: now,
            seen: now,
        };
        let Ok(maps) = std::fs::read_to_string(self.proc_root.join(pid.to_string()).join("maps"))
        else {
            return p;
        };
        for line in maps.lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 6 || !f[1].contains('x') || !f[5].starts_with('/') {
                continue;
            }
            let Some((s, e)) = f[0].split_once('-') else {
                continue;
            };
            let (Ok(start), Ok(end), Ok(offset)) = (
                u64::from_str_radix(s, 16),
                u64::from_str_radix(e, 16),
                u64::from_str_radix(f[2], 16),
            ) else {
                continue;
            };
            let dev = f[3]
                .split_once(':')
                .and_then(|(a, b)| {
                    Some(
                        (u64::from_str_radix(a, 16).ok()? << 32)
                            | u64::from_str_radix(b, 16).ok()?,
                    )
                })
                .unwrap_or(0);
            let ino: u64 = f[4].parse().unwrap_or(0);
            let path = f[5..].join(" ");
            let Some(file) = self.file(pid, dev, ino, &path, f[0]) else {
                continue;
            };
            let map: Map = self.files[file as usize].as_ref().unwrap().map.clone();
            let Some(bias) = symbols::bias(&map, start, offset) else {
                continue;
            };
            if let Some(module) = module(&path, start..end, bias, &map) {
                p.unwinder.add_module(module);
            }
            p.maps.push(Mapping {
                start,
                end,
                file,
                bias,
            });
        }
        p.maps.sort_unstable_by_key(|m| m.start);
        p
    }

    fn frame(maps: &[Mapping], addr: u64) -> Frame {
        let i = maps.partition_point(|m| m.start <= addr);
        match i.checked_sub(1).map(|i| &maps[i]) {
            Some(m) if addr < m.end => Frame::User(m.file, addr.wrapping_sub(m.bias)),
            _ => Frame::Unknown,
        }
    }

    pub fn sample(&mut self, s: &Sample) {
        if s.pid == 0 {
            return;
        }
        let now = Instant::now();
        if !self.procs.contains_key(&s.pid) {
            let p = self.map_process(s.pid);
            self.procs.insert(s.pid, p);
        }
        // A sample outside every module (a library loaded since): read the
        // mappings again, at most every REMAP.
        if let Some((ip, _, _)) = s.user {
            let stale = self.procs.get(&s.pid).is_some_and(|p| {
                matches!(Self::frame(&p.maps, ip), Frame::Unknown)
                    && now.duration_since(p.mapped) > REMAP
            });
            if stale {
                let mut p = self.map_process(s.pid);
                p.target = self.procs.get(&s.pid).and_then(|o| o.target);
                self.procs.insert(s.pid, p);
            }
        }
        let target = match self.procs.get(&s.pid).and_then(|p| p.target) {
            Some(t) => t,
            None => match self.target_of(s.pid) {
                Some(t) => {
                    self.procs.get_mut(&s.pid).unwrap().target = Some(t);
                    t
                }
                None => return,
            },
        };
        self.stats.samples += 1;
        let mut stack: Vec<Frame> = s.kernel.iter().map(|a| Frame::Kernel(*a)).collect();
        let kernel_frames = stack.len();
        let p = self.procs.get_mut(&s.pid).unwrap();
        p.seen = now;
        if let Some((ip, sp, bp)) = s.user {
            let data = s.stack;
            let mut read = |addr: u64| -> Result<u64, ()> {
                let off = addr.checked_sub(sp).ok_or(())? as usize;
                let b = data.get(off..off + 8).ok_or(())?;
                Ok(u64::from_le_bytes(b.try_into().map_err(|_| ())?))
            };
            let mut frames = p.unwinder.iter_frames(
                ip,
                UnwindRegsX86_64::new(ip, sp, bp),
                &mut self.cache,
                &mut read,
            );
            loop {
                match frames.next() {
                    Ok(Some(addr)) => {
                        let a = match addr {
                            FrameAddress::InstructionPointer(a) => a,
                            r => r.address_for_lookup(),
                        };
                        stack.push(Self::frame(&p.maps, a));
                        if stack.len() >= MAX_FRAMES {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(_) => {
                        self.stats.unwind_errors += 1;
                        break;
                    }
                }
            }
            // Past the last module the frame-pointer fallback reads stack
            // garbage: a stack ends at its last known frame, as today's.
            while stack.len() > kernel_frames + 1 && stack.last() == Some(&Frame::Unknown) {
                stack.pop();
            }
        }
        *self
            .counts
            .entry(target)
            .or_default()
            .entry(stack)
            .or_default() += 1;
    }

    /// Takes this interval's counts for a push, and forgets processes gone
    /// quiet and files no process maps.
    pub fn take(&mut self) -> Batch {
        let now = Instant::now();
        if self
            .kallsyms_read
            .is_none_or(|t| now.duration_since(t) > Duration::from_secs(600))
        {
            let text = std::fs::read_to_string(self.proc_root.join("kallsyms")).unwrap_or_default();
            self.kallsyms = Arc::new(Kallsyms::parse(&text));
            self.kallsyms_read = Some(now);
        }
        let counts = std::mem::take(&mut self.counts);
        let targets = counts
            .into_iter()
            .map(|(t, stacks)| (self.targets[t as usize].clone(), stacks))
            .collect();
        let batch = Batch {
            files: self.files.clone(),
            kallsyms: Arc::clone(&self.kallsyms),
            targets,
            duration: now.duration_since(self.started),
        };
        self.started = now;
        self.procs
            .retain(|_, p| now.duration_since(p.seen) < FORGET);
        let mut used = vec![false; self.files.len()];
        for p in self.procs.values() {
            for m in &p.maps {
                used[m.file as usize] = true;
            }
        }
        for (i, f) in self.files.iter_mut().enumerate() {
            if !used[i] {
                *f = None;
            }
        }
        self.file_ids
            .retain(|_, id| used.get(*id as usize).copied().unwrap_or(false));
        batch
    }

    pub fn processes(&self) -> usize {
        self.procs.len()
    }
}

/// The unwind sections of one mapped ELF file.
fn module(name: &str, avma: std::ops::Range<u64>, bias: u64, map: &Map) -> Option<Module<Bytes>> {
    let data: &[u8] = map;
    let file = object::File::parse(data).ok()?;
    let base = data.as_ptr() as usize;
    let section = |n: &str| {
        let s = file.section_by_name(n)?;
        let bytes = s.data().ok()?;
        let start = bytes.as_ptr() as usize - base;
        Some((
            s.address()..s.address() + s.size(),
            Bytes::new(Arc::clone(map), start..start + bytes.len()),
        ))
    };
    let eh_frame = section(".eh_frame");
    let eh_frame_hdr = section(".eh_frame_hdr");
    let info = ExplicitModuleSectionInfo {
        base_svma: 0,
        text_svma: file
            .section_by_name(".text")
            .map(|s| s.address()..s.address() + s.size()),
        got_svma: file
            .section_by_name(".got")
            .map(|s| s.address()..s.address() + s.size()),
        eh_frame_svma: eh_frame.as_ref().map(|e| e.0.clone()),
        eh_frame: eh_frame.map(|e| e.1),
        eh_frame_hdr_svma: eh_frame_hdr.as_ref().map(|e| e.0.clone()),
        eh_frame_hdr: eh_frame_hdr.map(|e| e.1),
        text: None,
        stubs_svma: None,
        stub_helper_svma: None,
        unwind_info: None,
        debug_frame: None,
        text_segment_svma: None,
        text_segment: None,
    };
    Some(Module::new(name.to_string(), avma, bias, info))
}

impl Batch {
    fn name(&self, f: Frame) -> &str {
        match f {
            Frame::User(file, svma) => self
                .files
                .get(file as usize)
                .and_then(|f| f.as_ref())
                .and_then(|f| f.name(svma))
                .unwrap_or(UNKNOWN),
            Frame::Kernel(a) => self.kallsyms.name(a).unwrap_or(UNKNOWN),
            Frame::Unknown => UNKNOWN,
        }
    }

    /// The push request: one gzipped pprof per target, labelled with
    /// `common` (cluster, node, …) and today's profile name.
    pub fn encode(&self, common: &[(String, String)], now_nanos: i64) -> Option<Vec<u8>> {
        let mut series = Vec::new();
        for (labels, stacks) in &self.targets {
            let mut b = pprof::Builder::new(
                now_nanos - self.duration.as_nanos() as i64,
                self.duration.as_nanos() as i64,
                1_000_000_000 / HZ as i64,
            );
            for (stack, n) in stacks {
                b.add(stack.iter().map(|f| self.name(*f)), *n);
            }
            if b.is_empty() {
                continue;
            }
            let mut all: Vec<(String, String)> = vec![
                ("__name__".into(), "process_cpu".into()),
                ("__delta__".into(), "false".into()),
                ("otel_scope_name".into(), "artemis-sensor".into()),
                (
                    "otel_scope_version".into(),
                    env!("CARGO_PKG_VERSION").into(),
                ),
            ];
            all.extend(common.iter().cloned());
            all.extend(labels.iter().filter(|(_, v)| !v.is_empty()).cloned());
            series.push(pprof::RawProfileSeries {
                labels: all
                    .into_iter()
                    .map(|(name, value)| pprof::LabelPair { name, value })
                    .collect(),
                samples: vec![pprof::RawSample {
                    raw_profile: crate::export::gzip(&b.encode()),
                    id: String::new(),
                }],
            });
        }
        if series.is_empty() {
            return None;
        }
        use prost::Message;
        Some(pprof::PushRequest { series }.encode_to_vec())
    }
}

/// The agent's own container ID: its pod from the downward API (`POD_UID`),
/// its container name from the kubelet's termination-log mount
/// (`/var/lib/kubelet/pods/<uid>/containers/<name>/<n>`).
pub fn own_container(pods: &[crate::kube::Pod], uid: &str, mountinfo: &str) -> Option<String> {
    let pod = pods.iter().find(|p| p.uid == uid)?;
    let marker = format!("/pods/{uid}/containers/");
    let name = mountinfo.lines().find_map(|l| {
        let root = l.split(' ').nth(3)?;
        root.split_once(marker.as_str())?.1.split('/').next()
    })?;
    pod.containers
        .iter()
        .find(|(_, n)| n.as_str() == name)
        .map(|(id, _)| id.clone())
}

/// Today's Kubernetes targets, from the agent's pod list.
pub fn containers(
    pods: &[crate::kube::Pod],
    defaults: &crate::podtags::Defaults,
) -> HashMap<String, Vec<(String, String)>> {
    let mut out = HashMap::new();
    for pod in pods
        .iter()
        .filter(|p| p.phase != "Succeeded" && p.phase != "Failed")
    {
        let label = |k: &str| pod.labels.get(k).cloned().unwrap_or_default();
        let or = |v: String, d: &str| if v.is_empty() { d.to_string() } else { v };
        for (id, container) in &pod.containers {
            out.insert(
                id.clone(),
                vec![
                    (
                        "service_name".into(),
                        crate::podtags::service_name(pod, container),
                    ),
                    ("namespace".into(), pod.namespace.clone()),
                    ("pod".into(), pod.name.clone()),
                    ("container".into(), container.clone()),
                    (
                        "project".into(),
                        or(label("artemis.example.com/project"), &defaults.project),
                    ),
                    (
                        "env".into(),
                        or(label("artemis.example.com/env"), &defaults.env),
                    ),
                    ("version".into(), label("artemis.example.com/version")),
                ],
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agents_own_container_comes_from_its_termination_log_mount() {
        let pod = crate::kube::Pod {
            uid: "u1".into(),
            containers: [
                ("aaa".to_string(), "agent-profiler".to_string()),
                ("bbb".to_string(), "artemis-sensor".to_string()),
            ]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let mi = "1 2 0:1 / / rw - overlay overlay rw\n3 1 253:0 /var/lib/kubelet/pods/u1/containers/artemis-sensor/1f2e /dev/termination-log rw - ext4 /dev/sda rw\n";
        assert_eq!(
            own_container(std::slice::from_ref(&pod), "u1", mi),
            Some("bbb".into())
        );
        assert_eq!(own_container(&[pod], "u2", mi), None);
    }

    #[test]
    fn interpreters_are_left_to_the_go_profiler() {
        let ex = INTERPRETERS.split(',').map(String::from).collect();
        let p = Profiler::new(Path::new("/proc"), true, ex);
        for n in [
            "python3.9",
            "python3",
            "pybin",
            "java",
            "node",
            "beam.smp",
            "php-fpm8.2",
        ] {
            assert!(p.excluded(n), "{n}");
        }
        for n in ["clickhouse", "k3s", "nodejs-exporter", "javac2", "pythonic"] {
            assert_eq!(p.excluded(n), n == "pythonic", "{n}");
        }
    }

    #[test]
    fn frames_resolve_to_files_by_mapping() {
        let maps = vec![
            Mapping {
                start: 0x1000,
                end: 0x2000,
                file: 0,
                bias: 0x1000,
            },
            Mapping {
                start: 0x5000,
                end: 0x6000,
                file: 1,
                bias: 0,
            },
        ];
        assert_eq!(Profiler::frame(&maps, 0x1234), Frame::User(0, 0x234));
        assert_eq!(Profiler::frame(&maps, 0x5010), Frame::User(1, 0x5010));
        assert_eq!(Profiler::frame(&maps, 0x3000), Frame::Unknown);
        assert_eq!(Profiler::frame(&maps, 0x10), Frame::Unknown);
    }

    #[test]
    fn a_batch_encodes_one_series_per_target_with_todays_labels() {
        let kallsyms = Kallsyms::parse("ffffffff81000000 T do_syscall_64\n");
        let mut stacks = HashMap::new();
        stacks.insert(vec![Frame::Kernel(0xffffffff81000010), Frame::Unknown], 4);
        let batch = Batch {
            files: Vec::new(),
            kallsyms: Arc::new(kallsyms),
            targets: vec![(
                vec![
                    ("service_name".into(), "ebpf/vm/postgres".into()),
                    ("version".into(), String::new()),
                ],
                stacks,
            )],
            duration: FLUSH,
        };
        let body = batch
            .encode(&[("cluster".into(), "c".into())], 1_000_000_000_000)
            .unwrap();
        use prost::Message;
        let req = pprof::PushRequest::decode(body.as_slice()).unwrap();
        let labels: Vec<_> = req.series[0]
            .labels
            .iter()
            .map(|l| (l.name.as_str(), l.value.as_str()))
            .collect();
        assert!(labels.contains(&("__name__", "process_cpu")));
        assert!(labels.contains(&("service_name", "ebpf/vm/postgres")));
        assert!(labels.contains(&("cluster", "c")));
        assert!(!labels.iter().any(|(k, _)| *k == "version"));
        let mut gz = flate2::read::GzDecoder::new(req.series[0].samples[0].raw_profile.as_slice());
        let mut raw = Vec::new();
        std::io::Read::read_to_end(&mut gz, &mut raw).unwrap();
        let p = pprof::Profile::decode(raw.as_slice()).unwrap();
        let names: Vec<_> = p
            .function
            .iter()
            .map(|f| p.string_table[f.name as usize].as_str())
            .collect();
        assert_eq!(names, ["do_syscall_64", "[unknown]"]);
        assert_eq!(p.sample[0].value[0], 4 * (1_000_000_000 / 19));
    }

    #[test]
    fn this_process_unwinds_through_its_own_modules() {
        // Linux only: needs /proc/self/maps and ELF modules.
        if !Path::new("/proc/self/maps").exists() {
            return;
        }
        let mut p = Profiler::new(Path::new("/proc"), true, Vec::new());
        let me = std::process::id();
        let proc = p.map_process(me);
        assert!(!proc.maps.is_empty());
        let addr = this_process_unwinds_through_its_own_modules as *const () as usize as u64;
        match Profiler::frame(&proc.maps, addr) {
            Frame::User(f, svma) => {
                let file = p.files[f as usize].as_ref().unwrap();
                let name = file.name(svma).unwrap_or_default();
                assert!(name.contains("this_process_unwinds"), "{name}");
            }
            other => panic!("{other:?}"),
        }
    }
}
