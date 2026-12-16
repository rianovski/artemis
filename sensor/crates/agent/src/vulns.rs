//! The hub's vulnerability matcher (`artemis-sensor vulns`), one per hub, in
//! place of Kubescape's kubevuln in every cluster. It
//!
//! 1. keeps the SBOMs node agents send (`{source="artemis-sbom"}` in Loki),
//!    one per image digest, on its own disk;
//! 2. downloads the OSV feeds for the ecosystems those SBOMs use, and NVD's
//!    CVSS severities, once a day through the hub's proxy;
//! 3. matches every SBOM against them and writes, by remote write:
//!    - `kubescape_vulnerabilities_total_workload_<severity>{cluster,
//!      project, namespace, workload, workload_kind,
//!      workload_container_name}`, the series the Security page reads,
//!      joined to workloads through the agents'
//!      `artemis_container_image_info`;
//!    - `artemis_image_vulnerabilities{image_id, severity}` and, for critical
//!      and high, `artemis_image_vulnerability{image_id, vuln, package,
//!      version, fixed, severity}`;
//!    - `artemis_vulndb_updated_timestamp_seconds{source}` and
//!      `artemis_vulns_sboms`, so stale feeds are visible.
//!
//! A new feed re-matches every stored SBOM: a CVE published today shows on
//! an image scanned last week, without touching a cluster.

use crate::model::Out;
use serde::Deserialize;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// --- Version ordering ---

/// dpkg's ordering of the non-digit parts: `~` before everything, letters
/// before other characters.
fn dpkg_char_order(c: Option<u8>) -> i32 {
    match c {
        None => 0,
        Some(b'~') => -1,
        Some(c) if c.is_ascii_digit() => 0,
        Some(c) if c.is_ascii_alphabetic() => c as i32,
        Some(c) => c as i32 + 256,
    }
}

fn dpkg_part(a: &str, b: &str) -> Ordering {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        while (i < a.len() && !a[i].is_ascii_digit()) || (j < b.len() && !b[j].is_ascii_digit()) {
            let ca = dpkg_char_order(a.get(i).copied().filter(|c| !c.is_ascii_digit()));
            let cb = dpkg_char_order(b.get(j).copied().filter(|c| !c.is_ascii_digit()));
            if ca != cb {
                return ca.cmp(&cb);
            }
            if i < a.len() && !a[i].is_ascii_digit() {
                i += 1;
            }
            if j < b.len() && !b[j].is_ascii_digit() {
                j += 1;
            }
        }
        let si = i;
        while i < a.len() && a[i].is_ascii_digit() {
            i += 1;
        }
        let sj = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        let na = std::str::from_utf8(&a[si..i])
            .unwrap_or("0")
            .trim_start_matches('0');
        let nb = std::str::from_utf8(&b[sj..j])
            .unwrap_or("0")
            .trim_start_matches('0');
        let o = na.len().cmp(&nb.len()).then_with(|| na.cmp(nb));
        if o != Ordering::Equal {
            return o;
        }
    }
    Ordering::Equal
}

/// Debian's version ordering: epoch, upstream version, revision.
pub fn dpkg_cmp(a: &str, b: &str) -> Ordering {
    let split = |v: &str| -> (u64, String, String) {
        let (epoch, rest) = match v.split_once(':') {
            Some((e, r)) if e.bytes().all(|c| c.is_ascii_digit()) => (e.parse().unwrap_or(0), r),
            _ => (0, v),
        };
        match rest.rsplit_once('-') {
            Some((u, r)) => (epoch, u.to_string(), r.to_string()),
            None => (epoch, rest.to_string(), String::new()),
        }
    };
    let (ea, ua, ra) = split(a);
    let (eb, ub, rb) = split(b);
    ea.cmp(&eb)
        .then_with(|| dpkg_part(&ua, &ub))
        .then_with(|| dpkg_part(&ra, &rb))
}

/// Alpine's ordering is close enough to dpkg's once `_rc`/`_alpha`/… sort
/// before a release, which `~` gives.
pub fn apk_cmp(a: &str, b: &str) -> Ordering {
    let norm = |v: &str| {
        v.replace("_alpha", "~alpha")
            .replace("_beta", "~beta")
            .replace("_pre", "~pre")
            .replace("_rc", "~rc")
            .replacen("-r", "-", 1)
    };
    dpkg_cmp(&norm(a), &norm(b))
}

/// Semantic versions (Go, npm): numbers, then a pre-release sorts first.
pub fn semver_cmp(a: &str, b: &str) -> Ordering {
    let parse = |v: &str| {
        let v = v.trim_start_matches('v');
        let v = v.split('+').next().unwrap_or(v);
        let (core, pre) = match v.split_once('-') {
            Some((c, p)) => (c, Some(p.to_string())),
            None => (v, None),
        };
        let nums: Vec<u64> = core.split('.').map(|n| n.parse().unwrap_or(0)).collect();
        (nums, pre)
    };
    let (na, pa) = parse(a);
    let (nb, pb) = parse(b);
    for i in 0..na.len().max(nb.len()) {
        let o = na.get(i).unwrap_or(&0).cmp(nb.get(i).unwrap_or(&0));
        if o != Ordering::Equal {
            return o;
        }
    }
    match (pa, pb) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => {
            let (xs, ys): (Vec<&str>, Vec<&str>) = (x.split('.').collect(), y.split('.').collect());
            for i in 0..xs.len().max(ys.len()) {
                let o = match (xs.get(i), ys.get(i)) {
                    (None, _) => Ordering::Less,
                    (_, None) => Ordering::Greater,
                    (Some(p), Some(q)) => match (p.parse::<u64>(), q.parse::<u64>()) {
                        (Ok(m), Ok(n)) => m.cmp(&n),
                        (Ok(_), Err(_)) => Ordering::Less,
                        (Err(_), Ok(_)) => Ordering::Greater,
                        _ => p.cmp(q),
                    },
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        }
    }
}

/// PyPI and Maven: dotted numbers first, then a qualifier (`rc1`, `.Final`)
/// where a release beats anything it qualifies.
pub fn generic_cmp(a: &str, b: &str) -> Ordering {
    let words = |v: &str| -> Vec<(u64, String)> {
        let mut out = Vec::new();
        let mut num = String::new();
        let mut word = String::new();
        for c in v.chars().chain(std::iter::once('.')) {
            if c.is_ascii_digit() {
                if !word.is_empty() {
                    out.push((u64::MAX, std::mem::take(&mut word).to_lowercase()));
                }
                num.push(c);
            } else if c.is_alphabetic() {
                if !num.is_empty() {
                    out.push((num.parse().unwrap_or(0), String::new()));
                    num.clear();
                }
                word.push(c);
            } else {
                if !num.is_empty() {
                    out.push((num.parse().unwrap_or(0), String::new()));
                    num.clear();
                }
                if !word.is_empty() {
                    out.push((u64::MAX, std::mem::take(&mut word).to_lowercase()));
                }
            }
        }
        out
    };
    let release = |w: &str| matches!(w, "final" | "ga" | "release" | "post" | "sp");
    let (wa, wb) = (words(a), words(b));
    for i in 0..wa.len().max(wb.len()) {
        let o = match (wa.get(i), wb.get(i)) {
            (None, None) => Ordering::Equal,
            (None, Some((n, w))) | (Some((n, w)), None) => {
                let other_is_more = wa.get(i).is_none();
                let more_is_later = *n != u64::MAX && *n > 0 || release(w);
                let o = if *n != u64::MAX && *n == 0 {
                    Ordering::Equal
                } else if more_is_later {
                    Ordering::Greater
                } else {
                    Ordering::Less
                };
                if other_is_more {
                    o.reverse()
                } else {
                    o
                }
            }
            (Some((n, w)), Some((m, x))) => match (*n == u64::MAX, *m == u64::MAX) {
                (false, false) => n.cmp(m),
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (true, true) => w.cmp(x),
            },
        };
        if o != Ordering::Equal {
            return o;
        }
    }
    Ordering::Equal
}

/// rpm's `epoch:version-release` order (rpmvercmp on each part; a missing
/// epoch is 0).
pub fn rpm_cmp(a: &str, b: &str) -> Ordering {
    fn split(v: &str) -> (u64, &str, &str) {
        let (epoch, rest) = match v.split_once(':') {
            Some((e, r)) if e.chars().all(|c| c.is_ascii_digit()) => (e.parse().unwrap_or(0), r),
            _ => (0, v),
        };
        let (version, release) = rest.rsplit_once('-').unwrap_or((rest, ""));
        (epoch, version, release)
    }
    let (ea, va, ra) = split(a);
    let (eb, vb, rb) = split(b);
    ea.cmp(&eb)
        .then_with(|| rpmvercmp(va, vb))
        .then_with(|| rpmvercmp(ra, rb))
}

/// rpm's segment comparison: digits against digits numerically, letters
/// against letters, a digit segment newer than a letter one, `~` older than
/// anything and `^` newer than the end.
fn rpmvercmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        let skip = |s: &[u8]| -> usize {
            s.iter()
                .position(|c| c.is_ascii_alphanumeric() || *c == b'~' || *c == b'^')
                .unwrap_or(s.len())
        };
        a = &a[skip(a)..];
        b = &b[skip(b)..];
        match (a.first(), b.first()) {
            (Some(b'~'), Some(b'~')) => {
                a = &a[1..];
                b = &b[1..];
                continue;
            }
            (Some(b'~'), _) => return Ordering::Less,
            (_, Some(b'~')) => return Ordering::Greater,
            (Some(b'^'), Some(b'^')) => {
                a = &a[1..];
                b = &b[1..];
                continue;
            }
            (Some(b'^'), None) => return Ordering::Greater,
            (None, Some(b'^')) => return Ordering::Less,
            (Some(b'^'), _) => return Ordering::Less,
            (_, Some(b'^')) => return Ordering::Greater,
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            _ => {}
        }
        let numeric = a[0].is_ascii_digit();
        let take = |s: &[u8]| -> usize {
            s.iter()
                .position(|c| {
                    if numeric {
                        !c.is_ascii_digit()
                    } else {
                        !c.is_ascii_alphabetic()
                    }
                })
                .unwrap_or(s.len())
        };
        let (na, nb) = (take(a), take(b));
        let (sa, sb) = (&a[..na], &b[..nb]);
        if sb.is_empty() {
            // Segments of different kinds: a number is newer.
            return if numeric {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        let o = if numeric {
            let ta = &sa[sa.iter().position(|c| *c != b'0').unwrap_or(sa.len())..];
            let tb = &sb[sb.iter().position(|c| *c != b'0').unwrap_or(sb.len())..];
            ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb))
        } else {
            sa.cmp(sb)
        };
        if o != Ordering::Equal {
            return o;
        }
        a = &a[na..];
        b = &b[nb..];
    }
}

fn cmp_for(eco: &str) -> fn(&str, &str) -> Ordering {
    match eco {
        "deb" => dpkg_cmp,
        "apk" => apk_cmp,
        "rpm" => rpm_cmp,
        "go" | "npm" => semver_cmp,
        _ => generic_cmp,
    }
}

// --- OSV ---

