//! Network collectors. They read the host network namespace through the
//! host's PID 1 (`/host/proc/1/net`), so they report the node's interfaces
//! even when the agent itself runs in a pod network.

use super::{read, read_trim, Host};
use crate::labels;
use crate::model::Out;
use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use std::path::PathBuf;

/// A container host has an address for each bridge.
const MAX_ADDRESSES: usize = 32;

fn net(h: &Host) -> PathBuf {
    h.proc.join("1/net")
}

pub fn arp(h: &Host, out: &mut Out) -> Result<(), String> {
    let s = read(&net(h).join("arp"))?;
    let mut by_device: BTreeMap<&str, f64> = BTreeMap::new();
    for line in s.lines().skip(1) {
        if let Some(dev) = line.split_whitespace().nth(5) {
            *by_device.entry(dev).or_default() += 1.0;
        }
    }
    for (dev, n) in by_device {
        out.gauge("node_arp_entries", labels!("device" => dev), n);
    }
    Ok(())
}

const RECEIVE: [&str; 8] = [
    "bytes",
    "packets",
    "errs",
    "drop",
    "fifo",
    "frame",
    "compressed",
    "multicast",
];
const TRANSMIT: [&str; 8] = [
    "bytes",
    "packets",
    "errs",
    "drop",
    "fifo",
    "colls",
    "carrier",
    "compressed",
];

pub fn netdev(h: &Host, out: &mut Out) -> Result<(), String> {
    let s = read(&net(h).join("dev"))?;
    for line in s.lines().skip(2) {
        let Some((dev, rest)) = line.split_once(':') else {
            continue;
        };
        let dev = dev.trim();
        if h.vm && super::vm_device_excluded(dev) {
            continue;
        }
        let v: Vec<f64> = rest
            .split_whitespace()
            .filter_map(|x| x.parse().ok())
            .collect();
        if v.len() < 16 {
            continue;
        }
        for (i, field) in RECEIVE.iter().enumerate() {
            out.counter(
                format!("node_network_receive_{field}_total"),
                labels!("device" => dev),
                v[i],
            );
        }
        for (i, field) in TRANSMIT.iter().enumerate() {
            out.counter(
                format!("node_network_transmit_{field}_total"),
                labels!("device" => dev),
                v[8 + i],
            );
        }
    }
    Ok(())
}

/// /sys/class/net attributes, as node_exporter's netclass collector names them.
const NETCLASS: [(&str, &str); 13] = [
    ("addr_assign_type", "node_network_address_assign_type"),
    ("carrier", "node_network_carrier"),
    ("carrier_changes", "node_network_carrier_changes_total"),
    (
        "carrier_down_count",
        "node_network_carrier_down_changes_total",
    ),
    ("carrier_up_count", "node_network_carrier_up_changes_total"),
    ("dev_id", "node_network_device_id"),
    ("dormant", "node_network_dormant"),
    ("flags", "node_network_flags"),
    ("ifindex", "node_network_iface_id"),
    ("iflink", "node_network_iface_link"),
    ("link_mode", "node_network_iface_link_mode"),
    ("mtu", "node_network_mtu_bytes"),
    ("name_assign_type", "node_network_name_assign_type"),
];

fn parse_number(s: &str) -> Option<f64> {
    match s.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).ok().map(|v| v as f64),
        None => s.parse().ok(),
    }
}

