//! Filesystem sizes, from the host's mount table and statvfs, with the
//! exclusions of Alloy's `prometheus.exporter.unix` defaults.

use super::{read, Host};
use crate::labels;
use crate::model::Out;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

fn mount_excluded(mountpoint: &str) -> bool {
    let under = |p: &str| mountpoint == p || mountpoint.starts_with(&format!("{p}/"));
    under("/dev")
        || under("/proc")
        || under("/sys")
        || mountpoint.starts_with("/run/credentials/")
        || mountpoint.starts_with("/var/lib/docker/")
}

/// Today's VM package also leaves out /run, container runtime state and
/// its own state, and tmpfs.
fn vm_excluded(mountpoint: &str, fstype: &str) -> bool {
    let under = |p: &str| mountpoint == p || mountpoint.starts_with(&format!("{p}/"));
    fstype == "tmpfs"
        || under("/run")
        || [
            "docker",
            "kubelet",
            "containerd",
            "rancher",
            "unified-agent",
            "artemis-sensor",
        ]
        .iter()
        .any(|d| under(&format!("/var/lib/{d}")))
}

const FS_EXCLUDED: [&str; 22] = [
    "autofs",
    "binfmt_misc",
    "bpf",
    "cgroup",
    "cgroup2",
    "configfs",
    "debugfs",
    "devpts",
    "devtmpfs",
    "fusectl",
    "hugetlbfs",
    "iso9660",
    "mqueue",
    "nsfs",
    "overlay",
    "proc",
    "procfs",
    "pstore",
    "rpc_pipefs",
    "securityfs",
    "selinuxfs",
    "squashfs",
];

fn fstype_excluded(fstype: &str) -> bool {
    FS_EXCLUDED.contains(&fstype) || fstype == "sysfs" || fstype == "tracefs"
}

/// Network filesystems can hang statvfs; they are asked from a helper
/// thread with a timeout so one dead mount cannot stall the agent.
fn remote(fstype: &str) -> bool {
    fstype.starts_with("nfs")
        || fstype.starts_with("cifs")
        || fstype.starts_with("smb")
        || fstype.starts_with("fuse")
        || fstype == "ceph"
}

/// mountinfo escapes space, tab, newline and backslash as octal.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            let v = (b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0');
            out.push(v as char);
            i += 4;
        } else {
            out.push(b[i] as char);
            i += 1;
        }
    }
    out
}

pub struct Mount {
    pub device: String,
    pub mountpoint: String,
    pub fstype: String,
    pub readonly: bool,
    /// `major:minor` of the mounted device.
    pub dev: String,
}

pub fn parse_mountinfo(s: &str) -> Vec<Mount> {
    let mut mounts = Vec::new();
    for line in s.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let l: Vec<&str> = left.split(' ').collect();
        let r: Vec<&str> = right.split(' ').collect();
        if l.len() < 6 || r.len() < 2 {
            continue;
        }
        let readonly = l[5].split(',').any(|o| o == "ro");
        mounts.push(Mount {
            device: unescape(r[1]),
            mountpoint: unescape(l[4]),
            fstype: r[0].to_string(),
            readonly,
            dev: l[2].to_string(),
        });
    }
    mounts
}

struct Stat {
    size: f64,
    free: f64,
    avail: f64,
    files: f64,
    files_free: f64,
}

#[cfg(not(unix))]
fn statvfs(_path: &Path) -> Option<Stat> {
    None
}

#[cfg(unix)]
fn statvfs(path: &Path) -> Option<Stat> {
    let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid NUL-terminated path and s a writable statvfs.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let frsize = s.f_frsize as f64;
    Some(Stat {
        size: s.f_blocks as f64 * frsize,
        free: s.f_bfree as f64 * frsize,
        avail: s.f_bavail as f64 * frsize,
        files: s.f_files as f64,
        files_free: s.f_ffree as f64,
    })
}

fn statvfs_with_timeout(path: &Path) -> Option<Stat> {
    let (tx, rx) = mpsc::channel();
    let p = path.to_path_buf();
    std::thread::spawn(move || {
        let _ = tx.send(statvfs(&p));
    });
    rx.recv_timeout(Duration::from_secs(5)).ok().flatten()
}

pub fn filesystem(h: &Host, out: &mut Out) -> Result<(), String> {
    let mounts = parse_mountinfo(&read(&h.proc.join("1/mountinfo"))?);
    let mut seen = std::collections::HashSet::new();
    for m in mounts {
        if mount_excluded(&m.mountpoint)
            || fstype_excluded(&m.fstype)
            || (h.vm && vm_excluded(&m.mountpoint, &m.fstype))
            || !seen.insert((m.device.clone(), m.mountpoint.clone()))
        {
            continue;
        }
        let path = h.root.join(m.mountpoint.trim_start_matches('/'));
        let stat = if remote(&m.fstype) {
            statvfs_with_timeout(&path)
        } else {
            statvfs(&path)
        };
        let l =
            || labels!("device" => m.device, "fstype" => m.fstype, "mountpoint" => m.mountpoint);
        let (major, minor) = m.dev.split_once(':').unwrap_or(("", ""));
        out.gauge(
            "node_filesystem_mount_info",
            labels!("device" => m.device, "major" => major, "minor" => minor, "mountpoint" => m.mountpoint),
            1.0,
        );
        out.gauge(
            "node_filesystem_readonly",
            l(),
            if m.readonly { 1.0 } else { 0.0 },
        );
        match stat {
            Some(s) => {
                out.gauge("node_filesystem_device_error", l(), 0.0);
                out.gauge("node_filesystem_size_bytes", l(), s.size);
                out.gauge("node_filesystem_free_bytes", l(), s.free);
                out.gauge("node_filesystem_avail_bytes", l(), s.avail);
                out.gauge("node_filesystem_files", l(), s.files);
                out.gauge("node_filesystem_files_free", l(), s.files_free);
            }
            None => out.gauge("node_filesystem_device_error", l(), 1.0),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mountinfo_is_parsed_and_unescaped() {
        let s = "36 25 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n\
                 40 36 0:5 / /mnt/a\\040b ro,nosuid - tmpfs tmpfs rw\n";
        let m = parse_mountinfo(s);
        assert_eq!(m.len(), 2);
        assert_eq!(
            (m[0].device.as_str(), m[0].fstype.as_str(), m[0].readonly),
            ("/dev/sda1", "ext4", false)
        );
        assert_eq!(m[1].mountpoint, "/mnt/a b");
        assert!(m[1].readonly);
    }

    #[test]
    fn exclusions_match_the_defaults() {
        assert!(
            mount_excluded("/proc/sys")
                && mount_excluded("/dev")
                && mount_excluded("/var/lib/docker/overlay2/x")
        );
        assert!(!mount_excluded("/var/lib/kubelet/pods/x") && !mount_excluded("/devices"));
        assert!(vm_excluded("/run/user/0", "ext4") && vm_excluded("/var/lib/containerd", "xfs"));
        assert!(vm_excluded("/dev/shm", "tmpfs") && !vm_excluded("/var/lib/pgsql", "xfs"));
        assert!(
            fstype_excluded("overlay")
                && fstype_excluded("cgroup2")
                && !fstype_excluded("tmpfs")
                && !fstype_excluded("ext4")
        );
    }
}
