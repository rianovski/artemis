//! Software bill of materials for the images running on this node, read
//! from each container's own filesystem (`/proc/<pid>/root`), so no image is
//! pulled and private registries need no credentials. One line per image
//! digest and day goes to the hub (`source="artemis-sbom"`), where the
//! matcher (`artemis-sensor vulns`) compares it with the vulnerability feeds.
//!
//! Read: the OS (`/etc/os-release`), dpkg, apk, Go modules in the main
//! binary, npm packages, Python distributions and Maven jars. RPM databases
//! are counted, not read yet. Only package names and versions leave the
//! agent; the image is named by its repository path without the registry.
//!
//! `artemis_container_image_info{namespace, workload, workload_kind,
//! container, image_id, image_tag}` says which workload runs which digest,
//! for the matcher's per-workload counts, and the tag it was deployed as
//! (only the tag: never the registry or the repository path), which
//! Artemis Insight shows as the service's version.

use crate::kube::Pod;
use crate::model::Out;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// One package: ecosystem as OSV names it (without the release), name, version.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct Package(pub &'static str, pub String, pub String);

/// The digest part of an image id (`…@sha256:abc` or `sha256:abc`).
pub fn digest(image_id: &str) -> Option<&str> {
    let d = image_id.rsplit('@').next().unwrap_or(image_id);
    let d = d.strip_prefix("docker-pullable://").unwrap_or(d);
    d.starts_with("sha256:").then_some(d)
}

/// An image reference without its registry host (`registry.example.com/a/b:1` → `a/b:1`).
pub fn repository(image: &str) -> String {
    match image.split_once('/') {
        Some((first, rest))
            if first.contains('.') || first.contains(':') || first == "localhost" =>
        {
            rest.to_string()
        }
        _ => image.to_string(),
    }
}

/// The tag of an image reference (`registry/a/b:1.4.2@sha256:…` → `1.4.2`),
/// when it has one that is a valid Docker tag; never the registry or path.
pub fn tag(image: &str) -> Option<&str> {
    let image = image.split('@').next().unwrap_or(image);
    let last = image.rsplit('/').next().unwrap_or(image);
    let (_, t) = last.rsplit_once(':')?;
    let valid = !t.is_empty()
        && t.len() <= 128
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-')
        && !t.starts_with('.')
        && !t.starts_with('-');
    valid.then_some(t)
}

/// `Deployment`/`StatefulSet`/… and its name, as the posture series name them.
pub fn workload_of(pod: &Pod) -> (String, String) {
    let Some((kind, name)) = pod.owners.first() else {
        return ("Pod".into(), pod.name.clone());
    };
    if kind == "ReplicaSet" {
        if let Some((base, hash)) = name.rsplit_once('-') {
            if (5..=10).contains(&hash.len())
                && hash
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            {
                return ("Deployment".into(), base.to_string());
            }
        }
    }
    if kind == "Job" {
        if let Some((base, stamp)) = name.rsplit_once('-') {
            if stamp.len() >= 8 && stamp.bytes().all(|b| b.is_ascii_digit()) {
                return ("CronJob".into(), base.to_string());
            }
        }
    }
    (kind.clone(), name.clone())
}

/// Which workload runs which image digest on this node.
pub fn image_info(pods: &[Pod], out: &mut Out) {
    let mut seen = BTreeSet::new();
    for p in pods {
        let (kind, workload) = workload_of(p);
        for (id, name) in &p.containers {
            let Some((image, image_id)) = p.images.get(id) else {
                continue;
            };
            let Some(d) = digest(image_id) else { continue };
            if seen.insert((
                p.namespace.clone(),
                workload.clone(),
                name.clone(),
                d.to_string(),
            )) {
                out.gauge(
                    "artemis_container_image_info",
                    vec![
                        ("namespace", p.namespace.clone()),
                        ("workload", workload.clone()),
                        ("workload_kind", kind.clone()),
                        ("container", name.clone()),
                        ("image_id", d.to_string()),
                        ("image_tag", tag(image).unwrap_or_default().to_string()),
                    ],
                    1.0,
                );
            }
        }
    }
}

// --- Package databases ---

fn read_limited(path: &Path, max: u64) -> Option<String> {
    let f = std::fs::File::open(path).ok()?;
    let mut s = String::new();
    f.take(max).read_to_string(&mut s).ok()?;
    Some(s)
}

/// `ID` and `VERSION_ID` of os-release.
pub fn os_release(text: &str) -> (String, String) {
    let mut id = String::new();
    let mut version = String::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            let v = v.trim().trim_matches('"').to_string();
            match k.trim() {
                "ID" => id = v,
                "VERSION_ID" => version = v,
                _ => {}
            }
        }
    }
    (id, version)
}

