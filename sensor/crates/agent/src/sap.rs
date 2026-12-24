//! SAP's Security Audit Log: the files an ABAP application server writes with
//! who logged in, which tables were read and what was changed in its users
//! and settings.
//!
//! A record is 200 characters with fixed columns and no line end, in UTF-16 on
//! a Unicode system and one byte a character on an old one. Each record worth
//! keeping becomes one line with fixed fields (`event=sap_logon_failed user=…
//! ip=…`), the same in every language of SAP. The layout is the documented
//! classic one; what does not start like a record is skipped until one does.

use crate::iis::logfmt_pair;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Characters in one record.
const RECORD: usize = 200;
/// Characters before the first name: kind, message, date, time and process.
const HEAD: usize = 32;
/// Files older than this are finished: SAP starts a new one every day.
const RECENT: Duration = Duration::from_secs(2 * 86400);

/// Messages for ordinary work (a transaction, report, function or service
/// started, a logoff). They are most of a busy system's log and name nothing
/// a rule looks at.
const ORDINARY: &[&str] = &["AU3", "AUC", "AUK", "AUW", "CUI", "CUV"];

/// What a message says happened.
fn event_of(message: &str) -> &'static str {
    match message {
        "AU1" => "sap_logon",
        "AU2" | "AUO" => "sap_logon_failed",
        "AU5" => "sap_rfc_logon",
        "AU6" => "sap_rfc_logon_failed",
        "AUM" => "sap_user_locked",
        "AU7" => "sap_user_created",
        "AU8" => "sap_user_deleted",
        "AUB" => "sap_authorizations_changed",
        "AU9" | "AUA" | "AUD" | "AUN" => "sap_user_changed",
        "AUE" | "AUF" | "AUI" | "AUJ" => "sap_audit_changed",
        "BUZ" | "CUL" => "sap_debug_change",
        "CUZ" => "sap_rfc_table_read",
        "DU9" => "sap_table_access",
        "EU1" | "EU2" => "sap_system_opened",
        "AUY" => "sap_download",
        _ => "sap_audit",
    }
}

/// Whether the characters start a record: its kind, a message such as AU1, a
/// date and a time.
fn starts_record(c: &[char]) -> bool {
    c.len() >= HEAD
        && matches!(c[0], '2' | '3')
        && c[1].is_ascii_uppercase()
        && c[2..4]
            .iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
        && c[4..18].iter().all(char::is_ascii_digit)
}

fn field(c: &[char], from: usize, len: usize) -> String {
    c[from..from + len]
        .iter()
        .collect::<String>()
        .trim_matches([' ', '\0'])
        .to_string()
}

/// One record as a line, or None for ordinary work.
fn line_of(c: &[char], system: &str, instance: &str) -> Option<String> {
    let message = field(c, 1, 3);
    if ORDINARY.contains(&message.as_str()) {
        return None;
    }
    let (date, time) = (field(c, 4, 8), field(c, 12, 6));
    let detail = field(c, 116, 64);
    let mut parts = detail.trim_start_matches('&').split('&').map(str::trim);
    let event = event_of(&message);
    // The user, table or setting the message is about. A lock names the
    // client first.
    let target = match event {
        "sap_user_locked" => parts.nth(1),
        "sap_user_created"
        | "sap_user_deleted"
        | "sap_user_changed"
        | "sap_authorizations_changed"
        | "sap_rfc_table_read"
        | "sap_table_access"
        | "sap_debug_change" => parts.next(),
        _ => None,
    };
    // The terminal in full, or its first 8 characters.
    let terminal = Some(field(c, 180, 20))
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| field(c, 32, 8));
    let mut out = String::new();
    logfmt_pair(&mut out, "event", event);
    logfmt_pair(&mut out, "id", &message);
    let mut pair = |key: &str, value: &str| {
        if !value.is_empty() {
            logfmt_pair(&mut out, key, value);
        }
    };
    pair("sid", system);
    pair("instance", instance);
    pair("client", &field(c, 112, 3));
    pair("user", &field(c, 40, 12));
    if terminal.parse::<std::net::IpAddr>().is_ok() {
        pair("ip", &terminal);
    } else {
        pair("terminal", &terminal);
    }
    pair("target", target.unwrap_or_default());
    pair("transaction", &field(c, 52, 20));
    pair("program", &field(c, 72, 40));
    pair("detail", &detail);
    // SAP's own clock, without a time zone.
    pair(
        "at",
        &format!(
            "{}-{}-{}T{}:{}:{}",
            &date[..4],
            &date[4..6],
            &date[6..8],
            &time[..2],
            &time[2..4],
            &time[4..6]
        ),
    );
    Some(out)
}