pub fn netclass(h: &Host, out: &mut Out) -> Result<(), String> {
    let dir = h.sys.join("class/net");
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries.flatten() {
        let dev = entry.file_name().to_string_lossy().to_string();
        if h.vm && super::vm_device_excluded(&dev) {
            continue;
        }
        let base = dir.join(&dev);
        let attr = |name: &str| read_trim(&base.join(name));
        for (file, metric) in NETCLASS {
            if let Some(v) = attr(file).as_deref().and_then(parse_number) {
                out.sample(metric, labels!("device" => dev), v);
            }
        }
        for (file, metric) in [
            ("netdev_group", "node_network_net_dev_group"),
            ("type", "node_network_protocol_type"),
            ("tx_queue_len", "node_network_transmit_queue_length"),
        ] {
            if let Some(v) = attr(file).as_deref().and_then(parse_number) {
                out.gauge(metric, labels!("device" => dev), v);
            }
        }
        if let Some(speed) = attr("speed")
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|s| *s >= 0.0)
        {
            out.gauge(
                "node_network_speed_bytes",
                labels!("device" => dev),
                speed * 125_000.0,
            );
        }
        if let Some(v) = attr("statistics/rx_nohandler").and_then(|v| v.parse::<f64>().ok()) {
            out.counter(
                "node_network_receive_nohandler_total",
                labels!("device" => dev),
                v,
            );
        }
        let operstate = attr("operstate").unwrap_or_default();
        out.gauge(
            "node_network_up",
            labels!("device" => dev),
            if operstate == "up" { 1.0 } else { 0.0 },
        );
        let flags = attr("flags")
            .as_deref()
            .and_then(parse_number)
            .unwrap_or(0.0) as u64;
        out.gauge(
            "node_network_info",
            labels!(
                "device" => dev,
                "address" => attr("address").unwrap_or_default(),
                "broadcast" => attr("broadcast").unwrap_or_default(),
                "duplex" => attr("duplex").unwrap_or_default(),
                "operstate" => operstate,
                "adminstate" => if flags & 1 == 1 { "up" } else { "down" },
            ),
            1.0,
        );
    }
    Ok(())
}

/// The machine's own IPv4 addresses, from the kernel's routing trie: each is
/// the `|--` line above a `/32 host LOCAL`.
fn local_addresses(fib_trie: &str) -> BTreeSet<Ipv4Addr> {
    let (mut out, mut leaf) = (BTreeSet::new(), None);
    for line in fib_trie.lines() {
        let line = line.trim();
        if let Some(ip) = line.strip_prefix("|-- ") {
            leaf = ip.parse::<Ipv4Addr>().ok();
        } else if line == "/32 host LOCAL" {
            out.extend(leaf.filter(|ip| !ip.is_loopback() && !ip.is_link_local()));
        }
    }
    out
}

/// Not one of node_exporter's: `artemis_host_address{address}`, by which the
/// hub knows a login or a database session from this machine as its own. A
/// Kubernetes node's is in `kube_node_info`, and kube-proxy may give it every
/// service's address as well.
pub fn addresses(h: &Host, out: &mut Out) -> Result<(), String> {
    if !h.vm {
        return Ok(());
    }
    let trie = read(&net(h).join("fib_trie"))?;
    for ip in local_addresses(&trie).into_iter().take(MAX_ADDRESSES) {
        out.gauge(
            "artemis_host_address",
            labels!("address" => ip.to_string()),
            1.0,
        );
    }
    Ok(())
}

/// node_exporter's default `--collector.netstat.fields`.
fn netstat_field(name: &str) -> bool {
    let (proto, field) = name.split_once('_').unwrap_or((name, ""));
    field.ends_with("InErrors")
        || field.ends_with("InErrs")
        || name == "Ip_Forwarding"
        || (matches!(proto, "Ip6" | "IpExt") && matches!(field, "InOctets" | "OutOctets"))
        || (matches!(proto, "Icmp" | "Icmp6") && matches!(field, "InMsgs" | "OutMsgs"))
        || (proto == "TcpExt"
            && (field.starts_with("Listen")
                || field.starts_with("Syncookies")
                || matches!(
                    field,
                    "TCPSynRetrans" | "TCPTimeouts" | "TCPOFOQueue" | "TCPRcvQDrop"
                )))
        || (proto == "Tcp"
            && matches!(
                field,
                "ActiveOpens"
                    | "InSegs"
                    | "OutSegs"
                    | "OutRsts"
                    | "PassiveOpens"
                    | "RetransSegs"
                    | "CurrEstab"
            ))
        || (matches!(proto, "Udp" | "Udp6")
            && matches!(
                field,
                "InDatagrams" | "OutDatagrams" | "NoPorts" | "RcvbufErrors" | "SndbufErrors"
            ))
}

