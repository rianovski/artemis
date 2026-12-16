//! Collectors that read /sys, and /proc/diskstats.

use super::{read, read_f64, read_trim, Host};
use crate::labels;
use crate::model::Out;

/// node_exporter's default `--collector.diskstats.device-exclude`:
/// `^(z?ram|loop|fd|(h|s|v|xv)d[a-z]|nvme\d+n\d+p)\d+$` (partitions and
/// virtual devices).
fn disk_excluded(dev: &str) -> bool {
    let digits_tail = |prefix_len: usize| {
        dev.len() > prefix_len && dev[prefix_len..].bytes().all(|b| b.is_ascii_digit())
    };
    for p in ["ram", "zram", "loop", "fd"] {
        if dev.starts_with(p) && digits_tail(p.len()) {
            return true;
        }
    }
    let b = dev.as_bytes();
    for p in ["hd", "sd", "vd", "xvd"] {
        if dev.starts_with(p)
            && b.len() > p.len() + 1
            && b[p.len()].is_ascii_lowercase()
            && digits_tail(p.len() + 1)
        {
            return true;
        }
    }
    if let Some(rest) = dev.strip_prefix("nvme") {
        // nvme<d>n<d>p<d>
        let parts: Vec<&str> = rest.splitn(2, 'n').collect();
        if parts.len() == 2 && !parts[0].is_empty() && parts[0].bytes().all(|b| b.is_ascii_digit())
        {
            if let Some((ns, part)) = parts[1].split_once('p') {
                let num = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
                return num(ns) && num(part);
            }
        }
    }
    false
}

pub fn diskstats(h: &Host, out: &mut Out) -> Result<(), String> {
    let s = read(&h.proc.join("diskstats"))?;
    for line in s.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 14 || disk_excluded(f[2]) {
            continue;
        }
        let dev = f[2];
        let n = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok());
        out.gauge(
            "node_disk_info",
            labels!("device" => dev, "major" => f[0], "minor" => f[1]),
            1.0,
        );
        let fields: [(usize, &str, f64); 11] = [
            (3, "node_disk_reads_completed_total", 1.0),
            (4, "node_disk_reads_merged_total", 1.0),
            (5, "node_disk_read_bytes_total", 512.0),
            (6, "node_disk_read_time_seconds_total", 0.001),
            (7, "node_disk_writes_completed_total", 1.0),
            (8, "node_disk_writes_merged_total", 1.0),
            (9, "node_disk_written_bytes_total", 512.0),
            (10, "node_disk_write_time_seconds_total", 0.001),
            (11, "node_disk_io_now", 1.0),
            (12, "node_disk_io_time_seconds_total", 0.001),
            (13, "node_disk_io_time_weighted_seconds_total", 0.001),
        ];
        let more: [(usize, &str, f64); 6] = [
            (14, "node_disk_discards_completed_total", 1.0),
            (15, "node_disk_discards_merged_total", 1.0),
            (16, "node_disk_discarded_sectors_total", 1.0),
            (17, "node_disk_discard_time_seconds_total", 0.001),
            (18, "node_disk_flush_requests_total", 1.0),
            (19, "node_disk_flush_requests_time_seconds_total", 0.001),
        ];
        for (i, name, scale) in fields.into_iter().chain(more) {
            if let Some(v) = n(i) {
                out.sample(name, labels!("device" => dev), v * scale);
            }
        }
    }
    Ok(())
}

const DMI: [&str; 17] = [
    "bios_date",
    "bios_release",
    "bios_vendor",
    "bios_version",
    "board_name",
    "board_serial",
    "board_vendor",
    "board_version",
    "chassis_asset_tag",
    "chassis_serial",
    "chassis_vendor",
    "chassis_version",
    "product_name",
    "product_serial",
    "product_uuid",
    "product_version",
    "sys_vendor",
];

pub fn dmi(h: &Host, out: &mut Out) -> Result<(), String> {
    let dir = h.sys.join("class/dmi/id");
    if !dir.exists() {
        return Err("no DMI".into());
    }
    let mut l = labels!();
    for name in DMI {
        let label = if name == "sys_vendor" {
            "system_vendor"
        } else {
            name
        };
        l.push((label, read_trim(&dir.join(name)).unwrap_or_default()));
    }
    out.gauge("node_dmi_info", l, 1.0);
    Ok(())
}

/// hwmon chip names. The chip label is the device's subsystem and name, as
/// node_exporter builds it (`platform_coretemp_0`), or `hwmonN` without one.
pub fn hwmon(h: &Host, out: &mut Out) -> Result<(), String> {
    let dir = h.sys.join("class/hwmon");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let base = entry.path();
        let hw = entry.file_name().to_string_lossy().to_string();
        let device = std::fs::canonicalize(base.join("device")).ok();
        let chip = device
            .as_ref()
            .and_then(|d| {
                let subsystem = std::fs::canonicalize(d.join("subsystem")).ok()?;
                let sub = subsystem.file_name()?.to_string_lossy().to_string();
                let name = d.file_name()?.to_string_lossy().to_string();
                Some(sanitize(&format!("{sub}_{name}")))
            })
            .unwrap_or_else(|| hw.clone());
        super::extra::hwmon_sensors(&base, &chip, out);
        if let Some(name) = read_trim(&base.join("name")) {
            out.gauge(
                "node_hwmon_chip_names",
                labels!("chip" => chip, "chip_name" => name),
                1.0,
            );
        }
    }
    Ok(())
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

pub fn cooling(h: &Host, out: &mut Out) -> Result<(), String> {
    let dir = h.sys.join("class/thermal");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(n) = name.strip_prefix("cooling_device") else {
            continue;
        };
        let base = entry.path();
        let kind = read_trim(&base.join("type")).unwrap_or_default();
        if let Some(v) = read_f64(&base.join("cur_state")) {
            out.gauge(
                "node_cooling_device_cur_state",
                labels!("name" => n, "type" => kind),
                v,
            );
        }
        if let Some(v) = read_f64(&base.join("max_state")) {
            out.gauge(
                "node_cooling_device_max_state",
                labels!("name" => n, "type" => kind),
                v,
            );
        }
    }
    Ok(())
}

pub fn power_supply(h: &Host, out: &mut Out) -> Result<(), String> {
    let dir = h.sys.join("class/power_supply");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let base = entry.path();
        if let Some(v) = read_f64(&base.join("online")) {
            out.gauge(
                "node_power_supply_online",
                labels!("power_supply" => name),
                v,
            );
        }
        let kind = read_trim(&base.join("type")).unwrap_or_default();
        out.gauge(
            "node_power_supply_info",
            labels!("power_supply" => name, "type" => kind),
            1.0,
        );
    }
    Ok(())
}

pub fn selinux(h: &Host, out: &mut Out) -> Result<(), String> {
    let enabled = h.sys.join("fs/selinux").join("enforce").exists();
    out.gauge(
        "node_selinux_enabled",
        labels!(),
        if enabled { 1.0 } else { 0.0 },
    );
    if enabled {
        if let Some(v) = read_f64(&h.sys.join("fs/selinux/enforce")) {
            out.gauge("node_selinux_current_mode", labels!(), v);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partitions_and_virtual_devices_are_excluded() {
        for d in [
            "sda1",
            "vdb2",
            "xvda1",
            "nvme0n1p1",
            "loop0",
            "ram3",
            "zram0",
            "fd0",
        ] {
            assert!(disk_excluded(d), "{d}");
        }
        for d in ["sda", "vdb", "nvme0n1", "dm-0", "sr0", "md0"] {
            assert!(!disk_excluded(d), "{d}");
        }
    }
}