#[derive(Deserialize, Default, Clone)]
struct Event {
    #[serde(default)]
    introduced: Option<String>,
    #[serde(default)]
    fixed: Option<String>,
    #[serde(default)]
    last_affected: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
struct Range {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    events: Vec<Event>,
}

#[derive(Deserialize, Default)]
struct OsvPackage {
    #[serde(default)]
    name: String,
    #[serde(default)]
    ecosystem: String,
}

#[derive(Deserialize, Default)]
struct OsvAffected {
    #[serde(default)]
    package: OsvPackage,
    #[serde(default)]
    ranges: Vec<Range>,
    #[serde(default)]
    versions: Vec<String>,
}

#[derive(Deserialize, Default)]
struct OsvSeverity {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    score: String,
}

#[derive(Deserialize, Default)]
struct Osv {
    id: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    upstream: Vec<String>,
    #[serde(default)]
    withdrawn: Option<String>,
    #[serde(default)]
    affected: Vec<OsvAffected>,
    #[serde(default)]
    severity: Vec<OsvSeverity>,
    #[serde(default)]
    database_specific: serde_json::Value,
}

/// One advisory's reach into one package, kept only for packages some SBOM has.
#[derive(Clone)]
pub struct Advisory {
    pub id: String,
    pub cve: Option<String>,
    /// Severity the advisory itself gives (GHSA, CVSS vector), if any.
    pub severity: Option<&'static str>,
    ranges: Vec<Range>,
    versions: Vec<String>,
}

impl Advisory {
    /// Whether `version` is affected, and the first version that fixes it.
    pub fn affects(&self, eco: &str, version: &str) -> (bool, String) {
        if self.versions.iter().any(|v| v == version) {
            return (true, String::new());
        }
        let cmp = cmp_for(eco);
        for r in &self.ranges {
            if r.kind == "GIT" {
                continue;
            }
            let mut affected = false;
            let mut fixed = String::new();
            for e in &r.events {
                if let Some(i) = &e.introduced {
                    if i == "0" || cmp(version, i) != Ordering::Less {
                        affected = true;
                    }
                }
                if let Some(f) = &e.fixed {
                    if affected && cmp(version, f) != Ordering::Less {
                        affected = false;
                    } else if affected {
                        fixed = f.clone();
                        break;
                    }
                }
                if let Some(l) = &e.last_affected {
                    if affected && cmp(version, l) == Ordering::Greater {
                        affected = false;
                    } else if affected {
                        break;
                    }
                }
            }
            if affected {
                return (true, fixed);
            }
        }
        (false, String::new())
    }
}

/// Severity name from a CVSS base score.
pub fn severity_of_score(score: f64) -> &'static str {
    if score >= 9.0 {
        "critical"
    } else if score >= 7.0 {
        "high"
    } else if score >= 4.0 {
        "medium"
    } else {
        "low"
    }
}

fn roundup(x: f64) -> f64 {
    let i = (x * 100_000.0).round() as i64;
    if i % 10_000 == 0 {
        i as f64 / 100_000.0
    } else {
        ((i / 10_000) + 1) as f64 / 10.0
    }
}

/// CVSS 3.x base score from its vector.
pub fn cvss3_score(vector: &str) -> Option<f64> {
    let m: HashMap<&str, &str> = vector
        .split('/')
        .filter_map(|p| p.split_once(':'))
        .collect();
    let av = match *m.get("AV")? {
        "N" => 0.85,
        "A" => 0.62,
        "L" => 0.55,
        "P" => 0.2,
        _ => return None,
    };
    let ac = match *m.get("AC")? {
        "L" => 0.77,
        "H" => 0.44,
        _ => return None,
    };
    let changed = *m.get("S")? == "C";
    let pr = match (*m.get("PR")?, changed) {
        ("N", _) => 0.85,
        ("L", false) => 0.62,
        ("L", true) => 0.68,
        ("H", false) => 0.27,
        ("H", true) => 0.5,
        _ => return None,
    };
    let ui = match *m.get("UI")? {
        "N" => 0.85,
        "R" => 0.62,
        _ => return None,
    };
    let cia = |k| match m.get(k).copied() {
        Some("H") => Some(0.56),
        Some("L") => Some(0.22),
        Some("N") => Some(0.0),
        _ => None,
    };
    let (c, i, a) = (cia("C")?, cia("I")?, cia("A")?);
    let iss = 1.0 - (1.0 - c) * (1.0 - i) * (1.0 - a);
    let impact = if changed {
        7.52 * (iss - 0.029) - 3.25 * (iss - 0.02f64).powi(15)
    } else {
        6.42 * iss
    };
    let exploit = 8.22 * av * ac * pr * ui;
    if impact <= 0.0 {
        return Some(0.0);
    }
    Some(if changed {
        roundup((1.08 * (impact + exploit)).min(10.0))
    } else {
        roundup((impact + exploit).min(10.0))
    })
}

fn advisory_severity(o: &Osv) -> Option<&'static str> {
    if let Some(s) = o.database_specific["severity"].as_str() {
        return match s.to_ascii_uppercase().as_str() {
            "CRITICAL" => Some("critical"),
            "HIGH" => Some("high"),
            "MODERATE" | "MEDIUM" => Some("medium"),
            "LOW" => Some("low"),
            _ => None,
        };
    }
    o.severity
        .iter()
        .find(|s| s.kind.starts_with("CVSS_V3"))
        .and_then(|s| cvss3_score(&s.score))
        .map(severity_of_score)
}

/// The OSV ecosystem an SBOM's package belongs to, given the image's OS.
pub fn osv_ecosystem(eco: &str, os: &str) -> Option<String> {
    let (id, version) = os.split_once(':').unwrap_or((os, ""));
    match eco {
        "deb" => match id {
            "debian" => Some(format!(
                "Debian:{}",
                version.split('.').next().unwrap_or(version)
            )),
            "ubuntu" => Some(format!("Ubuntu:{version}")),
            _ => None,
        },
        "apk" => {
            let mut parts = version.split('.');
            let (a, b) = (parts.next()?, parts.next()?);
            Some(format!("Alpine:v{a}.{b}"))
        }
        // RHEL itself publishes CSAF, not OSV; its rebuilds publish OSV.
        "rpm" => {
            let major = version.split('.').next().unwrap_or(version);
            match id {
                "rocky" => Some(format!("Rocky Linux:{major}")),
                "almalinux" => Some(format!("AlmaLinux:{major}")),
                _ => None,
            }
        }
        "go" => Some("Go".into()),
        "npm" => Some("npm".into()),
        "pypi" => Some("PyPI".into()),
        "maven" => Some("Maven".into()),
        _ => None,
    }
}

/// The feed (zip) an ecosystem's advisories are in.
fn feed_of(ecosystem: &str) -> &str {
    ecosystem.split(':').next().unwrap_or(ecosystem)
}

/// The ecosystem an advisory's package is indexed under: the one an SBOM's
/// package gets from `osv_ecosystem`. Ubuntu's feed names a long-term
/// release `Ubuntu:22.04:LTS` where the image's os-release says 22.04. Its
/// Pro and FIPS streams (`Ubuntu:Pro:22.04:LTS`) stay apart: a plain image
/// gets none of their fixes, and the release's own stream lists what is
/// still unfixed.
fn index_ecosystem(ecosystem: &str) -> &str {
    if ecosystem.starts_with("Ubuntu:") {
        ecosystem.strip_suffix(":LTS").unwrap_or(ecosystem)
    } else {
        ecosystem
    }
}

/// Package names compare as the feeds name them: PyPI normalized, the rest as is.
fn package_key(feed: &str, name: &str) -> String {
    if feed == "PyPI" {
        name.to_ascii_lowercase().replace(['_', '.'], "-")
    } else {
        name.to_string()
    }
}

/// Reads one zip file's entries one at a time, without holding the whole zip.
pub fn zip_entries(path: &Path, mut each: impl FnMut(&str, &[u8])) -> Result<usize, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let tail_len = len.min(65_557 + 65_536);
    f.seek(SeekFrom::Start(len - tail_len))
        .map_err(|e| e.to_string())?;
    let mut tail = vec![0; tail_len as usize];
    f.read_exact(&mut tail).map_err(|e| e.to_string())?;
    let at = tail
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .ok_or("no zip end record")?;
    let le16 = |b: &[u8], p: usize| u16::from_le_bytes([b[p], b[p + 1]]) as u64;
    let le32 = |b: &[u8], p: usize| u32::from_le_bytes([b[p], b[p + 1], b[p + 2], b[p + 3]]) as u64;
    let mut count = le16(&tail, at + 10);
    let mut cd_size = le32(&tail, at + 12);
    let mut cd_off = le32(&tail, at + 16);
    // Zip64: the counts and offsets live in the zip64 end record.
    if count == 0xffff || cd_off == 0xffff_ffff {
        let loc = tail[..at]
            .windows(4)
            .rposition(|w| w == b"PK\x06\x07")
            .ok_or("no zip64 locator")?;
        let rec = u64::from_le_bytes(tail[loc + 8..loc + 16].try_into().map_err(|_| "zip64")?);
        let mut r = [0u8; 56];
        f.seek(SeekFrom::Start(rec)).map_err(|e| e.to_string())?;
        f.read_exact(&mut r).map_err(|e| e.to_string())?;
        count = u64::from_le_bytes(r[32..40].try_into().map_err(|_| "zip64")?);
        cd_size = u64::from_le_bytes(r[40..48].try_into().map_err(|_| "zip64")?);
        cd_off = u64::from_le_bytes(r[48..56].try_into().map_err(|_| "zip64")?);
    }
    let mut cd = vec![0; cd_size as usize];
    f.seek(SeekFrom::Start(cd_off)).map_err(|e| e.to_string())?;
    f.read_exact(&mut cd).map_err(|e| e.to_string())?;
    let mut p = 0usize;
    let mut done = 0;
    for _ in 0..count {
        if cd.get(p..p + 4) != Some(b"PK\x01\x02") {
            break;
        }
        let method = le16(&cd, p + 10);
        let mut csize = le32(&cd, p + 20);
        let nlen = le16(&cd, p + 28) as usize;
        let xlen = le16(&cd, p + 30) as usize;
        let clen = le16(&cd, p + 32) as usize;
        let mut local = le32(&cd, p + 42);
        let name = String::from_utf8_lossy(&cd[p + 46..p + 46 + nlen]).into_owned();
        // Zip64 sizes and offsets in the extra field.
        if csize == 0xffff_ffff || local == 0xffff_ffff {
            let mut x = p + 46 + nlen;
            let end = x + xlen;
            while x + 4 <= end {
                let (id, size) = (le16(&cd, x), le16(&cd, x + 2) as usize);
                if id == 1 {
                    let mut q = x + 4;
                    let usize_field = le32(&cd, p + 24) == 0xffff_ffff;
                    if usize_field {
                        q += 8;
                    }
                    if csize == 0xffff_ffff {
                        csize = u64::from_le_bytes(cd[q..q + 8].try_into().unwrap_or([0; 8]));
                        q += 8;
                    }
                    if local == 0xffff_ffff {
                        local = u64::from_le_bytes(cd[q..q + 8].try_into().unwrap_or([0; 8]));
                    }
                }
                x += 4 + size;
            }
        }
        p += 46 + nlen + xlen + clen;
        let mut header = [0u8; 30];
        f.seek(SeekFrom::Start(local)).map_err(|e| e.to_string())?;
        f.read_exact(&mut header).map_err(|e| e.to_string())?;
        let skip = le16(&header, 26) + le16(&header, 28);
        f.seek(SeekFrom::Current(skip as i64))
            .map_err(|e| e.to_string())?;
        let mut raw = vec![0; csize as usize];
        f.read_exact(&mut raw).map_err(|e| e.to_string())?;
        let body = match method {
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
        each(&name, &body);
        done += 1;
    }
    Ok(done)
}

/// Advisories by (OSV ecosystem, package key), for the packages wanted.
pub type Index = HashMap<(String, String), Vec<Advisory>>;

/// Adds one feed's advisories to the index, for wanted (ecosystem, key) pairs.
/// Advisories named in `skip` are left out: a newer copy is read from the
/// feed's changes (`index_changes`).
pub fn index_feed(
    path: &Path,
    wanted: &HashSet<(String, String)>,
    index: &mut Index,
    skip: &HashSet<String>,
) -> Result<usize, String> {
    let mut kept = 0;
    zip_entries(path, |_, body| {
        kept += index_advisory(body, wanted, index, skip);
    })?;
    Ok(kept)
}

/// Adds one OSV document to the index; returns how many entries it gave.
fn index_advisory(
    body: &[u8],
    wanted: &HashSet<(String, String)>,
    index: &mut Index,
    skip: &HashSet<String>,
) -> usize {
    let Ok(o) = serde_json::from_slice::<Osv>(body) else {
        return 0;
    };
    if o.withdrawn.is_some() || skip.contains(&o.id) {
        return 0;
    }
    let cve = o
        .aliases
        .iter()
        .chain(&o.upstream)
        .find(|a| a.starts_with("CVE-"))
        .cloned()
        .or_else(|| o.id.starts_with("CVE-").then(|| o.id.clone()));
    let severity = advisory_severity(&o);
    let mut kept = 0;
    for a in &o.affected {
        let ecosystem = index_ecosystem(&a.package.ecosystem);
        let key = (
            ecosystem.to_string(),
            package_key(feed_of(ecosystem), &a.package.name),
        );
        if !wanted.contains(&key) {
            continue;
        }
        kept += 1;
        index.entry(key).or_default().push(Advisory {
            id: o.id.clone(),
            cve: cve.clone(),
            severity,
            ranges: a.ranges.clone(),
            versions: a.versions.clone(),
        });
    }
    kept
}

