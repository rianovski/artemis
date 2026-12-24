//! Host metrics with node_exporter's names, labels and units, for every
//! collector today's agent (Alloy's `prometheus.exporter.unix` defaults) runs.
//! Each reads `/proc` and `/sys` of the host through the read-only `/host`
//! mount, into reused strings, once per cycle.

mod extra;
mod fs;
mod misc;
mod net;
mod proc;
mod sys;

use crate::labels;
use crate::model::Out;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub struct Host {
    pub root: PathBuf,
    pub proc: PathBuf,
    pub sys: PathBuf,
    /// A VM or bare-metal host: today's VM package also leaves out
    /// container and runtime mounts and virtual interfaces.
    pub vm: bool,
}

impl Host {
    pub fn new(root: &Path) -> Host {
        Host {
            root: root.to_path_buf(),
            proc: root.join("proc"),
            sys: root.join("sys"),
            vm: false,
        }
    }
}

/// Virtual interfaces today's VM package leaves out (`netdev` and `netclass`).
pub fn vm_device_excluded(dev: &str) -> bool {
    dev == "lo"
        || [
            "veth", "cali", "cni", "flannel", "vxlan", "tunl", "docker", "br-", "kube-",
        ]
        .iter()
        .any(|p| dev.starts_with(p))
}

type Collector = fn(&Host, &mut Out) -> Result<(), String>;

/// node_exporter's collector names, so `node_scrape_collector_*` match.
const COLLECTORS: &[(&str, Collector)] = &[
    ("addresses", net::addresses),
    ("arp", net::arp),
    ("conntrack", proc::conntrack),
    ("cpu", proc::cpu),
    ("diskstats", sys::diskstats),
    ("dmi", sys::dmi),
    ("entropy", proc::entropy),
    ("filefd", proc::filefd),
    ("filesystem", fs::filesystem),
    ("hwmon", sys::hwmon),
    ("loadavg", proc::loadavg),
    ("meminfo", proc::meminfo),
    ("netclass", net::netclass),
    ("netdev", net::netdev),
    ("netstat", net::netstat),
    ("nfs", extra::nfs),
    ("os", misc::os),
    ("powersupplyclass", sys::power_supply),
    ("pressure", proc::pressure),
    ("processes", proc::processes),
    ("schedstat", proc::schedstat),
    ("selinux", sys::selinux),
    ("sockstat", net::sockstat),
    ("softnet", net::softnet),
    ("stat", proc::stat),
    ("thermal_zone", sys::cooling),
    ("time", misc::time),
    ("timex", misc::timex),
    ("udp_queues", net::udp_queues),
    ("uname", misc::uname),
    ("vmstat", proc::vmstat),
    ("xfs", extra::xfs),
];

pub fn collect(host: &Host, out: &mut Out) {
    for (name, collector) in COLLECTORS {
        let started = Instant::now();
        let ok = match collector(host, out) {
            Ok(()) => 1.0,
            Err(e) => {
                crate::log::warn("collector failed", &[("collector", name), ("err", &e)]);
                0.0
            }
        };
        out.gauge(
            "node_scrape_collector_duration_seconds",
            labels!("collector" => name),
            started.elapsed().as_secs_f64(),
        );
        out.gauge(
            "node_scrape_collector_success",
            labels!("collector" => name),
            ok,
        );
    }
}

pub(crate) fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

pub(crate) fn read_trim(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
}

pub(crate) fn read_f64(path: &Path) -> Option<f64> {
    read_trim(path).and_then(|s| s.parse().ok())
}
