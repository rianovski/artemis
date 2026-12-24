//! Pod logs: the container log files of this node's pods in the allowed
//! namespaces (`*` for all, less the excluded ones and pods that opt out), tailed from `/var/log/pods`, parsed from the CRI format,
//! redacted like today's agent does, and sent as OTLP logs every two
//! seconds. Positions are kept on the node, so a restart neither repeats nor
//! skips lines; payloads the hub does not take wait in a bounded spool.

use crate::export::{gzip, Exporter, Spool};
use crate::kube::Pod;
use crate::otlp;
use crate::podtags::service_name;
use regex::Regex;
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct Config {
    pub host_root: PathBuf,
    pub state_dir: PathBuf,
    /// Namespaces whose pods' logs are collected; `*` means every one.
    pub namespaces: Vec<String>,
    /// Namespaces never collected, even under `*`.
    pub exclude_namespaces: Vec<String>,
    pub cluster: String,
    pub node: String,
    pub project: String,
    pub env: String,
    /// Tetragon's export file, when the security module runs.
    pub runtime_events: Option<PathBuf>,
    /// The agent's own runtime events (`runtime.rs`), in place of the file.
    pub runtime_native: Option<std::sync::Arc<std::sync::Mutex<crate::runtime::Table>>>,
    /// Image SBOM lines waiting to be sent (`source="artemis-sbom"`).
    pub sbom: Option<std::sync::Arc<crate::sbom::Shared>>,
    /// A VM: no pods; the journal and `files` instead, every stream labelled
    /// `platform="vm"`, and Tetragon's events kept whatever their namespace.
    pub vm: bool,
    /// Log file patterns on a VM (`{a,b}` and `*` in the file name).
    pub files: Vec<String>,
    /// Lines from journalctl, on a VM.
    pub journal: Option<std::sync::mpsc::Receiver<JournalEntry>>,
    /// `platform` on a host's streams: "vm" or "windows".
    pub platform: &'static str,
    /// Docker's `json-file` logs of every container (a VM with Docker).
    pub docker: bool,
    /// IIS sites and their W3C log directories (Windows).
    pub iis: Option<Arc<Mutex<Vec<IisSite>>>>,
    /// Windows Event Log entries.
    pub events: Option<std::sync::mpsc::Receiver<EventEntry>>,
    /// Where SAP application servers write their Security Audit Log.
    pub sap: Option<crate::sap::Places>,
}

/// An IIS site and where it writes its request logs.
#[derive(Debug, Clone, PartialEq)]
pub struct IisSite {
    pub name: String,
    pub dir: PathBuf,
}

/// One Windows Event Log entry.
#[derive(Debug, Clone)]
pub struct EventEntry {
    pub channel: String,
    pub record_id: u64,
    /// The name this record's position is kept under.
    pub position: String,
    pub provider: String,
    pub level: &'static str,
    pub event_id: u32,
    pub time_ns: u64,
    pub message: String,
}

/// Event Log positions: the last record read per channel.
pub fn event_positions(state_dir: &Path) -> BTreeMap<String, u64> {
    std::fs::read(state_dir.join("eventlog-positions.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Bytes read from one file per tick, and the longest line kept.
const READ_PER_TICK: usize = 1 << 20;
const MAX_LINE: usize = 64 * 1024;
/// Lines one container may send per tick. A container log file over it keeps
/// the rest in the file for the next tick; other sources count them dropped.
const LINES_PER_TICK: usize = 5_000;
const TICK: Duration = Duration::from_secs(2);

// --- Redaction (today's agent's loki.process "sanitize" stages) ---

pub(crate) struct Rule {
    re: Regex,
    replace: &'static str,
}

pub(crate) fn rules() -> Vec<Rule> {
    let r = |p: &str, replace| Rule {
        re: Regex::new(p).expect("valid redaction pattern"),
        replace,
    };
    vec![
        r(r"(?i)Bearer\s+([A-Za-z0-9._~+/=-]+)", "[REDACTED]"),
        r(
            r#"(?i)(?:authorization|password|token|secret|api[_-]?key)["' :=]+([^"' ,}]+)"#,
            "[REDACTED]",
        ),
        r(
            r"(-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|$))",
            "[REDACTED-PRIVATE-KEY]",
        ),
        r(r"^\s*([A-Za-z0-9+/]{60,}={0,2})\s*$", "[REDACTED-BASE64]"),
        // user:password@ in a URL.
        r(
            r"(?i)[a-z][a-z0-9+.-]*://[^/\s:@]+:([^/\s@]+)@",
            "[REDACTED]",
        ),
        // Azure connection strings.
        r(
            r"(?i)(?:AccountKey|SharedAccessKey|SharedAccessSignature)=([^;\s]+)",
            "[REDACTED]",
        ),
        r(r"\b(AKIA[0-9A-Z]{16})\b", "[REDACTED]"),
        r(
            r"\b((?:ghp|gho|ghu|ghs|github_pat)_[A-Za-z0-9_]{20,}|glpat-[A-Za-z0-9_-]{20,})",
            "[REDACTED]",
        ),
        r(
            r"(eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,})",
            "[REDACTED-JWT]",
        ),
        r(
            r#"(?i)(?:set-cookie|cookie)["' :=]+([^"'\n]+)"#,
            "[REDACTED]",
        ),
    ]
}

/// Replaces each match's first capture group, as Loki's `stage.replace` does.
pub(crate) fn redact(rules: &[Rule], line: &str) -> String {
    let mut s = line.to_string();
    for rule in rules {
        if !rule.re.is_match(&s) {
            continue;
        }
        let mut out = String::with_capacity(s.len());
        let mut last = 0;
        for caps in rule.re.captures_iter(&s) {
            let Some(g) = caps.get(1) else { continue };
            out.push_str(&s[last..g.start()]);
            out.push_str(rule.replace);
            last = g.end();
        }
        out.push_str(&s[last..]);
        s = out;
    }
    s
}

// --- CRI format: `<RFC3339Nano> <stream> <P|F> <message>` ---

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Whether the file's first line was written after `since`, by its CRI time.
fn first_line_after(path: &Path, since: SystemTime) -> bool {
    let mut head = [0u8; 64];
    let n = std::fs::File::open(path)
        .and_then(|mut f| f.read(&mut head))
        .unwrap_or(0);
    let since = since
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    std::str::from_utf8(&head[..n])
        .ok()
        .and_then(|h| h.split(' ').next())
        .and_then(parse_time)
        .is_some_and(|t| t > since)
}

/// RFC 3339 with optional fraction and offset, to Unix nanoseconds.
pub fn parse_time(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (
        n(0..4)?,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    );
    let mut i = 19;
    let mut nanos: i64 = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let frac = &s[start..i];
        let digits = frac.len().min(9);
        nanos = frac[..digits].parse::<i64>().ok()? * 10i64.pow((9 - digits) as u32);
    }
    let offset = match b.get(i) {
        Some(b'Z') => 0,
        Some(sign @ (b'+' | b'-')) => {
            let oh = n(i + 1..i + 3)?;
            let om = n(i + 4..i + 6)?;
            let v = (oh * 3600 + om * 60) * 1_000_000_000;
            if *sign == b'+' {
                v
            } else {
                -v
            }
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se;
    // A year past 2262 does not fit: no time, rather than a wrong one.
    let nanos = secs.checked_mul(1_000_000_000)?.checked_add(nanos)?;
    u64::try_from(nanos.checked_sub(offset)?).ok()
}

pub struct CriLine<'a> {
    pub time: u64,
    pub stream: &'a str,
    pub partial: bool,
    pub message: &'a str,
}

pub fn parse_cri(line: &str) -> Option<CriLine<'_>> {
    let mut parts = line.splitn(4, ' ');
    let time = parse_time(parts.next()?)?;
    let stream = parts.next()?;
    let tag = parts.next()?;
    let message = parts.next().unwrap_or("");
    Some(CriLine {
        time,
        stream,
        partial: tag.split(':').next() == Some("P"),
        message,
    })
}

// --- Tailing ---

#[derive(serde::Serialize, serde::Deserialize, Clone, Default)]
struct Position {
    inode: u64,
    offset: u64,
}

struct Tail {
    pos: Position,
    partial: String,
    partial_time: u64,
    /// Bytes the last read consumed, to give back what a tick did not send.
    last_read: usize,
}

/// One journal entry, from `journalctl -o json`.
pub struct JournalEntry {
    pub time_ns: u64,
    pub unit: String,
    pub level: String,
    pub message: String,
    pub cursor: String,
}

/// journald's priority as Alloy's `__journal_priority_keyword` names it.
fn priority_keyword(p: &str) -> &'static str {
    match p {
        "0" => "emerg",
        "1" => "alert",
        "2" => "crit",
        "3" => "error",
        "4" => "warning",
        "5" => "notice",
        "6" => "info",
        "7" => "debug",
        _ => "",
    }
}

fn journal_entry(line: &str) -> Option<JournalEntry> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
    // A message journald holds as bytes arrives as an array of numbers.
    let message = match v.get("MESSAGE")? {
        serde_json::Value::String(m) => m.clone(),
        serde_json::Value::Array(b) => String::from_utf8_lossy(
            &b.iter()
                .filter_map(|x| x.as_u64().map(|n| n as u8))
                .collect::<Vec<u8>>(),
        )
        .into_owned(),
        _ => return None,
    };
    Some(JournalEntry {
        time_ns: s("__REALTIME_TIMESTAMP").parse::<u64>().ok()? * 1000,
        unit: s("_SYSTEMD_UNIT"),
        level: priority_keyword(&s("PRIORITY")).to_string(),
        message,
        cursor: s("__CURSOR"),
    })
}