/// dpkg's status file: installed packages, by source package when it has
/// one (the feeds name source packages), and the binary version.
pub fn dpkg(text: &str) -> Vec<Package> {
    let mut out = Vec::new();
    for para in text.split("\n\n") {
        let (mut name, mut version, mut source, mut installed) = ("", "", "", true);
        for line in para.lines() {
            if let Some(v) = line.strip_prefix("Package: ") {
                name = v.trim();
            } else if let Some(v) = line.strip_prefix("Version: ") {
                version = v.trim();
            } else if let Some(v) = line.strip_prefix("Source: ") {
                source = v.trim();
            } else if let Some(v) = line.strip_prefix("Status: ") {
                installed = v.contains("installed")
                    && !v.contains("not-installed")
                    && !v.contains("config-files");
            }
        }
        if name.is_empty() || version.is_empty() || !installed {
            continue;
        }
        // `Source: openssl (3.0.11-1)` carries the source's own version.
        let (src, src_version) = match source.split_once(" (") {
            Some((s, v)) => (s.trim(), v.trim_end_matches(')').trim()),
            None => (source, version),
        };
        let (n, v) = if src.is_empty() {
            (name, version)
        } else {
            (src, src_version)
        };
        out.push(Package("deb", n.to_string(), v.to_string()));
    }
    out.sort();
    out.dedup();
    out
}

/// apk's installed database, by origin (source) package.
pub fn apk(text: &str) -> Vec<Package> {
    let mut out = Vec::new();
    for para in text.split("\n\n") {
        let (mut name, mut version, mut origin) = ("", "", "");
        for line in para.lines() {
            match line.split_once(':') {
                Some(("P", v)) => name = v,
                Some(("V", v)) => version = v,
                Some(("o", v)) => origin = v,
                _ => {}
            }
        }
        if !name.is_empty() && !version.is_empty() {
            let n = if origin.is_empty() { name } else { origin };
            out.push(Package("apk", n.to_string(), version.to_string()));
        }
    }
    out.sort();
    out.dedup();
    out
}

fn uvarint(b: &[u8]) -> Option<(u64, usize)> {
    let mut x = 0u64;
    for (i, byte) in b.iter().enumerate().take(10) {
        x |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((x, i + 1));
        }
    }
    None
}

/// A Go binary's module list (`go version -m`), from its build info: the Go
/// toolchain as `stdlib` and every dependency. Only the inline format (Go
/// 1.18 and later) is read.
pub fn go_modules(data: &[u8]) -> Vec<Package> {
    const MAGIC: &[u8] = b"\xff Go buildinf:";
    let Some(at) = data.windows(MAGIC.len()).position(|w| w == MAGIC) else {
        return Vec::new();
    };
    let header = &data[at..];
    if header.len() < 32 || header[15] & 2 == 0 {
        return Vec::new();
    }
    let mut rest = &header[32..];
    let mut strings = Vec::new();
    for _ in 0..2 {
        let Some((n, used)) = uvarint(rest) else {
            return Vec::new();
        };
        let n = n as usize;
        if rest.len() < used + n {
            return Vec::new();
        }
        strings.push(String::from_utf8_lossy(&rest[used..used + n]).into_owned());
        rest = &rest[used + n..];
    }
    let mut out = Vec::new();
    let toolchain = strings[0].trim_start_matches("go");
    if !toolchain.is_empty() {
        out.push(Package(
            "go",
            "stdlib".into(),
            toolchain.split(' ').next().unwrap_or(toolchain).to_string(),
        ));
    }
    for line in strings[1].lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() >= 3 && (f[0] == "dep" || f[0] == "=>") && f[2].starts_with('v') {
            out.push(Package("go", f[1].to_string(), f[2].to_string()));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// `name` and `version` of a package.json.
fn npm_manifest(text: &str) -> Option<Package> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let name = v["name"].as_str()?;
    let version = v["version"].as_str()?;
    Some(Package("npm", name.to_string(), version.to_string()))
}

/// `Name` and `Version` of a Python distribution's METADATA.
fn python_metadata(text: &str) -> Option<Package> {
    let mut name = None;
    let mut version = None;
    for line in text.lines() {
        if line.is_empty() {
            break;
        }
        if let Some(v) = line.strip_prefix("Name: ") {
            name = Some(v.trim());
        } else if let Some(v) = line.strip_prefix("Version: ") {
            version = Some(v.trim());
        }
    }
    Some(Package("pypi", name?.to_string(), version?.to_string()))
}

/// Bytes read by offset: a jar in memory, or a stretch of a file (a jar on
/// disk, or a jar stored inside it), so a large jar is never read whole.
pub trait ReadAt {
    fn size(&self) -> u64;
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>>;
}

impl ReadAt for [u8] {
    fn size(&self) -> u64 {
        self.len() as u64
    }
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let start = usize::try_from(offset).ok()?;
        self.get(start..start.checked_add(len)?).map(<[u8]>::to_vec)
    }
}

/// `len` bytes of a file from `base`.
pub struct FileWindow<'a> {
    pub file: &'a std::fs::File,
    pub base: u64,
    pub len: u64,
}

impl ReadAt for FileWindow<'_> {
    fn size(&self) -> u64 {
        self.len
    }
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        if offset.checked_add(len as u64)? > self.len {
            return None;
        }
        let mut buf = vec![0; len];
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            self.file.read_exact_at(&mut buf, self.base + offset).ok()?;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            let mut done = 0;
            while done < len {
                let n = self
                    .file
                    .seek_read(&mut buf[done..], self.base + offset + done as u64)
                    .ok()?;
                if n == 0 {
                    return None;
                }
                done += n;
            }
        }
        Some(buf)
    }
}