/// The lines in what was added to a file, and the bytes they took. A record
/// written only in part stays for the next read.
pub fn read(bytes: &[u8], system: &str, instance: &str) -> (Vec<String>, usize) {
    // Digits and capitals: a zero in every pair tells UTF-16 and its order.
    let pairs = bytes.chunks_exact(2).take(HEAD);
    let zeros = |at: usize| pairs.clone().filter(|p| p[at] == 0).count();
    let half = pairs.len() / 2;
    let (width, chars): (usize, Vec<char>) = if zeros(1) > half || zeros(0) > half {
        let little = zeros(1) > half;
        let one = |p: &[u8]| {
            let unit = if little {
                u16::from_le_bytes([p[0], p[1]])
            } else {
                u16::from_be_bytes([p[0], p[1]])
            };
            char::from_u32(u32::from(unit)).unwrap_or(char::REPLACEMENT_CHARACTER)
        };
        (2, bytes.chunks_exact(2).map(one).collect())
    } else {
        (1, bytes.iter().map(|b| char::from(*b)).collect())
    };
    let mut lines = Vec::new();
    let mut at = 0;
    while at + RECORD <= chars.len() {
        let rest = &chars[at..at + RECORD];
        if starts_record(rest) {
            lines.extend(line_of(rest, system, instance));
            at += RECORD;
        } else {
            at += 1;
        }
    }
    (lines, at * width)
}

/// An audit file with the system and instance its path names.
#[derive(Debug, PartialEq)]
pub struct AuditFile {
    pub path: PathBuf,
    pub system: String,
    pub instance: String,
}

fn names(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut found: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

/// The audit files written lately: `<root>/<SID>/<instance>/log/audit_*` (or
/// `*.AUD`) under each root, and the same names in the folders `extra` gives.
pub fn files(roots: &[PathBuf], extra: &[PathBuf]) -> Vec<AuditFile> {
    let mut folders = Vec::new();
    for root in roots {
        for (system, path) in names(root) {
            // A system's name is three characters; its neighbours are SAP's own folders.
            if system.len() != 3 {
                continue;
            }
            for (instance, path) in names(&path) {
                folders.push((path.join("log"), system.clone(), instance));
            }
        }
    }
    folders.extend(
        extra
            .iter()
            .map(|p| (p.clone(), String::new(), String::new())),
    );
    let since = SystemTime::now() - RECENT;
    let mut out: Vec<AuditFile> = Vec::new();
    for (folder, system, instance) in folders {
        for (name, path) in names(&folder) {
            let lower = name.to_ascii_lowercase();
            if !(lower.starts_with("audit_") || lower.ends_with(".aud")) {
                continue;
            }
            let written = std::fs::metadata(&path)
                .ok()
                .filter(std::fs::Metadata::is_file)
                .and_then(|m| m.modified().ok());
            if written.is_some_and(|t| t > since) && !out.iter().any(|f| f.path == path) {
                out.push(AuditFile {
                    path,
                    system: system.clone(),
                    instance: instance.clone(),
                });
            }
        }
    }
    out
}

/// Where to look: the usual folders, and those `ARTEMIS_SAP_AUDIT` adds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Places {
    pub roots: Vec<PathBuf>,
    pub extra: Vec<PathBuf>,
}

