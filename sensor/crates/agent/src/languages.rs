//! Each container's language runtime, for APM per namespace (phase 17.0a,
//! `docs/apm.md`): `artemis_container_runtime{namespace,pod,container,runtime}`
//! is 1 for a container running one of [`RUNTIMES`]. Artemis Insight joins it
//! with the pod's owner: java, dotnet, nodejs and python take zero-code
//! instrumentation; the others are shown so a workload is never "unknown"
//! (a Go binary, nginx, Erlang) and the page can say what tracing it needs.
//!
//! A process is recognised by its name, its first argument, its executable's
//! name, the runtime libraries it mapped (a self-contained .NET app or a
//! renamed JVM), and last the executable itself: an ELF with Go's build info
//! is Go, one whose `.comment` names rustc is Rust, any other compiled
//! program is `native` (C/C++), except shells and init helpers.
//! What a process is never changes, so each pid is read once per start time,
//! and only pids that run in a pod; the whole of /proc is walked at most
//! once a minute.

use crate::kube::Pod;
use crate::labels;
use crate::model::Out;
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const RESCAN: Duration = Duration::from_secs(60);

/// Runtimes in the order a container with several is named by: the
/// application's own runtime before a helper it starts (a Java service that
/// runs a Python script names Java, PHP-FPM behind nginx names PHP), and
/// `native` only when nothing else runs there.
pub const RUNTIMES: [&str; 14] = [
    "java", "dotnet", "nodejs", "python", "ruby", "php", "erlang", "go", "rust", "deno", "perl",
    "nginx", "httpd", "native",
];

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A name followed by nothing, digits and dots, or a dash and more:
/// `python3.11`, `php-fpm8.2`, `ruby3.2`.
fn versioned(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|rest| {
        rest.chars().all(|c| c.is_ascii_digit() || c == '.')
            || rest.starts_with('-')
            || rest.starts_with(':')
    })
}

/// Servers written in C/C++ whose processes may map an interpreter they
/// embed (PostgreSQL's PL/Python, PL/Perl): their name settles it.
const NATIVE_SERVERS: [&str; 16] = [
    "postgres",
    "postmaster",
    "mysqld",
    "mariadbd",
    "mongod",
    "mongos",
    "redis-server",
    "valkey-server",
    "memcached",
    "haproxy",
    "envoy",
    "clamd",
    "freshclam",
    "squid",
    "varnishd",
    "typesense-serve",
];

/// Shells, init helpers and tools that start an application: never what a
/// container runs, so a compiled one is not called `native`.
const HELPERS: [&str; 22] = [
    "sh",
    "bash",
    "ash",
    "dash",
    "zsh",
    "busybox",
    "sleep",
    "tini",
    "tini-static",
    "dumb-init",
    "catatonit",
    "pause",
    "su-exec",
    "gosu",
    "tail",
    "cat",
    "env",
    "timeout",
    "runsvdir",
    "runsv",
    "s6-svscan",
    "s6-supervise",
];

/// The runtime a process name, first argument or executable names, if any.
pub fn by_name(name: &str) -> Option<&'static str> {
    // Process titles a server sets itself may hold slashes
    // ("puma 6.4.0 (tcp://0.0.0.0:3000)"): read them before the path's base.
    let title = name.trim();
    if title.starts_with("puma ") {
        return Some("ruby");
    }
    if title.starts_with("PM2 v") {
        return Some("nodejs");
    }
    if title.starts_with("nginx:") {
        return Some("nginx");
    }
    if title.starts_with("php-fpm:") {
        return Some("php");
    }
    let name = base(title);
    match name {
        "java" | "javaw" => return Some("java"),
        "node" | "nodejs" | "bun" => return Some("nodejs"),
        "dotnet" => return Some("dotnet"),
        "deno" => return Some("deno"),
        "beam.smp" | "beam" | "erl" | "erlexec" | "elixir" | "iex" | "mix" => {
            return Some("erlang")
        }
        // Launchers whose process keeps the script's name (a shebang script's
        // `comm` is the script, not the interpreter).
        "gunicorn" | "uvicorn" | "celery" | "hypercorn" | "daphne" | "flask" | "waitress-serve"
        | "uwsgi" | "granian" => return Some("python"),
        "rails" | "rake" | "bundle" | "sidekiq" | "rackup" | "thin" | "falcon" => {
            return Some("ruby")
        }
        "httpd" | "apache2" | "lighttpd" => return Some("httpd"),
        "nginx" | "openresty" => return Some("nginx"),
        _ => {}
    }
    // Next.js renames its process "next-server (v14.2.3)"; `comm` keeps 15 bytes.
    if name.starts_with("next-server") || name.starts_with("next-router-wor") {
        return Some("nodejs");
    }
    if name == "puma" || name.starts_with("unicorn") {
        return Some("ruby");
    }
    if name.starts_with("php-fpm") || versioned(name, "php") {
        return Some("php");
    }
    if NATIVE_SERVERS.contains(&name) {
        return Some("native");
    }
    if versioned(name, "python") {
        return Some("python");
    }
    if versioned(name, "ruby") {
        return Some("ruby");
    }
    if versioned(name, "perl") {
        return Some("perl");
    }
    None
}