/// Largest compressed nested jar inflated in memory; stored ones (Spring
/// Boot's) are read in place whatever their size.
const MAX_NESTED_DEFLATED: usize = 16 << 20;
/// Largest central directory read.
const MAX_CENTRAL: usize = 16 << 20;

/// Maven coordinates from the `pom.properties` entries of a jar (a zip),
/// nested jars (Spring Boot's `BOOT-INF/lib`) included. Only the central
/// directory and the entries wanted are read.
#[cfg(test)]
pub fn jar_packages<R: ReadAt + ?Sized>(data: &R, depth: usize, out: &mut Vec<Package>) {
    jar_packages_in(data, None, depth, out)
}

fn jar_packages_in<R: ReadAt + ?Sized>(
    data: &R,
    file: Option<(&std::fs::File, u64)>,
    depth: usize,
    out: &mut Vec<Package>,
) {
    let size = data.size();
    // The central directory's end record is in the last 64 KiB + 22 bytes.
    let tail_len = size.min(65_557);
    let Some(tail) = data.read_at(size - tail_len, tail_len as usize) else {
        return;
    };
    let Some(eocd) = tail.windows(4).rposition(|w| w == b"PK\x05\x06") else {
        return;
    };
    let le16 = |b: &[u8], p: usize| {
        b.get(p..p + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
    };
    let le32 = |b: &[u8], p: usize| {
        b.get(p..p + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    let (Some(entries), Some(cd_size), Some(cd_off)) = (
        le16(&tail, eocd + 10),
        le32(&tail, eocd + 12),
        le32(&tail, eocd + 16),
    ) else {
        return;
    };
    if cd_size > MAX_CENTRAL {
        return;
    }
    let Some(cd) = data.read_at(cd_off as u64, cd_size) else {
        return;
    };
    let mut p = 0;
    for _ in 0..entries {
        if cd.get(p..p + 4) != Some(b"PK\x01\x02") {
            return;
        }
        let (Some(method), Some(csize), Some(nlen), Some(xlen), Some(clen), Some(local)) = (
            le16(&cd, p + 10),
            le32(&cd, p + 20),
            le16(&cd, p + 28),
            le16(&cd, p + 30),
            le16(&cd, p + 32),
            le32(&cd, p + 42),
        ) else {
            return;
        };
        let name =
            String::from_utf8_lossy(cd.get(p + 46..p + 46 + nlen).unwrap_or_default()).into_owned();
        p += 46 + nlen + xlen + clen;
        let wanted_props = name.starts_with("META-INF/maven/") && name.ends_with("/pom.properties");
        let nested = depth == 0 && name.ends_with(".jar");
        if !wanted_props && !nested {
            continue;
        }
        let Some(header) = data.read_at(local as u64, 30) else {
            continue;
        };
        let (Some(lnlen), Some(lxlen)) = (le16(&header, 26), le16(&header, 28)) else {
            continue;
        };
        let start = (local + 30 + lnlen + lxlen) as u64;
        if nested && method == 0 {
            if let Some((f, base)) = file {
                let window = FileWindow {
                    file: f,
                    base: base + start,
                    len: csize as u64,
                };
                if start + csize as u64 <= size {
                    jar_packages_in(&window, Some((f, base + start)), depth + 1, out);
                }
                continue;
            }
        }
        if (nested && csize > MAX_NESTED_DEFLATED) || (wanted_props && csize > 1 << 20) {
            continue;
        }
        let Some(raw) = data.read_at(start, csize) else {
            continue;
        };
        let body: Vec<u8> = match method {
            0 => raw,
            8 => {
                let mut v = Vec::new();
                if flate2::read::DeflateDecoder::new(&raw[..])
                    .take(32 << 20)
                    .read_to_end(&mut v)
                    .is_err()
                {
                    continue;
                }
                v
            }
            _ => continue,
        };
        if nested {
            jar_packages_in(&body[..], None, depth + 1, out);
            continue;
        }
        let text = String::from_utf8_lossy(&body);
        let get = |k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(k).map(|v| v.trim().to_string()))
        };
        if let (Some(g), Some(a), Some(v)) = (get("groupId="), get("artifactId="), get("version="))
        {
            out.push(Package("maven", format!("{g}:{a}"), v));
        }
    }
}

/// A jar on disk, read by offset.
fn jar_file(path: &Path, out: &mut Vec<Package>) {
    let Ok(f) = std::fs::File::open(path) else {
        return;
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return;
    };
    let window = FileWindow {
        file: &f,
        base: 0,
        len,
    };
    jar_packages_in(&window, Some((&f, 0)), 0, out);
}

/// A Go binary's build info, found by reading the file 4 MiB at a time.
fn go_modules_file(path: &Path) -> Vec<Package> {
    const MAGIC: &[u8] = b"\xff Go buildinf:";
    const CHUNK: usize = 4 << 20;
    let Ok(f) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(len) = f.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    let window = FileWindow {
        file: &f,
        base: 0,
        len,
    };
    let mut offset = 0u64;
    while offset < len.min(1 << 30) {
        let n = CHUNK.min((len - offset) as usize);
        let Some(chunk) = window.read_at(offset, n) else {
            break;
        };
        if let Some(at) = chunk.windows(MAGIC.len()).position(|w| w == MAGIC) {
            let start = offset + at as u64;
            let n = (1usize << 20).min((len - start) as usize);
            return window
                .read_at(start, n)
                .map(|b| go_modules(&b))
                .unwrap_or_default();
        }
        if n < CHUNK {
            break;
        }
        offset += (CHUNK - MAGIC.len()) as u64;
    }
    Vec::new()
}

/// Where applications keep their language packages; walked a few levels deep.
const APP_DIRS: &[&str] = &[
    "/app",
    "/usr/src/app",
    "/opt",
    "/srv",
    "/home",
    "/workspace",
    "/usr/lib/node_modules",
    "/usr/local/lib",
    "/usr/lib/python3",
    "/deployments",
];
const MAX_FILES: usize = 20_000;

fn walk(dir: &Path, depth: usize, seen: &mut usize, found: &mut Vec<PathBuf>) {
    if depth == 0 || *seen >= MAX_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        *seen += 1;
        if *seen >= MAX_FILES {
            return;
        }
        let Ok(t) = e.file_type() else { continue };
        let path = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        if t.is_symlink() {
            continue;
        }
        if t.is_dir() {
            if name == "proc" || name == "sys" || name == ".git" {
                continue;
            }
            if name.ends_with(".dist-info") {
                found.push(path.join("METADATA"));
                continue;
            }
            walk(&path, depth - 1, seen, found);
        } else if name == "package.json"
            && path.parent().and_then(|p| p.parent()).is_some_and(|p| {
                p.ends_with("node_modules")
                    || p.parent().is_some_and(|q| q.ends_with("node_modules"))
            })
            || name.ends_with(".jar")
        {
            found.push(path);
        }
    }
}