/// Puts changed advisories in the index in place of their old copies. A
/// withdrawn or deleted advisory leaves the index. Each change is read from
/// its file (`<feed>.changes/<id>.json`) when its turn comes and dropped
/// once indexed: one check brings up to 3000 Ubuntu kernel advisories of
/// half a megabyte each, 1.4 GB held together (the matcher's OOM since
/// 2026-12-09).
pub fn index_changes(
    index: &mut Index,
    wanted: &HashSet<(String, String)>,
    changed: &[(String, PathBuf)],
) {
    let ids: HashSet<&str> = changed.iter().map(|(id, _)| id.as_str()).collect();
    for list in index.values_mut() {
        list.retain(|a| !ids.contains(a.id.as_str()));
    }
    index.retain(|_, list| !list.is_empty());
    let none = HashSet::new();
    for (_, path) in changed {
        if let Ok(body) = std::fs::read(path) {
            index_advisory(&body, wanted, index, &none);
        }
    }
}

/// The index of the wanted packages from every feed's zip, with the changes
/// kept since in place of the zip's copies. One advisory at a time is read.
pub fn build_index(
    feeds_dir: &Path,
    feeds: &BTreeSet<String>,
    wanted: &HashSet<(String, String)>,
) -> Index {
    let mut index = Index::new();
    for feed in feeds {
        let kept = change_files(&feed_file(feeds_dir, feed, ".changes"));
        let skip: HashSet<String> = kept.iter().map(|(id, _)| id.clone()).collect();
        let path = feed_file(feeds_dir, feed, ".zip");
        if let Err(e) = index_feed(&path, wanted, &mut index, &skip) {
            crate::log::warn(
                "vulnerability feed unreadable",
                &[("feed", feed), ("err", &e)],
            );
        }
        let none = HashSet::new();
        for (_, change) in &kept {
            if let Ok(body) = std::fs::read(change) {
                index_advisory(&body, wanted, &mut index, &none);
            }
        }
    }
    index
}

// --- Feed changes ---
//
// A feed's zip is downloaded whole once a day (Ubuntu's, 900 MB, once a
// week). In between, OSV's `<ecosystem>/modified_id.csv` lists every
// advisory newest change first, so each check downloads only the advisories
// changed since the last one, as `<feed>.changes/<id>.json`. The changes are
// read over the zip; a new zip starts them again.

/// Advisory changes downloaded per check at most; the rest wait for the next.
const CHANGES_PER_CHECK: usize = 3000;
/// Change downloads at a time.
const CHANGE_DOWNLOADS: usize = 16;
/// More changes pending than this: the whole zip is cheaper.
const MAX_CHANGES: usize = 20_000;
/// OSV publishes a zip a little after the changes in it: changes this much
/// older than the zip's download are read again.
const ZIP_LAG_S: f64 = 3.0 * 3600.0;

/// Where a feed's changes are kept, and how far they reach.
#[derive(Deserialize, serde::Serialize, Default, Clone, Debug, PartialEq)]
pub struct FeedSync {
    /// Change time (seconds) up to which every change is downloaded.
    pub cursor: f64,
    /// When the feed was last found complete (seconds); 0 before.
    pub synced: f64,
}

/// Seconds since the epoch of an RFC 3339 UTC time, to the second.
pub fn rfc3339_s(s: &str) -> Option<f64> {
    let b = s.get(0..19)?;
    let n = |at: usize, len: usize| -> Option<i64> { b.get(at..at + len)?.parse().ok() };
    let (y, m, d) = (n(0, 4)?, n(5, 2)?, n(8, 2)?);
    let (hh, mm, ss) = (n(11, 2)?, n(14, 2)?, n(17, 2)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days from the civil date (H. Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + hh * 3600 + mm * 60 + ss) as f64)
}

/// An advisory id that is safe as a file name and a URL path segment.
fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b':'))
}

/// The changes at or after `since`, oldest first, from a `modified_id.csv`
/// (newest first). Stops reading past `since`, and after `MAX_CHANGES + 1`.
pub fn changes_since(csv: impl std::io::BufRead, since: f64) -> Result<Vec<(f64, String)>, String> {
    let mut out = Vec::new();
    for line in csv.lines() {
        let line = line.map_err(|e| e.to_string())?;
        let Some((at, id)) = line.split_once(',') else {
            continue;
        };
        let Some(t) = rfc3339_s(at.trim()) else {
            continue;
        };
        if t < since {
            break;
        }
        out.push((t, id.trim().to_string()));
        if out.len() > MAX_CHANGES {
            break;
        }
    }
    out.reverse();
    Ok(out)
}

fn feed_file(feeds_dir: &Path, feed: &str, suffix: &str) -> PathBuf {
    feeds_dir.join(format!("{}{suffix}", feed.replace(' ', "_")))
}

/// Every change kept for a feed, as (id, file), named by the file alone: the
/// bodies are read one at a time by whoever indexes them.
fn change_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|x| x != "json") || !path.is_file() {
            continue;
        }
        let Some(id) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
            continue;
        };
        out.push((id, path));
    }
    out
}

/// Bytes of the files in a directory (0 if there is none).
fn dir_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}

/// Whether a feed's kept changes weigh more than its zip: then the zip is
/// the cheaper download and read. A kernel update changed 11,400 Ubuntu
/// advisories of half a megabyte each on 2026-12-09, five times Ubuntu's
/// 955 MB zip, on a 10 GiB volume.
fn changes_outweigh_zip(zip: &Path, changes_dir: &Path) -> bool {
    let zip_bytes = std::fs::metadata(zip).map(|m| m.len()).unwrap_or(0);
    zip_bytes > 0 && dir_bytes(changes_dir) > zip_bytes
}

enum SyncError {
    /// More changes than `MAX_CHANGES`: download the zip.
    TooMany,
    Failed(String),
}

/// Downloads a feed's changes since its cursor. Returns them as (id, file),
/// never the bodies (see `index_changes`); moves the cursor, and `synced`
/// once nothing is left.
fn sync_feed(
    agent: &ureq::Agent,
    feeds_dir: &Path,
    feed: &str,
    sync: &mut FeedSync,
) -> Result<Vec<(String, PathBuf)>, SyncError> {
    let started = now_s();
    let base = format!("{FEED_URL}/{}", feed.replace(' ', "%20"));
    let csv = agent
        .get(&format!("{base}/modified_id.csv"))
        .call()
        .map_err(|e| SyncError::Failed(format!("{base}/modified_id.csv: {e}")))?;
    let pending = changes_since(
        std::io::BufReader::new(csv.into_reader().take(256 << 20)),
        sync.cursor,
    )
    .map_err(SyncError::Failed)?;
    if pending.len() > MAX_CHANGES {
        return Err(SyncError::TooMany);
    }
    let dir = feed_file(feeds_dir, feed, ".changes");
    std::fs::create_dir_all(&dir).map_err(|e| SyncError::Failed(e.to_string()))?;
    let batch = &pending[..pending.len().min(CHANGES_PER_CHECK)];
    // Several at a time: a busy day is a few thousand small files.
    let results: Vec<std::sync::Mutex<Option<Result<(), String>>>> =
        batch.iter().map(|_| std::sync::Mutex::new(None)).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..CHANGE_DOWNLOADS {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((_, id)) = batch.get(i) else {
                    return;
                };
                let r = if safe_id(id) {
                    let path = dir.join(format!("{id}.json"));
                    match download(agent, &format!("{base}/{id}.json"), &path) {
                        Ok(_) => Ok(()),
                        // Deleted since: a stub keeps it out of the zip's copy too.
                        Err(e) if e.contains("status code 404") => {
                            let stub = serde_json::json!({"id": id, "withdrawn": "deleted"});
                            std::fs::write(&path, stub.to_string()).map_err(|e| e.to_string())
                        }
                        Err(e) => Err(e),
                    }
                } else {
                    Ok(())
                };
                if let Ok(mut slot) = results[i].lock() {
                    *slot = Some(r);
                }
            });
        }
    });
    // The cursor moves over the changes downloaded without a gap.
    let mut got = Vec::new();
    let mut complete = pending.len() <= CHANGES_PER_CHECK;
    let mut gap = false;
    for ((t, id), r) in batch.iter().zip(results) {
        match r.into_inner().ok().flatten() {
            Some(Ok(())) => {
                if !gap {
                    sync.cursor = sync.cursor.max(*t);
                }
                let path = dir.join(format!("{id}.json"));
                if path.is_file() {
                    got.push((id.clone(), path));
                }
            }
            Some(Err(e)) => {
                if !gap {
                    crate::log::warn(
                        "vulnerability feed change download failed",
                        &[("feed", feed), ("err", &e)],
                    );
                }
                gap = true;
                complete = false;
            }
            None => {
                gap = true;
                complete = false;
            }
        }
    }
    if complete {
        sync.synced = started;
    }
    Ok(got)
}

// --- NVD severities ---

#[derive(Deserialize)]
struct NvdFeed {
    #[serde(default)]
    vulnerabilities: Vec<NvdItem>,
}

#[derive(Deserialize)]
struct NvdItem {
    cve: NvdCve,
}

#[derive(Deserialize)]
struct NvdCve {
    id: String,
    #[serde(default)]
    metrics: NvdMetrics,
}

#[derive(Deserialize, Default)]
struct NvdMetrics {
    #[serde(default, rename = "cvssMetricV31")]
    v31: Vec<NvdMetric>,
    #[serde(default, rename = "cvssMetricV30")]
    v30: Vec<NvdMetric>,
    #[serde(default, rename = "cvssMetricV40")]
    v40: Vec<NvdMetric>,
    #[serde(default, rename = "cvssMetricV2")]
    v2: Vec<NvdMetricV2>,
}

#[derive(Deserialize)]
struct NvdMetric {
    #[serde(rename = "cvssData")]
    data: NvdData,
}

#[derive(Deserialize)]
struct NvdData {
    #[serde(default, rename = "baseScore")]
    score: f64,
}

#[derive(Deserialize)]
struct NvdMetricV2 {
    #[serde(rename = "cvssData")]
    data: NvdData,
}

/// CVE id → severity, from one NVD 2.0 JSON feed (gzipped).
pub fn nvd_severities(
    gz: &[u8],
    into: &mut HashMap<String, &'static str>,
) -> Result<usize, String> {
    let feed: NvdFeed =
        serde_json::from_reader(flate2::read::GzDecoder::new(gz)).map_err(|e| e.to_string())?;
    let n = feed.vulnerabilities.len();
    for v in feed.vulnerabilities {
        let m = &v.cve.metrics;
        let score = m
            .v31
            .first()
            .or(m.v30.first())
            .or(m.v40.first())
            .map(|x| x.data.score)
            .or_else(|| m.v2.first().map(|x| x.data.score));
        if let Some(s) = score {
            into.insert(v.cve.id, severity_of_score(s));
        }
    }
    Ok(n)
}

// --- SBOMs ---

#[derive(Deserialize, serde::Serialize, Clone, Debug, PartialEq)]
pub struct Sbom {
    pub image_id: String,
    #[serde(default)]
    pub image: String,
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub packages: Vec<(String, String, String)>,
    #[serde(default)]
    pub seen: f64,
}

/// One finding: an advisory on one package of one image.
#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub vuln: String,
    pub package: String,
    pub version: String,
    pub fixed: String,
    pub severity: &'static str,
}