/// Follows the host's journal with journalctl from the saved cursor (or
/// from now). `--follow` needs an inotify watch; on a host that has none
/// left journalctl stops at once, so the reader polls instead: every two
/// seconds, the entries after the last cursor. Entries the collector has
/// not taken within a bounded queue are counted as dropped.
pub fn follow_journal(
    state_dir: &Path,
    dropped: Arc<Mutex<u64>>,
) -> std::sync::mpsc::Receiver<JournalEntry> {
    let (tx, rx) = std::sync::mpsc::sync_channel(20_000);
    let mut cursor = std::fs::read_to_string(state_dir.join("journal-cursor"))
        .ok()
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());
    let since = format!(
        "--since=@{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    );
    std::thread::Builder::new()
        .name("journal".into())
        .spawn(move || {
            let mut follow = true;
            loop {
                let started = Instant::now();
                let mut cmd = std::process::Command::new("journalctl");
                cmd.args(["--output=json", "--no-pager"]);
                if follow {
                    cmd.arg("--follow");
                }
                match &cursor {
                    Some(c) => cmd.arg(format!("--after-cursor={c}")),
                    None if follow => cmd.arg("--lines=0"),
                    None => cmd.arg(&since),
                };
                cmd.stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null());
                match cmd.spawn() {
                    Ok(mut child) => {
                        if let Some(out) = child.stdout.take() {
                            use std::io::BufRead;
                            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                                let Some(e) = journal_entry(&line) else {
                                    continue;
                                };
                                cursor = Some(e.cursor.clone());
                                if tx.try_send(e).is_err() {
                                    if let Ok(mut d) = dropped.lock() {
                                        *d += 1;
                                    }
                                }
                            }
                        }
                        let _ = child.wait();
                    }
                    Err(e) => crate::log::warn("journalctl failed", &[("err", &e.to_string())]),
                }
                if follow && started.elapsed() < Duration::from_secs(5) {
                    crate::log::info("journal: no inotify watch left; polling", &[]);
                    follow = false;
                }
                std::thread::sleep(if follow {
                    Duration::from_secs(10)
                } else {
                    TICK
                });
            }
        })
        .expect("journal thread");
    rx
}

/// The level of a Serilog compact JSON line (CLEF): `@l`, or Information
/// when a line with `@t` has none. Other lines are left to Loki.
fn clef_level(line: &str) -> Option<&'static str> {
    if !line.starts_with('{') || !line.contains("\"@t\"") {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    v.get("@t")?;
    Some(
        match v
            .get("@l")
            .and_then(|l| l.as_str())
            .unwrap_or("Information")
        {
            "Verbose" | "Trace" => "trace",
            "Debug" => "debug",
            "Warning" | "Warn" => "warning",
            "Error" => "error",
            "Fatal" | "Critical" => "fatal",
            _ => "info",
        },
    )
}

/// `telephony-api=D:\Logs\api-*.json` names the service of the files it
/// matches; a plain pattern leaves the name to the file.
fn file_entry(entry: &str) -> (Option<&str>, &str) {
    match entry.split_once('=') {
        Some((name, pattern))
            if !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) =>
        {
            (Some(name), pattern)
        }
        _ => (None, entry),
    }
}

/// The service a log file belongs to, from its name less the extension and a
/// rolling date or counter: `telephony-api-20261125.json`,
/// `telephony-api-2026-11-25.log` and `telephony-api20261125.json` are all
/// `telephony-api`; `orders.log` is `orders`.
fn file_service(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut stem = name.as_str();
    // Extensions and a rotation counter (`app.log.1`) go.
    while let Some((head, ext)) = stem.rsplit_once('.') {
        let counter = !ext.is_empty() && ext.chars().all(|c| c.is_ascii_digit());
        let extension =
            !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric());
        if head.is_empty() || !(counter || extension) {
            break;
        }
        stem = head;
    }
    // A trailing run of digits and separators holding a date (6+ digits) or a counter after a separator.
    let tail_start = stem
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
        .last()
        .map(|(i, _)| i)
        .unwrap_or(stem.len());
    let tail = &stem[tail_start..];
    let digits = tail.chars().filter(char::is_ascii_digit).count();
    let counter = tail.starts_with(['-', '_', '.']) && digits > 0;
    let base = if digits >= 6 || counter {
        &stem[..tail_start]
    } else {
        stem
    };
    let base = base.trim_end_matches(['-', '_', '.']);
    if base.is_empty() {
        stem.to_string()
    } else {
        base.to_lowercase()
    }
}

/// A log file pattern's matches under the host root: `{a,b}` alternatives
/// anywhere, `*` within the file name.
fn expand(host_root: &Path, pattern: &str) -> Vec<PathBuf> {
    if let (Some(open), Some(close)) = (pattern.find('{'), pattern.find('}')) {
        if open < close {
            return pattern[open + 1..close]
                .split(',')
                .flat_map(|alt| {
                    expand(
                        host_root,
                        &format!("{}{alt}{}", &pattern[..open], &pattern[close + 1..]),
                    )
                })
                .collect();
        }
    }
    let path = host_root.join(pattern.trim_start_matches('/'));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if !name.contains('*') {
        return if path.is_file() {
            vec![path]
        } else {
            Vec::new()
        };
    }
    let (prefix, suffix) = name.split_once('*').unwrap_or((&name, ""));
    let Some(dir) = path.parent() else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    let n = p
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    n.starts_with(prefix) && n.ends_with(suffix) && p.is_file()
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

struct RuntimeEvent {
    event: &'static str,
    binary: String,
    namespace: String,
    pod: String,
}

/// One line of Tetragon's JSON export: the first of process_exec,
/// process_exit or process_kprobe, and its process's binary and pod.
fn runtime_event(line: &str) -> Option<RuntimeEvent> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let (event, body) = ["process_exec", "process_exit", "process_kprobe"]
        .into_iter()
        .find_map(|k| v.get(k).map(|b| (k, b)))?;
    let process = body.get("process")?;
    let s = |v: Option<&serde_json::Value>| v.and_then(|v| v.as_str()).unwrap_or("").to_string();
    let pod = process.get("pod");
    Some(RuntimeEvent {
        event,
        binary: s(process.get("binary")),
        namespace: s(pod.and_then(|p| p.get("namespace"))),
        pod: s(pod.and_then(|p| p.get("name"))),
    })
}

pub struct Stats {
    pub lines: u64,
    pub dropped_lines: u64,
    /// Ticks a container log file was over its share and kept the rest.
    pub deferred_ticks: u64,
    pub sent_batches: u64,
    pub failed_batches: u64,
    pub spool_bytes: u64,
}