/// Everything readable in one container's root filesystem.
pub fn read_root(
    root: &Path,
    exe: Option<&Path>,
) -> (String, Vec<Package>, BTreeMap<&'static str, usize>) {
    let mut packages = Vec::new();
    let mut notes = BTreeMap::new();
    let os = read_limited(&root.join("etc/os-release"), 8192)
        .or_else(|| read_limited(&root.join("usr/lib/os-release"), 8192))
        .map(|t| os_release(&t))
        .unwrap_or_default();
    if let Some(t) = read_limited(&root.join("var/lib/dpkg/status"), 32 << 20) {
        packages.extend(dpkg(&t));
    }
    if let Ok(dir) = std::fs::read_dir(root.join("var/lib/dpkg/status.d")) {
        for e in dir.flatten() {
            if let Some(t) = read_limited(&e.path(), 1 << 20) {
                packages.extend(dpkg(&t));
            }
        }
    }
    if let Some(t) = read_limited(&root.join("lib/apk/db/installed"), 32 << 20) {
        packages.extend(apk(&t));
    }
    // RHEL 9 and its rebuilds keep rpmdb.sqlite; RHEL 8 and older a
    // Berkeley DB, which is not read.
    let sqlite = [
        "var/lib/rpm/rpmdb.sqlite",
        "usr/lib/sysimage/rpm/rpmdb.sqlite",
    ]
    .iter()
    .map(|p| root.join(p))
    .find(|p| p.exists());
    match sqlite.and_then(|p| crate::rpmdb::packages(&p)) {
        Some(found) => packages.extend(found),
        None if root.join("var/lib/rpm/Packages").exists()
            || root.join("var/lib/rpm/rpmdb.sqlite").exists() =>
        {
            *notes.entry("rpm_unread").or_default() += 1;
        }
        None => {}
    }
    if let Some(exe) = exe {
        packages.extend(go_modules_file(exe));
    }
    let mut found = Vec::new();
    let mut seen = 0;
    for d in APP_DIRS {
        walk(
            &root.join(d.trim_start_matches('/')),
            7,
            &mut seen,
            &mut found,
        );
    }
    for path in found {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name == "package.json" {
            if let Some(p) = read_limited(&path, 1 << 20).and_then(|t| npm_manifest(&t)) {
                packages.push(p);
            }
        } else if name == "METADATA" {
            if let Some(p) = read_limited(&path, 1 << 20).and_then(|t| python_metadata(&t)) {
                packages.push(p);
            }
        } else if name.ends_with(".jar") {
            jar_file(&path, &mut packages);
        }
    }
    packages.sort();
    packages.dedup();
    let os = if os.0.is_empty() {
        String::new()
    } else {
        format!("{}:{}", os.0, os.1)
    };
    (os, packages, notes)
}

#[derive(serde::Serialize)]
struct Line<'a> {
    event: &'static str,
    image_id: &'a str,
    image: String,
    os: &'a str,
    packages: &'a [Package],
}

