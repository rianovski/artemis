//! uname, os-release, the clock and the kernel's NTP state.

use super::{read, read_trim, Host};
use crate::labels;
use crate::model::Out;
#[cfg(target_os = "linux")]
use std::ffi::CStr;

#[cfg(target_os = "linux")]
fn field(chars: &[libc::c_char]) -> String {
    // SAFETY: utsname fields are NUL-terminated C strings.
    unsafe { CStr::from_ptr(chars.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(not(target_os = "linux"))]
pub fn uname(_: &Host, _: &mut Out) -> Result<(), String> {
    Err("uname needs Linux".into())
}

#[cfg(target_os = "linux")]
pub fn uname(_: &Host, out: &mut Out) -> Result<(), String> {
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    // SAFETY: u is a writable utsname.
    if unsafe { libc::uname(&mut u) } != 0 {
        return Err("uname failed".into());
    }
    out.gauge(
        "node_uname_info",
        labels!(
            "sysname" => field(&u.sysname),
            "nodename" => field(&u.nodename),
            "release" => field(&u.release),
            "version" => field(&u.version),
            "machine" => field(&u.machine),
            "domainname" => field(&u.domainname),
        ),
        1.0,
    );
    Ok(())
}

pub fn parse_os_release(s: &str) -> std::collections::HashMap<String, String> {
    s.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| {
            (
                k.trim().to_string(),
                v.trim().trim_matches('"').trim_matches('\'').to_string(),
            )
        })
        .collect()
}

pub fn os(h: &Host, out: &mut Out) -> Result<(), String> {
    let s = read(&h.root.join("etc/os-release"))
        .or_else(|_| read(&h.root.join("usr/lib/os-release")))?;
    let m = parse_os_release(&s);
    let get = |k: &str| m.get(k).cloned().unwrap_or_default();
    out.gauge(
        "node_os_info",
        labels!(
            "id" => get("ID"),
            "id_like" => get("ID_LIKE"),
            "name" => get("NAME"),
            "pretty_name" => get("PRETTY_NAME"),
            "version" => get("VERSION"),
            "version_codename" => get("VERSION_CODENAME"),
            "version_id" => get("VERSION_ID"),
        ),
        1.0,
    );
    if let Ok(v) = get("VERSION_ID").parse::<f64>() {
        out.gauge(
            "node_os_version",
            labels!("id" => get("ID"), "id_like" => get("ID_LIKE"), "name" => get("NAME")),
            v,
        );
    }
    if let Some(t) = support_end(&get("SUPPORT_END")) {
        out.gauge(
            "node_os_support_end_timestamp_seconds",
            labels!("id" => get("ID"), "id_like" => get("ID_LIKE"), "name" => get("NAME")),
            t,
        );
    }
    Ok(())
}

/// `SUPPORT_END=2027-06-30` as a Unix timestamp (midnight UTC).
fn support_end(s: &str) -> Option<f64> {
    let t = crate::logs::parse_time(&format!("{s}T00:00:00Z"))?;
    Some((t / 1_000_000_000) as f64)
}

pub fn time(h: &Host, out: &mut Out) -> Result<(), String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?;
    out.gauge("node_time_seconds", labels!(), now.as_secs_f64());
    // The agent runs in UTC, as node_exporter in today's agent does.
    out.gauge(
        "node_time_zone_offset_seconds",
        labels!("time_zone" => "UTC"),
        0.0,
    );
    let dir = h.sys.join("devices/system/clocksource");
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(device) = name.strip_prefix("clocksource") else {
                continue;
            };
            let base = entry.path();
            for source in read_trim(&base.join("available_clocksource"))
                .unwrap_or_default()
                .split_whitespace()
            {
                out.gauge(
                    "node_time_clocksource_available_info",
                    labels!("clocksource" => source, "device" => device),
                    1.0,
                );
            }
            if let Some(current) = read_trim(&base.join("current_clocksource")) {
                out.gauge(
                    "node_time_clocksource_current_info",
                    labels!("clocksource" => current, "device" => device),
                    1.0,
                );
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
const STA_NANO: i32 = 0x2000;
#[cfg(target_os = "linux")]
const TIME_ERROR: i32 = 5;
#[cfg(target_os = "linux")]
const PPM16: f64 = 65536e6;

#[cfg(not(target_os = "linux"))]
pub fn timex(_: &Host, _: &mut Out) -> Result<(), String> {
    Err("adjtimex needs Linux".into())
}

#[cfg(target_os = "linux")]
pub fn timex(_: &Host, out: &mut Out) -> Result<(), String> {
    let mut t: libc::timex = unsafe { std::mem::zeroed() };
    // SAFETY: modes = 0 only reads the kernel's state into t.
    let state = unsafe { libc::adjtimex(&mut t) };
    if state < 0 {
        return Err("adjtimex failed".into());
    }
    let divisor = if t.status & STA_NANO != 0 { 1e9 } else { 1e6 };
    out.gauge(
        "node_timex_sync_status",
        labels!(),
        if state == TIME_ERROR { 0.0 } else { 1.0 },
    );
    out.gauge(
        "node_timex_offset_seconds",
        labels!(),
        t.offset as f64 / divisor,
    );
    out.gauge(
        "node_timex_frequency_adjustment_ratio",
        labels!(),
        1.0 + t.freq as f64 / PPM16,
    );
    out.gauge(
        "node_timex_maxerror_seconds",
        labels!(),
        t.maxerror as f64 / 1e6,
    );
    out.gauge(
        "node_timex_estimated_error_seconds",
        labels!(),
        t.esterror as f64 / 1e6,
    );
    out.gauge("node_timex_status", labels!(), t.status as f64);
    out.gauge(
        "node_timex_loop_time_constant",
        labels!(),
        t.constant as f64,
    );
    out.gauge("node_timex_tick_seconds", labels!(), t.tick as f64 / 1e6);
    out.gauge(
        "node_timex_pps_frequency_hertz",
        labels!(),
        t.ppsfreq as f64 / PPM16,
    );
    out.gauge(
        "node_timex_pps_jitter_seconds",
        labels!(),
        t.jitter as f64 / divisor,
    );
    out.gauge("node_timex_pps_shift_seconds", labels!(), t.shift as f64);
    out.gauge(
        "node_timex_pps_stability_hertz",
        labels!(),
        t.stabil as f64 / PPM16,
    );
    out.counter("node_timex_pps_jitter_total", labels!(), t.jitcnt as f64);
    out.counter(
        "node_timex_pps_calibration_total",
        labels!(),
        t.calcnt as f64,
    );
    out.counter("node_timex_pps_error_total", labels!(), t.errcnt as f64);
    out.counter(
        "node_timex_pps_stability_exceeded_total",
        labels!(),
        t.stbcnt as f64,
    );
    out.gauge("node_timex_tai_offset_seconds", labels!(), t.tai as f64);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_values_lose_their_quotes() {
        let m = parse_os_release("NAME=\"Ubuntu\"\nVERSION_ID=\"22.04\"\nID=ubuntu\n");
        assert_eq!(m["NAME"], "Ubuntu");
        assert_eq!(m["VERSION_ID"], "22.04");
        assert_eq!(m["ID"], "ubuntu");
    }
}
