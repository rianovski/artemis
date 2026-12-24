//! New scripts in web folders: a PHP, JSP or ASP file that the web server
//! itself wrote is how a web shell arrives. A deployment writes as another
//! user, or writes many files at once.
//!
//! Once a minute the folders a running web server serves are compared with
//! what they held a minute before. Only folders whose modification time
//! changed are read again. Containers are read through `/proc/<pid>/root`,
//! and every path is opened with `openat2` inside that root, so a link in a
//! container never leads to a file of the host. Files are never opened: a
//! signal carries the file's path (threat rule TD-013).

use crate::threat::WebServer as Server;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

/// Endings a web server or its application runtime runs as code.
const SCRIPTS: &[&str] = &[
    "php", "php3", "php4", "php5", "php7", "php8", "phtml", "phar", "jsp", "jspx", "jspf", "war",
    "asp", "aspx", "ashx", "asmx", "cfm",
];
/// Where web servers keep their sites unless told otherwise. `*` stands for
/// any part of one name.
const FOLDERS: &[&str] = &[
    "/var/www",
    "/srv/www",
    "/srv/http",
    "/usr/share/nginx/html",
    "/usr/local/apache2/htdocs",
    "/usr/local/tomcat/webapps",
    "/opt/tomcat/webapps",
    "/opt/tomcat*/webapps",
    "/var/lib/tomcat*/webapps",
    "/opt/bitnami/*/htdocs",
    "/home/*/public_html",
    "/usr/sap/*/J*/j2ee/cluster/apps/sap.com/irj/servlet_jsp/irj/root",
];
/// Configuration that names other folders (`root`, `DocumentRoot`): files,
/// or folders of files.
const CONFIGS: &[&str] = &[
    "/etc/nginx/nginx.conf",
    "/etc/nginx/conf.d",
    "/etc/nginx/sites-enabled",
    "/etc/apache2/sites-enabled",
    "/etc/httpd/conf",
    "/etc/httpd/conf.d",
    "/usr/local/apache2/conf",
];
/// Applications write scripts here as part of their work (compiled
/// templates, caches); package folders and repositories only cost time.
const SKIPPED: &[&str] = &[
    "cache",
    "caches",
    "templates_c",
    "compiled",
    "smarty",
    "twig",
    "node_modules",
    ".git",
];
/// More new scripts than this in one pass are an update of the application.
const DEPLOYMENT: usize = 20;
const MAX_DEPTH: usize = 16;
/// Folders watched for one web server, and on the whole machine.
const MAX_FOLDERS: usize = 20_000;
const MAX_ALL_FOLDERS: usize = 100_000;
/// The configuration is read again every this many passes.
const DISCOVER_EVERY: u32 = 10;
const MAX_CONFIG: u64 = 1 << 20;

/// A script that appeared, written by the web server's own user.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub server: Server,
    pub file: String,
}

fn is_script(name: &OsStr) -> bool {
    let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SCRIPTS.contains(&ext.to_ascii_lowercase().as_str())
}

/// The path as a log line may carry it: whoever wrote the file chose its name.
fn printable(path: &Path) -> String {
    let s: String = path
        .to_string_lossy()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "/._-+@%~".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    // The end tells more than the beginning; one character is one byte here.
    if s.len() > 300 {
        format!("...{}", &s[s.len() - 297..])
    } else {
        s
    }
}

/// A process's view of the file system.
struct Root(File);

impl Root {
    fn of(proc_root: &Path, pid: u32) -> std::io::Result<Root> {
        Ok(Root(File::open(
            proc_root.join(pid.to_string()).join("root"),
        )?))
    }

    /// Opens `path` as the process sees it, links included when `links`.
    fn open(&self, path: &Path, flags: i32, links: bool) -> std::io::Result<File> {
        // SAFETY: open_how is plain numbers, for which zero is valid.
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        how.flags = (flags | libc::O_CLOEXEC | libc::O_NONBLOCK) as u64;
        how.resolve = libc::RESOLVE_IN_ROOT
            | libc::RESOLVE_NO_MAGICLINKS
            | if links { 0 } else { libc::RESOLVE_NO_SYMLINKS };
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: the pointers live through the call and the size is theirs.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                self.0.as_raw_fd(),
                path.as_ptr(),
                &how,
                std::mem::size_of::<libc::open_how>(),
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: a new descriptor that nothing else owns.
        Ok(unsafe { File::from_raw_fd(fd as i32) })
    }