/// The findings of one SBOM, one per vulnerability and package (an
/// advisory and its CVE alias count once).
pub fn match_sbom(s: &Sbom, index: &Index, nvd: &HashMap<String, &'static str>) -> Vec<Finding> {
    let mut out: BTreeMap<(String, String), Finding> = BTreeMap::new();
    for (eco, name, version) in &s.packages {
        let Some(ecosystem) = osv_ecosystem(eco, &s.os) else {
            continue;
        };
        // Advisories are indexed under the SBOM's own ecosystem names
        // (`index_ecosystem`), Ubuntu's included.
        let key = package_key(feed_of(&ecosystem), name);
        let Some(list) = index.get(&(ecosystem, key)) else {
            continue;
        };
        for a in list {
            let (hit, fixed) = a.affects(eco, version);
            if !hit {
                continue;
            }
            let vuln = a.cve.clone().unwrap_or_else(|| a.id.clone());
            let severity = a
                .severity
                .or_else(|| a.cve.as_ref().and_then(|c| nvd.get(c).copied()))
                .unwrap_or("unknown");
            out.entry((vuln.clone(), name.clone())).or_insert(Finding {
                vuln,
                package: name.clone(),
                version: version.clone(),
                fixed,
                severity,
            });
        }
    }
    out.into_values().collect()
}

/// The SBOM lines in one Loki query answer.
pub fn sboms_from_loki(answer: &serde_json::Value, seen: f64) -> Vec<Sbom> {
    let mut out = Vec::new();
    for stream in answer["data"]["result"].as_array().into_iter().flatten() {
        for v in stream["values"].as_array().into_iter().flatten() {
            if let Some(line) = v[1].as_str() {
                if let Ok(mut s) = serde_json::from_str::<Sbom>(line) {
                    s.seen = seen;
                    out.push(s);
                }
            }
        }
    }
    out
}

// --- The service ---

struct Config {
    dir: PathBuf,
    loki: String,
    select: String,
    write: String,
    proxy: Option<String>,
    every: Duration,
    feeds_every: Duration,
    /// How often feeds are checked for changes.
    check_every: Duration,
}

fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.to_string())
}

fn now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn internet(proxy: &Option<String>) -> Result<ureq::Agent, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let mut b = ureq::AgentBuilder::new()
        .tls_config(Arc::new(tls))
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(300));
    if let Some(p) = proxy {
        b = b.proxy(ureq::Proxy::new(p).map_err(|e| e.to_string())?);
    }
    Ok(b.build())
}

fn download(agent: &ureq::Agent, url: &str, to: &Path) -> Result<u64, String> {
    let resp = agent.get(url).call().map_err(|e| format!("{url}: {e}"))?;
    let tmp = to.with_extension("part");
    let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    let n =
        std::io::copy(&mut resp.into_reader().take(2 << 30), &mut f).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, to).map_err(|e| e.to_string())?;
    Ok(n)
}

fn age_s(path: &Path) -> f64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map_or(f64::INFINITY, |d| d.as_secs_f64())
}

struct State {
    sboms: BTreeMap<String, Sbom>,
    nvd: HashMap<String, &'static str>,
    index: Index,
    indexed_for: HashSet<(String, String)>,
    feeds_at: BTreeMap<String, f64>,
    loki_from_ns: u128,
    /// NVD files still to fetch after this cycle's share.
    nvd_pending: bool,
}

const FEED_URL: &str = "https://osv-vulnerabilities.storage.googleapis.com";
const NVD_URL: &str = "https://nvd.nist.gov/feeds/json/cve/2.0";
/// SBOMs not seen again for this long are dropped (the image is gone).
const SBOM_TTL_S: f64 = 14.0 * 86_400.0;
/// NVD files downloaded per cycle.
const NVD_FILES_PER_CYCLE: usize = 3;
/// The NVD modified feed is downloaded again when older than this.
const NVD_MODIFIED_S: f64 = 2.0 * 3600.0;

impl State {
    fn load(dir: &Path) -> State {
        let sboms: BTreeMap<String, Sbom> = std::fs::read(dir.join("sboms.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let nvd: HashMap<String, &'static str> = std::fs::read(dir.join("nvd-severity.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<HashMap<String, String>>(&b).ok())
            .map(|m| {
                m.into_iter()
                    .filter_map(|(k, v)| intern_severity(&v).map(|s| (k, s)))
                    .collect()
            })
            .unwrap_or_default();
        State {
            sboms,
            nvd,
            index: Index::new(),
            indexed_for: HashSet::new(),
            feeds_at: BTreeMap::new(),
            loki_from_ns: 0,
            nvd_pending: true,
        }
    }

    fn save(&self, dir: &Path) {
        if let Ok(b) = serde_json::to_vec(&self.sboms) {
            let _ = std::fs::write(dir.join("sboms.json.tmp"), b)
                .and_then(|_| std::fs::rename(dir.join("sboms.json.tmp"), dir.join("sboms.json")));
        }
    }

    /// (OSV ecosystem, package key) of every stored package.
    fn wanted(&self) -> HashSet<(String, String)> {
        let mut w = HashSet::new();
        for s in self.sboms.values() {
            for (eco, name, _) in &s.packages {
                if let Some(e) = osv_ecosystem(eco, &s.os) {
                    w.insert((e.clone(), package_key(feed_of(&e), name)));
                }
            }
        }
        w
    }

    /// Whether a stored SBOM has a package the index was not built for: its
    /// advisories were left out, so the feeds are read again.
    fn needs_index(&self) -> bool {
        !self.wanted().is_subset(&self.indexed_for)
    }
}

fn intern_severity(s: &str) -> Option<&'static str> {
    ["critical", "high", "medium", "low"]
        .into_iter()
        .find(|x| *x == s)
}

fn ingest(cfg: &Config, state: &mut State, local: &ureq::Agent) -> Result<usize, String> {
    let now_ns = (now_s() * 1e9) as u128;
    let from = if state.loki_from_ns == 0 {
        now_ns - 26 * 3600 * 1_000_000_000
    } else {
        state.loki_from_ns
    };
    let mut start = from;
    let mut got = 0;
    for _ in 0..200 {
        let answer: serde_json::Value = local
            .get(&format!("{}/loki/api/v1/query_range", cfg.loki))
            .query("query", r#"{source="artemis-sbom"}"#)
            .query("start", &start.to_string())
            .query("end", &now_ns.to_string())
            .query("limit", "500")
            .query("direction", "forward")
            .call()
            .map_err(|e| format!("loki: {e}"))?
            .into_json()
            .map_err(|e| e.to_string())?;
        let mut last = start;
        let mut n = 0;
        for stream in answer["data"]["result"].as_array().into_iter().flatten() {
            for v in stream["values"].as_array().into_iter().flatten() {
                n += 1;
                if let Some(t) = v[0].as_str().and_then(|t| t.parse::<u128>().ok()) {
                    last = last.max(t);
                }
            }
        }
        for s in sboms_from_loki(&answer, now_s()) {
            got += 1;
            state.sboms.insert(s.image_id.clone(), s);
        }
        if n < 500 || last <= start {
            break;
        }
        start = last + 1;
    }
    state.loki_from_ns = now_ns;
    let cutoff = now_s() - SBOM_TTL_S;
    state.sboms.retain(|_, s| s.seen >= cutoff);
    Ok(got)
}

fn refresh_feeds(cfg: &Config, state: &mut State) {
    let agent = match internet(&cfg.proxy) {
        Ok(a) => a,
        Err(e) => {
            crate::log::warn("vulnerability feeds: no client", &[("err", &e)]);
            return;
        }
    };
    let feeds_dir = cfg.dir.join("feeds");
    let _ = std::fs::create_dir_all(&feeds_dir);
    let wanted = state.wanted();
    let feeds: BTreeSet<String> = wanted.iter().map(|(e, _)| feed_of(e).to_string()).collect();
    // A new zip or new packages: the index is built again from the files.
    let mut rebuild = state.indexed_for != wanted;
    let mut changes: Vec<(String, PathBuf)> = Vec::new();
    for feed in &feeds {
        let path = feed_file(&feeds_dir, feed, ".zip");
        let sync_path = feed_file(&feeds_dir, feed, ".sync.json");
        let changes_dir = feed_file(&feeds_dir, feed, ".changes");
        let zip_at = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64());
        let mut sync: FeedSync = std::fs::read(&sync_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            // A zip from before changes were kept: they start from it.
            .unwrap_or_else(|| FeedSync {
                cursor: zip_at.map_or(0.0, |t| t - ZIP_LAG_S),
                synced: 0.0,
            });
        // Ubuntu's feed is 900 MB: weekly is enough, its changes come between.
        let max_age = if feed == "Ubuntu" {
            7.0 * 86_400.0
        } else {
            cfg.feeds_every.as_secs_f64()
        };
        let mut whole = age_s(&path) >= max_age || changes_outweigh_zip(&path, &changes_dir);
        if !whole {
            match sync_feed(&agent, &feeds_dir, feed, &mut sync) {
                Ok(got) => {
                    if !got.is_empty() {
                        crate::log::info(
                            "vulnerability feed changes",
                            &[("feed", feed), ("advisories", &got.len().to_string())],
                        );
                    }
                    changes.extend(got);
                }
                Err(SyncError::TooMany) => whole = true,
                Err(SyncError::Failed(e)) => crate::log::warn(
                    "vulnerability feed changes failed",
                    &[("feed", feed), ("err", &e)],
                ),
            }
        }
        if whole {
            let started = now_s();
            let url = format!("{FEED_URL}/{}/all.zip", feed.replace(' ', "%20"));
            match download(&agent, &url, &path) {
                Ok(bytes) => {
                    rebuild = true;
                    let _ = std::fs::remove_dir_all(&changes_dir);
                    sync = FeedSync {
                        cursor: started - ZIP_LAG_S,
                        synced: started,
                    };
                    crate::log::info(
                        "vulnerability feed updated",
                        &[("feed", feed), ("bytes", &bytes.to_string())],
                    );
                }
                Err(e) => crate::log::warn(
                    "vulnerability feed download failed",
                    &[("feed", feed), ("err", &e)],
                ),
            }
        }
        if let Ok(b) = serde_json::to_vec(&sync) {
            let _ = std::fs::write(&sync_path, b);
        }
        // How current the feed is: when it was last found complete.
        let at = if sync.synced > 0.0 {
            Some(sync.synced)
        } else {
            zip_at
        };
        if let Some(at) = at {
            state.feeds_at.insert(format!("osv:{feed}"), at);
        }
    }
    // NVD: every year once, then the modified feed (NVD updates it every two
    // hours) at most two hours old.
    let nvd_dir = cfg.dir.join("nvd");
    let _ = std::fs::create_dir_all(&nvd_dir);
    let year = 1970 + (now_s() / 31_557_600.0) as i32;
    let mut nvd_got: Vec<String> = Vec::new();
    // Newest years first, a few files per cycle: the first fill takes many
    // cycles instead of holding up matching for an hour.
    let mut budget = NVD_FILES_PER_CYCLE;
    state.nvd_pending = false;
    for y in ["modified".to_string()]
        .into_iter()
        .chain((2002..=year).rev().map(|y| y.to_string()))
    {
        let path = nvd_dir.join(format!("{y}.json.gz"));
        let max_age = if y == "modified" {
            cfg.feeds_every.as_secs_f64().min(NVD_MODIFIED_S)
        } else if y == year.to_string() {
            cfg.feeds_every.as_secs_f64()
        } else {
            30.0 * 86_400.0
        };
        if age_s(&path) < max_age {
            continue;
        }
        if budget == 0 {
            state.nvd_pending = true;
            break;
        }
        budget -= 1;
        match download(&agent, &format!("{NVD_URL}/nvdcve-2.0-{y}.json.gz"), &path) {
            Ok(_) => nvd_got.push(y),
            Err(e) => crate::log::warn("NVD feed download failed", &[("year", &y), ("err", &e)]),
        }
    }
    if nvd_got == ["modified"] && !state.nvd.is_empty() {
        // Only the modified feed is new: it is read over what is loaded.
        if let Ok(b) = std::fs::read(nvd_dir.join("modified.json.gz")) {
            if let Err(e) = nvd_severities(&b, &mut state.nvd) {
                crate::log::warn(
                    "NVD feed unreadable",
                    &[("file", "modified.json.gz"), ("err", &e)],
                );
            }
        }
        save_nvd(cfg, &state.nvd);
        state.feeds_at.insert("nvd".into(), now_s());
    } else if !nvd_got.is_empty() || state.nvd.is_empty() {
        let mut nvd = HashMap::new();
        let mut files: Vec<PathBuf> = std::fs::read_dir(&nvd_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "gz"))
            .collect();
        // The modified feed last: it overrides the yearly ones.
        files.sort_by_key(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("modified"))
        });
        for f in files {
            if let Ok(b) = std::fs::read(&f) {
                if let Err(e) = nvd_severities(&b, &mut nvd) {
                    crate::log::warn(
                        "NVD feed unreadable",
                        &[("file", &f.display().to_string()), ("err", &e)],
                    );
                }
            }
        }
        if !nvd.is_empty() {
            save_nvd(cfg, &nvd);
            state.nvd = nvd;
        }
        state.feeds_at.insert("nvd".into(), now_s());
    } else if let Some(at) = std::fs::metadata(nvd_dir.join("modified.json.gz"))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
    {
        state.feeds_at.insert("nvd".into(), at.as_secs_f64());
    }
    if rebuild {
        // The old index goes before the new one is built: not two at once.
        state.index = Index::new();
        state.index = build_index(&feeds_dir, &feeds, &wanted);
        state.indexed_for = wanted;
    } else if !changes.is_empty() {
        index_changes(&mut state.index, &wanted, &changes);
    }
}