/// `ARTEMIS_SAP_AUDIT`: `on` (the default), `off`, or folders to add,
/// separated by commas.
pub fn places(setting: &str, roots: Vec<PathBuf>) -> Option<Places> {
    match setting.trim() {
        "off" => None,
        "" | "on" => Some(Places {
            roots,
            extra: Vec::new(),
        }),
        folders => Some(Places {
            roots,
            extra: folders
                .split(',')
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .map(PathBuf::from)
                .collect(),
        }),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A record with the columns filled as SAP does.
    pub fn record(id: &str, user: &str, terminal: &str, program: &str, detail: &str) -> String {
        let short: String = terminal.chars().take(8).collect();
        let r = format!(
            "2{id}20261224171501000779800001D1{short:<8}{user:<12}{:<20}{program:<40}1001{detail:<64}{terminal:<20}",
            "SESSION_MANAGER"
        );
        assert_eq!(r.chars().count(), RECORD);
        r
    }

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn records_become_lines_in_both_encodings() {
        let text = record("AU2", "SAP*", "192.0.2.10", "SAPMSYST", "A&1&P");
        let want = r#"event=sap_logon_failed id=AU2 sid=PRD instance=D00 client=100 user=SAP* ip=192.0.2.10 transaction=SESSION_MANAGER program=SAPMSYST detail=A&1&P at=2026-12-24T17:15:01"#;
        assert_eq!(read(&utf16(&text), "PRD", "D00"), (vec![want.into()], 400));
        assert_eq!(
            read(text.as_bytes(), "PRD", "D00"),
            (vec![want.into()], 200)
        );
        let big: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(read(&big, "PRD", "D00").0, vec![want.to_string()]);
    }

    #[test]
    fn a_message_names_what_it_is_about() {
        let line = |id, detail| {
            read(
                record(id, "ANA", "PC-ANA", "X", detail).as_bytes(),
                "PRD",
                "D00",
            )
            .0
        };
        assert!(line("AU7", "MALLORY")[0].contains("event=sap_user_created "));
        assert!(line("AU7", "MALLORY")[0].contains(" terminal=PC-ANA target=MALLORY "));
        assert!(line("AUM", "100&BUDI")[0].contains(" target=BUDI "));
        assert!(line("CUZ", "&USR02&03")[0].contains("event=sap_rfc_table_read "));
        assert!(line("CUZ", "&USR02&03")[0].contains(" target=USR02 "));
        assert!(line("ZZ9", "")[0].starts_with("event=sap_audit id=ZZ9 "));
        assert!(
            line("AUK", "SRFC&&RFC_PING").is_empty(),
            "ordinary work stays"
        );
    }

    #[test]
    fn a_partial_record_waits_and_noise_is_passed_over() {
        let one = record("AU1", "ANA", "PC", "SAPMSYST", "A&0&P");
        let text = format!("garbage\n{one}\n{}", &one[..60]);
        let (lines, used) = read(&utf16(&text), "PRD", "D00");
        assert_eq!(lines.len(), 1);
        // What is left is shorter than a record and read again with the rest.
        let left = &utf16(&text)[used..];
        assert!(left.len() < 400);
        let mut later = left.to_vec();
        later.extend(utf16(&one[60..]));
        assert_eq!(read(&later, "PRD", "D00").0.len(), 1);
        assert_eq!(read(&[], "PRD", "D00"), (Vec::new(), 0));
    }

    #[test]
    fn files_are_found_by_system_and_instance() {
        let root = std::env::temp_dir().join(format!("artemis-sap-{}", std::process::id()));
        let log = root.join("usr/sap/PRD/D00/log");
        let extra = root.join("audit");
        for d in [&log, &extra, &root.join("usr/sap/trans/log")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(log.join("audit_20261224"), "x").unwrap();
        std::fs::write(log.join("SLOG00"), "x").unwrap();
        std::fs::write(extra.join("20261224.AUD"), "x").unwrap();
        let p = places(&extra.display().to_string(), vec![root.join("usr/sap")]).unwrap();
        let found = files(&p.roots, &p.extra);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(
            (found[0].system.as_str(), found[0].instance.as_str()),
            ("PRD", "D00")
        );
        assert!(found[1].path.ends_with("20261224.AUD"));
        assert_eq!(places("off", Vec::new()), None);
        assert_eq!(places("on", Vec::new()), Some(Places::default()));
    }
}
