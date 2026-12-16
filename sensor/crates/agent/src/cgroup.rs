//! Container metrics with cAdvisor's names and semantics, read straight from
//! the cgroup filesystem (v1 and v2) instead of the kubelet's cAdvisor
//! endpoint. Every pod cgroup and every container cgroup under it becomes a
//! series with cAdvisor's `id` (the cgroup path); a container the pod's
//! status names gets its `container` label, the sandbox does not.

use crate::kube::Pod;
use crate::labels;
use crate::model::{Labels, Out};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub enum Layout {
    V2 {
        root: PathBuf,
    },
    V1 {
        cpuacct: PathBuf,
        cpu: PathBuf,
        memory: PathBuf,
    },
}

impl Layout {
    pub fn detect(host_root: &Path) -> Option<Layout> {
        let fs = host_root.join("sys/fs/cgroup");
        if fs.join("cgroup.controllers").exists() {
            return Some(Layout::V2 { root: fs });
        }
        let pick = |names: &[&str]| names.iter().map(|n| fs.join(n)).find(|p| p.exists());
        Some(Layout::V1 {
            cpuacct: pick(&["cpu,cpuacct", "cpuacct,cpu", "cpuacct"])?,
            cpu: pick(&["cpu,cpuacct", "cpuacct,cpu", "cpu"])?,
            memory: pick(&["memory"])?,
        })
    }

    /// The hierarchy the pod tree is walked in.
    fn walk_root(&self) -> &Path {
        match self {
            Layout::V2 { root } => root,
            Layout::V1 { cpuacct, .. } => cpuacct,
        }
    }
}

/// The pod UID in a cgroup directory name: `pod<uid>` (cgroupfs) or
/// `kubepods-<qos>-pod<uid_with_underscores>.slice` (systemd).
pub fn pod_uid(name: &str) -> Option<String> {
    let i = name.rfind("pod")?;
    let uid = name[i + 3..].trim_end_matches(".slice").replace('_', "-");
    (uid.len() == 36 && uid.bytes().filter(|b| *b == b'-').count() == 4).then_some(uid)
}

/// The container ID in a cgroup directory name: the last run of 64 hex
/// digits (`cri-containerd-<id>.scope`, `docker-<id>.scope`, `<id>`).
pub fn container_id(name: &str) -> Option<&str> {
    let b = name.as_bytes();
    let mut end = b.len();
    while end >= 64 {
        let start = end - 64;
        if b[start..end].iter().all(|c| c.is_ascii_hexdigit())
            && (start == 0 || !b[start - 1].is_ascii_hexdigit())
        {
            return Some(&name[start..end]);
        }
        end -= 1;
    }
    None
}

/// Pod cgroup directories under the kubepods tree (at most three levels:
/// kubepods / qos / pod), as paths relative to the hierarchy root.
fn pod_dirs(root: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = ["kubepods.slice", "kubepods"]
        .iter()
        .map(|k| (root.join(k), 0))
        .filter(|(p, _)| p.is_dir())
        .collect();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            if !e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            if let Some(uid) = pod_uid(&name) {
                found.push((uid, e.path()));
            } else if depth < 2 {
                stack.push((e.path(), depth + 1));
            }
        }
    }
    found
}

fn read(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok()
}

fn read_u64(p: &Path) -> Option<f64> {
    read(p)?.trim().parse::<f64>().ok()
}

fn kv(s: &str) -> HashMap<&str, f64> {
    s.lines()
        .filter_map(|l| l.split_once(' '))
        .filter_map(|(k, v)| Some((k, v.trim().parse().ok()?)))
        .collect()
}

struct Stats {
    cpu_seconds: Option<f64>,
    periods: Option<f64>,
    throttled_periods: Option<f64>,
    throttled_seconds: Option<f64>,
    usage: Option<f64>,
    working_set: Option<f64>,
    rss: Option<f64>,
    limit: Option<f64>,
    quota: Option<f64>,
    period: Option<f64>,
    /// Processes the kernel's OOM killer ended in this cgroup (cAdvisor's
    /// `container_oom_events_total`); `None` where the kernel keeps no count.
    oom_kills: Option<f64>,
}