fn save_nvd(cfg: &Config, nvd: &HashMap<String, &'static str>) {
    let plain: HashMap<&String, &&str> = nvd.iter().collect();
    if let Ok(b) = serde_json::to_vec(&plain) {
        let _ = std::fs::write(cfg.dir.join("nvd-severity.json"), b);
    }
}

/// A running container's labels and its image digest.
type Running = Vec<(BTreeMap<String, String>, String)>;

/// Which workloads run which digest, from the agents' series.
fn workloads(cfg: &Config, local: &ureq::Agent) -> Result<Running, String> {
    let q = "max by (cluster, project, namespace, workload, workload_kind, container, image_id) (last_over_time(artemis_container_image_info[15m]))";
    let answer: serde_json::Value = local
        .get(&format!("{}/api/v1/query", cfg.select))
        .query("query", q)
        .call()
        .map_err(|e| format!("metrics: {e}"))?
        .into_json()
        .map_err(|e| e.to_string())?;
    Ok(answer["data"]["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            let m: BTreeMap<String, String> = serde_json::from_value(r["metric"].clone()).ok()?;
            let id = m.get("image_id")?.clone();
            Some((m, id))
        })
        .collect())
}

const SEVERITIES: [&str; 4] = ["critical", "high", "medium", "low"];
/// Detail series per image, critical and high only.
const MAX_DETAIL: usize = 300;

pub fn emit(
    findings: &BTreeMap<String, Vec<Finding>>,
    running: &[(BTreeMap<String, String>, String)],
    out: &mut Out,
) {
    for (image, list) in findings {
        // Every matched image, vulnerable or not: "scanned" for the page.
        out.gauge(
            "artemis_vulns_image_matched",
            vec![("image_id", image.clone())],
            1.0,
        );
        let mut per: BTreeMap<&str, usize> = BTreeMap::new();
        for f in list {
            *per.entry(f.severity).or_default() += 1;
        }
        for (sev, n) in &per {
            out.gauge(
                "artemis_image_vulnerabilities",
                vec![("image_id", image.clone()), ("severity", sev.to_string())],
                *n as f64,
            );
        }
        for f in list
            .iter()
            .filter(|f| matches!(f.severity, "critical" | "high"))
            .take(MAX_DETAIL)
        {
            out.gauge(
                "artemis_image_vulnerability",
                vec![
                    ("image_id", image.clone()),
                    ("vuln", f.vuln.clone()),
                    ("package", f.package.clone()),
                    ("version", f.version.clone()),
                    ("fixed", f.fixed.clone()),
                    ("severity", f.severity.to_string()),
                ],
                1.0,
            );
        }
    }
    for (labels, image) in running {
        let Some(list) = findings.get(image) else {
            continue;
        };
        let l = |k: &str| labels.get(k).cloned().unwrap_or_default();
        for sev in SEVERITIES {
            let n = list.iter().filter(|f| f.severity == sev).count();
            if n == 0 {
                continue;
            }
            out.gauge(
                format!("kubescape_vulnerabilities_total_workload_{sev}"),
                vec![
                    ("cluster", l("cluster")),
                    ("project", l("project")),
                    ("namespace", l("namespace")),
                    ("workload", l("workload")),
                    ("workload_kind", l("workload_kind")),
                    ("workload_container_name", l("container")),
                ],
                n as f64,
            );
        }
    }
}