/// /proc/net/netstat and /proc/net/snmp: pairs of header and value lines.
fn paired(s: &str, out: &mut BTreeMap<String, f64>) {
    let lines: Vec<&str> = s.lines().collect();
    for pair in lines.chunks(2) {
        let [names, values] = pair else { continue };
        let (Some((proto, names)), Some((_, values))) =
            (names.split_once(':'), values.split_once(':'))
        else {
            continue;
        };
        for (n, v) in names.split_whitespace().zip(values.split_whitespace()) {
            if let Ok(v) = v.parse() {
                out.insert(format!("{proto}_{n}"), v);
            }
        }
    }
}

/// /proc/net/snmp6: `Ip6InOctets 123`, the protocol being the leading
/// letters and digits before the first capital after them.
fn snmp6(s: &str, out: &mut BTreeMap<String, f64>) {
    for line in s.lines() {
        let mut f = line.split_whitespace();
        let (Some(key), Some(v)) = (f.next(), f.next()) else {
            continue;
        };
        let split = key
            .char_indices()
            .skip(1)
            .find(|(i, c)| {
                c.is_ascii_uppercase() && key[..*i].ends_with(|p: char| p.is_ascii_digit())
            })
            .map(|(i, _)| i);
        let Some(i) = split else { continue };
        if let Ok(v) = v.parse() {
            out.insert(format!("{}_{}", &key[..i], &key[i..]), v);
        }
    }
}

pub fn netstat(h: &Host, out: &mut Out) -> Result<(), String> {
    let mut all = BTreeMap::new();
    paired(&read(&net(h).join("netstat"))?, &mut all);
    paired(&read(&net(h).join("snmp"))?, &mut all);
    if let Ok(s) = read(&net(h).join("snmp6")) {
        snmp6(&s, &mut all);
    }
    for (name, v) in all.into_iter().filter(|(n, _)| netstat_field(n)) {
        out.gauge(format!("node_netstat_{name}"), labels!(), v);
    }
    Ok(())
}

pub fn sockstat(h: &Host, out: &mut Out) -> Result<(), String> {
    let page = 4096.0;
    for file in ["sockstat", "sockstat6"] {
        let Ok(s) = read(&net(h).join(file)) else {
            if file == "sockstat" {
                return Err("no sockstat".into());
            }
            continue;
        };
        for line in s.lines() {
            let Some((proto, rest)) = line.split_once(':') else {
                continue;
            };
            let f: Vec<&str> = rest.split_whitespace().collect();
            for kv in f.chunks(2) {
                let [k, v] = kv else { continue };
                let Ok(v) = v.parse::<f64>() else { continue };
                if proto == "sockets" {
                    out.gauge(format!("node_sockstat_sockets_{k}"), labels!(), v);
                    continue;
                }
                out.gauge(format!("node_sockstat_{proto}_{k}"), labels!(), v);
                if *k == "mem" && matches!(proto, "TCP" | "UDP") {
                    out.gauge(
                        format!("node_sockstat_{proto}_mem_bytes"),
                        labels!(),
                        v * page,
                    );
                }
            }
        }
    }
    Ok(())
}