/// The runtime the libraries a process mapped give away.
pub fn by_maps(maps: &str) -> Option<&'static str> {
    for line in maps.lines() {
        let Some(path) = line.split_whitespace().nth(5) else {
            continue;
        };
        let file = base(path);
        if file == "libjvm.so" {
            return Some("java");
        }
        // .NET 7+ maps its JIT code twice through a memfd named doublemapper,
        // also in a single-file app where the runtime is linked in.
        if file == "libcoreclr.so" || file == "libclrjit.so" || path == "/memfd:doublemapper" {
            return Some("dotnet");
        }
        if file.starts_with("libnode.so") {
            return Some("nodejs");
        }
        if file.starts_with("libpython3") || file.starts_with("libpython2") {
            return Some("python");
        }
        if file.starts_with("libruby") {
            return Some("ruby");
        }
        // mod_php inside Apache: the application is PHP.
        if file.starts_with("libphp") {
            return Some("php");
        }
    }
    None
}

/// What a compiled executable is, from its ELF section headers: Go keeps
/// `.go.buildinfo` (and `.gopclntab`) even when stripped, rustc writes its
/// version into `.comment`. Reads the headers and at most 4 KiB of
/// `.comment`, never the whole file.
pub fn by_elf(file: &mut (impl Read + Seek)) -> Option<&'static str> {
    let mut h = [0u8; 64];
    file.read_exact(&mut h).ok()?;
    if &h[..4] != b"\x7fELF" || h[4] != 2 || h[5] != 1 {
        // Not a little-endian 64-bit ELF (a script, or a 32-bit build).
        return None;
    }
    let u16_at = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
    let u32_at = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
    let u64_at = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let shoff = u64_at(&h, 0x28);
    let shentsize = u16_at(&h, 0x3A);
    let shnum = u16_at(&h, 0x3C);
    let shstrndx = u16_at(&h, 0x3E);
    if shoff == 0 || shentsize < 64 || shnum == 0 || shnum > 4096 || shstrndx >= shnum {
        // Section headers stripped: compiled, but nothing more to tell.
        return Some("native");
    }
    let mut table = vec![0u8; shentsize * shnum];
    file.seek(SeekFrom::Start(shoff)).ok()?;
    file.read_exact(&mut table).ok()?;
    let section = |i: usize| {
        let s = &table[i * shentsize..];
        (u32_at(s, 0), u64_at(s, 0x18), u64_at(s, 0x20))
    };
    let read = |file: &mut dyn ReadSeek, offset: u64, size: u64, cap: u64| -> Option<Vec<u8>> {
        let mut buf = vec![0u8; size.min(cap) as usize];
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut buf).ok()?;
        Some(buf)
    };
    let (_, str_off, str_size) = section(shstrndx);
    let names = read(file, str_off, str_size, 64 * 1024)?;
    let name_of = |at: usize| {
        let s = names.get(at..).unwrap_or_default();
        let end = s.iter().position(|b| *b == 0).unwrap_or(s.len());
        &s[..end]
    };
    let mut comment = None;
    for i in 0..shnum {
        let (name, offset, size) = section(i);
        match name_of(name) {
            b".go.buildinfo" | b".gopclntab" | b".note.go.buildid" => return Some("go"),
            b".comment" => comment = Some((offset, size)),
            _ => {}
        }
    }
    if let Some((offset, size)) = comment {
        let text = read(file, offset, size, 4096)?;
        if text.windows(5).any(|w| w == b"rustc") {
            return Some("rust");
        }
    }
    Some("native")
}

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

fn first_arg(proc_root: &Path, pid: u32) -> String {
    let raw = std::fs::read(proc_root.join(pid.to_string()).join("cmdline")).unwrap_or_default();
    let first = raw.split(|b| *b == 0).next().unwrap_or_default();
    String::from_utf8_lossy(first).into_owned()
}