struct Stream {
    labels: Vec<(&'static str, String)>,
    /// Structured metadata on every line, as today's file sources set it.
    attrs: Vec<(&'static str, String)>,
    lines: Vec<(u64, String)>,
}

/// `filename`, `log.file.name` and `log.file.path` of a tailed file, as
/// today's `loki.source.file` and its OTLP conversion put them on each line.
fn file_attrs(shown: &str) -> Vec<(&'static str, String)> {
    let name = shown
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(shown)
        .to_string();
    vec![
        ("filename", shown.to_string()),
        ("log.file.name", name),
        ("log.file.path", shown.to_string()),
    ]
}

/// Today's agents read the Tetragon export at this path on both platforms;
/// the line keeps it wherever this agent finds the file.
const TETRAGON_FILE: &str = "/var/run/tetragon/tetragon.log";

pub struct Collector {
    cfg: Config,
    /// Each IIS log file's `#Fields:`.
    iis_fields: HashMap<PathBuf, Vec<String>>,
    /// The last Event Log record read per channel, saved with the positions.
    event_positions: BTreeMap<String, u64>,
    /// The last journal entry read, saved with the file positions.
    journal_cursor: Option<String>,
    rules: Vec<Rule>,
    tails: HashMap<PathBuf, Tail>,
    started: SystemTime,
    positions_file: PathBuf,
    dirty: bool,
}

pub fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

impl Collector {
    pub fn new(cfg: Config) -> Collector {
        let positions_file = cfg.state_dir.join("log-positions.json");
        let journal_cursor = std::fs::read_to_string(cfg.state_dir.join("journal-cursor"))
            .ok()
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty());
        let saved: BTreeMap<String, Position> = std::fs::read(&positions_file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let tails = saved
            .into_iter()
            .map(|(p, pos)| {
                (
                    PathBuf::from(p),
                    Tail {
                        pos,
                        partial: String::new(),
                        partial_time: 0,
                        last_read: 0,
                    },
                )
            })
            .collect();
        let event_positions = event_positions(&cfg.state_dir);
        Collector {
            cfg,
            iis_fields: HashMap::new(),
            event_positions,
            journal_cursor,
            rules: rules(),
            tails,
            started: SystemTime::now(),
            positions_file,
            dirty: false,
        }
    }

    /// The pod's container log files: `/var/log/pods/<ns>_<pod>_<uid>/<container>/*.log`.
    fn files(&self, pod: &Pod) -> Vec<(String, PathBuf)> {
        let dir = self
            .cfg
            .host_root
            .join("var/log/pods")
            .join(format!("{}_{}_{}", pod.namespace, pod.name, pod.uid));
        let mut out = Vec::new();
        let Ok(containers) = std::fs::read_dir(&dir) else {
            return out;
        };
        for c in containers.flatten() {
            let container = c.file_name().to_string_lossy().to_string();
            let Ok(logs) = std::fs::read_dir(c.path()) else {
                continue;
            };
            for f in logs.flatten() {
                let name = f.file_name().to_string_lossy().to_string();
                // `0.log` is current; rotated files carry a timestamp suffix
                // and are read only while a tail is still finishing them.
                if name.ends_with(".log") {
                    out.push((container.clone(), f.path()));
                }
            }
        }
        out
    }

    fn wanted(&self, pod: &Pod) -> bool {
        // "sdk": the application sends its own logs; "false": opted out.
        let opt = |m: &BTreeMap<String, String>| {
            matches!(
                m.get("artemis.example.com/logs").map(String::as_str),
                Some("sdk" | "false")
            )
        };
        self.namespace_wanted(&pod.namespace) && !opt(&pod.labels) && !opt(&pod.annotations)
    }

    fn namespace_wanted(&self, namespace: &str) -> bool {
        crate::system::sent(namespace)
            && !self.cfg.exclude_namespaces.iter().any(|n| n == namespace)
            && self
                .cfg
                .namespaces
                .iter()
                .any(|n| n == "*" || n == namespace)
    }

    /// The whole lines added to a file since the last read, at most
    /// `READ_PER_TICK` bytes; `None` when there is nothing new.
    fn read_new(&mut self, path: &Path) -> Option<String> {
        let mut text = None;
        self.read_with(path, |buf| {
            let end = buf.iter().rposition(|b| *b == b'\n')?;
            text = Some(String::from_utf8_lossy(&buf[..end]).into_owned());
            Some(end + 1)
        });
        text
    }

    /// Hands `take` the bytes added to a file since the last read, at most
    /// `READ_PER_TICK`. It answers how many it used, or None to wait for
    /// more; the rest is offered again next tick.
    fn read_with(&mut self, path: &Path, take: impl FnOnce(&[u8]) -> Option<usize>) -> Option<()> {
        let meta = std::fs::metadata(path).ok()?;
        let (inode, size) = (inode(&meta), meta.len());
        let started = self.started;
        let tail = self.tails.entry(path.to_path_buf()).or_insert_with(|| {
            // A file older than the agent starts at its end (today's
            // tail_from_end); one created since starts at the beginning.
            // Without a birth time (RHEL 8's XFS) the first line's CRI time
            // decides: an active file's mtime is always recent.
            let new = match meta.created() {
                Ok(t) => t > started,
                Err(_) => first_line_after(path, started),
            };
            Tail {
                pos: Position {
                    inode,
                    offset: if new { 0 } else { size },
                },
                partial: String::new(),
                partial_time: 0,
                last_read: 0,
            }
        });
        if tail.pos.inode != inode || size < tail.pos.offset {
            // Rotated or truncated: the file at this path is a new one.
            tail.pos = Position { inode, offset: 0 };
            tail.partial.clear();
        }
        if size == tail.pos.offset {
            return None;
        }
        let mut f = std::fs::File::open(path).ok()?;
        f.seek(SeekFrom::Start(tail.pos.offset)).ok()?;
        let want = ((size - tail.pos.offset) as usize).min(READ_PER_TICK);
        let mut buf = vec![0u8; want];
        let n = f.read(&mut buf).ok()?;
        buf.truncate(n);
        let Some(used) = take(&buf) else {
            if n == READ_PER_TICK {
                tail.pos.offset += n as u64; // one line longer than a tick's read: skip it
            }
            return None;
        };
        tail.pos.offset += used as u64;
        tail.last_read = used;
        self.dirty = true;
        Some(())
    }

    /// Reads what is new in one container log file into `lines`.
    /// New complete lines of one CRI file, by output stream.
    fn read_file(
        &mut self,
        path: &Path,
        out: &mut BTreeMap<String, Vec<(u64, String)>>,
        stats: &mut Stats,
    ) {
        let Some(text) = self.read_new(path) else {
            return;
        };
        let Some(tail) = self.tails.get_mut(path) else {
            return;
        };
        // read_new consumed the text and its final newline. Lossy UTF-8 can
        // change the length, and then the bytes left cannot be found again.
        let consumed = text.len() + 1;
        let exact = tail.last_read == consumed;
        let mut at = 0usize;
        for raw in text.split('\n') {
            let start = at;
            at += raw.len() + 1;
            let Some(cri) = parse_cri(raw) else { continue };
            if !cri.partial
                && exact
                && out
                    .get(cri.stream)
                    .is_some_and(|l| l.len() >= LINES_PER_TICK)
            {
                // Over this tick's share: leave this line and the rest in the
                // file, read again next tick, instead of losing them.
                tail.pos.offset -= (consumed - start) as u64;
                stats.deferred_ticks += 1;
                break;
            }
            if cri.partial {
                if tail.partial.len() < MAX_LINE {
                    tail.partial.push_str(cri.message);
                }
                if tail.partial_time == 0 {
                    tail.partial_time = cri.time;
                }
                continue;
            }
            let (time, mut message) = if tail.partial.is_empty() {
                (cri.time, cri.message.to_string())
            } else {
                let mut m = std::mem::take(&mut tail.partial);
                m.push_str(cri.message);
                (std::mem::take(&mut tail.partial_time), m)
            };
            if message.len() > MAX_LINE {
                let mut cut = MAX_LINE;
                while !message.is_char_boundary(cut) {
                    cut -= 1;
                }
                message.truncate(cut);
            }
            let lines = out.entry(cri.stream.to_string()).or_default();
            if lines.len() >= LINES_PER_TICK {
                stats.dropped_lines += 1;
                continue;
            }
            stats.lines += 1;
            lines.push((time, redact(&self.rules, &message)));
        }
    }

    /// Tetragon's exported events, as today's `runtime_events` pipeline sent
    /// them: one line per process exec, exit or kprobe event of a pod in the
    /// allowed namespaces, with the event, binary, namespace and pod only.
    fn runtime_events(&mut self, stats: &mut Stats) -> Vec<Stream> {
        // Threat signals go whatever the log namespaces and rate limit say:
        // the detector already sends one line per workload, rule and binary
        // in ten minutes.
        let mut threat: BTreeMap<(String, String), Vec<(u64, String)>> = BTreeMap::new();
        let events: Vec<RuntimeEvent> = if let Some(table) = &self.cfg.runtime_native {
            let (lines, signals) = table
                .lock()
                .map(|mut t| {
                    let signals = t.threat.as_mut().map(|d| d.drain()).unwrap_or_default();
                    (t.drain_lines(), signals)
                })
                .unwrap_or_default();
            let mut at = now_ns();
            for signal in signals {
                at += 1;
                stats.lines += 1;
                threat
                    .entry((signal.namespace.clone(), signal.pod.clone()))
                    .or_default()
                    .push((at, signal.line()));
            }
            lines
                .into_iter()
                .map(|l| RuntimeEvent {
                    event: l.event,
                    binary: l.binary,
                    namespace: l.namespace,
                    pod: l.pod,
                })
                .collect()
        } else {
            let Some(path) = self.cfg.runtime_events.clone() else {
                return Vec::new();
            };
            let Some(text) = self.read_new(&path) else {
                return Vec::new();
            };
            text.split('\n').filter_map(runtime_event).collect()
        };
        // Read time, as today's pipeline stamped them, one nanosecond apart:
        // Loki keeps only one of two equal lines with the same timestamp, and
        // the same process exits many times a minute.
        let mut now = now_ns();
        let mut by_pod: BTreeMap<(String, String), Vec<(u64, String)>> = BTreeMap::new();
        let mut kept = 0;
        for e in events {
            if !self.cfg.vm && !self.namespace_wanted(&e.namespace) {
                continue;
            }
            if kept >= LINES_PER_TICK {
                stats.dropped_lines += 1;
                continue;
            }
            kept += 1;
            stats.lines += 1;
            let line = if self.cfg.vm {
                format!("event={} binary={}", e.event, e.binary)
            } else {
                format!(
                    "event={} binary={} namespace={} pod={}",
                    e.event, e.binary, e.namespace, e.pod
                )
            };
            now += 1;
            by_pod
                .entry((e.namespace, e.pod))
                .or_default()
                .push((now, line));
        }
        if self.cfg.vm {
            return [("tetragon", by_pod), ("artemis-threat", threat)]
                .into_iter()
                .filter_map(|(source, by_pod)| {
                    let mut lines: Vec<_> = by_pod.into_values().flatten().collect();
                    lines.sort();
                    (!lines.is_empty()).then(|| Stream {
                        labels: self.vm_labels(source),
                        attrs: file_attrs(TETRAGON_FILE),
                        lines,
                    })
                })
                .collect();
        }
        let stream = |source: &str, namespace: String, pod: String, lines| Stream {
            labels: vec![
                ("cluster", self.cfg.cluster.clone()),
                ("node", self.cfg.node.clone()),
                ("source", source.to_string()),
                ("namespace", namespace),
                ("pod", pod),
            ],
            attrs: file_attrs(TETRAGON_FILE),
            lines,
        };
        by_pod
            .into_iter()
            .map(|((namespace, pod), lines)| stream("tetragon", namespace, pod, lines))
            .chain(
                threat.into_iter().map(|((namespace, pod), lines)| {
                    stream("artemis-threat", namespace, pod, lines)
                }),
            )
            .collect()
    }

    /// The labels every VM stream carries, as today's VM package sets them.
    fn vm_labels(&self, source: &str) -> Vec<(&'static str, String)> {
        vec![
            ("cluster", self.cfg.cluster.clone()),
            ("node", self.cfg.node.clone()),
            ("platform", self.cfg.platform.into()),
            ("project", self.cfg.project.clone()),
            ("source", source.into()),
        ]
    }

    /// New lines of the VM's log files, one stream per file.
    fn vm_files(
        &mut self,
        live: &mut std::collections::HashSet<PathBuf>,
        stats: &mut Stats,
    ) -> Vec<Stream> {
        let mut streams = Vec::new();
        let paths: Vec<(PathBuf, String)> = self
            .cfg
            .files
            .iter()
            .flat_map(|entry| {
                let (named, pattern) = file_entry(entry);
                expand(&self.cfg.host_root, pattern)
                    .into_iter()
                    .map(move |p| {
                        let service = named
                            .map(str::to_string)
                            .unwrap_or_else(|| file_service(&p));
                        (p, service)
                    })
            })
            .collect();
        for (path, service) in paths {
            live.insert(path.clone());
            let Some(text) = self.read_new(&path) else {
                continue;
            };
            let mut now = now_ns();
            let mut lines = Vec::new();
            for raw in text
                .split('\n')
                .map(|l| l.strip_suffix('\r').unwrap_or(l))
                .filter(|l| !l.is_empty())
            {
                if lines.len() >= LINES_PER_TICK {
                    stats.dropped_lines += 1;
                    continue;
                }
                let mut line = raw.to_string();
                if line.len() > MAX_LINE {
                    let mut cut = MAX_LINE;
                    while !line.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    line.truncate(cut);
                }
                now += 1;
                stats.lines += 1;
                lines.push((now, redact(&self.rules, &line)));
            }
            if !lines.is_empty() {
                let mut by_level: std::collections::BTreeMap<
                    Option<&'static str>,
                    Vec<(u64, String)>,
                > = std::collections::BTreeMap::new();
                for (t, line) in lines {
                    by_level
                        .entry(clef_level(&line))
                        .or_default()
                        .push((t, line));
                }
                // Today's VM agent ran in a container with the host at /host;
                // a Windows path (D:\Logs\app.json) is shown as it is.
                let shown = if cfg!(windows) {
                    path.display().to_string()
                } else {
                    let rel = path.strip_prefix(&self.cfg.host_root).unwrap_or(&path);
                    format!("/host/{}", rel.display())
                };
                for (level, lines) in by_level {
                    let mut labels = self.vm_labels("file");
                    if !service.is_empty() {
                        labels.push(("service_name", service.clone()));
                    }
                    if let Some(level) = level {
                        labels.push(("level", level.into()));
                    }
                    streams.push(Stream {
                        labels,
                        attrs: file_attrs(&shown),
                        lines,
                    });
                }
            }
        }
        streams
    }

    /// Docker's own log files (`json-file` driver), one stream per container
    /// and output. Containers on the `journald` driver are in the journal.
    fn vm_docker(
        &mut self,
        live: &mut std::collections::HashSet<PathBuf>,
        stats: &mut Stats,
    ) -> Vec<Stream> {
        let dir = self.cfg.host_root.join("var/lib/docker/containers");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut streams = Vec::new();
        for entry in entries.flatten() {
            let id = entry.file_name().to_string_lossy().to_string();
            if id.len() < 12 {
                continue;
            }
            let path = entry.path().join(format!("{id}-json.log"));
            if !path.is_file() {
                continue;
            }
            live.insert(path.clone());
            let Some(text) = self.read_new(&path) else {
                continue;
            };
            let (name, image) = crate::cgroup::docker_meta(&self.cfg.host_root, &id);
            let mut by: BTreeMap<String, Vec<(u64, String)>> = BTreeMap::new();
            let mut kept = 0;
            for raw in text.split('\n').filter(|l| !l.is_empty()) {
                #[derive(serde::Deserialize)]
                struct Line {
                    #[serde(default)]
                    log: String,
                    #[serde(default)]
                    stream: String,
                    #[serde(default)]
                    time: String,
                }
                let Ok(line) = serde_json::from_str::<Line>(raw) else {
                    continue;
                };
                if kept >= LINES_PER_TICK {
                    stats.dropped_lines += 1;
                    continue;
                }
                kept += 1;
                stats.lines += 1;
                let mut text = line.log.trim_end_matches(['\n', '\r']).to_string();
                if text.len() > MAX_LINE {
                    let mut cut = MAX_LINE;
                    while !text.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    text.truncate(cut);
                }
                let t = parse_time(&line.time).unwrap_or_else(now_ns);
                by.entry(if line.stream.is_empty() {
                    "stdout".into()
                } else {
                    line.stream
                })
                .or_default()
                .push((t, redact(&self.rules, &text)));
            }
            for (output, lines) in by {
                let mut labels = self.vm_labels("docker");
                labels.push(("container", name.clone()));
                labels.push(("service_name", name.clone()));
                streams.push(Stream {
                    labels,
                    attrs: vec![("stream", output), ("image", image.clone())],
                    lines,
                });
            }
        }
        streams
    }

    /// IIS request logs written in the last two days, one stream per site and
    /// level; every line is logfmt (`iis.rs`).
    fn vm_iis(
        &mut self,
        live: &mut std::collections::HashSet<PathBuf>,
        stats: &mut Stats,
    ) -> Vec<Stream> {
        let Some(sites) = self
            .cfg
            .iis
            .as_ref()
            .and_then(|s| s.lock().ok().map(|s| s.clone()))
        else {
            return Vec::new();
        };
        let recent = SystemTime::now() - Duration::from_secs(2 * 86400);
        type Key = (String, &'static str, String);
        let mut by: BTreeMap<Key, Vec<(u64, String)>> = BTreeMap::new();
        for site in sites {
            let Ok(entries) = std::fs::read_dir(&site.dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let is_log = path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("log"));
                let fresh = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| t > recent);
                if !is_log || !fresh {
                    continue;
                }
                live.insert(path.clone());
                if !self.iis_fields.contains_key(&path) {
                    let fields = iis_header(&path).unwrap_or_default();
                    self.iis_fields.insert(path.clone(), fields);
                }
                let Some(text) = self.read_new(&path) else {
                    continue;
                };
                let shown = path.display().to_string();
                for raw in text.split('\n') {
                    if let Some(fields) = crate::iis::fields_of(raw) {
                        self.iis_fields.insert(path.clone(), fields);
                        continue;
                    }
                    let fields = &self.iis_fields[&path];
                    let Some(e) = crate::iis::parse(fields, raw) else {
                        continue;
                    };
                    let lines = by
                        .entry((site.name.clone(), e.level, shown.clone()))
                        .or_default();
                    if lines.len() >= LINES_PER_TICK {
                        stats.dropped_lines += 1;
                        continue;
                    }
                    stats.lines += 1;
                    let t = if e.time_ns == 0 { now_ns() } else { e.time_ns };
                    lines.push((t, redact(&self.rules, &e.line)));
                }
            }
        }
        self.iis_fields.retain(|p, _| live.contains(p));
        by.into_iter()
            .map(|((site, level, shown), lines)| {
                let mut labels = self.vm_labels("iis");
                labels.push(("service_name", site.clone()));
                labels.push(("site", site));
                labels.push(("level", level.into()));
                Stream {
                    labels,
                    attrs: file_attrs(&shown),
                    lines,
                }
            })
            .collect()
    }

    /// New records of SAP's Security Audit Log, one stream per system and
    /// instance (`sap.rs`).
    fn vm_sap(
        &mut self,
        live: &mut std::collections::HashSet<PathBuf>,
        stats: &mut Stats,
    ) -> Vec<Stream> {
        let Some(places) = &self.cfg.sap else {
            return Vec::new();
        };
        let mut streams = Vec::new();
        for file in crate::sap::files(&places.roots, &places.extra) {
            live.insert(file.path.clone());
            let mut lines = Vec::new();
            self.read_with(&file.path, |buf| {
                let (read, used) = crate::sap::read(buf, &file.system, &file.instance);
                lines = read;
                (used > 0).then_some(used)
            });
            if lines.is_empty() {
                continue;
            }
            stats.lines += lines.len() as u64;
            let now = now_ns();
            let mut labels = self.vm_labels("sap");
            let service = if file.system.is_empty() {
                "sap".to_string()
            } else {
                format!("sap-{}", file.system.to_lowercase())
            };
            labels.push(("service_name", service));
            streams.push(Stream {
                labels,
                attrs: file_attrs(&file.path.display().to_string()),
                lines: lines
                    .iter()
                    .zip(now..)
                    .map(|(line, at)| (at, redact(&self.rules, line)))
                    .collect(),
            });
        }
        streams
    }

    /// Event Log entries received since the last tick, one stream per
    /// channel, level, source and event id.
    fn vm_events(&mut self, stats: &mut Stats) -> Vec<Stream> {
        let Some(rx) = &self.cfg.events else {
            return Vec::new();
        };
        type Key = (String, &'static str, String, u32);
        let mut by: BTreeMap<Key, Vec<(u64, String)>> = BTreeMap::new();
        let mut kept = 0;
        while let Ok(e) = rx.try_recv() {
            self.event_positions.insert(e.position.clone(), e.record_id);
            self.dirty = true;
            if kept >= LINES_PER_TICK {
                stats.dropped_lines += 1;
                continue;
            }
            kept += 1;
            stats.lines += 1;
            by.entry((e.channel, e.level, e.provider, e.event_id))
                .or_default()
                .push((e.time_ns, redact(&self.rules, &e.message)));
        }
        by.into_iter()
            .map(|((channel, level, provider, event_id), lines)| {
                let mut labels = self.vm_labels("eventlog");
                labels.push(("service_name", provider.clone()));
                labels.push(("channel", channel));
                labels.push(("level", level.into()));
                Stream {
                    labels,
                    attrs: vec![("provider", provider), ("event_id", event_id.to_string())],
                    lines,
                }
            })
            .collect()
    }

    /// Journal entries received since the last tick, one stream per unit and
    /// level, as today's `loki.source.journal`.
    fn vm_journal(&mut self, stats: &mut Stats) -> Vec<Stream> {
        let Some(rx) = &self.cfg.journal else {
            return Vec::new();
        };
        let mut by: BTreeMap<(String, String), Vec<(u64, String)>> = BTreeMap::new();
        let mut kept = 0;
        while let Ok(e) = rx.try_recv() {
            self.journal_cursor = Some(e.cursor);
            self.dirty = true;
            if kept >= LINES_PER_TICK {
                stats.dropped_lines += 1;
                continue;
            }
            kept += 1;
            stats.lines += 1;
            by.entry((e.unit, e.level))
                .or_default()
                .push((e.time_ns, redact(&self.rules, &e.message)));
        }
        by.into_iter()
            .map(|((unit, level), lines)| {
                let mut labels = self.vm_labels("journal");
                labels.push(("service_name", unit));
                labels.push(("level", level));
                Stream {
                    labels,
                    attrs: vec![("job", "loki.source.journal.system".into())],
                    lines,
                }
            })
            .collect()
    }

    fn tick(&mut self, pods: &[Pod], stats: &mut Stats) -> Vec<Stream> {
        let mut streams = Vec::new();
        let mut live = std::collections::HashSet::new();
        let wanted: Vec<&Pod> = pods.iter().filter(|p| self.wanted(p)).collect();
        for pod in wanted {
            for (container, path) in self.files(pod) {
                live.insert(path.clone());
                let mut by_stream = BTreeMap::new();
                self.read_file(&path, &mut by_stream, stats);
                let shown = path.strip_prefix(&self.cfg.host_root).unwrap_or(&path);
                let shown = format!("/{}", shown.display());
                for (output, lines) in by_stream.into_iter().filter(|(_, l)| !l.is_empty()) {
                    let project = crate::projects::of_pod(pod, &self.cfg.project);
                    let env = pod
                        .labels
                        .get("artemis.example.com/env")
                        .cloned()
                        .unwrap_or_else(|| self.cfg.env.clone());
                    streams.push(Stream {
                        labels: vec![
                            ("cluster", self.cfg.cluster.clone()),
                            ("node", self.cfg.node.clone()),
                            ("namespace", pod.namespace.clone()),
                            ("pod", pod.name.clone()),
                            ("container", container.clone()),
                            ("service_name", service_name(pod, &container)),
                            ("project", project),
                            ("env", env),
                            (
                                "version",
                                pod.labels
                                    .get("artemis.example.com/version")
                                    .cloned()
                                    .unwrap_or_default(),
                            ),
                        ],
                        attrs: {
                            let mut a = file_attrs(&shown);
                            a.push(("stream", output));
                            a
                        },
                        lines,
                    });
                }
            }
        }
        if self.cfg.vm {
            let files = self.vm_files(&mut live, stats);
            streams.extend(files);
            let journal = self.vm_journal(stats);
            streams.extend(journal);
            if self.cfg.docker {
                let docker = self.vm_docker(&mut live, stats);
                streams.extend(docker);
            }
            let iis = self.vm_iis(&mut live, stats);
            streams.extend(iis);
            let events = self.vm_events(stats);
            streams.extend(events);
            let sap = self.vm_sap(&mut live, stats);
            streams.extend(sap);
        }
        if let Some(sbom) = &self.cfg.sbom {
            let lines: Vec<String> = sbom
                .lines
                .lock()
                .map(|mut l| l.drain(..).collect())
                .unwrap_or_default();
            if !lines.is_empty() {
                let mut at = now_ns();
                stats.lines += lines.len() as u64;
                streams.push(Stream {
                    labels: vec![
                        ("cluster", self.cfg.cluster.clone()),
                        ("node", self.cfg.node.clone()),
                        ("source", "artemis-sbom".into()),
                    ],
                    attrs: Vec::new(),
                    lines: lines
                        .into_iter()
                        .map(|l| {
                            at += 1;
                            (at, l)
                        })
                        .collect(),
                });
            }
        }
        let events = self.runtime_events(stats);
        if let Some(p) = &self.cfg.runtime_events {
            live.insert(p.clone());
        }
        streams.extend(events);
        // Forget files that are gone, once the pod list is known.
        if !pods.is_empty() || self.cfg.vm {
            let before = self.tails.len();
            self.tails.retain(|p, _| live.contains(p));
            self.dirty |= self.tails.len() != before;
        }
        streams
    }

    fn save_positions(&mut self) {
        if !self.dirty {
            return;
        }
        let map: BTreeMap<String, Position> = self
            .tails
            .iter()
            .map(|(p, t)| (p.display().to_string(), t.pos.clone()))
            .collect();
        if !self.event_positions.is_empty() {
            let f = self.cfg.state_dir.join("eventlog-positions.json");
            let tmp = f.with_extension("tmp");
            if std::fs::write(
                &tmp,
                serde_json::to_vec(&self.event_positions).unwrap_or_default(),
            )
            .is_ok()
            {
                let _ = std::fs::rename(&tmp, &f);
            }
        }
        if let Some(c) = &self.journal_cursor {
            let f = self.cfg.state_dir.join("journal-cursor");
            let tmp = f.with_extension("tmp");
            if std::fs::write(&tmp, c).is_ok() {
                let _ = std::fs::rename(&tmp, &f);
            }
        }
        let tmp = self.positions_file.with_extension("tmp");
        if std::fs::write(&tmp, serde_json::to_vec(&map).unwrap_or_default()).is_ok()
            && std::fs::rename(&tmp, &self.positions_file).is_ok()
        {
            self.dirty = false;
        }
    }
}

/// Lines per payload are bounded so one busy tick never makes a request Loki
/// cannot pass from its distributor to its ingester (gRPC caps messages at
/// 4 MiB, and a refused push is answered 503 and resent forever).
const MAX_PAYLOAD_BYTES: usize = 1 << 20;

/// Splits streams into payloads of at most about `max` bytes of lines and
/// metadata. A stream too big for one payload is split across several.
fn batches(streams: Vec<Stream>, max: usize) -> Vec<Vec<otlp::LogStream>> {
    let mut out: Vec<Vec<otlp::LogStream>> = Vec::new();
    let mut current: Vec<otlp::LogStream> = Vec::new();
    let mut size = 0usize;
    for st in streams {
        let per_line = 32
            + st.attrs
                .iter()
                .map(|(k, v)| k.len() + v.len() + 8)
                .sum::<usize>();
        let mut lines = Vec::new();
        for line in st.lines {
            let n = per_line + line.1.len();
            if size + n > max && (size > 0 || !lines.is_empty()) {
                if !lines.is_empty() {
                    current.push((
                        st.labels.clone(),
                        st.attrs.clone(),
                        std::mem::take(&mut lines),
                    ));
                }
                out.push(std::mem::take(&mut current));
                size = 0;
            }
            size += n;
            lines.push(line);
        }
        if !lines.is_empty() {
            current.push((st.labels, st.attrs, lines));
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Runs forever on its own thread.
pub fn run(
    cfg: Config,
    pods: Arc<Mutex<Vec<Pod>>>,
    mut exporter: Exporter,
    stats: Arc<Mutex<Stats>>,
) {
    let _ = std::fs::create_dir_all(&cfg.state_dir);
    // Loki refuses lines more than an hour behind their stream.
    let mut spool = Spool::new(cfg.state_dir.join("logs-spool"), 256 << 20)
        .with_max_age(Duration::from_secs(3600));
    let mut collector = Collector::new(cfg);
    loop {
        let tick = Instant::now();
        // Paused in Artemis Insight: nothing is read, so nothing is lost.
        if crate::hostctl::paused() {
            std::thread::sleep(TICK);
            continue;
        }
        let current = pods.lock().map(|p| p.clone()).unwrap_or_default();
        let mut s = Stats {
            lines: 0,
            dropped_lines: 0,
            deferred_ticks: 0,
            sent_batches: 0,
            failed_batches: 0,
            spool_bytes: 0,
        };
        let streams = collector.tick(&current, &mut s);
        for batch in batches(streams, MAX_PAYLOAD_BYTES) {
            let body = gzip(&otlp::encode_logs(&batch, now_ns()));
            match exporter.post(&body) {
                Ok(()) => {
                    s.sent_batches += 1;
                    spool.drain(&mut exporter, 20);
                }
                Err(e) if crate::export::rejected(&e) => {
                    // The hub refused the batch (lines too old, say): resending it
                    // changes nothing, and Loki kept whatever it could accept.
                    s.failed_batches += 1;
                    crate::log::warn("logs refused by the hub; not resent", &[("err", &e)]);
                }
                Err(e) => {
                    s.failed_batches += 1;
                    spool.push(&body);
                    crate::log::warn("sending logs failed; spooled", &[("err", &e)]);
                }
            }
        }
        // Positions move only after the lines are sent or spooled.
        collector.save_positions();
        if let Ok(mut total) = stats.lock() {
            total.lines += s.lines;
            total.dropped_lines += s.dropped_lines;
            total.deferred_ticks += s.deferred_ticks;
            total.sent_batches += s.sent_batches;
            total.failed_batches += s.failed_batches;
            total.spool_bytes = spool.bytes();
        }
        std::thread::sleep(TICK.saturating_sub(tick.elapsed()));
    }
}

/// The last `#Fields:` in the first 64 KiB of an IIS log (the agent may
/// start reading in the middle of a file).
fn iis_header(path: &Path) -> Option<Vec<String>> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 64 << 10];
    let n = f.read(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf[..n]);
    text.lines().rev().find_map(crate::iis::fields_of)
}

/// A file's identity across renames; 0 where the platform has none (a
/// rotated file is then noticed by its size going down).
#[cfg(unix)]
fn inode(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}

#[cfg(not(unix))]
fn inode(_meta: &std::fs::Metadata) -> u64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_times_parse_with_fraction_and_offset() {
        assert_eq!(parse_time("1970-01-01T00:00:01Z"), Some(1_000_000_000));
        assert_eq!(
            parse_time("2026-10-26T04:40:23.123456789Z"),
            Some(1_792_989_623_123_456_789)
        );
        assert_eq!(
            parse_time("2026-10-26T11:40:23.5+07:00"),
            Some(1_792_989_623_500_000_000)
        );
        assert_eq!(parse_time("nonsense"), None);
        assert_eq!(parse_time("9999-12-31T23:59:59Z"), None);
    }

    #[test]
    fn cri_lines_split_into_time_tag_and_message() {
        let l = parse_cri("2026-10-26T04:40:23.1Z stdout P hello wor").unwrap();
        assert!(l.partial);
        assert_eq!(l.message, "hello wor");
        let l = parse_cri("2026-10-26T04:40:23.1Z stderr F done").unwrap();
        assert!(!l.partial);
    }

    #[test]
    fn journal_entries_parse_like_loki_source_journal() {
        let e = journal_entry(r#"{"__CURSOR":"s=1;i=2","__REALTIME_TIMESTAMP":"1793030000000001","PRIORITY":"3","_SYSTEMD_UNIT":"sshd.service","MESSAGE":"failed"}"#).unwrap();
        assert_eq!(
            (e.unit.as_str(), e.level.as_str(), e.message.as_str()),
            ("sshd.service", "error", "failed")
        );
        assert_eq!(
            (e.time_ns, e.cursor.as_str()),
            (1_793_030_000_000_001_000, "s=1;i=2")
        );
        let b = journal_entry(r#"{"__REALTIME_TIMESTAMP":"1","MESSAGE":[104,105]}"#).unwrap();
        assert_eq!(
            (b.message.as_str(), b.unit.as_str(), b.level.as_str()),
            ("hi", "", "")
        );
    }

    #[test]
    fn file_patterns_expand_braces_and_stars() {
        let root = std::env::temp_dir().join(format!("artemis-glob-{}", std::process::id()));
        std::fs::create_dir_all(root.join("var/log/nginx")).unwrap();
        for f in [
            "var/log/messages",
            "var/log/nginx/a.log",
            "var/log/nginx/b.log",
            "var/log/nginx/c.gz",
        ] {
            std::fs::write(root.join(f), "").unwrap();
        }
        let got: Vec<String> = expand(&root, "/var/log/{syslog,messages,nginx/*.log}")
            .iter()
            .map(|p| p.strip_prefix(&root).unwrap().display().to_string())
            .collect();
        assert_eq!(
            got,
            [
                "var/log/messages",
                "var/log/nginx/a.log",
                "var/log/nginx/b.log"
            ]
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn file_lines_carry_todays_metadata() {
        let a = file_attrs("/var/log/pods/ns_p_u/app/0.log");
        assert_eq!(
            a,
            vec![
                ("filename", "/var/log/pods/ns_p_u/app/0.log".to_string()),
                ("log.file.name", "0.log".to_string()),
                (
                    "log.file.path",
                    "/var/log/pods/ns_p_u/app/0.log".to_string()
                ),
            ]
        );
        assert_eq!(
            parse_cri("2026-10-26T04:40:23.1Z stderr F x")
                .unwrap()
                .stream,
            "stderr"
        );
    }

    #[test]
    fn runtime_events_keep_todays_fields() {
        let e = runtime_event(r#"{"process_exec":{"process":{"binary":"/bin/sh","pod":{"namespace":"artemis-demo","name":"orders-1"}},"parent":{}},"node_name":"n","time":"t"}"#).unwrap();
        assert_eq!(e.event, "process_exec");
        assert_eq!(
            (e.binary.as_str(), e.namespace.as_str(), e.pod.as_str()),
            ("/bin/sh", "artemis-demo", "orders-1")
        );
        let host =
            runtime_event(r#"{"process_exit":{"process":{"binary":"/usr/bin/x"}}}"#).unwrap();
        assert_eq!((host.event, host.namespace.as_str()), ("process_exit", ""));
        assert!(runtime_event(r#"{"process_loader":{}}"#).is_none());
        assert!(runtime_event("not json").is_none());
    }

    #[test]
    fn redaction_matches_todays_agent() {
        let r = rules();
        assert_eq!(redact(&r, "sent Bearer abc.def"), "sent Bearer [REDACTED]");
        // Both rules apply, as in today's pipeline.
        assert_eq!(
            redact(&r, "Authorization: Bearer abc.def"),
            "Authorization: [REDACTED] [REDACTED]"
        );
        assert_eq!(
            redact(&r, "password=hunter2 user=x"),
            "password=[REDACTED] user=x"
        );
        assert_eq!(
            redact(&r, "t eyJhbGciOiJI.eyJzdWIiOiIx.SflKxwRJSMeK"),
            "t [REDACTED-JWT]"
        );
        assert_eq!(redact(&r, "plain line"), "plain line");
    }

    #[test]
    fn a_busy_tick_is_split_into_bounded_payloads() {
        let stream = |n: usize| Stream {
            labels: vec![("namespace", "a".to_string())],
            attrs: vec![("filename", "/var/log/pods/x".to_string())],
            lines: (0..n).map(|i| (i as u64, "x".repeat(200))).collect(),
        };
        let out = batches(vec![stream(10_000), stream(3)], 1 << 20);
        assert!(out.len() > 1);
        let total: usize = out.iter().flatten().map(|(_, _, l)| l.len()).sum();
        assert_eq!(total, 10_003);
        // 63 = 32 per line + "filename" and its value + 8, as batches() counts.
        for batch in &out {
            let bytes: usize = batch
                .iter()
                .flat_map(|(_, _, l)| l.iter())
                .map(|(_, l)| l.len() + 63)
                .sum();
            assert!(bytes <= 1 << 20, "payload of {bytes} bytes");
        }
        assert_eq!(batches(vec![stream(2)], 1 << 20).len(), 1);
        assert!(batches(Vec::new(), 1 << 20).is_empty());
    }

    #[test]
    fn a_file_without_birth_time_is_new_only_by_its_first_line() {
        let dir = std::env::temp_dir().join(format!("artemis-first-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (old, new) = (dir.join("old.log"), dir.join("new.log"));
        std::fs::write(&old, "2026-10-23T06:47:08Z stdout F old\n").unwrap();
        std::fs::write(&new, "2099-01-01T00:00:00Z stdout F new\n").unwrap();
        let now = SystemTime::now();
        assert!(!first_line_after(&old, now));
        assert!(first_line_after(&new, now));
        assert!(!first_line_after(&dir.join("missing.log"), now));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn redaction_covers_urls_and_cloud_keys() {
        let r = rules();
        assert_eq!(
            redact(&r, "dial postgres://app:s3cr3t@db:5432/x"),
            "dial postgres://app:[REDACTED]@db:5432/x"
        );
        assert_eq!(
            redact(
                &r,
                "DefaultEndpointsProtocol=https;AccountName=a;AccountKey=abc+/=;EndpointSuffix=x"
            ),
            "DefaultEndpointsProtocol=https;AccountName=a;AccountKey=[REDACTED];EndpointSuffix=x"
        );
        assert_eq!(
            redact(&r, "key AKIAABCDEFGHIJKLMNOP used"),
            "key [REDACTED] used"
        );
        assert_eq!(
            redact(&r, "push with ghp_abcdefghijklmnopqrstuvwxyz0123"),
            "push with [REDACTED]"
        );
        assert_eq!(
            redact(&r, "GET https://example.com/a@b"),
            "GET https://example.com/a@b"
        );
    }

    #[test]
    fn namespaces_all_less_excluded_and_opted_out() {
        let root = std::env::temp_dir().join(format!("artemis-logs-ns-{}", std::process::id()));
        let c = Collector::new(Config {
            host_root: root.clone(),
            state_dir: root.join("state"),
            namespaces: vec!["*".into()],
            exclude_namespaces: vec!["kube-system".into()],
            cluster: "c".into(),
            node: "n".into(),
            project: "p".into(),
            env: "e".into(),
            runtime_events: None,
            runtime_native: None,
            sbom: None,
            vm: false,
            files: Vec::new(),
            journal: None,
            platform: "vm",
            docker: false,
            iis: None,
            events: None,
            sap: None,
        });
        let pod = |ns: &str| Pod {
            namespace: ns.into(),
            ..Default::default()
        };
        assert!(c.wanted(&pod("shop")));
        assert!(!c.wanted(&pod("kube-system")));
        let mut quiet = pod("shop");
        quiet
            .annotations
            .insert("artemis.example.com/logs".into(), "false".into());
        assert!(!c.wanted(&quiet));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_is_tailed_across_partial_lines_and_rotation() {
        let root = std::env::temp_dir().join(format!("artemis-logs-{}", std::process::id()));
        let pod = Pod {
            namespace: "artemis-demo".into(),
            name: "api-1".into(),
            uid: "u1".into(),
            ..Default::default()
        };
        let dir = root.join("var/log/pods/artemis-demo_api-1_u1/app");
        std::fs::create_dir_all(&dir).unwrap();
        let mut c = Collector::new(Config {
            host_root: root.clone(),
            state_dir: root.join("state"),
            namespaces: vec!["artemis-demo".into()],
            exclude_namespaces: Vec::new(),
            cluster: "c".into(),
            node: "n".into(),
            project: "p".into(),
            env: "e".into(),
            runtime_events: Some(root.join("tetragon.log")),
            runtime_native: None,
            sbom: None,
            vm: false,
            files: Vec::new(),
            journal: None,
            platform: "vm",
            docker: false,
            iis: None,
            events: None,
            sap: None,
        });
        std::fs::create_dir_all(root.join("state")).unwrap();
        // Created after the collector started: read from the beginning.
        std::thread::sleep(Duration::from_millis(20));
        let log = dir.join("0.log");
        std::fs::write(&log, "2026-10-26T04:40:23Z stdout P part one \n2026-10-26T04:40:24Z stdout F and two\n2026-10-26T04:40:25Z stdout F token=s3cret\n").unwrap();
        let mut s = Stats {
            lines: 0,
            dropped_lines: 0,
            deferred_ticks: 0,
            sent_batches: 0,
            failed_batches: 0,
            spool_bytes: 0,
        };
        let streams = c.tick(std::slice::from_ref(&pod), &mut s);
        assert_eq!(streams.len(), 1);
        let lines: Vec<&str> = streams[0].lines.iter().map(|(_, l)| l.as_str()).collect();
        assert_eq!(lines, ["part one and two", "token=[REDACTED]"]);
        assert!(streams[0].labels.contains(&("service_name", "app".into())));
        // Rotation: a new file at the same path starts from its beginning.
        std::fs::remove_file(&log).unwrap();
        std::fs::write(&log, "2026-10-26T04:41:00Z stdout F after rotation\n").unwrap();
        let streams = c.tick(std::slice::from_ref(&pod), &mut s);
        assert_eq!(streams[0].lines[0].1, "after rotation");
        // Over a tick's share: the rest waits in the file, nothing is dropped.
        let burst: String = (0..LINES_PER_TICK + 1000)
            .map(|i| format!("2026-10-26T04:42:00Z stdout F line {i}\n"))
            .collect();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .and_then(|mut f| std::io::Write::write_all(&mut f, burst.as_bytes()))
            .unwrap();
        let first = c.tick(std::slice::from_ref(&pod), &mut s);
        assert_eq!(first[0].lines.len(), LINES_PER_TICK);
        let second = c.tick(std::slice::from_ref(&pod), &mut s);
        assert_eq!(second[0].lines.len(), 1000);
        assert_eq!(
            second[0].lines[999].1,
            format!("line {}", LINES_PER_TICK + 999)
        );
        assert_eq!((s.dropped_lines, s.deferred_ticks), (0, 1));
        // Tetragon's events: only pods in the allowed namespaces, one stream per pod.
        std::fs::write(
            root.join("tetragon.log"),
            concat!(
                r#"{"process_exec":{"process":{"binary":"/bin/sh","pod":{"namespace":"artemis-demo","name":"api-1"}}}}"#,
                "\n",
                r#"{"process_exec":{"process":{"binary":"/bin/ls","pod":{"namespace":"kube-system","name":"x"}}}}"#,
                "\n",
                r#"{"process_exit":{"process":{"binary":"/bin/sh"}}}"#,
                "\n",
                r#"{"process_exec":{"process":{"binary":"/bin/sh","pod":{"namespace":"artemis-demo","name":"api-1"}}}}"#,
                "\n"
            ),
        )
        .unwrap();
        let streams = c.tick(std::slice::from_ref(&pod), &mut s);
        assert_eq!(streams.len(), 1);
        assert!(streams[0].labels.contains(&("source", "tetragon".into())));
        assert_eq!(
            streams[0].lines[0].1,
            "event=process_exec binary=/bin/sh namespace=artemis-demo pod=api-1"
        );
        let times: Vec<u64> = streams[0].lines.iter().map(|(t, _)| *t).collect();
        assert!(times.windows(2).all(|w| w[0] < w[1]));
        c.save_positions();
        assert!(root.join("state/log-positions.json").exists());
        std::fs::remove_dir_all(root).ok();
    }

    fn host_collector(root: &Path, docker: bool, iis: Vec<IisSite>) -> Collector {
        let mut c = Collector::new(Config {
            host_root: root.to_path_buf(),
            state_dir: root.join("state"),
            namespaces: Vec::new(),
            exclude_namespaces: Vec::new(),
            cluster: "web-vms".into(),
            node: "web01".into(),
            project: "p".into(),
            env: "e".into(),
            runtime_events: None,
            runtime_native: None,
            sbom: None,
            vm: true,
            files: Vec::new(),
            journal: None,
            platform: if iis.is_empty() { "vm" } else { "windows" },
            docker,
            iis: (!iis.is_empty()).then(|| Arc::new(Mutex::new(iis))),
            events: None,
            sap: None,
        });
        // Files the agent finds at its start are read from their start here.
        c.started = SystemTime::UNIX_EPOCH;
        c
    }

    fn label<'a>(s: &'a Stream, k: &str) -> &'a str {
        s.labels
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    }

    #[test]
    fn clef_levels() {
        assert_eq!(
            clef_level(r#"{"@t":"2026-11-25T03:44:58Z","@m":"x","@l":"Warning"}"#),
            Some("warning")
        );
        assert_eq!(
            clef_level(r#"{"@t":"2026-11-25T03:44:58Z","@mt":"started"}"#),
            Some("info")
        );
        assert_eq!(clef_level(r#"{"@t":"x","@l":"Fatal"}"#), Some("fatal"));
        assert_eq!(clef_level(r#"{"level":"error","msg":"x"}"#), None);
        assert_eq!(clef_level("plain text @t"), None);
    }

    #[test]
    fn file_services() {
        for (file, want) in [
            ("telephony-api-20261125.json", "telephony-api"),
            ("telephony-worker-2026-11-25.log", "telephony-worker"),
            ("telephony-api20261125.json", "telephony-api"),
            ("telephony-api.json", "telephony-api"),
            ("orders.log", "orders"),
            ("app-v2.log", "app-v2"),
            ("app.log.1", "app"),
            ("Telephony-Api_001.txt", "telephony-api"),
        ] {
            assert_eq!(file_service(Path::new(file)), want, "{file}");
        }
        assert_eq!(
            file_entry("telephony-api=D:\\Logs\\api-*.json"),
            (Some("telephony-api"), "D:\\Logs\\api-*.json")
        );
        assert_eq!(
            file_entry("D:\\Logs\\a=b-*.json"),
            (None, "D:\\Logs\\a=b-*.json")
        );
        assert_eq!(file_entry("/var/log/syslog"), (None, "/var/log/syslog"));
    }

    #[test]
    fn docker_json_logs_become_streams_per_container() {
        let root = std::env::temp_dir().join(format!("artemis-docker-logs-{}", std::process::id()));
        let id = "0123456789abcdef0123456789abcdef";
        let dir = root.join("var/lib/docker/containers").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.v2.json"),
            r#"{"Name":"/orders-api","Config":{"Image":"shop/orders:1.2"}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join(format!("{id}-json.log")),
            concat!(
                r#"{"log":"listening on :8080\n","stream":"stdout","time":"2026-11-24T03:00:00.5Z"}"#,
                "\n",
                r#"{"log":"boom\n","stream":"stderr","time":"2026-11-24T03:00:01Z"}"#,
                "\n",
            ),
        )
        .unwrap();
        let mut c = host_collector(&root, true, Vec::new());
        let mut stats = stats0();
        let streams = c.tick(&[], &mut stats);
        let docker: Vec<&Stream> = streams
            .iter()
            .filter(|s| label(s, "source") == "docker")
            .collect();
        assert_eq!(docker.len(), 2);
        let err = docker
            .iter()
            .find(|s| s.attrs.contains(&("stream", "stderr".into())))
            .unwrap();
        assert_eq!(label(err, "container"), "orders-api");
        assert_eq!(label(err, "platform"), "vm");
        assert_eq!(
            err.lines,
            vec![(1_795_489_201_000_000_000, "boom".to_string())]
        );
        assert!(err.attrs.contains(&("image", "shop/orders:1.2".into())));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn iis_logs_become_logfmt_per_site_and_level() {
        let root = std::env::temp_dir().join(format!("artemis-iis-logs-{}", std::process::id()));
        let dir = root.join("W3SVC1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("u_ex261124.log"),
            "#Software: Microsoft Internet Information Services 10.0\r\n#Fields: date time cs-method cs-uri-stem sc-status time-taken\r\n2026-11-24 03:00:00 GET /health 200 3\r\n2026-11-24 03:00:01 POST /orders 503 1200\r\n",
        )
        .unwrap();
        let mut c = host_collector(
            &root,
            false,
            vec![IisSite {
                name: "Default Web Site".into(),
                dir: dir.clone(),
            }],
        );
        let mut stats = stats0();
        let streams = c.tick(&[], &mut stats);
        let iis: Vec<&Stream> = streams
            .iter()
            .filter(|s| label(s, "source") == "iis")
            .collect();
        assert_eq!(iis.len(), 2);
        let err = iis.iter().find(|s| label(s, "level") == "error").unwrap();
        assert_eq!(label(err, "site"), "Default Web Site");
        assert_eq!(label(err, "platform"), "windows");
        assert_eq!(
            err.lines[0].1,
            "method=POST path=/orders status=503 duration_ms=1200"
        );
        assert!(err
            .attrs
            .contains(&("log.file.name", "u_ex261124.log".into())));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sap_audit_records_become_lines_once() {
        let root = std::env::temp_dir().join(format!("artemis-sapaudit-{}", std::process::id()));
        let log = root.join("usr/sap/PRD/D00/log");
        std::fs::create_dir_all(&log).unwrap();
        let mut c = host_collector(&root, false, Vec::new());
        c.cfg.sap = crate::sap::places("on", vec![root.join("usr/sap")]);
        let record =
            |id, user| crate::sap::tests::record(id, user, "192.0.2.10", "SAPMSYST", "A&1");
        let file = log.join("audit_20261224");
        let bytes = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let first = bytes(&(record("AU2", "ANA") + &record("AUK", "ANA")));
        let second = bytes(&record("AU1", "ANA"));
        // The third record arrives in two parts.
        std::fs::write(&file, [&first[..], &second[..100]].concat()).unwrap();
        let mut s = stats0();
        let streams = c.tick(&[], &mut s);
        assert_eq!(streams.len(), 1);
        assert_eq!(label(&streams[0], "source"), "sap");
        assert_eq!(label(&streams[0], "service_name"), "sap-prd");
        assert_eq!(streams[0].lines.len(), 1);
        assert!(streams[0].lines[0].1.starts_with("event=sap_logon_failed "));
        assert!(c.tick(&[], &mut s).is_empty());
        std::fs::write(&file, [&first[..], &second[..]].concat()).unwrap();
        let streams = c.tick(&[], &mut s);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(streams[0].lines.len(), 1);
        assert!(streams[0].lines[0].1.starts_with("event=sap_logon "));
    }

    fn stats0() -> Stats {
        Stats {
            lines: 0,
            dropped_lines: 0,
            deferred_ticks: 0,
            sent_batches: 0,
            failed_batches: 0,
            spool_bytes: 0,
        }
    }
}
