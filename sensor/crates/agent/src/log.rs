//! One-line JSON logs on stderr, or in a file for a Windows service (which
//! has no console): `to_file` sends them to `agent.log`, kept under 10 MiB
//! with one older copy.

use std::io::Write;
use std::sync::Mutex;

static FILE: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);
const MAX_FILE: u64 = 10 << 20;

/// Writes the log to `path` from now on.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn to_file(path: std::path::PathBuf) {
    if let Ok(mut f) = FILE.lock() {
        *f = Some(path);
    }
}

fn write(s: &str) {
    let Ok(file) = FILE.lock() else {
        eprintln!("{s}");
        return;
    };
    let Some(path) = file.as_ref() else {
        eprintln!("{s}");
        return;
    };
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_FILE) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{s}");
    }
}

fn line(level: &str, msg: &str, fields: &[(&str, &str)]) {
    let mut s = format!(
        "{{\"level\":\"{level}\",\"msg\":{}",
        serde_json::Value::from(msg)
    );
    for (k, v) in fields {
        s.push_str(&format!(
            ",{}:{}",
            serde_json::Value::from(*k),
            serde_json::Value::from(*v)
        ));
    }
    s.push('}');
    write(&s);
}

pub fn info(msg: &str, fields: &[(&str, &str)]) {
    line("info", msg, fields);
}

pub fn warn(msg: &str, fields: &[(&str, &str)]) {
    line("warn", msg, fields);
}

/// Step-by-step logging for one-off debugging (`ARTEMIS_TRACE=1`).
pub fn trace(step: &str) {
    if std::env::var("ARTEMIS_TRACE").as_deref() == Ok("1") {
        line("trace", step, &[]);
    }
}