/// The runtime of one process, from the cheapest evidence first.
fn classify(proc_root: &Path, pid: u32, comm: &str) -> Option<&'static str> {
    let dir = proc_root.join(pid.to_string());
    let exe = std::fs::read_link(dir.join("exe"))
        .map(|p| {
            p.to_string_lossy()
                .trim_end_matches(" (deleted)")
                .to_string()
        })
        .unwrap_or_default();
    if let Some(r) = by_name(comm)
        .or_else(|| by_name(&first_arg(proc_root, pid)))
        .or_else(|| by_name(&exe))
    {
        return Some(r);
    }
    if let Some(r) = std::fs::read_to_string(dir.join("maps"))
        .ok()
        .and_then(|m| by_maps(&m))
    {
        return Some(r);
    }
    // A kernel thread has no executable; a helper is not the application.
    if exe.is_empty() || HELPERS.contains(&base(&exe)) || HELPERS.contains(&comm) {
        return None;
    }
    let mut file = std::fs::File::open(dir.join("exe")).ok()?;
    by_elf(&mut file)
}

/// The pod UID and container ID a process runs in, from its cgroup path.
fn container_of(proc_root: &Path, pid: u32) -> Option<(String, String)> {
    let cg = std::fs::read_to_string(proc_root.join(pid.to_string()).join("cgroup")).ok()?;
    let line = cg.lines().find(|l| l.contains("pod"))?;
    let path = line.rsplit(':').next()?;
    let mut uid = None;
    let mut id = None;
    for part in path.split('/') {
        if let Some(u) = crate::cgroup::pod_uid(part) {
            uid = Some(u);
        }
        if let Some(c) = crate::cgroup::container_id(part) {
            id = Some(c.to_string());
        }
    }
    Some((uid?, id?))
}