/// The JSON line one image's SBOM is sent as.
pub fn line(image_id: &str, image: &str, os: &str, packages: &[Package]) -> String {
    serde_json::to_string(&Line {
        event: "sbom",
        image_id,
        image: repository(image),
        os,
        packages,
    })
    .unwrap_or_default()
}

/// A digest's SBOM is sent again after this long, so the hub's copy stays fresh.
const RESEND_S: f64 = 86_400.0;

pub struct Shared {
    pub lines: Mutex<VecDeque<String>>,
    pub images: Mutex<(usize, usize, usize)>,
    /// On a VM, the digest the host's own packages are sent under and its
    /// OS (phase 18.4).
    pub host_image: Mutex<Option<(String, String)>>,
}

/// A host scanned as if it were an image: its root, and the name it is
/// sent under (`host/<name>`).
pub struct HostScan {
    pub root: PathBuf,
    pub name: String,
}

/// The digest a host's SBOM is sent under: its packages' hash, so an update
/// is a new SBOM and an unchanged host is not sent again.
pub fn host_digest(os: &str, packages: &[Package]) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    ctx.update(os.as_bytes());
    for Package(e, n, v) in packages {
        for part in [*e, n.as_str(), v.as_str()] {
            ctx.update(part.as_bytes());
            ctx.update(b"\0");
        }
    }
    let hex: String = ctx
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hex}")
}

/// How often a host's own packages are read again.
const HOST_EVERY_S: f64 = 6.0 * 3600.0;

fn now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Reads the SBOM of every new digest on this node every `every`, in a
/// thread of its own; the logs thread sends what it finds.
pub fn start(
    host_proc: PathBuf,
    pods: Arc<Mutex<Vec<Pod>>>,
    state: PathBuf,
    every: Duration,
    host: Option<HostScan>,
) -> Arc<Shared> {
    let shared = Arc::new(Shared {
        lines: Mutex::new(VecDeque::new()),
        images: Mutex::new((0, 0, 0)),
        host_image: Mutex::new(None),
    });
    let out = Arc::clone(&shared);
    let _ = std::thread::Builder::new()
        .name("sbom".into())
        .spawn(move || {
            let mut sent: HashMap<String, f64> = std::fs::read(&state)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            // Let the pod list arrive first.
            std::thread::sleep(Duration::from_secs(60));
            let mut host_read = f64::MIN;
            loop {
                let current = pods.lock().map(|p| p.clone()).unwrap_or_default();
                let (mut scanned, mut rpm) = scan(&host_proc, &current, &mut sent, &out);
                if let Some(h) = host
                    .as_ref()
                    .filter(|_| now_s() - host_read >= HOST_EVERY_S)
                {
                    host_read = now_s();
                    if let Some((s, r)) = scan_host(h, &mut sent, &out) {
                        scanned += s;
                        rpm += r;
                    }
                }
                sent.retain(|_, at| now_s() - *at < 7.0 * RESEND_S);
                if let Ok(bytes) = serde_json::to_vec(&sent) {
                    let _ = std::fs::write(&state, bytes);
                }
                if let Ok(mut i) = out.images.lock() {
                    *i = (sent.len(), scanned, rpm);
                }
                std::thread::sleep(every);
            }
        });
    shared
}

/// The host's own packages (a VM): sent under their hash when new or due.
fn scan_host(
    h: &HostScan,
    sent: &mut HashMap<String, f64>,
    out: &Shared,
) -> Option<(usize, usize)> {
    let (os, packages, rpm) = read_root_isolated(&h.root, Path::new("/nonexistent"))?;
    if packages.is_empty() && os.is_empty() {
        return Some((1, rpm));
    }
    let d = host_digest(&os, &packages);
    if let Ok(mut image) = out.host_image.lock() {
        *image = Some((d.clone(), os.clone()));
    }
    if sent.get(&d).is_some_and(|at| now_s() - at < RESEND_S) {
        return Some((1, rpm));
    }
    let queued = out.lines.lock().is_ok_and(|mut lines| {
        let room = lines.len() < 500;
        if room {
            lines.push_back(line(&d, &format!("host/{}", h.name), &os, &packages));
        }
        room
    });
    if queued {
        sent.insert(d, now_s());
    }
    Some((1, rpm))
}

/// `artemis_container_image_info` for the host itself, so the hub's
/// vulnerability pages name it like a workload.
pub fn host_image_info(shared: &Shared, host: &str, out: &mut Out) {
    let Some((d, os)) = shared.host_image.lock().ok().and_then(|i| i.clone()) else {
        return;
    };
    out.gauge(
        "artemis_container_image_info",
        vec![
            ("namespace", host.to_string()),
            ("workload", host.to_string()),
            ("workload_kind", "Host".to_string()),
            ("container", "host".to_string()),
            ("image_id", d),
            ("image_tag", os),
        ],
        1.0,
    );
}

