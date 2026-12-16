//! Collectors that produce data only on some hosts: XFS, the NFS client,
//! netfilter conntrack statistics, hwmon sensors. Names follow
//! node_exporter, checked against the node-exporter already running on
//! lab-k3s's Rocky and Ubuntu 20.04 nodes.

use super::{read, read_f64, read_trim, Host};
use crate::labels;
use crate::model::Out;

/// /sys/fs/xfs/<device>/stats/stats line prefixes and the metric of each field.
const XFS: &[(&str, &[&str])] = &[
    (
        "extent_alloc",
        &[
            "extent_allocation_extents_allocated",
            "extent_allocation_blocks_allocated",
            "extent_allocation_extents_freed",
            "extent_allocation_blocks_freed",
        ],
    ),
    (
        "abt",
        &[
            "allocation_btree_lookups",
            "allocation_btree_compares",
            "allocation_btree_records_inserted",
            "allocation_btree_records_deleted",
        ],
    ),
    (
        "blk_map",
        &[
            "block_mapping_reads",
            "block_mapping_writes",
            "block_mapping_unmaps",
            "block_mapping_extent_list_insertions",
            "block_mapping_extent_list_deletions",
            "block_mapping_extent_list_lookups",
            "block_mapping_extent_list_compares",
        ],
    ),
    (
        "bmbt",
        &[
            "block_map_btree_lookups",
            "block_map_btree_compares",
            "block_map_btree_records_inserted",
            "block_map_btree_records_deleted",
        ],
    ),
    (
        "dir",
        &[
            "directory_operation_lookup",
            "directory_operation_create",
            "directory_operation_remove",
            "directory_operation_getdents",
        ],
    ),
    (
        "ig",
        &[
            "inode_operation_attempts",
            "inode_operation_found",
            "inode_operation_recycled",
            "inode_operation_missed",
            "inode_operation_duplicates",
            "inode_operation_reclaims",
            "inode_operation_attribute_changes",
        ],
    ),
    (
        "vnodes",
        &[
            "vnode_active",
            "vnode_allocate",
            "vnode_get",
            "vnode_hold",
            "vnode_release",
            "vnode_reclaim",
            "vnode_remove",
        ],
    ),
    ("rw", &["write_calls", "read_calls"]),
];

pub fn parse_xfs(stats: &str, device: &str, out: &mut Out) {
    for line in stats.lines() {
        let mut f = line.split_whitespace();
        let Some(prefix) = f.next() else { continue };
        let Some((_, names)) = XFS.iter().find(|(p, _)| *p == prefix) else {
            continue;
        };
        for (name, v) in names.iter().zip(f) {
            if let Ok(v) = v.parse::<f64>() {
                out.counter(
                    format!("node_xfs_{name}_total"),
                    labels!("device" => device),
                    v,
                );
            }
        }
    }
}

pub fn xfs(h: &Host, out: &mut Out) -> Result<(), String> {
    let dir = h.sys.join("fs/xfs");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(());
    };
    for e in entries.flatten() {
        let device = e.file_name().to_string_lossy().to_string();
        if device == "stats" {
            continue;
        }
        if let Ok(s) = read(&e.path().join("stats/stats")) {
            parse_xfs(&s, &device, out);
        }
    }
    Ok(())
}

const NFS_V2: &[&str] = &[
    "Null", "GetAttr", "SetAttr", "Root", "Lookup", "ReadLink", "Read", "WrCache", "Write",
    "Create", "Remove", "Rename", "Link", "SymLink", "MkDir", "RmDir", "ReadDir", "FsStat",
];
const NFS_V3: &[&str] = &[
    "Null",
    "GetAttr",
    "SetAttr",
    "Lookup",
    "Access",
    "ReadLink",
    "Read",
    "Write",
    "Create",
    "MkDir",
    "SymLink",
    "MkNod",
    "Remove",
    "RmDir",
    "Rename",
    "Link",
    "ReadDir",
    "ReadDirPlus",
    "FsStat",
    "FsInfo",
    "PathConf",
    "Commit",
];
const NFS_V4: &[&str] = &[
    "Null",
    "Read",
    "Write",
    "Commit",
    "Open",
    "OpenConfirm",
    "OpenNoattr",
    "OpenDowngrade",
    "Close",
    "Setattr",
    "FsInfo",
    "Renew",
    "SetClientID",
    "SetClientIDConfirm",
    "Lock",
    "Lockt",
    "Locku",
    "Access",
    "Getattr",
    "Lookup",
    "LookupRoot",
    "Remove",
    "Rename",
    "Link",
    "Symlink",
    "Create",
    "Pathconf",
    "StatFs",
    "ReadLink",
    "ReadDir",
    "ServerCaps",
    "DelegReturn",
    "GetACL",
    "SetACL",
    "FsLocations",
    "ReleaseLockowner",
    "Secinfo",
    "FsidPresent",
    "ExchangeID",
    "CreateSession",
    "DestroySession",
    "Sequence",
    "GetLeaseTime",
    "ReclaimComplete",
    "LayoutGet",
    "GetDeviceInfo",
    "LayoutCommit",
    "LayoutReturn",
    "SecinfoNoName",
    "TestStateID",
    "FreeStateID",
    "GetDeviceList",
    "BindConnToSession",
    "DestroyClientID",
    "Seek",
    "Allocate",
    "DeAllocate",
    "LayoutStats",
    "Clone",
];