/// `oom_kill` from cgroup v2 `memory.events` (`low`, `high`, `max`, `oom`,
/// `oom_kill`) or v1 `memory.oom_control` (`oom_kill_disable`, `under_oom`,
/// and `oom_kill` on kernels that count it). Only the kill count is
/// reported: `oom` (v2) counts times the limit was hit, which a reclaim can
/// resolve with no kill, and `under_oom` is a state, not a count. A file
/// without `oom_kill` gives nothing rather than a wrong number.
fn oom_kills(events: &str) -> Option<f64> {
    kv(events).get("oom_kill").copied()
}

fn working_set(usage: f64, inactive_file: f64) -> f64 {
    if usage > inactive_file {
        usage - inactive_file
    } else {
        0.0
    }
}

fn stats(layout: &Layout, rel: &Path) -> Stats {
    match layout {
        Layout::V2 { root } => {
            let d = root.join(rel);
            let cpu = read(&d.join("cpu.stat")).unwrap_or_default();
            let cpu = kv(&cpu);
            let mem = read(&d.join("memory.stat")).unwrap_or_default();
            let mem = kv(&mem);
            let usage = read_u64(&d.join("memory.current"));
            let (quota, period) = match read(&d.join("cpu.max"))
                .as_deref()
                .map(str::split_whitespace)
                .map(|mut f| (f.next(), f.next()))
            {
                Some((Some(q), Some(p))) => (q.parse::<f64>().ok(), p.parse::<f64>().ok()),
                _ => (None, None),
            };
            let limit = read(&d.join("memory.max")).map(|s| s.trim().parse::<f64>().unwrap_or(0.0));
            Stats {
                cpu_seconds: cpu.get("usage_usec").map(|v| v / 1e6),
                periods: cpu.get("nr_periods").copied(),
                throttled_periods: cpu.get("nr_throttled").copied(),
                throttled_seconds: cpu.get("throttled_usec").map(|v| v / 1e6),
                usage,
                working_set: usage
                    .map(|u| working_set(u, mem.get("inactive_file").copied().unwrap_or(0.0))),
                rss: mem.get("anon").copied(),
                limit,
                quota,
                period,
                oom_kills: read(&d.join("memory.events"))
                    .as_deref()
                    .and_then(oom_kills),
            }
        }
        Layout::V1 {
            cpuacct,
            cpu,
            memory,
        } => {
            let c = kv(&read(&cpu.join(rel).join("cpu.stat")).unwrap_or_default())
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect::<HashMap<_, _>>();
            let m_dir = memory.join(rel);
            let mem_s = read(&m_dir.join("memory.stat")).unwrap_or_default();
            let mem = kv(&mem_s);
            let usage = read_u64(&m_dir.join("memory.usage_in_bytes"));
            let quota = read(&cpu.join(rel).join("cpu.cfs_quota_us"))
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|q| *q > 0.0);
            Stats {
                cpu_seconds: read_u64(&cpuacct.join(rel).join("cpuacct.usage")).map(|v| v / 1e9),
                periods: c.get("nr_periods").copied(),
                throttled_periods: c.get("nr_throttled").copied(),
                throttled_seconds: c.get("throttled_time").map(|v| v / 1e9),
                usage,
                working_set: usage.map(|u| {
                    working_set(u, mem.get("total_inactive_file").copied().unwrap_or(0.0))
                }),
                rss: mem.get("total_rss").copied(),
                limit: read_u64(&m_dir.join("memory.limit_in_bytes")),
                quota,
                period: read_u64(&cpu.join(rel).join("cpu.cfs_period_us")),
                oom_kills: read(&m_dir.join("memory.oom_control"))
                    .as_deref()
                    .and_then(oom_kills),
            }
        }
    }
}

/// cAdvisor leaves out these interfaces.
fn ignored_interface(dev: &str) -> bool {
    ["lo", "veth", "docker", "nerdctl"]
        .iter()
        .any(|p| dev.starts_with(p))
}