    fn folder(&self, path: &Path, links: bool) -> std::io::Result<File> {
        self.open(path, libc::O_RDONLY | libc::O_DIRECTORY, links)
    }

    /// A folder's real path in this root, links resolved.
    fn real(&self, path: &Path) -> Option<PathBuf> {
        let dir = self.folder(path, true).ok()?;
        let real = std::fs::read_link(format!("/proc/self/fd/{}", dir.as_raw_fd())).ok()?;
        // A mount namespace's paths are told from its own root; the test's
        // root is an ordinary folder.
        let own = std::fs::read_link(format!("/proc/self/fd/{}", self.0.as_raw_fd())).ok()?;
        let inner = real.strip_prefix(&own).unwrap_or(&real);
        Some(Path::new("/").join(inner))
    }

    fn names(&self, path: &Path) -> Vec<PathBuf> {
        let Ok(dir) = self.folder(path, true) else {
            return Vec::new();
        };
        entries(&dir).map(|e| path.join(e.file_name())).collect()
    }

    /// The folders `pattern` stands for.
    fn expand(&self, pattern: &str) -> Vec<PathBuf> {
        let mut found = vec![PathBuf::from("/")];
        for part in pattern.split('/').filter(|p| !p.is_empty()) {
            found = match part.split_once('*') {
                None => found.into_iter().map(|p| p.join(part)).collect(),
                Some((start, end)) => found
                    .iter()
                    .flat_map(|p| self.names(p))
                    .filter(|p| {
                        p.file_name().and_then(OsStr::to_str).is_some_and(|n| {
                            n.len() >= part.len() - 1 && n.starts_with(start) && n.ends_with(end)
                        })
                    })
                    .take(1000)
                    .collect(),
            };
        }
        found
    }

    fn text(&self, path: &Path) -> Option<String> {
        let file = self.open(path, libc::O_RDONLY, true).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(MAX_CONFIG).read_to_end(&mut bytes).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The folders the web servers' configuration names.
    fn configured(&self) -> BTreeSet<PathBuf> {
        let mut out = BTreeSet::new();
        for path in CONFIGS.iter().map(Path::new) {
            let mut files = self.names(path);
            files.truncate(500);
            files.push(path.to_path_buf());
            for text in files.iter().filter_map(|f| self.text(f)) {
                out.extend(roots_in(&text));
            }
        }
        out
    }
}

fn entries(dir: &File) -> impl Iterator<Item = std::fs::DirEntry> {
    std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))
        .into_iter()
        .flatten()
        .flatten()
}

/// `root /srv/app;` (nginx) and `DocumentRoot "/srv/app"` (Apache).
fn roots_in(text: &str) -> Vec<PathBuf> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let key = words.next()?;
            if key != "root" && !key.eq_ignore_ascii_case("documentroot") {
                return None;
            }
            let path = words
                .next()?
                .trim_matches(|c| c == '"' || c == '\'' || c == ';');
            let path = path.trim_end_matches(['"', '\'']);
            // "/" alone is a mistake or a trap; variables are not known here.
            (path.starts_with('/') && path.len() > 1 && !path.contains('$'))
                .then(|| PathBuf::from(path))
        })
        .collect()
}

/// Where a Java server keeps its applications, from its command line.
fn java_folders(cmdline: &[u8]) -> Vec<PathBuf> {
    cmdline
        .split(|b| *b == 0)
        .filter_map(|arg| std::str::from_utf8(arg).ok())
        .filter_map(|arg| {
            let (key, value) = arg.split_once('=')?;
            let folder = match key {
                "-Dcatalina.base" => "webapps",
                "-Djboss.server.base.dir" => "deployments",
                _ => return None,
            };
            value
                .starts_with('/')
                .then(|| Path::new(value).join(folder))
        })
        .collect()
}