/// Picks the container's runtime among what its processes run.
pub fn pick(found: &[&'static str]) -> Option<&'static str> {
    RUNTIMES.iter().copied().find(|r| found.contains(r))
}

pub struct Languages {
    proc_root: PathBuf,
    /// pid → (start time, runtime): a pid is classified once per start.
    seen: HashMap<u32, (u64, Option<&'static str>)>,
    /// (pod UID, container ID) → runtime, from the last walk.
    containers: BTreeMap<(String, String), &'static str>,
    last: Option<Instant>,
}

impl Languages {
    pub fn new(proc_root: &Path) -> Languages {
        Languages {
            proc_root: proc_root.to_path_buf(),
            seen: HashMap::new(),
            containers: BTreeMap::new(),
            last: None,
        }
    }

    fn walk(&mut self) {
        let Ok(dir) = std::fs::read_dir(&self.proc_root) else {
            return;
        };
        let mut alive = HashMap::new();
        let mut found: BTreeMap<(String, String), Vec<&'static str>> = BTreeMap::new();
        for entry in dir.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            let Some(sample) = crate::processes::parse_stat(&stat) else {
                continue;
            };
            // A process outside any pod (the node's own) is never classified.
            let key = container_of(&self.proc_root, pid);
            let runtime = match self.seen.get(&pid) {
                Some((start, runtime)) if *start == sample.start_ticks => *runtime,
                _ if key.is_none() => None,
                _ => classify(&self.proc_root, pid, &sample.comm),
            };
            alive.insert(pid, (sample.start_ticks, runtime));
            if let (Some(runtime), Some(key)) = (runtime, key) {
                found.entry(key).or_default().push(runtime);
            }
        }
        self.seen = alive;
        self.containers = found
            .into_iter()
            .filter_map(|(k, list)| pick(&list).map(|r| (k, r)))
            .collect();
    }

    pub fn collect(&mut self, pods: &[Pod], out: &mut Out) {
        if self.last.is_none_or(|t| t.elapsed() >= RESCAN) {
            self.walk();
            self.last = Some(Instant::now());
        }
        emit(&self.containers, pods, out);
    }
}

fn emit(containers: &BTreeMap<(String, String), &'static str>, pods: &[Pod], out: &mut Out) {
    let by_uid: HashMap<&str, &Pod> = pods.iter().map(|p| (p.cgroup_uid.as_str(), p)).collect();
    for ((uid, id), runtime) in containers {
        let Some(pod) = by_uid.get(uid.as_str()) else {
            continue;
        };
        if !crate::system::sent(&pod.namespace) {
            continue;
        }
        let Some(container) = pod.containers.get(id) else {
            continue;
        };
        out.gauge(
            "artemis_container_runtime",
            labels!("component" => "apm", "namespace" => pod.namespace, "pod" => pod.name, "container" => container, "runtime" => runtime),
            1.0,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_first_arguments() {
        assert_eq!(by_name("java"), Some("java"));
        assert_eq!(by_name("/usr/lib/jvm/bin/java"), Some("java"));
        assert_eq!(by_name("node"), Some("nodejs"));
        assert_eq!(by_name("next-server (v1"), Some("nodejs"));
        assert_eq!(by_name("python3.11"), Some("python"));
        assert_eq!(by_name("/usr/local/bin/python"), Some("python"));
        assert_eq!(by_name("gunicorn"), Some("python"));
        assert_eq!(by_name("dotnet"), Some("dotnet"));
        assert_eq!(by_name("pythonista"), None);
        assert_eq!(by_name("nginx"), Some("nginx"));
        assert_eq!(by_name("sh"), None);
        assert_eq!(by_name(""), None);
    }

    #[test]
    fn mapped_libraries() {
        let jvm = "7f00-7f10 r-xp 00000000 08:01 123 /opt/java/openjdk/lib/server/libjvm.so\n";
        assert_eq!(by_maps(jvm), Some("java"));
        let clr = "7f00-7f10 r-xp 00000000 08:01 1 /usr/share/dotnet/shared/Microsoft.NETCore.App/8.0.0/libcoreclr.so\n";
        assert_eq!(by_maps(clr), Some("dotnet"));
        assert_eq!(by_maps("7f00-7f10 rw-p 00000000 00:00 0 \n"), None);
        assert_eq!(
            by_maps("7f00-7f10 r-xp 0 08:01 1 /usr/lib/libpython3.11.so.1.0\n"),
            Some("python")
        );
    }

    /// A 64-bit little-endian ELF with the named sections and, for
    /// `.comment`, the given text.
    fn elf(sections: &[&str], comment: &[u8]) -> Vec<u8> {
        let mut names = vec![0u8];
        let mut at = vec![];
        for s in sections.iter().chain([".shstrtab"].iter()) {
            at.push(names.len() as u32);
            names.extend_from_slice(s.as_bytes());
            names.push(0);
        }
        let comment_off = 64u64;
        let names_off = comment_off + comment.len() as u64;
        let shoff = names_off + names.len() as u64;
        let shnum = at.len() + 1;
        let mut f = vec![0u8; 64];
        f[..4].copy_from_slice(b"\x7fELF");
        f[4] = 2;
        f[5] = 1;
        f[0x28..0x30].copy_from_slice(&shoff.to_le_bytes());
        f[0x3A..0x3C].copy_from_slice(&64u16.to_le_bytes());
        f[0x3C..0x3E].copy_from_slice(&(shnum as u16).to_le_bytes());
        f[0x3E..0x40].copy_from_slice(&((shnum - 1) as u16).to_le_bytes());
        f.extend_from_slice(comment);
        f.extend_from_slice(&names);
        f.extend_from_slice(&[0u8; 64]);
        for (i, name) in at.iter().enumerate() {
            let mut h = [0u8; 64];
            h[..4].copy_from_slice(&name.to_le_bytes());
            let (off, size) = if i == at.len() - 1 {
                (names_off, names.len() as u64)
            } else if sections[i] == ".comment" {
                (comment_off, comment.len() as u64)
            } else {
                (0, 0)
            };
            h[0x18..0x20].copy_from_slice(&off.to_le_bytes());
            h[0x20..0x28].copy_from_slice(&size.to_le_bytes());
            f.extend_from_slice(&h);
        }
        f
    }

    #[test]
    fn compiled_executables() {
        let probe = |b: Vec<u8>| by_elf(&mut std::io::Cursor::new(b));
        assert_eq!(
            probe(elf(&[".text", ".gopclntab", ".go.buildinfo"], b"")),
            Some("go")
        );
        assert_eq!(probe(elf(&[".note.go.buildid", ".text"], b"")), Some("go"));
        assert_eq!(
            probe(elf(
                &[".text", ".comment"],
                b"GCC: (Debian 12.2.0)\0rustc version 1.83.0\0"
            )),
            Some("rust")
        );
        assert_eq!(
            probe(elf(&[".text", ".comment"], b"GCC: (Alpine 13.2.1)\0")),
            Some("native")
        );
        assert_eq!(probe(elf(&[".text"], b"")), Some("native"));
        // A shell script or a truncated file says nothing.
        assert_eq!(probe(b"#!/bin/sh\nexec /app\n".to_vec()), None);
        assert_eq!(probe(b"\x7fELF".to_vec()), None);
        // Section headers stripped away: compiled, nothing more.
        let mut stripped = elf(&[".text"], b"");
        stripped[0x28..0x30].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(probe(stripped), Some("native"));
    }

    #[test]
    fn interpreters_and_servers_by_name() {
        for (name, runtime) in [
            ("php-fpm8.2", "php"),
            ("php-fpm: pool www", "php"),
            ("php", "php"),
            ("/usr/local/bin/php8.3", "php"),
            ("ruby", "ruby"),
            ("ruby3.2", "ruby"),
            ("puma 6.4.0 (tcp://0.0.0.0:3000) [app]", "ruby"),
            ("sidekiq", "ruby"),
            ("beam.smp", "erlang"),
            ("deno", "deno"),
            ("perl", "perl"),
            ("perl5.36", "perl"),
            ("uwsgi", "python"),
            ("PM2 v5.3.0: God Daemon (/root/.pm2)", "nodejs"),
            ("nginx: worker process", "nginx"),
            ("/usr/sbin/nginx", "nginx"),
            ("httpd", "httpd"),
            ("apache2", "httpd"),
            ("postgres", "native"),
        ] {
            assert_eq!(by_name(name), Some(runtime), "{name}");
        }
        assert_eq!(by_name("redis-server"), Some("native"));
        assert_eq!(by_name("phpstorm"), None);
        assert_eq!(by_name("rubyish"), None);
        assert_eq!(by_name("perlite"), None);
    }

    #[test]
    fn more_mapped_runtimes() {
        let line = |p: &str| format!("7f00-7f10 r-xp 00000000 08:01 1 {p}\n");
        assert_eq!(by_maps(&line("/memfd:doublemapper")), Some("dotnet"));
        assert_eq!(by_maps(&line("/app/libclrjit.so")), Some("dotnet"));
        assert_eq!(by_maps(&line("/usr/lib/libruby.so.3.2")), Some("ruby"));
        assert_eq!(
            by_maps(&line("/usr/lib/apache2/modules/libphp8.2.so")),
            Some("php")
        );
        assert_eq!(by_maps(&line("/usr/lib/libstdc++.so.6")), None);
    }

    #[test]
    fn the_application_runtime_wins() {
        assert_eq!(pick(&["native", "nginx", "php"]), Some("php"));
        assert_eq!(pick(&["nginx", "go"]), Some("go"));
        assert_eq!(pick(&["native"]), Some("native"));
        assert_eq!(pick(&["python", "java"]), Some("java"));
        assert_eq!(pick(&["nodejs"]), Some("nodejs"));
        assert_eq!(pick(&[]), None);
    }

    #[test]
    fn reads_a_proc_tree() {
        let root = std::env::temp_dir().join(format!("artemis-lang-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let uid = "3a6c2aeb-d466-4370-a663-2269b141d744";
        let cid = "a".repeat(64);
        let cg = format!("0::/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod{}.slice/cri-containerd-{cid}.scope\n", uid.replace('-', "_"));
        for (pid, comm, argv0) in [(10u32, "sh", "/bin/sh"), (11, "java", "java")] {
            let d = root.join(pid.to_string());
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(
                d.join("stat"),
                format!("{pid} ({comm}) S 1 1 1 0 -1 0 0 0 0 0 5 5 0 0 20 0 1 0 100 0 10 0"),
            )
            .unwrap();
            std::fs::write(d.join("cmdline"), format!("{argv0}\0-jar\0app.jar\0")).unwrap();
            std::fs::write(d.join("cgroup"), &cg).unwrap();
        }
        let mut l = Languages::new(&root);
        let mut pod = Pod {
            namespace: "orders".into(),
            name: "orders-api-1".into(),
            cgroup_uid: uid.to_string(),
            ..Default::default()
        };
        pod.containers.insert(cid.clone(), "app".to_string());
        let mut out = Out::default();
        l.collect(&[pod], &mut out);
        let points = &out.families["artemis_container_runtime"].points;
        assert_eq!(points.len(), 1);
        let labels: BTreeMap<_, _> = points[0].0.iter().cloned().collect();
        assert_eq!(labels["runtime"], "java");
        assert_eq!(labels["container"], "app");
        assert_eq!(labels["pod"], "orders-api-1");
        let _ = std::fs::remove_dir_all(&root);
    }
}