/// Interface counters seen from inside the cgroup's first process.
fn network(proc: &Path, procs_file: &Path) -> Vec<(String, [f64; 4])> {
    let Some(pid) = read(procs_file).and_then(|s| s.lines().next().map(str::to_string)) else {
        return Vec::new();
    };
    let Some(dev) = read(&proc.join(pid.trim()).join("net/dev")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in dev.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        let v: Vec<f64> = rest
            .split_whitespace()
            .filter_map(|x| x.parse().ok())
            .collect();
        if v.len() >= 16 && !ignored_interface(name) {
            // receive bytes, receive errors, transmit bytes, transmit errors
            out.push((name.to_string(), [v[0], v[2], v[8], v[10]]));
        }
    }
    out
}

fn emit(out: &mut Out, base: &Labels, s: &Stats) {
    let l = || base.clone();
    if let Some(v) = s.cpu_seconds {
        let mut cl = l();
        cl.push(("cpu", "total".into()));
        out.counter("container_cpu_usage_seconds_total", cl, v);
    }
    if let Some(q) = s.quota {
        out.gauge("container_spec_cpu_quota", l(), q);
        for (name, v) in [
            ("container_cpu_cfs_periods_total", s.periods),
            (
                "container_cpu_cfs_throttled_periods_total",
                s.throttled_periods,
            ),
            (
                "container_cpu_cfs_throttled_seconds_total",
                s.throttled_seconds,
            ),
        ] {
            if let Some(v) = v {
                out.counter(name, l(), v);
            }
        }
    }
    if let Some(v) = s.period {
        out.gauge("container_spec_cpu_period", l(), v);
    }
    if let Some(v) = s.oom_kills {
        out.counter("container_oom_events_total", l(), v);
    }
    for (name, v) in [
        ("container_memory_usage_bytes", s.usage),
        ("container_memory_working_set_bytes", s.working_set),
        ("container_memory_rss", s.rss),
        ("container_spec_memory_limit_bytes", s.limit),
    ] {
        if let Some(v) = v {
            out.gauge(name, l(), v);
        }
    }
}

pub fn collect(layout: &Layout, host_proc: &Path, pods: &[Pod], out: &mut Out) {
    let by_uid: HashMap<&str, &Pod> = pods.iter().map(|p| (p.cgroup_uid.as_str(), p)).collect();
    let root = layout.walk_root();
    for (uid, dir) in pod_dirs(root) {
        let Some(pod) = by_uid.get(uid.as_str()) else {
            continue;
        };
        let rel = dir.strip_prefix(root).unwrap_or(&dir).to_path_buf();
        let id = |rel: &Path| format!("/{}", rel.display());
        let pod_labels: Labels =
            labels!("component" => "cadvisor", "namespace" => pod.namespace, "pod" => pod.name);
        let mut l = pod_labels.clone();
        l.push(("id", id(&rel)));
        emit(out, &l, &stats(layout, &rel));
        let Ok(children) = std::fs::read_dir(&dir) else {
            continue;
        };
        for child in children.flatten() {
            if !child.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let name = child.file_name().to_string_lossy().to_string();
            let Some(cid) = container_id(&name) else {
                continue;
            };
            let crel = rel.join(&name);
            let mut l = pod_labels.clone();
            l.push(("id", id(&crel)));
            let container = pod.containers.get(cid);
            if let Some(c) = container {
                l.push(("container", c.clone()));
            }
            emit(out, &l, &stats(layout, &crel));
            // cAdvisor reports a pod's network on its sandbox, the one
            // container the pod status does not name.
            if container.is_none() {
                for (dev, [rx, rx_err, tx, tx_err]) in
                    network(host_proc, &root.join(&crel).join("cgroup.procs"))
                {
                    let mut nl = l.clone();
                    nl.push(("interface", dev));
                    out.counter("container_network_receive_bytes_total", nl.clone(), rx);
                    out.counter("container_network_receive_errors_total", nl.clone(), rx_err);
                    out.counter("container_network_transmit_bytes_total", nl.clone(), tx);
                    out.counter("container_network_transmit_errors_total", nl, tx_err);
                }
            }
        }
    }
}

/// Docker containers' cgroup directories on a host without Kubernetes:
/// `system.slice/docker-<id>.scope` (systemd driver) or `docker/<id>`
/// (cgroupfs driver), relative to the hierarchy root.
fn docker_dirs(root: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    for parent in ["system.slice", "docker"] {
        let Ok(entries) = std::fs::read_dir(root.join(parent)) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let docker = parent == "docker" || name.starts_with("docker-");
            if let (true, Some(id)) = (docker, container_id(&name)) {
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    found.push((id.to_string(), PathBuf::from(parent).join(&name)));
                }
            }
        }
    }
    found
}