pub fn parse_nfs(s: &str, out: &mut Out) {
    for line in s.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let n = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok());
        match f.first().copied() {
            Some("net") => {
                if let Some(v) = n(2) {
                    out.counter("node_nfs_packets_total", labels!("protocol" => "udp"), v);
                }
                if let Some(v) = n(3) {
                    out.counter("node_nfs_packets_total", labels!("protocol" => "tcp"), v);
                }
                if let Some(v) = n(4) {
                    out.counter("node_nfs_connections_total", labels!(), v);
                }
            }
            Some("rpc") => {
                for (i, name) in [
                    (1, "node_nfs_rpcs_total"),
                    (2, "node_nfs_rpc_retransmissions_total"),
                    (3, "node_nfs_rpc_authentication_refreshes_total"),
                ] {
                    if let Some(v) = n(i) {
                        out.counter(name, labels!(), v);
                    }
                }
            }
            Some(p @ ("proc2" | "proc3" | "proc4")) => {
                let (proto, names) = match p {
                    "proc2" => ("2", NFS_V2),
                    "proc3" => ("3", NFS_V3),
                    _ => ("4", NFS_V4),
                };
                // f[1] is the count of values that follow.
                for (name, v) in names.iter().zip(f.iter().skip(2)) {
                    if let Ok(v) = v.parse::<f64>() {
                        out.counter(
                            "node_nfs_requests_total",
                            labels!("method" => name, "proto" => proto),
                            v,
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

pub fn nfs(h: &Host, out: &mut Out) -> Result<(), String> {
    if let Ok(s) = read(&h.proc.join("1/net/rpc/nfs")) {
        parse_nfs(&s, out);
    }
    Ok(())
}

/// Per-CPU counters in /proc/net/stat/nf_conntrack, summed, as node_exporter
/// reports them from netlink.
pub fn parse_conntrack_stat(s: &str, out: &mut Out) {
    let mut lines = s.lines();
    let Some(header) = lines.next() else { return };
    let names: Vec<&str> = header.split_whitespace().collect();
    let mut sums = vec![0u64; names.len()];
    for line in lines {
        for (i, v) in line.split_whitespace().enumerate().take(names.len()) {
            sums[i] += u64::from_str_radix(v, 16).unwrap_or(0);
        }
    }
    for (name, sum) in names.iter().zip(sums) {
        if matches!(
            *name,
            "found"
                | "invalid"
                | "ignore"
                | "insert"
                | "insert_failed"
                | "drop"
                | "early_drop"
                | "search_restart"
        ) {
            out.gauge(
                format!("node_nf_conntrack_stat_{name}"),
                labels!(),
                sum as f64,
            );
        }
    }
}

pub fn conntrack_stat(h: &Host, out: &mut Out) {
    if let Ok(s) = read(&h.proc.join("1/net/stat/nf_conntrack")) {
        parse_conntrack_stat(&s, out);
    }
}

/// hwmon sensors: labels and temperatures.
pub fn hwmon_sensors(base: &std::path::Path, chip: &str, out: &mut Out) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for e in entries.flatten() {
        let file = e.file_name().to_string_lossy().to_string();
        if let Some(sensor) = file.strip_suffix("_label") {
            if let Some(label) = read_trim(&e.path()) {
                out.gauge(
                    "node_hwmon_sensor_label",
                    labels!("chip" => chip, "label" => label, "sensor" => sensor),
                    1.0,
                );
            }
        }
        if let Some(sensor) = file
            .strip_suffix("_input")
            .filter(|s| s.starts_with("temp"))
        {
            if let Some(v) = read_f64(&e.path()) {
                out.gauge(
                    "node_hwmon_temp_celsius",
                    labels!("chip" => chip, "sensor" => sensor),
                    v / 1000.0,
                );
            }
            for (suffix, name) in [
                ("_max", "node_hwmon_temp_max_celsius"),
                ("_crit", "node_hwmon_temp_crit_celsius"),
            ] {
                if let Some(v) = read_f64(&base.join(format!("{sensor}{suffix}"))) {
                    out.gauge(
                        name,
                        labels!("chip" => chip, "sensor" => sensor),
                        v / 1000.0,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xfs_lines_map_to_node_exporter_names() {
        let mut out = Out::default();
        parse_xfs(
            "extent_alloc 1 2 3 4\nrw 10 20\nunknown 1\n",
            "sda1",
            &mut out,
        );
        assert_eq!(
            out.families["node_xfs_extent_allocation_blocks_freed_total"].points[0].1,
            4.0
        );
        assert_eq!(out.families["node_xfs_read_calls_total"].points[0].1, 20.0);
        assert_eq!(out.series(), 6);
    }

    #[test]
    fn nfs_client_stats_parse() {
        let mut out = Out::default();
        parse_nfs(
            "net 0 5 7 2\nrpc 100 3 1\nproc3 22 0 10 0 4 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n",
            &mut out,
        );
        let req = &out.families["node_nfs_requests_total"].points;
        assert_eq!(req.len(), 22);
        assert!(req
            .iter()
            .any(|(l, v)| *v == 10.0 && l.contains(&("method", "GetAttr".into()))));
        assert_eq!(
            out.families["node_nfs_rpc_retransmissions_total"].points[0].1,
            3.0
        );
        assert_eq!(out.families["node_nfs_packets_total"].points.len(), 2);
    }

    #[test]
    fn conntrack_stats_sum_over_cpus() {
        let mut out = Out::default();
        parse_conntrack_stat("entries searched found new invalid ignore delete delete_list insert insert_failed drop early_drop\n00000001 0 a 0 1 0 0 0 0 0 2 0\n00000001 0 5 0 1 0 0 0 0 0 0 0\n", &mut out);
        assert_eq!(
            out.families["node_nf_conntrack_stat_found"].points[0].1,
            15.0
        );
        assert_eq!(out.families["node_nf_conntrack_stat_drop"].points[0].1, 2.0);
        assert!(!out.families.contains_key("node_nf_conntrack_stat_entries"));
    }
}