pub fn softnet(h: &Host, out: &mut Out) -> Result<(), String> {
    let s = read(&net(h).join("softnet_stat"))?;
    for (row, line) in s.lines().enumerate() {
        let v: Vec<u64> = line
            .split_whitespace()
            .filter_map(|x| u64::from_str_radix(x, 16).ok())
            .collect();
        if v.len() < 11 {
            continue;
        }
        let cpu = v
            .get(12)
            .map(|c| c.to_string())
            .unwrap_or_else(|| row.to_string());
        let l = || labels!("cpu" => cpu);
        out.counter("node_softnet_processed_total", l(), v[0] as f64);
        out.counter("node_softnet_dropped_total", l(), v[1] as f64);
        out.counter("node_softnet_times_squeezed_total", l(), v[2] as f64);
        out.counter("node_softnet_cpu_collision_total", l(), v[8] as f64);
        out.counter("node_softnet_received_rps_total", l(), v[9] as f64);
        out.counter("node_softnet_flow_limit_count_total", l(), v[10] as f64);
        if let Some(backlog) = v.get(11) {
            out.gauge("node_softnet_backlog_len", l(), *backlog as f64);
        }
    }
    Ok(())
}

pub fn udp_queues(h: &Host, out: &mut Out) -> Result<(), String> {
    for (file, ip) in [("udp", "v4"), ("udp6", "v6")] {
        let Ok(s) = read(&net(h).join(file)) else {
            continue;
        };
        let (mut tx, mut rx) = (0u64, 0u64);
        for line in s.lines().skip(1) {
            if let Some(q) = line.split_whitespace().nth(4) {
                if let Some((t, r)) = q.split_once(':') {
                    tx += u64::from_str_radix(t, 16).unwrap_or(0);
                    rx += u64::from_str_radix(r, 16).unwrap_or(0);
                }
            }
        }
        out.gauge(
            "node_udp_queues",
            labels!("ip" => ip, "queue" => "tx"),
            tx as f64,
        );
        out.gauge(
            "node_udp_queues",
            labels!("ip" => ip, "queue" => "rx"),
            rx as f64,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_knows_its_own_addresses() {
        let trie = "Main:
  +-- 0.0.0.0/0 3 0 5
     |-- 0.0.0.0
        /0 universe UNICAST
        |-- 127.0.0.1
           /32 host LOCAL
     +-- 10.20.4.0/24 2 0 2
        |-- 10.20.4.0
           /24 link UNICAST
        |-- 10.20.4.17
           /32 host LOCAL
        |-- 10.20.4.255
           /32 link BROADCAST
        |-- 169.254.3.4
           /32 host LOCAL
Local:
        |-- 10.20.4.17
           /32 host LOCAL
";
        let found: Vec<String> = local_addresses(trie)
            .iter()
            .map(|a| a.to_string())
            .collect();
        assert_eq!(found, ["10.20.4.17"]);
    }

    #[test]
    fn netstat_fields_match_node_exporter_defaults() {
        for f in [
            "Tcp_RetransSegs",
            "TcpExt_ListenDrops",
            "Udp6_NoPorts",
            "Ip6_InOctets",
            "Icmp_InErrors",
            "UdpLite_InErrors",
            "Ip_Forwarding",
        ] {
            assert!(netstat_field(f), "{f}");
        }
        for f in ["Tcp_MaxConn", "TcpExt_TCPHPHits", "Ip_InReceives"] {
            assert!(!netstat_field(f), "{f}");
        }
    }

    #[test]
    fn snmp6_splits_the_protocol() {
        let mut m = BTreeMap::new();
        snmp6(
            "Ip6InOctets 10\nUdpLite6InErrors 2\nIcmp6OutMsgs 3\n",
            &mut m,
        );
        assert_eq!(m.get("Ip6_InOctets"), Some(&10.0));
        assert_eq!(m.get("UdpLite6_InErrors"), Some(&2.0));
        assert_eq!(m.get("Icmp6_OutMsgs"), Some(&3.0));
    }

    #[test]
    fn paired_reads_header_and_value_lines() {
        let mut m = BTreeMap::new();
        paired("Tcp: RtoAlgorithm RetransSegs\nTcp: 1 42\n", &mut m);
        assert_eq!(m.get("Tcp_RetransSegs"), Some(&42.0));
    }
}