/// Whether the cgroup's first process shares the host's network namespace.
fn host_network(proc: &Path, procs_file: &Path) -> bool {
    let Some(pid) = read(procs_file).and_then(|s| s.lines().next().map(str::to_string)) else {
        return true;
    };
    let ns = |pid: &str| std::fs::read_link(proc.join(pid).join("ns/net")).ok();
    ns(&pid).is_none() || ns(&pid) == ns("1")
}

/// A Docker container's name and image, from the engine's own record.
pub(crate) fn docker_meta(host_root: &Path, id: &str) -> (String, String) {
    #[derive(serde::Deserialize, Default)]
    struct Record {
        #[serde(rename = "Name", default)]
        name: String,
        #[serde(rename = "Config", default)]
        config: RecordConfig,
    }
    #[derive(serde::Deserialize, Default)]
    struct RecordConfig {
        #[serde(rename = "Image", default)]
        image: String,
    }
    let path = host_root.join(format!("var/lib/docker/containers/{id}/config.v2.json"));
    let r: Record = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let name = r.name.trim_start_matches('/').to_string();
    (
        if name.is_empty() {
            id[..12].to_string()
        } else {
            name
        },
        r.config.image,
    )
}

/// Marks a pod that is a VM's Docker container (`docker_pods`).
pub const DOCKER_LABEL: &str = "artemis.example.com/runtime";

/// Docker containers on a VM, with cAdvisor's metric names: `name` and
/// `container` are the container's name, `image` its image.
/// The Docker containers of a VM as pods of the namespace `host` (phase
/// 18.4), for the image SBOM: container ID, name, image and image ID.
pub fn docker_pods(layout: &Layout, host_root: &Path, host: &str) -> Vec<crate::kube::Pod> {
    docker_dirs(layout.walk_root())
        .into_iter()
        .filter_map(|(id, _)| {
            let (name, image) = docker_meta(host_root, &id);
            let image_id = docker_image_id(host_root, &id)?;
            // Spans find a process's container by its cgroup (`cgroup_uid`)
            // and name its service as container APM does (agent 0.20.0).
            let mut labels = std::collections::BTreeMap::new();
            labels.insert(DOCKER_LABEL.to_string(), "docker".to_string());
            #[cfg(unix)]
            if let Some(m) = std::fs::read(
                host_root.join(format!("var/lib/docker/containers/{id}/config.v2.json")),
            )
            .ok()
            .and_then(|b| crate::docker_apm::meta(&b, &id))
            {
                labels.insert(
                    "artemis.example.com/service".to_string(),
                    crate::docker_apm::service_name(&m),
                );
            }
            Some(crate::kube::Pod {
                namespace: host.to_string(),
                name: name.clone(),
                uid: id.clone(),
                cgroup_uid: id.clone(),
                labels,
                containers: [(id.clone(), name)].into(),
                images: [(id, (image, image_id))].into(),
                ..Default::default()
            })
        })
        .collect()
}

/// The image ID (`sha256:…`) a Docker container runs.
fn docker_image_id(host_root: &Path, id: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Record {
        #[serde(rename = "Image", default)]
        image: String,
    }
    let path = host_root.join(format!("var/lib/docker/containers/{id}/config.v2.json"));
    let r: Record = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    r.image.starts_with("sha256:").then_some(r.image)
}