/// One pass: a process of every container whose digest is due, and its root.
fn scan(
    host_proc: &Path,
    pods: &[Pod],
    sent: &mut HashMap<String, f64>,
    out: &Shared,
) -> (usize, usize) {
    // container id → (image, digest)
    let mut wanted: HashMap<&str, (&str, &str)> = HashMap::new();
    for p in pods {
        for id in p.containers.keys() {
            if let Some((image, image_id)) = p.images.get(id) {
                if let Some(d) = digest(image_id) {
                    if sent.get(d).is_none_or(|at| now_s() - at >= RESEND_S) {
                        wanted.insert(id.as_str(), (image.as_str(), d));
                    }
                }
            }
        }
    }
    if wanted.is_empty() {
        return (0, 0);
    }
    let (mut scanned, mut rpm) = (0, 0);
    let Ok(dir) = std::fs::read_dir(host_proc) else {
        return (0, 0);
    };
    for entry in dir.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(cg) = std::fs::read_to_string(entry.path().join("cgroup")) else {
            continue;
        };
        let Some(id) = cg
            .lines()
            .find_map(|l| l.rsplit('/').find_map(crate::cgroup::container_id))
        else {
            continue;
        };
        let Some((image, d)) = wanted.get(id).copied() else {
            continue;
        };
        if sent.get(d).is_some_and(|at| now_s() - at < RESEND_S) {
            continue;
        }
        let root = host_proc.join(pid.to_string()).join("root");
        let exe = host_proc.join(pid.to_string()).join("exe");
        let found = read_root_isolated(&root, &exe);
        sent.insert(d.to_string(), now_s());
        scanned += 1;
        let Some((os, packages, rpm_unread)) = found else {
            continue;
        };
        rpm += rpm_unread;
        if packages.is_empty() && os.is_empty() {
            continue;
        }
        // A few MB waiting at most; an image left out is scanned next pass.
        let queued = out.lines.lock().is_ok_and(|mut lines| {
            let room = lines.len() < 500 && lines.iter().map(String::len).sum::<usize>() < 8 << 20;
            if room {
                lines.push_back(line(d, image, &os, &packages));
            }
            room
        });
        if !queued {
            sent.remove(d);
        }
    }
    (scanned, rpm)
}

/// Memory a scan may map: past it the scan fails, the agent does not.
#[cfg(unix)]
const SCAN_ADDRESS_SPACE: libc::rlim_t = 384 << 20;
/// How long one container's scan may take.
const SCAN_TIMEOUT: Duration = Duration::from_secs(120);

/// One container's packages, read by a child process (`artemis-sensor
/// sbom-scan`) whose address space is capped and which the kernel kills
/// first under memory pressure, so a large image can never take the agent
/// down with it; freed scan memory also goes back with the child.
#[cfg(not(unix))]
fn read_root_isolated(root: &Path, exe: &Path) -> Option<(String, Vec<Package>, usize)> {
    let (os, packages, notes) = read_root(root, Some(exe));
    Some((os, packages, notes.values().sum()))
}

#[cfg(unix)]
fn read_root_isolated(root: &Path, exe: &Path) -> Option<(String, Vec<Package>, usize)> {
    use std::os::unix::process::CommandExt;
    let me = std::env::current_exe().ok()?;
    let mut cmd = std::process::Command::new(me);
    cmd.arg("sbom-scan")
        .arg(root)
        .arg(exe)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    // SAFETY: only async-signal-safe calls (open/write/close, setrlimit)
    // run between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            let fd = libc::open(c"/proc/self/oom_score_adj".as_ptr(), libc::O_WRONLY);
            if fd >= 0 {
                libc::write(fd, b"1000".as_ptr().cast(), 4);
                libc::close(fd);
            }
            let cap = libc::rlimit {
                rlim_cur: SCAN_ADDRESS_SPACE,
                rlim_max: SCAN_ADDRESS_SPACE,
            };
            libc::setrlimit(libc::RLIMIT_AS, &cap);
            Ok(())
        });
    }
    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stdout.take(64 << 20).read_to_string(&mut buf);
        buf
    });
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < SCAN_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(100))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    parse_scan(&reader.join().ok()?)
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ScanOut {
    os: String,
    packages: Vec<(String, String, String)>,
    rpm_unread: usize,
}

/// `artemis-sensor sbom-scan <root> <exe>`: the child's side.
pub fn scan_main(root: &Path, exe: &Path) {
    let (os, packages, notes) = read_root(root, Some(exe));
    let out = ScanOut {
        os,
        packages: packages
            .into_iter()
            .map(|Package(e, n, v)| (e.to_string(), n, v))
            .collect(),
        rpm_unread: notes.get("rpm_unread").copied().unwrap_or(0),
    };
    if let Ok(text) = serde_json::to_string(&out) {
        println!("{text}");
    }
}

fn parse_scan(text: &str) -> Option<(String, Vec<Package>, usize)> {
    let out: ScanOut = serde_json::from_str(text.trim()).ok()?;
    let eco = |e: &str| -> Option<&'static str> {
        ["deb", "apk", "rpm", "go", "npm", "pypi", "maven"]
            .into_iter()
            .find(|x| *x == e)
    };
    let packages = out
        .packages
        .into_iter()
        .filter_map(|(e, n, v)| Some(Package(eco(&e)?, n, v)))
        .collect();
    Some((out.os, packages, out.rpm_unread))
}