fn effective_uid(status: &str) -> Option<u32> {
    let line = status.lines().find_map(|l| l.strip_prefix("Uid:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

fn hash(name: &OsStr) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    name.as_bytes().hash(&mut h);
    h.finish()
}

/// What a folder held when it was last read. The names are kept as hashes:
/// an application has thousands.
struct Folder {
    /// 0 when it changed so lately that another change could go unseen.
    mtime: i128,
    scripts: HashSet<u64>,
    folders: Vec<PathBuf>,
}

#[derive(Default)]
struct Site {
    folders: HashMap<PathBuf, Folder>,
    /// Known from a pass before: only then is a new file new.
    learned: bool,
}

/// One mount namespace with web servers in it.
#[derive(Default)]
struct Group {
    sites: BTreeMap<PathBuf, Site>,
    passes: u32,
}

pub struct Watcher {
    proc_root: PathBuf,
    /// A VM's or bare-metal host's agent, not a cluster's.
    host: bool,
    extra: Vec<PathBuf>,
    groups: HashMap<u64, Group>,
    /// Folders watched, and web folders left out because there were too many.
    pub watched: usize,
    pub skipped: usize,
}

impl Watcher {
    /// `extra` are the folders of `ARTEMIS_WEB_FOLDERS`.
    pub fn new(proc_root: &Path, host: bool, extra: &str) -> Watcher {
        Watcher {
            proc_root: proc_root.to_path_buf(),
            host,
            extra: extra
                .split(',')
                .map(str::trim)
                .filter(|p| p.starts_with('/') && p.len() > 1)
                .map(PathBuf::from)
                .collect(),
            groups: HashMap::new(),
            watched: 0,
            skipped: 0,
        }
    }

    /// Compares every web server's folders with the pass before.
    pub fn pass(&mut self, servers: &[Server], now: f64) -> Vec<Found> {
        let mut by_view: BTreeMap<u64, Vec<&Server>> = BTreeMap::new();
        for s in servers {
            let ns = self.proc_root.join(s.pid.to_string()).join("ns/mnt");
            if let Ok(m) = std::fs::metadata(ns) {
                by_view.entry(m.ino()).or_default().push(s);
            }
        }
        self.groups.retain(|ns, _| by_view.contains_key(ns));
        self.watched = 0;
        self.skipped = 0;
        let mut found = Vec::new();
        for (ns, servers) in by_view {
            let mut group = self.groups.remove(&ns).unwrap_or_default();
            self.look(&mut group, &servers, now, &mut found);
            self.groups.insert(ns, group);
        }
        found
    }

    fn look(&mut self, group: &mut Group, servers: &[&Server], now: f64, found: &mut Vec<Found>) {
        let Some(root) = servers
            .iter()
            .find_map(|s| Root::of(&self.proc_root, s.pid).ok())
        else {
            return;
        };
        if group.passes.is_multiple_of(DISCOVER_EVERY) {
            let folders = self.discover(&root, servers);
            group.sites.retain(|path, _| folders.contains(path));
            for path in folders {
                group.sites.entry(path).or_default();
            }
        }
        group.passes = group.passes.wrapping_add(1);
        let owners = self.owners(servers);
        let mut new = Vec::new();
        for (path, site) in group.sites.iter_mut() {
            let left = MAX_FOLDERS.min(MAX_ALL_FOLDERS.saturating_sub(self.watched));
            if compare(&root, path, site, left, now, &mut new) {
                self.watched += site.folders.len();
            } else {
                *site = Site::default();
                self.skipped += 1;
            }
        }
        let new: Vec<Found> = new
            .into_iter()
            .filter_map(|(file, uid)| {
                Some(Found {
                    server: (*owners.get(&uid)?).clone(),
                    file: printable(&file),
                })
            })
            .collect();
        if new.len() <= DEPLOYMENT {
            found.extend(new);
        }
    }

    /// The web folders of one view, none of them inside another.
    fn discover(&self, root: &Root, servers: &[&Server]) -> BTreeSet<PathBuf> {
        let mut wanted: BTreeSet<PathBuf> = FOLDERS.iter().flat_map(|f| root.expand(f)).collect();
        wanted.extend(self.extra.iter().cloned());
        wanted.extend(root.configured());
        for s in servers {
            let cmdline = self.proc_root.join(s.pid.to_string()).join("cmdline");
            wanted.extend(java_folders(&std::fs::read(cmdline).unwrap_or_default()));
        }
        let mut out = BTreeSet::new();
        // In order, a folder comes before what is inside it.
        let real: BTreeSet<PathBuf> = wanted.iter().filter_map(|p| root.real(p)).collect();
        for path in real {
            let inside = path.ancestors().skip(1).any(|a| out.contains(a));
            if !inside && path != Path::new("/") {
                out.insert(path);
            }
        }
        out
    }

    /// The users the web servers run as. Root only where a container has no
    /// other: on a host, root's files are an administrator's.
    fn owners<'a>(&self, servers: &[&'a Server]) -> HashMap<u32, &'a Server> {
        let mut out = HashMap::new();
        for s in servers {
            let status = self.proc_root.join(s.pid.to_string()).join("status");
            let status = std::fs::read_to_string(status).unwrap_or_default();
            if let Some(uid) = effective_uid(&status) {
                out.entry(uid).or_insert(*s);
            }
        }
        if self.host || out.len() > 1 {
            out.remove(&0);
        }
        out
    }
}