pub fn collect_docker(layout: &Layout, host_root: &Path, host_proc: &Path, out: &mut Out) {
    let root = layout.walk_root();
    for (id, rel) in docker_dirs(root) {
        let (name, image) = docker_meta(host_root, &id);
        let l: Labels = labels!(
            "component" => "cadvisor",
            "id" => format!("/{}", rel.display()),
            "name" => name,
            "container" => name,
            "image" => image,
        );
        emit(out, &l, &stats(layout, &rel));
        let procs = root.join(&rel).join("cgroup.procs");
        if host_network(host_proc, &procs) {
            continue; // the host's own interfaces, already in node_network_*
        }
        for (dev, [rx, rx_err, tx, tx_err]) in network(host_proc, &procs) {
            let mut nl = l.clone();
            nl.push(("interface", dev));
            out.counter("container_network_receive_bytes_total", nl.clone(), rx);
            out.counter("container_network_receive_errors_total", nl.clone(), rx_err);
            out.counter("container_network_transmit_bytes_total", nl.clone(), tx);
            out.counter("container_network_transmit_errors_total", nl, tx_err);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_containers_are_found_and_named() {
        let root = std::env::temp_dir().join(format!("artemis-docker-{}", std::process::id()));
        let id = "a".repeat(64);
        let other = "b".repeat(64);
        for d in [
            format!("cg/system.slice/docker-{id}.scope"),
            format!("cg/system.slice/containerd-{other}.scope"),
            format!("cg/docker/{other}"),
            format!("host/var/lib/docker/containers/{id}"),
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(
            root.join(format!(
                "host/var/lib/docker/containers/{id}/config.v2.json"
            )),
            r#"{"Name":"/web","Image":"sha256:cafe","Config":{"Image":"nginx:1.27"}}"#,
        )
        .unwrap();
        let mut dirs = docker_dirs(&root.join("cg"));
        dirs.sort();
        assert_eq!(dirs.len(), 2);
        assert_eq!(dirs[0].0, id);
        assert_eq!(
            docker_meta(&root.join("host"), &id),
            ("web".into(), "nginx:1.27".into())
        );
        assert_eq!(docker_meta(&root.join("host"), &other).0, "b".repeat(12));
        assert_eq!(
            docker_image_id(&root.join("host"), &id).as_deref(),
            Some("sha256:cafe")
        );
        assert_eq!(docker_image_id(&root.join("host"), &other), None);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn oom_kills_come_from_v2_events_and_v1_oom_control() {
        assert_eq!(
            oom_kills("low 0\nhigh 0\nmax 7\noom 2\noom_kill 1\n"),
            Some(1.0)
        );
        assert_eq!(
            oom_kills("low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\n"),
            Some(0.0)
        );
        // v1 on a kernel that counts kills.
        assert_eq!(
            oom_kills("oom_kill_disable 0\nunder_oom 0\noom_kill 5\n"),
            Some(5.0)
        );
        // v1 on an older kernel, and v2 before `oom_kill` (4.x): no count,
        // and `oom` / `under_oom` are not taken for one.
        assert_eq!(oom_kills("oom_kill_disable 0\nunder_oom 1\n"), None);
        assert_eq!(oom_kills("low 0\nhigh 0\nmax 3\noom 2\n"), None);
        assert_eq!(oom_kills(""), None);
    }

    #[test]
    fn a_v1_tree_reads_oom_control_and_skips_kernels_without_a_count() {
        let root = std::env::temp_dir().join(format!("artemis-cg1-{}", std::process::id()));
        let id = "c5546c314a88241d5442e804b056c4dfd41bb76ef41ab90cb1ea1dab6b2473d0";
        let pod = "pod3a6c2aeb-d466-4370-a663-2269b141d744";
        let fs = root.join("sys/fs/cgroup");
        for ctl in ["cpu,cpuacct", "memory"] {
            std::fs::create_dir_all(fs.join(ctl).join("kubepods").join(pod).join(id)).unwrap();
        }
        let mem = fs.join("memory/kubepods").join(pod);
        std::fs::write(
            mem.join(id).join("memory.oom_control"),
            "oom_kill_disable 0\nunder_oom 0\noom_kill 2\n",
        )
        .unwrap();
        // The pod's own file is from a kernel with no kill count.
        std::fs::write(
            mem.join("memory.oom_control"),
            "oom_kill_disable 0\nunder_oom 0\n",
        )
        .unwrap();
        let mut p = Pod {
            namespace: "app".into(),
            name: "redis-1".into(),
            cgroup_uid: "3a6c2aeb-d466-4370-a663-2269b141d744".into(),
            ..Default::default()
        };
        p.containers.insert(id.into(), "redis".into());
        let layout = Layout::detect(&root).unwrap();
        assert!(matches!(layout, Layout::V1 { .. }));
        let mut out = Out::default();
        collect(&layout, &root.join("proc"), &[p], &mut out);
        let oom = &out.families["container_oom_events_total"].points;
        assert_eq!(oom.len(), 1);
        assert_eq!(oom[0].1, 2.0);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn pod_uids_from_both_drivers() {
        assert_eq!(
            pod_uid("kubepods-burstable-pod3a6c2aeb_d466_4370_a663_2269b141d744.slice").as_deref(),
            Some("3a6c2aeb-d466-4370-a663-2269b141d744")
        );
        assert_eq!(
            pod_uid("pod3a6c2aeb-d466-4370-a663-2269b141d744").as_deref(),
            Some("3a6c2aeb-d466-4370-a663-2269b141d744")
        );
        assert_eq!(pod_uid("kubepods-burstable.slice"), None);
    }

    #[test]
    fn container_ids_from_scope_names() {
        let id = "48ebfdd4e576a7f007d595ca8d813e2d70870e2153cea074c4efc5a3bf1a2c94";
        assert_eq!(
            container_id(&format!("cri-containerd-{id}.scope")),
            Some(id)
        );
        assert_eq!(container_id(id), Some(id));
        assert_eq!(container_id("kubepods-burstable.slice"), None);
    }

    #[test]
    fn a_v2_tree_gives_pod_and_container_series() {
        let root = std::env::temp_dir().join(format!("artemis-cg-{}", std::process::id()));
        let id = "b5546c314a88241d5442e804b056c4dfd41bb76ef41ab90cb1ea1dab6b2473d0";
        let pod_dir = root.join("sys/fs/cgroup/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod3a6c2aeb_d466_4370_a663_2269b141d744.slice");
        let c_dir = pod_dir.join(format!("cri-containerd-{id}.scope"));
        std::fs::create_dir_all(&c_dir).unwrap();
        std::fs::write(root.join("sys/fs/cgroup/cgroup.controllers"), "cpu memory").unwrap();
        for d in [&pod_dir, &c_dir] {
            std::fs::write(
                d.join("cpu.stat"),
                "usage_usec 2000000\nnr_periods 10\nnr_throttled 2\nthrottled_usec 500000\n",
            )
            .unwrap();
            std::fs::write(d.join("memory.current"), "1000\n").unwrap();
            std::fs::write(d.join("memory.stat"), "anon 600\ninactive_file 300\n").unwrap();
            std::fs::write(d.join("memory.max"), "max\n").unwrap();
            std::fs::write(d.join("cpu.max"), "20000 100000\n").unwrap();
            std::fs::write(
                d.join("memory.events"),
                "low 0\nhigh 0\nmax 12\noom 4\noom_kill 3\n",
            )
            .unwrap();
        }
        let mut pod = Pod {
            namespace: "app".into(),
            name: "redis-1".into(),
            cgroup_uid: "3a6c2aeb-d466-4370-a663-2269b141d744".into(),
            ..Default::default()
        };
        pod.containers.insert(id.into(), "redis".into());
        let layout = Layout::detect(&root).unwrap();
        let mut out = Out::default();
        collect(&layout, &root.join("proc"), &[pod], &mut out);
        let ws = &out.families["container_memory_working_set_bytes"].points;
        assert_eq!(ws.len(), 2);
        assert!(ws.iter().all(|(_, v)| *v == 700.0));
        assert!(ws
            .iter()
            .any(|(l, _)| l.iter().any(|(k, v)| *k == "container" && v == "redis")));
        assert_eq!(
            out.families["container_spec_memory_limit_bytes"].points[0].1,
            0.0
        );
        assert_eq!(
            out.families["container_cpu_usage_seconds_total"].points[0].1,
            2.0
        );
        let oom = &out.families["container_oom_events_total"].points;
        assert_eq!(oom.len(), 2, "pod and container, as the other series");
        assert!(oom.iter().all(|(_, v)| *v == 3.0));
        assert!(oom
            .iter()
            .any(|(l, _)| l.iter().any(|(k, v)| *k == "container" && v == "redis")));
        assert_eq!(
            out.families["container_cpu_cfs_throttled_seconds_total"].points[0].1,
            0.5
        );
        std::fs::remove_dir_all(root).ok();
    }
}