pub fn run() -> Result<(), String> {
    let cfg = Config {
        dir: PathBuf::from(env("ARTEMIS_VULNS_DIR", "/var/lib/artemis-vulns")),
        loki: env("ARTEMIS_VULNS_LOKI", "http://artemis-loki:13100"),
        select: env(
            "ARTEMIS_VULNS_SELECT",
            "http://artemis-vmselect:8481/select/0/prometheus",
        ),
        write: env(
            "ARTEMIS_VULNS_WRITE",
            "http://artemis-rw-bridge:8490/api/v1/write",
        ),
        proxy: std::env::var("HTTPS_PROXY").ok().filter(|p| !p.is_empty()),
        every: Duration::from_secs(
            60 * env("ARTEMIS_VULNS_MINUTES", "10")
                .parse::<u64>()
                .unwrap_or(10)
                .max(1),
        ),
        feeds_every: Duration::from_secs(
            3600 * env("ARTEMIS_VULNS_FEED_HOURS", "24")
                .parse::<u64>()
                .unwrap_or(24)
                .max(1),
        ),
        check_every: Duration::from_secs(
            60 * env("ARTEMIS_VULNS_CHECK_MINUTES", "30")
                .parse::<u64>()
                .unwrap_or(30)
                .max(5),
        ),
    };
    let _ = std::fs::create_dir_all(&cfg.dir);
    let local = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(60))
        .build();
    let mut state = State::load(&cfg.dir);
    let id = crate::otlp::Identity {
        common: vec![("job", "artemis-vulns".to_string())],
        resource: Vec::new(),
        typed_counters: false,
    };
    crate::log::info(
        "vulnerability matcher started",
        &[("sboms", &state.sboms.len().to_string())],
    );
    let mut feeds_checked = Instant::now() - Duration::from_secs(86_400 * 2);
    loop {
        let cycle = Instant::now();
        match ingest(&cfg, &mut state, &local) {
            Ok(n) if n > 0 => {
                state.save(&cfg.dir);
                crate::log::info(
                    "SBOMs received",
                    &[
                        ("count", &n.to_string()),
                        ("images", &state.sboms.len().to_string()),
                    ],
                );
            }
            Ok(_) => {}
            Err(e) => crate::log::warn("reading SBOMs failed", &[("err", &e)]),
        }
        // Feeds are checked every half hour (the advisories changed since
        // the last check; a whole zip only when it is older than its age),
        // and whenever the SBOMs need an ecosystem not indexed.
        if feeds_checked.elapsed() >= cfg.check_every || state.nvd_pending || state.needs_index() {
            refresh_feeds(&cfg, &mut state);
            feeds_checked = Instant::now();
        }
        let findings: BTreeMap<String, Vec<Finding>> = state
            .sboms
            .values()
            .map(|s| (s.image_id.clone(), match_sbom(s, &state.index, &state.nvd)))
            .collect();
        let running = workloads(&cfg, &local).unwrap_or_else(|e| {
            crate::log::warn("reading running images failed", &[("err", &e)]);
            Vec::new()
        });
        let mut out = Out::default();
        emit(&findings, &running, &mut out);
        out.gauge("artemis_vulns_sboms", vec![], state.sboms.len() as f64);
        out.gauge(
            "artemis_vulns_advisories_indexed",
            vec![],
            state.index.values().map(Vec::len).sum::<usize>() as f64,
        );
        out.gauge("artemis_vulns_match_timestamp_seconds", vec![], now_s());
        for (source, at) in &state.feeds_at {
            out.gauge(
                "artemis_vulndb_updated_timestamp_seconds",
                vec![("source", source.clone())],
                *at,
            );
        }
        let mut enc = crate::remote_write::Encoder::new(&id, &[], (now_s() * 1000.0) as i64);
        enc.add(out);
        for body in enc.finish() {
            let sent = local
                .post(&cfg.write)
                .set(
                    "Content-Type",
                    "application/x-protobuf;proto=io.prometheus.write.v2.Request",
                )
                .set("Content-Encoding", "snappy")
                .set("X-Prometheus-Remote-Write-Version", "2.0.0")
                .send_bytes(&body);
            if let Err(e) = sent {
                crate::log::warn("writing findings failed", &[("err", &e.to_string())]);
            }
        }
        std::thread::sleep(cfg.every.saturating_sub(cycle.elapsed()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debian_versions_order_like_dpkg() {
        assert_eq!(dpkg_cmp("1.0", "1.0"), Ordering::Equal);
        assert_eq!(dpkg_cmp("1.0~rc1", "1.0"), Ordering::Less);
        assert_eq!(
            dpkg_cmp("3.0.11-1~deb12u2", "3.0.13-1~deb12u1"),
            Ordering::Less
        );
        assert_eq!(dpkg_cmp("1:1.0", "2.0"), Ordering::Greater);
        assert_eq!(
            dpkg_cmp("2.36-9+deb12u4", "2.36-9+deb12u10"),
            Ordering::Less
        );
        assert_eq!(dpkg_cmp("1.2.3a", "1.2.3"), Ordering::Greater);
    }

    #[test]
    fn alpine_semver_and_generic_versions() {
        assert_eq!(apk_cmp("3.1.4-r5", "3.1.4-r12"), Ordering::Less);
        assert_eq!(apk_cmp("1.2_rc1-r0", "1.2-r0"), Ordering::Less);
        assert_eq!(semver_cmp("v0.20.0", "v0.23.0"), Ordering::Less);
        assert_eq!(semver_cmp("1.0.0-alpha", "1.0.0"), Ordering::Less);
        assert_eq!(semver_cmp("4.17.21", "4.17.20"), Ordering::Greater);
        assert_eq!(generic_cmp("2.31.0", "2.32.0"), Ordering::Less);
        assert_eq!(generic_cmp("1.33", "2.0"), Ordering::Less);
        assert_eq!(generic_cmp("5.3.18", "5.3.18.RELEASE"), Ordering::Less);
        assert_eq!(generic_cmp("2.0rc1", "2.0"), Ordering::Less);
        assert_eq!(generic_cmp("1.0", "1.0.0"), Ordering::Equal);
    }

    fn advisory(events: &[(&str, &str)]) -> Advisory {
        Advisory {
            id: "X-1".into(),
            cve: Some("CVE-2024-1".into()),
            severity: None,
            ranges: vec![Range {
                kind: "ECOSYSTEM".into(),
                events: events
                    .iter()
                    .map(|(k, v)| match *k {
                        "introduced" => Event {
                            introduced: Some(v.to_string()),
                            ..Event::default()
                        },
                        "fixed" => Event {
                            fixed: Some(v.to_string()),
                            ..Event::default()
                        },
                        _ => Event {
                            last_affected: Some(v.to_string()),
                            ..Event::default()
                        },
                    })
                    .collect(),
            }],
            versions: vec![],
        }
    }

    #[test]
    fn ranges_decide_who_is_affected() {
        let a = advisory(&[("introduced", "0"), ("fixed", "3.0.13-1~deb12u1")]);
        assert_eq!(
            a.affects("deb", "3.0.11-1~deb12u2"),
            (true, "3.0.13-1~deb12u1".into())
        );
        assert!(!a.affects("deb", "3.0.13-1~deb12u1").0);
        let b = advisory(&[
            ("introduced", "1.2.0"),
            ("fixed", "1.2.5"),
            ("introduced", "2.0.0"),
            ("last_affected", "2.0.3"),
        ]);
        assert!(!b.affects("npm", "1.1.9").0);
        assert!(b.affects("npm", "1.2.4").0);
        assert!(!b.affects("npm", "1.3.0").0);
        assert!(b.affects("npm", "2.0.3").0);
        assert!(!b.affects("npm", "2.0.4").0);
    }

    #[test]
    fn cvss_vectors_score_like_the_calculator() {
        assert_eq!(
            cvss3_score("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"),
            Some(9.8)
        );
        assert_eq!(
            cvss3_score("CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:C/C:H/I:H/A:H"),
            Some(10.0)
        );
        assert_eq!(
            cvss3_score("CVSS:3.1/AV:L/AC:L/PR:L/UI:N/S:U/C:H/I:N/A:N"),
            Some(5.5)
        );
        assert_eq!(severity_of_score(5.5), "medium");
    }

    #[test]
    fn rpm_versions_order_as_rpm_does() {
        use std::cmp::Ordering::*;
        for (a, b, o) in [
            ("1:3.0.7-27.el9", "1:3.0.7-28.el9_4", Less),
            ("3.0.7-28.el9", "1:3.0.7-1.el9", Less),
            ("5.14.0-427.13.1.el9_4", "5.14.0-427.13.1.el9_4", Equal),
            ("5.14.0-427.el9", "5.14.0-70.el9", Greater),
            ("1.0~rc1-1", "1.0-1", Less),
            ("1.0^git1-1", "1.0-1", Greater),
            ("2.a-1", "2.1-1", Less),
            ("1.010-1", "1.10-1", Equal),
        ] {
            assert_eq!(rpm_cmp(a, b), o, "{a} vs {b}");
        }
        assert_eq!(
            osv_ecosystem("rpm", "rocky:9.4").as_deref(),
            Some("Rocky Linux:9")
        );
        assert_eq!(
            osv_ecosystem("rpm", "almalinux:9.3").as_deref(),
            Some("AlmaLinux:9")
        );
        assert_eq!(osv_ecosystem("rpm", "rhel:9.4"), None);
    }

    #[test]
    fn ecosystems_follow_the_image_os() {
        assert_eq!(
            osv_ecosystem("deb", "debian:12").as_deref(),
            Some("Debian:12")
        );
        assert_eq!(
            osv_ecosystem("deb", "debian:11.9").as_deref(),
            Some("Debian:11")
        );
        assert_eq!(
            osv_ecosystem("apk", "alpine:3.20.3").as_deref(),
            Some("Alpine:v3.20")
        );
        assert_eq!(
            osv_ecosystem("deb", "ubuntu:22.04").as_deref(),
            Some("Ubuntu:22.04")
        );
        assert_eq!(osv_ecosystem("go", "").as_deref(), Some("Go"));
        assert_eq!(osv_ecosystem("deb", "rocky:9"), None);
    }

    #[test]
    fn a_sbom_matches_through_the_index_with_nvd_severity() {
        let mut index = Index::new();
        let mut a = advisory(&[("introduced", "0"), ("fixed", "3.0.13-1~deb12u1")]);
        a.id = "DEBIAN-CVE-2024-1".into();
        index.insert(("Debian:12".into(), "openssl".into()), vec![a]);
        let mut g = advisory(&[("introduced", "0"), ("fixed", "0.23.0")]);
        g.id = "GHSA-x".into();
        g.cve = None;
        g.severity = Some("high");
        index.insert(("Go".into(), "golang.org/x/net".into()), vec![g]);
        let s = Sbom {
            image_id: "sha256:a".into(),
            image: "a".into(),
            os: "debian:12".into(),
            packages: vec![
                ("deb".into(), "openssl".into(), "3.0.11-1~deb12u2".into()),
                ("deb".into(), "bash".into(), "5.2".into()),
                ("go".into(), "golang.org/x/net".into(), "v0.20.0".into()),
            ],
            seen: 0.0,
        };
        let nvd = HashMap::from([("CVE-2024-1".to_string(), "critical")]);
        let f = match_sbom(&s, &index, &nvd);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].vuln, "CVE-2024-1");
        assert_eq!(f[0].severity, "critical");
        assert_eq!(f[1].vuln, "GHSA-x");
        assert_eq!(f[1].fixed, "0.23.0");
    }

    #[test]
    fn findings_become_workload_series() {
        let findings = BTreeMap::from([(
            "sha256:a".to_string(),
            vec![
                Finding {
                    vuln: "CVE-1".into(),
                    package: "p".into(),
                    version: "1".into(),
                    fixed: "2".into(),
                    severity: "critical",
                },
                Finding {
                    vuln: "CVE-2".into(),
                    package: "p".into(),
                    version: "1".into(),
                    fixed: "".into(),
                    severity: "low",
                },
            ],
        )]);
        let labels: BTreeMap<String, String> = [
            ("cluster", "c"),
            ("project", "p"),
            ("namespace", "n"),
            ("workload", "w"),
            ("workload_kind", "Deployment"),
            ("container", "app"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let mut out = Out::default();
        emit(&findings, &[(labels, "sha256:a".into())], &mut out);
        let crit = &out.families["kubescape_vulnerabilities_total_workload_critical"].points;
        assert_eq!(crit.len(), 1);
        assert!(crit[0]
            .0
            .iter()
            .any(|(k, v)| *k == "workload_container_name" && v == "app"));
        assert_eq!(out.families["artemis_image_vulnerability"].points.len(), 1);
        assert!(!out
            .families
            .contains_key("kubescape_vulnerabilities_total_workload_high"));
    }

    #[test]
    fn loki_answers_give_sboms() {
        let answer = serde_json::json!({"data": {"result": [{"values": [["1", r#"{"event":"sbom","image_id":"sha256:a","image":"x","os":"debian:12","packages":[["deb","bash","5"]]}"#]]}]}});
        let s = sboms_from_loki(&answer, 5.0);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].packages[0].1, "bash");
        assert_eq!(s[0].seen, 5.0);
    }

    #[test]
    fn zip_entries_are_read_from_a_file() {
        let dir = std::env::temp_dir().join(format!("artemis-vulns-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("feed.zip");
        // A zip with one stored and one deflated entry.
        let mut deflated = Vec::new();
        {
            use std::io::Write;
            let mut e =
                flate2::write::DeflateEncoder::new(&mut deflated, flate2::Compression::default());
            e.write_all(br#"{"id":"GHSA-2","affected":[]}"#).unwrap();
            e.finish().unwrap();
        }
        let entries: Vec<(&str, u16, Vec<u8>, usize)> = vec![
            ("a.json", 0, br#"{"id":"GHSA-1"}"#.to_vec(), 15),
            ("b.json", 8, deflated.clone(), 30),
        ];
        let mut data = Vec::new();
        let mut central = Vec::new();
        for (name, method, body, raw_len) in &entries {
            let off = data.len() as u32;
            data.extend(b"PK\x03\x04");
            data.extend([20, 0, 0, 0]);
            data.extend(method.to_le_bytes());
            data.extend([0; 8]);
            data.extend((body.len() as u32).to_le_bytes());
            data.extend((*raw_len as u32).to_le_bytes());
            data.extend((name.len() as u16).to_le_bytes());
            data.extend([0, 0]);
            data.extend(name.as_bytes());
            data.extend(body);
            central.extend(b"PK\x01\x02");
            central.extend([20, 0, 20, 0, 0, 0]);
            central.extend(method.to_le_bytes());
            central.extend([0; 8]);
            central.extend((body.len() as u32).to_le_bytes());
            central.extend((*raw_len as u32).to_le_bytes());
            central.extend((name.len() as u16).to_le_bytes());
            central.extend([0; 12]);
            central.extend(off.to_le_bytes());
            central.extend(name.as_bytes());
        }
        let at = data.len() as u32;
        data.extend(&central);
        data.extend(b"PK\x05\x06");
        data.extend([0; 4]);
        data.extend(2u16.to_le_bytes());
        data.extend(2u16.to_le_bytes());
        data.extend((central.len() as u32).to_le_bytes());
        data.extend(at.to_le_bytes());
        data.extend([0, 0]);
        std::fs::write(&path, data).unwrap();
        let mut ids = Vec::new();
        zip_entries(&path, |_, body| {
            ids.push(
                serde_json::from_slice::<serde_json::Value>(body).unwrap()["id"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            )
        })
        .unwrap();
        assert_eq!(ids, vec!["GHSA-1", "GHSA-2"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn osv_change_times_read_to_the_second() {
        assert_eq!(rfc3339_s("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(
            rfc3339_s("2026-12-07T05:57:31.100768778Z"),
            Some(1_796_623_051.0)
        );
        assert_eq!(rfc3339_s("2024-02-29T12:00:00Z"), Some(1_709_208_000.0));
        assert_eq!(rfc3339_s("not a time"), None);
        assert_eq!(rfc3339_s("2026-13-01T00:00:00Z"), None);
    }

    #[test]
    fn changes_are_read_back_to_the_cursor_oldest_first() {
        let csv = "2026-12-07T05:57:31.1Z,UBUNTU-CVE-2026-3\n\
                   2026-12-07T05:00:00Z,UBUNTU-CVE-2026-2\n\
                   2026-12-07T04:00:00Z,UBUNTU-CVE-2026-1\n\
                   2026-12-06T00:00:00Z,UBUNTU-CVE-2026-0\n";
        let since = rfc3339_s("2026-12-07T04:00:00Z").unwrap();
        let got = changes_since(csv.as_bytes(), since).unwrap();
        let ids: Vec<&str> = got.iter().map(|(_, id)| id.as_str()).collect();
        // The change at the cursor itself is read again: it may have had company.
        assert_eq!(
            ids,
            [
                "UBUNTU-CVE-2026-1",
                "UBUNTU-CVE-2026-2",
                "UBUNTU-CVE-2026-3"
            ]
        );
        assert!(changes_since(csv.as_bytes(), f64::MAX).unwrap().is_empty());
    }

    #[test]
    fn advisory_ids_must_be_plain_names() {
        assert!(safe_id("UBUNTU-CVE-2026-99712"));
        assert!(safe_id("ALSA-2024:1234"));
        assert!(safe_id("GHSA-xxxx-yyyy-zzzz"));
        assert!(!safe_id("../etc/passwd"));
        assert!(!safe_id("a/b"));
        assert!(!safe_id(".hidden"));
        assert!(!safe_id(""));
    }

    #[test]
    fn changed_advisories_replace_their_old_copies() {
        // As an SBOM names them; the advisories say `Ubuntu:22.04:LTS`.
        let wanted: HashSet<(String, String)> =
            [("Ubuntu:22.04", "openssl"), ("Ubuntu:22.04", "zlib")]
                .iter()
                .map(|(e, n)| (e.to_string(), n.to_string()))
                .collect();
        let doc = |id: &str, pkg: &str, fixed: &str| {
            serde_json::json!({
                "id": id,
                "upstream": ["CVE-2026-1"],
                "affected": [{
                    "package": {"ecosystem": "Ubuntu:22.04:LTS", "name": pkg},
                    "ranges": [{"type": "ECOSYSTEM", "events": [{"introduced": "0"}, {"fixed": fixed}]}]
                }]
            })
            .to_string()
            .into_bytes()
        };
        let none = HashSet::new();
        let mut index = Index::new();
        index_advisory(
            &doc("UBUNTU-CVE-2026-1", "openssl", "3.0.2-0ubuntu1.10"),
            &wanted,
            &mut index,
            &none,
        );
        index_advisory(
            &doc("UBUNTU-CVE-2026-2", "zlib", "1:1.2.11"),
            &wanted,
            &mut index,
            &none,
        );
        // A zip entry the changes replace is left out.
        let skip: HashSet<String> = ["UBUNTU-CVE-2026-2".to_string()].into();
        assert_eq!(
            index_advisory(
                &doc("UBUNTU-CVE-2026-2", "zlib", "1"),
                &wanted,
                &mut Index::new(),
                &skip
            ),
            0
        );

        // The changes are files, read by index_changes one at a time.
        let dir = test_dir("changes-replace");
        let changed = [
            // The fix moved to a newer version.
            (
                "UBUNTU-CVE-2026-1",
                doc("UBUNTU-CVE-2026-1", "openssl", "3.0.2-0ubuntu1.12"),
            ),
            // Withdrawn (or deleted: the same stub).
            (
                "UBUNTU-CVE-2026-2",
                br#"{"id":"UBUNTU-CVE-2026-2","withdrawn":"deleted"}"#.to_vec(),
            ),
        ]
        .map(|(id, body)| {
            let path = dir.join(format!("{id}.json"));
            std::fs::write(&path, body).unwrap();
            (id.to_string(), path)
        });
        index_changes(&mut index, &wanted, &changed);
        let _ = std::fs::remove_dir_all(&dir);
        let key = ("Ubuntu:22.04".to_string(), "openssl".to_string());
        let list = &index[&key];
        assert_eq!(list.len(), 1);
        assert_eq!(
            list[0].affects("deb", "3.0.2-0ubuntu1.10"),
            (true, "3.0.2-0ubuntu1.12".to_string())
        );
        assert!(!index.contains_key(&("Ubuntu:22.04".to_string(), "zlib".to_string())));
    }

    #[test]
    fn ubuntu_ecosystems_index_as_images_name_them() {
        assert_eq!(index_ecosystem("Ubuntu:22.04:LTS"), "Ubuntu:22.04");
        assert_eq!(index_ecosystem("Ubuntu:24.10"), "Ubuntu:24.10");
        // Pro and FIPS streams never meet a plain image's packages.
        assert_eq!(index_ecosystem("Ubuntu:Pro:22.04:LTS"), "Ubuntu:Pro:22.04");
        assert_eq!(
            index_ecosystem("Ubuntu:Pro:FIPS-updates:22.04:LTS"),
            "Ubuntu:Pro:FIPS-updates:22.04"
        );
        assert_eq!(index_ecosystem("Debian:12"), "Debian:12");
        assert_eq!(
            osv_ecosystem("deb", "ubuntu:22.04").as_deref(),
            Some(index_ecosystem("Ubuntu:22.04:LTS"))
        );
    }

    /// Ubuntu images were never matched (2026-11-04..12-15): the index kept
    /// `Ubuntu:24.04:LTS` advisories only for a package named that way, and
    /// images name it `Ubuntu:24.04`.
    #[test]
    fn ubuntu_images_match_their_release_advisories() {
        let dir = test_dir("ubuntu");
        let docs = [
            osv(
                "UBUNTU-CVE-2026-0101",
                &["CVE-2026-0101"],
                &[
                    ("Ubuntu:24.04:LTS", "openssl", "3.0.13-0ubuntu3.5"),
                    ("Ubuntu:Pro:24.04:LTS", "openssl", "3.0.13-0ubuntu3.5"),
                    ("Ubuntu:22.04:LTS", "openssl", "3.0.2-0ubuntu1.18"),
                ],
            ),
            // Fixed only in Pro (ESM): nothing a plain 24.04 image can get.
            osv(
                "UBUNTU-CVE-2026-0102",
                &["CVE-2026-0102"],
                &[("Ubuntu:Pro:24.04:LTS", "openssl", "3.0.13-0ubuntu3.6+esm1")],
            ),
            // An interim release has no suffix.
            osv(
                "UBUNTU-CVE-2026-0103",
                &["CVE-2026-0103"],
                &[("Ubuntu:24.10", "zlib", "1:1.3.dfsg-3.1ubuntu3")],
            ),
        ];
        let entries: Vec<(String, Vec<u8>)> = docs
            .into_iter()
            .map(|d| {
                let id = serde_json::from_slice::<Osv>(&d).unwrap().id;
                (format!("{id}.json"), d)
            })
            .collect();
        write_zip(&feed_file(&dir, "Ubuntu", ".zip"), &entries);
        let image = |id: &str, os: &str, packages: &[(&str, &str)]| Sbom {
            image_id: id.into(),
            image: id.into(),
            os: os.into(),
            packages: packages
                .iter()
                .map(|(n, v)| ("deb".to_string(), n.to_string(), v.to_string()))
                .collect(),
            seen: 0.0,
        };
        let sboms = [
            image(
                "sha256:noble",
                "ubuntu:24.04",
                &[
                    ("openssl", "3.0.13-0ubuntu3.1"),
                    ("zlib", "1:1.3.dfsg-3.1ubuntu2"),
                ],
            ),
            image(
                "sha256:oracular",
                "ubuntu:24.10",
                &[("zlib", "1:1.3.dfsg-3.1ubuntu2")],
            ),
            image(
                "sha256:jammy",
                "ubuntu:22.04",
                &[("openssl", "3.0.2-0ubuntu1.18")],
            ),
        ];
        let state = state_with(&dir, &sboms);
        let wanted = state.wanted();
        let index = build_index(&dir, &feeds_of(&wanted), &wanted);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(index.keys().all(|k| wanted.contains(k)));
        assert!(!index.keys().any(|(e, _)| e.contains("Pro")));
        let found = |s: &Sbom| -> Vec<(String, String, String)> {
            match_sbom(s, &index, &HashMap::new())
                .into_iter()
                .map(|f| (f.vuln, f.package, f.fixed))
                .collect()
        };
        let t = |v: &str, p: &str, f: &str| (v.to_string(), p.to_string(), f.to_string());
        assert_eq!(
            found(&sboms[0]),
            vec![t("CVE-2026-0101", "openssl", "3.0.13-0ubuntu3.5")]
        );
        assert_eq!(
            found(&sboms[1]),
            vec![t("CVE-2026-0103", "zlib", "1:1.3.dfsg-3.1ubuntu3")]
        );
        // At the fixed version: nothing.
        assert!(found(&sboms[2]).is_empty());
    }

    /// A fresh directory for one test (tests run side by side in one process).
    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("artemis-vulns-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A zip of stored entries, read as OSV's `all.zip` is.
    fn write_zip(path: &Path, entries: &[(String, Vec<u8>)]) {
        let mut data = Vec::new();
        let mut central = Vec::new();
        for (name, body) in entries {
            let off = data.len() as u32;
            let len = (body.len() as u32).to_le_bytes();
            data.extend(b"PK\x03\x04");
            data.extend([20, 0, 0, 0, 0, 0]);
            data.extend([0; 8]);
            data.extend(len);
            data.extend(len);
            data.extend((name.len() as u16).to_le_bytes());
            data.extend([0, 0]);
            data.extend(name.as_bytes());
            data.extend(body);
            central.extend(b"PK\x01\x02");
            central.extend([20, 0, 20, 0, 0, 0, 0, 0]);
            central.extend([0; 8]);
            central.extend(len);
            central.extend(len);
            central.extend((name.len() as u16).to_le_bytes());
            central.extend([0; 12]);
            central.extend(off.to_le_bytes());
            central.extend(name.as_bytes());
        }
        let at = data.len() as u32;
        let n = (entries.len() as u16).to_le_bytes();
        data.extend(&central);
        data.extend(b"PK\x05\x06");
        data.extend([0; 4]);
        data.extend(n);
        data.extend(n);
        data.extend((central.len() as u32).to_le_bytes());
        data.extend(at.to_le_bytes());
        data.extend([0, 0]);
        std::fs::write(path, data).unwrap();
    }

    /// An OSV advisory; `affected` is (ecosystem, package, fixed) from
    /// "introduced 0", or `=version` for one listed affected version.
    fn osv(id: &str, aliases: &[&str], affected: &[(&str, &str, &str)]) -> Vec<u8> {
        let affected: Vec<serde_json::Value> = affected
            .iter()
            .map(|(eco, name, fixed)| match fixed.strip_prefix('=') {
                Some(v) => serde_json::json!({
                    "package": {"ecosystem": eco, "name": name},
                    "versions": [v]
                }),
                None => serde_json::json!({
                    "package": {"ecosystem": eco, "name": name},
                    "ranges": [{"type": "ECOSYSTEM", "events": [{"introduced": "0"}, {"fixed": fixed}]}]
                }),
            })
            .collect();
        serde_json::json!({"id": id, "aliases": aliases, "affected": affected})
            .to_string()
            .into_bytes()
    }

    /// Feeds as the matcher keeps them: one zip per feed, the advisories
    /// in it given as (id, document).
    fn fixture_feeds(dir: &Path) -> Vec<(&'static str, Vec<(String, Vec<u8>)>)> {
        let feeds = vec![
            (
                "Debian",
                vec![
                    osv(
                        "DEBIAN-CVE-2026-0001",
                        &["CVE-2026-0001"],
                        &[
                            ("Debian:12", "openssl", "3.0.13-1~deb12u1"),
                            ("Debian:11", "openssl", "1.1.1w-0+deb11u2"),
                        ],
                    ),
                    // The same CVE again: the first advisory names the fix.
                    osv(
                        "DSA-5999-1",
                        &["CVE-2026-0001"],
                        &[("Debian:12", "openssl", "3.0.14-1~deb12u1")],
                    ),
                    osv(
                        "DEBIAN-CVE-2026-0002",
                        &["CVE-2026-0002"],
                        &[("Debian:12", "zlib", "1:1.2.13.dfsg-1")],
                    ),
                ],
            ),
            (
                "npm",
                vec![
                    osv(
                        "GHSA-aaaa-bbbb-cccc",
                        &["CVE-2026-0003"],
                        &[("npm", "lodash", "4.17.21"), ("PyPI", "Foo.Bar", "1.2")],
                    ),
                    osv("MAL-2026-0001", &[], &[("npm", "evil-pkg", "=1.0.0")]),
                ],
            ),
            (
                "PyPI",
                vec![
                    osv(
                        "PYSEC-2026-1",
                        &["CVE-2026-0004"],
                        &[("PyPI", "requests", "=2.31.0")],
                    ),
                    // OSV puts an advisory of two ecosystems in both zips.
                    osv(
                        "GHSA-aaaa-bbbb-cccc",
                        &["CVE-2026-0003"],
                        &[("npm", "lodash", "4.17.21"), ("PyPI", "Foo.Bar", "1.2")],
                    ),
                ],
            ),
            (
                "Go",
                vec![osv(
                    "GO-2026-0001",
                    &["CVE-2026-0005"],
                    &[
                        ("Go", "golang.org/x/net", "0.23.0"),
                        ("Go", "stdlib", "1.22.1"),
                    ],
                )],
            ),
        ];
        feeds
            .into_iter()
            .map(|(feed, docs)| {
                let entries: Vec<(String, Vec<u8>)> = docs
                    .into_iter()
                    .map(|d| {
                        let id = serde_json::from_slice::<Osv>(&d).unwrap().id;
                        (format!("{id}.json"), d)
                    })
                    .collect();
                write_zip(&feed_file(dir, feed, ".zip"), &entries);
                (feed, entries)
            })
            .collect()
    }

    fn fixture_sboms() -> Vec<Sbom> {
        let pkgs = |list: &[(&str, &str, &str)]| -> Vec<(String, String, String)> {
            list.iter()
                .map(|(e, n, v)| (e.to_string(), n.to_string(), v.to_string()))
                .collect()
        };
        vec![
            Sbom {
                image_id: "sha256:deb".into(),
                image: "deb".into(),
                os: "debian:12".into(),
                packages: pkgs(&[
                    ("deb", "openssl", "3.0.11-1~deb12u2"),
                    ("deb", "bash", "5.2.15-2"),
                    ("npm", "lodash", "4.17.20"),
                    ("pypi", "Foo_Bar", "1.1"),
                    ("pypi", "requests", "2.31.0"),
                    ("go", "golang.org/x/net", "v0.20.0"),
                ]),
                seen: 0.0,
            },
            Sbom {
                image_id: "sha256:alp".into(),
                image: "alp".into(),
                os: "alpine:3.20.3".into(),
                packages: pkgs(&[
                    ("apk", "busybox", "1.36.1-r29"),
                    ("go", "stdlib", "1.22.0"),
                    ("npm", "lodash", "4.17.21"),
                ]),
                seen: 0.0,
            },
        ]
    }

    fn state_with(dir: &Path, sboms: &[Sbom]) -> State {
        let mut state = State::load(dir);
        for s in sboms {
            state.sboms.insert(s.image_id.clone(), s.clone());
        }
        state
    }

    fn feeds_of(wanted: &HashSet<(String, String)>) -> BTreeSet<String> {
        wanted.iter().map(|(e, _)| feed_of(e).to_string()).collect()
    }

    fn fixture_nvd() -> HashMap<String, &'static str> {
        HashMap::from([
            ("CVE-2026-0001".to_string(), "critical"),
            ("CVE-2026-0004".to_string(), "medium"),
        ])
    }

    #[test]
    fn the_index_keeps_only_packages_some_sbom_has() {
        let dir = test_dir("filter");
        fixture_feeds(&dir);
        let state = state_with(&dir, &fixture_sboms());
        let wanted = state.wanted();
        let index = build_index(&dir, &feeds_of(&wanted), &wanted);
        assert!(index.keys().all(|k| wanted.contains(k)));
        let has = |e: &str, k: &str| index.contains_key(&(e.to_string(), k.to_string()));
        assert!(has("Debian:12", "openssl"));
        // Another release, a package no image has, a malicious package.
        assert!(!has("Debian:11", "openssl"));
        assert!(!has("Debian:12", "zlib"));
        assert!(!has("npm", "evil-pkg"));
        // PyPI names compare normalized: the SBOM's Foo_Bar is Foo.Bar.
        assert!(has("PyPI", "foo-bar"));
        let ids: Vec<&str> = index[&("Debian:12".to_string(), "openssl".to_string())]
            .iter()
            .map(|a| a.id.as_str())
            .collect();
        assert_eq!(ids, ["DEBIAN-CVE-2026-0001", "DSA-5999-1"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn findings_are_the_same_with_only_the_wanted_packages_indexed() {
        let dir = test_dir("same-findings");
        let feeds = fixture_feeds(&dir);
        // Every package of every advisory, as if each were in some image.
        let every: HashSet<(String, String)> = feeds
            .iter()
            .flat_map(|(_, entries)| entries)
            .flat_map(|(_, d)| serde_json::from_slice::<Osv>(d).unwrap().affected)
            .map(|a| {
                let key = package_key(feed_of(&a.package.ecosystem), &a.package.name);
                (a.package.ecosystem, key)
            })
            .collect();
        let all = build_index(&dir, &feeds_of(&every), &every);
        let state = state_with(&dir, &fixture_sboms());
        let wanted = state.wanted();
        let some = build_index(&dir, &feeds_of(&wanted), &wanted);
        assert!(some.len() < all.len());
        let nvd = fixture_nvd();
        for s in state.sboms.values() {
            assert_eq!(
                match_sbom(s, &some, &nvd),
                match_sbom(s, &all, &nvd),
                "{}",
                s.image_id
            );
        }
        let got: Vec<(String, String, String, &str)> =
            match_sbom(&state.sboms["sha256:deb"], &some, &nvd)
                .into_iter()
                .map(|f| (f.vuln, f.package, f.fixed, f.severity))
                .collect();
        let want = [
            ("CVE-2026-0001", "openssl", "3.0.13-1~deb12u1", "critical"),
            ("CVE-2026-0003", "Foo_Bar", "1.2", "unknown"),
            ("CVE-2026-0003", "lodash", "4.17.21", "unknown"),
            ("CVE-2026-0004", "requests", "", "medium"),
            ("CVE-2026-0005", "golang.org/x/net", "0.23.0", "unknown"),
        ]
        .map(|(v, p, f, s)| (v.to_string(), p.to_string(), f.to_string(), s));
        assert_eq!(got, want);
        let alp: Vec<String> = match_sbom(&state.sboms["sha256:alp"], &some, &nvd)
            .into_iter()
            .map(|f| format!("{} {}", f.vuln, f.package))
            .collect();
        assert_eq!(alp, ["CVE-2026-0005 stdlib"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn changes_read_from_files_match_a_rebuild() {
        let dir = test_dir("changes-files");
        fixture_feeds(&dir);
        let changes = feed_file(&dir, "Debian", ".changes");
        std::fs::create_dir_all(&changes).unwrap();
        for (id, body) in [
            // The fix moved.
            (
                "DEBIAN-CVE-2026-0001",
                osv(
                    "DEBIAN-CVE-2026-0001",
                    &["CVE-2026-0001"],
                    &[("Debian:12", "openssl", "3.0.15-1~deb12u1")],
                ),
            ),
            // Withdrawn.
            (
                "DSA-5999-1",
                br#"{"id":"DSA-5999-1","withdrawn":"deleted"}"#.to_vec(),
            ),
            // New.
            (
                "DEBIAN-CVE-2026-0006",
                osv(
                    "DEBIAN-CVE-2026-0006",
                    &["CVE-2026-0006"],
                    &[("Debian:12", "bash", "5.2.15-3")],
                ),
            ),
        ] {
            std::fs::write(changes.join(format!("{id}.json")), body).unwrap();
        }
        let state = state_with(&dir, &fixture_sboms());
        let wanted = state.wanted();
        let feeds = feeds_of(&wanted);
        // At start: the zips and every change kept.
        let rebuilt = build_index(&dir, &feeds, &wanted);
        // Running: the zips first, then the changes as they come.
        let mut running = Index::new();
        for feed in &feeds {
            index_feed(
                &feed_file(&dir, feed, ".zip"),
                &wanted,
                &mut running,
                &HashSet::new(),
            )
            .ok();
        }
        index_changes(&mut running, &wanted, &change_files(&changes));
        let ids = |index: &Index| -> BTreeMap<(String, String), Vec<String>> {
            index
                .iter()
                .map(|(k, list)| {
                    let mut ids: Vec<String> = list.iter().map(|a| a.id.clone()).collect();
                    ids.sort();
                    (k.clone(), ids)
                })
                .collect()
        };
        assert_eq!(ids(&rebuilt), ids(&running));
        let nvd = fixture_nvd();
        for s in state.sboms.values() {
            assert_eq!(match_sbom(s, &rebuilt, &nvd), match_sbom(s, &running, &nvd));
        }
        let deb = match_sbom(&state.sboms["sha256:deb"], &running, &nvd);
        let openssl = deb.iter().find(|f| f.package == "openssl").unwrap();
        assert_eq!(openssl.fixed, "3.0.15-1~deb12u1");
        assert!(deb
            .iter()
            .any(|f| f.vuln == "CVE-2026-0006" && f.package == "bash"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_sbom_package_is_indexed_at_the_next_refresh() {
        let dir = test_dir("new-package");
        fixture_feeds(&dir);
        let sboms = fixture_sboms();
        let mut state = state_with(&dir, &sboms[1..]);
        let wanted = state.wanted();
        state.index = build_index(&dir, &feeds_of(&wanted), &wanted);
        state.indexed_for = wanted;
        assert!(!state.needs_index());
        let nvd = fixture_nvd();
        let alp_before = match_sbom(&sboms[1], &state.index, &nvd);
        // Debian's openssl and more: packages the index was not built for.
        state
            .sboms
            .insert(sboms[0].image_id.clone(), sboms[0].clone());
        assert!(state.needs_index());
        assert!(match_sbom(&sboms[0], &state.index, &nvd)
            .iter()
            .all(|f| f.package != "openssl"));
        let wanted = state.wanted();
        state.index = build_index(&dir, &feeds_of(&wanted), &wanted);
        state.indexed_for = wanted;
        assert!(!state.needs_index());
        assert!(match_sbom(&sboms[0], &state.index, &nvd)
            .iter()
            .any(|f| f.vuln == "CVE-2026-0001" && f.package == "openssl"));
        assert_eq!(match_sbom(&sboms[1], &state.index, &nvd), alp_before);
        // An image gone takes nothing new: no reading again for it alone.
        state.sboms.remove("sha256:alp");
        assert!(!state.needs_index());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn changes_heavier_than_the_zip_bring_the_zip() {
        let dir = test_dir("heavy-changes");
        let zip = dir.join("Ubuntu.zip");
        let changes = dir.join("Ubuntu.changes");
        // No zip yet: its age already asks for it.
        assert!(!changes_outweigh_zip(&zip, &changes));
        std::fs::write(&zip, vec![0u8; 100]).unwrap();
        assert!(!changes_outweigh_zip(&zip, &changes));
        std::fs::create_dir_all(&changes).unwrap();
        std::fs::write(changes.join("UBUNTU-CVE-2026-1.json"), vec![b' '; 60]).unwrap();
        assert!(!changes_outweigh_zip(&zip, &changes));
        std::fs::write(changes.join("UBUNTU-CVE-2026-2.json"), vec![b' '; 50]).unwrap();
        assert!(changes_outweigh_zip(&zip, &changes));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// OSV itself: `cargo test -- --ignored real_feed_changes`.
    #[test]
    #[ignore]
    fn real_feed_changes() {
        let dir = std::env::temp_dir().join(format!("artemis-vulns-sync-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let agent = internet(&std::env::var("HTTPS_PROXY").ok()).unwrap();
        let from = now_s() - 3600.0;
        let mut sync = FeedSync {
            cursor: from,
            synced: 0.0,
        };
        let start = Instant::now();
        let got = match sync_feed(&agent, &dir, "Ubuntu", &mut sync) {
            Ok(got) => got,
            Err(SyncError::TooMany) => panic!("too many"),
            Err(SyncError::Failed(e)) => panic!("{e}"),
        };
        eprintln!("{} changes in {:?}, {:?}", got.len(), start.elapsed(), sync);
        // Caught up, or a full batch done and the rest left for the next check.
        assert!(sync.synced > 0.0 || got.len() == CHANGES_PER_CHECK);
        assert!(got.is_empty() || sync.cursor > from);
        let wanted: HashSet<(String, String)> = got
            .iter()
            .filter_map(|(_, p)| serde_json::from_slice::<Osv>(&std::fs::read(p).ok()?).ok())
            .flat_map(|o| o.affected)
            .map(|a| (a.package.ecosystem.clone(), a.package.name.clone()))
            .collect();
        let mut index = Index::new();
        index_changes(&mut index, &wanted, &got);
        eprintln!("indexed {} packages", index.len());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Real feeds: `ARTEMIS_VULNS_TEST_FEEDS=<dir with Alpine.zip, Go.zip,
    /// 2024.json.gz> cargo test -- --ignored real_feeds`.
    #[test]
    #[ignore]
    fn real_feeds() {
        let dir = PathBuf::from(std::env::var("ARTEMIS_VULNS_TEST_FEEDS").unwrap());
        let wanted: HashSet<(String, String)> = [
            ("Alpine:v3.18", "openssl"),
            ("Alpine:v3.18", "busybox"),
            ("Go", "golang.org/x/net"),
            ("Go", "stdlib"),
        ]
        .iter()
        .map(|(e, n)| (e.to_string(), n.to_string()))
        .collect();
        let mut index = Index::new();
        let a = index_feed(
            &dir.join("Alpine.zip"),
            &wanted,
            &mut index,
            &HashSet::new(),
        )
        .unwrap();
        let g = index_feed(&dir.join("Go.zip"), &wanted, &mut index, &HashSet::new()).unwrap();
        let mut nvd = HashMap::new();
        let n =
            nvd_severities(&std::fs::read(dir.join("2024.json.gz")).unwrap(), &mut nvd).unwrap();
        eprintln!("alpine {a} go {g} nvd {n} rated {}", nvd.len());
        assert!(a > 10 && g > 10 && nvd.len() > 10_000);
        let s = Sbom {
            image_id: "sha256:x".into(),
            image: "x".into(),
            os: "alpine:3.18.0".into(),
            packages: vec![
                ("apk".into(), "openssl".into(), "3.1.0-r0".into()),
                ("go".into(), "golang.org/x/net".into(), "v0.10.0".into()),
                ("go".into(), "stdlib".into(), "1.20.4".into()),
            ],
            seen: 0.0,
        };
        let f = match_sbom(&s, &index, &nvd);
        for x in f.iter().take(15) {
            eprintln!(
                "{} {} {} -> {} {}",
                x.vuln, x.package, x.version, x.fixed, x.severity
            );
        }
        eprintln!("findings {}", f.len());
        assert!(f.iter().any(|x| x.package == "openssl"));
        assert!(f.iter().any(|x| x.package == "golang.org/x/net"));
        // Only one NVD year is loaded here: some severities stay unknown.
        assert!(f.iter().any(|x| x.severity != "unknown"));
    }
}