/// Looks once a minute, on a thread of its own: a slow disk or network
/// folder must not hold up anything else.
pub fn start(
    proc_root: &Path,
    host: bool,
    extra: &str,
    table: std::sync::Arc<std::sync::Mutex<crate::runtime::Table>>,
) {
    let mut watcher = Watcher::new(proc_root, host, extra);
    let probe = Root::of(proc_root, std::process::id())
        .or_else(|_| File::open("/").map(Root))
        .and_then(|r| r.folder(Path::new("/"), true));
    if let Err(e) = probe {
        crate::log::warn("web folders are not watched", &[("err", &e.to_string())]);
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("webfiles".into())
        .spawn(move || loop {
            let servers = table.lock().map(|t| t.web_servers()).unwrap_or_default();
            let found = watcher.pass(&servers, crate::runtime::now_s());
            if let Ok(mut t) = table.lock() {
                if let Some(d) = t.threat.as_mut() {
                    d.web_folders = (watcher.watched, watcher.skipped);
                    for f in &found {
                        d.web_file(&f.server, &f.file, crate::runtime::now_s());
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(60));
        });
    if let Err(e) = spawned {
        crate::log::warn("web folders are not watched", &[("err", &e.to_string())]);
    }
}

/// Reads what changed under `path` and adds the scripts that were not there
/// before, with their owner. False when it holds more than `left` folders.
fn compare(
    root: &Root,
    path: &Path,
    site: &mut Site,
    left: usize,
    now: f64,
    new: &mut Vec<(PathBuf, u32)>,
) -> bool {
    let mut seen = HashMap::with_capacity(site.folders.len());
    let mut found = Vec::new();
    let mut todo = vec![(path.to_path_buf(), 0)];
    while let Some((at, depth)) = todo.pop() {
        if seen.len() >= left {
            return false;
        }
        let Ok(dir) = root.folder(&at, false) else {
            continue;
        };
        let Ok(meta) = dir.metadata() else { continue };
        let mtime = i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec());
        let before = site.folders.remove(&at);
        let folder = match before {
            Some(f) if f.mtime == mtime => f,
            before => {
                let settled = now - meta.mtime() as f64 > 2.0;
                let mut f = Folder {
                    mtime: if settled { mtime } else { 0 },
                    scripts: HashSet::new(),
                    folders: Vec::new(),
                };
                for e in entries(&dir) {
                    let name = e.file_name();
                    let Ok(kind) = e.file_type() else { continue };
                    if kind.is_dir() {
                        let skip = name
                            .to_str()
                            .is_some_and(|n| SKIPPED.contains(&n.to_ascii_lowercase().as_str()));
                        // Laravel compiles its pages into framework/views.
                        let views = name == "views" && at.ends_with("framework");
                        if !skip && !views && depth < MAX_DEPTH {
                            f.folders.push(at.join(&name));
                        }
                    } else if is_script(&name)
                        && !kind.is_fifo()
                        && !kind.is_socket()
                        && !kind.is_symlink()
                    {
                        let id = hash(&name);
                        f.scripts.insert(id);
                        let known = before.as_ref().is_some_and(|b| b.scripts.contains(&id));
                        if site.learned && !known {
                            if let Ok(m) = e.metadata() {
                                found.push((at.join(&name), m.uid()));
                            }
                        }
                    }
                }
                f
            }
        };
        todo.extend(folder.folders.iter().map(|p| (p.clone(), depth + 1)));
        seen.insert(at, folder);
    }
    site.folders = seen;
    site.learned = true;
    new.extend(found);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A made-up /proc with one web server whose root is a folder.
    struct Machine {
        dir: PathBuf,
        root: PathBuf,
        server: Server,
    }

    impl Machine {
        fn new(name: &str, uid: u32) -> Machine {
            let dir = std::env::temp_dir().join(format!("webfiles-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let root = dir.join("fs");
            let pid = dir.join("proc/7");
            std::fs::create_dir_all(pid.join("ns")).unwrap();
            std::fs::create_dir_all(root.join("var/www/html/uploads")).unwrap();
            std::fs::write(pid.join("ns/mnt"), "").unwrap();
            std::fs::write(pid.join("cmdline"), "php-fpm\0").unwrap();
            std::fs::write(
                pid.join("status"),
                format!("Name:\tphp-fpm\nUid:\t0\t{uid}\t0\t0\n"),
            )
            .unwrap();
            symlink(&root, pid.join("root")).unwrap();
            let server = Server {
                pid: 7,
                binary: "/usr/sbin/php-fpm8.2".into(),
                namespace: "shop".into(),
                workload: "web".into(),
                pod: "web-1".into(),
            };
            Machine { dir, root, server }
        }

        fn write(&self, path: &str) {
            let path = self.root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        }

        fn watch(&self, host: bool, extra: &str) -> Watcher {
            Watcher::new(&self.dir.join("proc"), host, extra)
        }

        fn pass(&self, w: &mut Watcher) -> Vec<String> {
            let mut files: Vec<String> = w
                .pass(std::slice::from_ref(&self.server), super::tests::now())
                .into_iter()
                .map(|f| f.file)
                .collect();
            files.sort();
            files
        }
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn now() -> f64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
    }

    /// The user the tests' files belong to.
    fn me() -> u32 {
        std::fs::metadata(std::env::temp_dir().join("."))
            .map(|_| unsafe { libc::geteuid() })
            .unwrap()
    }

    #[test]
    fn a_script_written_by_the_web_server_is_found_once() {
        let m = Machine::new("found", me());
        m.write("var/www/html/index.php");
        let mut w = m.watch(false, "");
        assert!(m.pass(&mut w).is_empty(), "what was there is not new");
        m.write("var/www/html/uploads/a b.PHP");
        m.write("var/www/html/uploads/photo.jpg");
        m.write("var/www/html/new/deep/x.jsp");
        m.write("var/www/html/cache/page.php");
        m.write("var/www/html/storage/framework/views/1.php");
        assert_eq!(
            m.pass(&mut w),
            [
                "/var/www/html/new/deep/x.jsp",
                "/var/www/html/uploads/a_b.PHP"
            ]
        );
        assert!(m.pass(&mut w).is_empty(), "known now");
        // Replaced under the same name, as an update does.
        std::fs::remove_file(m.root.join("var/www/html/index.php")).unwrap();
        m.write("var/www/html/index.php");
        assert!(m.pass(&mut w).is_empty());
    }

    #[test]
    fn another_users_files_and_whole_releases_are_not_reported() {
        let m = Machine::new("owner", me() + 1);
        let mut w = m.watch(false, "");
        m.pass(&mut w);
        m.write("var/www/html/deployed.php");
        assert!(m.pass(&mut w).is_empty(), "written by someone else");

        let m = Machine::new("release", me());
        let mut w = m.watch(false, "");
        m.pass(&mut w);
        for i in 0..=DEPLOYMENT {
            m.write(&format!("var/www/html/plugin/{i}.php"));
        }
        assert!(m.pass(&mut w).is_empty(), "an update writes many");
        m.write("var/www/html/plugin/last.php");
        assert_eq!(m.pass(&mut w), ["/var/www/html/plugin/last.php"]);
    }

    #[test]
    fn root_counts_only_in_a_container_without_another_user() {
        let m = Machine::new("root", 0);
        let owners = |host: bool, servers: &[&Server]| {
            let w = m.watch(host, "");
            let mut uids: Vec<u32> = w.owners(servers).into_keys().collect();
            uids.sort();
            uids
        };
        assert_eq!(owners(false, &[&m.server]), [0]);
        assert!(owners(true, &[&m.server]).is_empty());
        let worker = m.dir.join("proc/8");
        std::fs::create_dir_all(&worker).unwrap();
        std::fs::write(worker.join("status"), "Uid:\t33\t33\t33\t33\n").unwrap();
        let worker = Server {
            pid: 8,
            ..m.server.clone()
        };
        assert_eq!(owners(false, &[&m.server, &worker]), [33]);
    }

    #[test]
    fn folders_come_from_the_configuration_and_links_stay_inside() {
        let m = Machine::new("config", me());
        let outside = m.dir.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        m.write("srv/app/public/index.php");
        std::fs::create_dir_all(m.root.join("etc/nginx/sites-available")).unwrap();
        std::fs::create_dir_all(m.root.join("etc/nginx/sites-enabled")).unwrap();
        std::fs::write(
            m.root.join("etc/nginx/sites-available/app"),
            format!(
                "server {{\n  root /srv/current;\n  root {};\n}}\n",
                outside.display()
            ),
        )
        .unwrap();
        // Absolute, as on a real machine: they mean the container's files.
        symlink(
            "/etc/nginx/sites-available/app",
            m.root.join("etc/nginx/sites-enabled/app"),
        )
        .unwrap();
        symlink("/srv/app/public", m.root.join("srv/current")).unwrap();
        symlink(&outside, m.root.join("var/www/html/out")).unwrap();
        let mut w = m.watch(false, "/extra, relative");
        m.write("extra/a.php");
        m.pass(&mut w);
        let sites: Vec<_> = w.groups.values().flat_map(|g| g.sites.keys()).collect();
        assert_eq!(
            sites,
            [
                Path::new("/extra"),
                Path::new("/srv/app/public"),
                Path::new("/var/www")
            ]
        );
        std::fs::write(outside.join("host.php"), "x").unwrap();
        m.write("srv/app/public/shell.php");
        assert_eq!(m.pass(&mut w), ["/srv/app/public/shell.php"]);
    }

    #[test]
    fn a_folder_with_too_many_folders_is_left_out() {
        let m = Machine::new("many", me());
        for i in 0..5 {
            std::fs::create_dir_all(m.root.join(format!("var/www/html/{i}"))).unwrap();
        }
        let root = Root::of(&m.dir.join("proc"), 7).unwrap();
        let (mut site, mut new) = (Site::default(), Vec::new());
        let path = Path::new("/var/www");
        assert!(!compare(&root, path, &mut site, 3, now(), &mut new));
        assert!(compare(&root, path, &mut site, 8, now(), &mut new));
    }

    #[test]
    fn names_and_command_lines_are_read_as_written() {
        assert_eq!(
            java_folders(b"java\0-Dcatalina.base=/opt/tc\0-Dcatalina.base=x\0-jar\0a.jar\0"),
            [Path::new("/opt/tc/webapps")]
        );
        assert_eq!(
            roots_in("  root   /a/b;\n# root /c;\nDocumentRoot \"/d\"\nroot /;\nroot $x;\n"),
            [Path::new("/a/b"), Path::new("/d")]
        );
        assert_eq!(
            printable(Path::new("/a/b c\nrule=x.php")),
            "/a/b_c_rule_x.php"
        );
        assert_eq!(
            printable(Path::new(&format!("/{}", "a".repeat(400)))).len(),
            300
        );
    }
}