pub fn collect(shared: &Shared, out: &mut Out) {
    if let Ok(i) = shared.images.lock() {
        out.gauge("artemis_sbom_images", vec![], i.0 as f64);
        out.gauge("artemis_sbom_scanned_last", vec![], i.1 as f64);
        out.gauge("artemis_sbom_rpm_unread", vec![], i.2 as f64);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn host_digest_follows_the_packages() {
        use super::{host_digest, Package};
        let a = vec![Package("rpm", "bash".into(), "5.1.8-9.el9".into())];
        let b = vec![Package("rpm", "bash".into(), "5.1.8-10.el9".into())];
        let d = host_digest("rocky:9.4", &a);
        assert!(d.starts_with("sha256:") && d.len() == 71, "{d}");
        assert_eq!(d, host_digest("rocky:9.4", &a));
        assert_ne!(d, host_digest("rocky:9.4", &b));
        assert_eq!(super::digest(&d), Some(d.as_str()));
    }

    #[test]
    fn tag_is_only_the_tag() {
        use super::tag;
        assert_eq!(tag("registry.example.com/team/app:1.4.2"), Some("1.4.2"));
        assert_eq!(tag("localhost:5000/app:v2-rc.1"), Some("v2-rc.1"));
        assert_eq!(tag("app:latest@sha256:abcd"), Some("latest"));
        assert_eq!(tag("registry:5000/app"), None);
        assert_eq!(tag("app@sha256:abcd"), None);
        assert_eq!(tag("app"), None);
        assert_eq!(tag("app:bad/tag"), None);
        assert_eq!(tag("app:.hidden"), None);
    }

    use super::*;

    #[test]
    fn digests_and_repositories_lose_their_registry() {
        assert_eq!(digest("registry.example.com/a/b@sha256:abc"), Some("sha256:abc"));
        assert_eq!(digest("sha256:abc"), Some("sha256:abc"));
        assert_eq!(digest("docker-pullable://x@sha256:abc"), Some("sha256:abc"));
        assert_eq!(digest("abc"), None);
        assert_eq!(
            repository("registry.example.com/platform/kubescape:v4"),
            "platform/kubescape:v4"
        );
        assert_eq!(repository("library/nginx:1"), "library/nginx:1");
        assert_eq!(repository("localhost:5000/x"), "x");
    }

    #[test]
    fn dpkg_uses_source_packages_and_skips_removed_ones() {
        let t = "Package: libssl3\nStatus: install ok installed\nSource: openssl (3.0.11-1~deb12u2)\nVersion: 3.0.11-1~deb12u2\n\nPackage: bash\nStatus: install ok installed\nVersion: 5.2.15-2+b2\n\nPackage: old\nStatus: deinstall ok config-files\nVersion: 1\n";
        assert_eq!(
            dpkg(t),
            vec![
                Package("deb", "bash".into(), "5.2.15-2+b2".into()),
                Package("deb", "openssl".into(), "3.0.11-1~deb12u2".into())
            ]
        );
    }

    #[test]
    fn apk_uses_the_origin() {
        let t = "P:libcrypto3\nV:3.1.4-r5\no:openssl\n\nP:musl\nV:1.2.4-r2\no:musl\n";
        assert_eq!(
            apk(t),
            vec![
                Package("apk", "musl".into(), "1.2.4-r2".into()),
                Package("apk", "openssl".into(), "3.1.4-r5".into())
            ]
        );
    }

    #[test]
    fn os_release_gives_id_and_version() {
        assert_eq!(
            os_release("NAME=\"Debian\"\nID=debian\nVERSION_ID=\"12\"\n"),
            ("debian".into(), "12".into())
        );
    }

    #[test]
    fn go_build_info_lists_the_toolchain_and_modules() {
        let mods = "path\tex/app\nmod\tex/app\t(devel)\t\ndep\tgolang.org/x/net\tv0.20.0\th1:x\ndep\tgithub.com/a/b\tv1.2.3\th1:y\n";
        let mut data = b"junk".to_vec();
        let mut header = b"\xff Go buildinf:".to_vec();
        header.push(8);
        header.push(2);
        header.resize(32, 0);
        data.extend(header);
        for s in ["go1.22.4", mods] {
            data.push(s.len() as u8);
            data.extend(s.as_bytes());
        }
        let got = go_modules(&data);
        assert!(got.contains(&Package("go", "stdlib".into(), "1.22.4".into())));
        assert!(got.contains(&Package("go", "golang.org/x/net".into(), "v0.20.0".into())));
        assert_eq!(got.len(), 3);
    }

    #[test]
    fn python_and_npm_manifests() {
        assert_eq!(
            python_metadata("Metadata-Version: 2.1\nName: requests\nVersion: 2.31.0\n\nbody"),
            Some(Package("pypi", "requests".into(), "2.31.0".into()))
        );
        assert_eq!(
            npm_manifest(r#"{"name":"lodash","version":"4.17.20"}"#),
            Some(Package("npm", "lodash".into(), "4.17.20".into()))
        );
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut data = Vec::new();
        let mut central = Vec::new();
        for (name, body) in files {
            let offset = data.len() as u32;
            data.extend(b"PK\x03\x04");
            data.extend([20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            data.extend((body.len() as u32).to_le_bytes());
            data.extend((body.len() as u32).to_le_bytes());
            data.extend((name.len() as u16).to_le_bytes());
            data.extend([0, 0]);
            data.extend(name.as_bytes());
            data.extend(*body);
            central.extend(b"PK\x01\x02");
            central.extend([20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            central.extend((body.len() as u32).to_le_bytes());
            central.extend((body.len() as u32).to_le_bytes());
            central.extend((name.len() as u16).to_le_bytes());
            central.extend([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            central.extend(offset.to_le_bytes());
            central.extend(name.as_bytes());
        }
        let at = data.len() as u32;
        let n = files.len() as u16;
        data.extend(&central);
        data.extend(b"PK\x05\x06");
        data.extend([0, 0, 0, 0]);
        data.extend(n.to_le_bytes());
        data.extend(n.to_le_bytes());
        data.extend((central.len() as u32).to_le_bytes());
        data.extend(at.to_le_bytes());
        data.extend([0, 0]);
        data
    }

    #[test]
    fn jars_and_nested_jars_give_maven_coordinates() {
        let inner = zip_of(&[(
            "META-INF/maven/org.yaml/snakeyaml/pom.properties",
            b"groupId=org.yaml\nartifactId=snakeyaml\nversion=1.33\n",
        )]);
        let outer = zip_of(&[
            (
                "META-INF/maven/com.ex/app/pom.properties",
                b"version=1.0\ngroupId=com.ex\nartifactId=app\n",
            ),
            ("BOOT-INF/lib/snakeyaml-1.33.jar", &inner),
        ]);
        let want = vec![
            Package("maven", "com.ex:app".into(), "1.0".into()),
            Package("maven", "org.yaml:snakeyaml".into(), "1.33".into()),
        ];
        let mut out = Vec::new();
        jar_packages(&outer[..], 0, &mut out);
        assert_eq!(out, want);
        // The same jar on disk, its stored nested jar read in place.
        let dir = std::env::temp_dir().join(format!("artemis-sbom-jar-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("app.jar");
        std::fs::write(&path, &outer).unwrap();
        let mut from_file = Vec::new();
        jar_file(&path, &mut from_file);
        assert_eq!(from_file, want);
        // And a Go binary's build info found across the 4 MiB chunks.
        let mut bin = vec![0u8; (4 << 20) - 5];
        bin.extend(b"\xff Go buildinf:");
        bin.extend([8, 2]);
        bin.extend([0u8; 16]);
        let (v, m) = (
            "go1.22.4",
            "path\tx\ndep\tgolang.org/x/net\tv0.20.0\th1:abc\n",
        );
        bin.push(v.len() as u8);
        bin.extend(v.as_bytes());
        bin.push(m.len() as u8);
        bin.extend(m.as_bytes());
        let exe = dir.join("exe");
        std::fs::write(&exe, &bin).unwrap();
        let go = go_modules_file(&exe);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            go.contains(&Package("go", "golang.org/x/net".into(), "v0.20.0".into())),
            "{go:?}"
        );
        assert!(
            go.contains(&Package("go", "stdlib".into(), "1.22.4".into())),
            "{go:?}"
        );
    }

    #[test]
    fn a_scan_childs_answer_is_read_back() {
        let text = r#"{"os":"debian:12","packages":[["deb","bash","5.2"],["evil","x","1"]],"rpm_unread":0}"#;
        let (os, packages, rpm) = parse_scan(text).unwrap();
        assert_eq!(os, "debian:12");
        assert_eq!(packages, vec![Package("deb", "bash".into(), "5.2".into())]);
        assert_eq!(rpm, 0);
        assert!(parse_scan("").is_none());
    }

    #[test]
    fn the_line_is_json_without_the_registry() {
        let l = line(
            "sha256:abc",
            "registry.example.com/a/b:1",
            "debian:12",
            &[Package("deb", "bash".into(), "5".into())],
        );
        assert_eq!(
            l,
            r#"{"event":"sbom","image_id":"sha256:abc","image":"a/b:1","os":"debian:12","packages":[["deb","bash","5"]]}"#
        );
    }

    #[test]
    fn workloads_are_named_like_the_posture_series() {
        let mut p = Pod {
            name: "web-7d9f4c6b8-x2x".into(),
            ..Pod::default()
        };
        p.owners = vec![("ReplicaSet".into(), "web-7d9f4c6b8".into())];
        assert_eq!(workload_of(&p), ("Deployment".into(), "web".into()));
        p.owners = vec![("Job".into(), "backup-29384720".into())];
        assert_eq!(workload_of(&p), ("CronJob".into(), "backup".into()));
        p.owners = vec![];
        assert_eq!(workload_of(&p).0, "Pod");
    }
}
