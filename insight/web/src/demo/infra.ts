// Demo answers for infrastructure pages: Kubernetes, network, DNS, host and pod
// detail, the agents and the hub.
import { CLUSTER, SERVICES, WORKSPACE, EDGES, events, hexId, iso, now, rangeOf, round, series, workloads } from "./core";

const NODES = [1, 2, 3, 4].map((n) => `node-${n}`);
const GiB = 1073741824;

/** As the API weighs a request (advice in kubernetes.go). */
const advice = (request: number, limit: number, peak: number) => peak > request || peak > 0.9 * limit ? "under" : peak < 0.3 * request ? "over" : "";

export function kubernetes(params: URLSearchParams) {
  const r = rangeOf(params);
  const w = workloads(params);
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()),
    nodes: NODES.map((node, i) => ({
      node, ready: true, pressure: i === 2 ? ["DiskPressure"] : [], unschedulable: false, roles: i === 0 ? ["control-plane"] : ["worker"], kubelet: "v1.30.4", os: "Ubuntu 22.04.4 LTS",
      cpu_allocatable: 7.6, memory_allocatable_bytes: 29 * GiB, cpu_requested: [5.1, 6.8, 4.2, 3.3][i], memory_requested_bytes: [18, 24, 20, 12][i] * GiB, pods: [7, 8, 6, 6][i],
    })),
    controllers: [
      ...SERVICES.map((s) => ({ kind: "Deployment", namespace: s.namespace, name: s.name, desired: 3, ready: s.name === "orders-api" ? 2 : 3 })),
      { kind: "StatefulSet", namespace: "data", name: "postgres", desired: 1, ready: 1 }, { kind: "StatefulSet", namespace: "data", name: "redis", desired: 1, ready: 1 },
      { kind: "StatefulSet", namespace: "data", name: "kafka", desired: 3, ready: 3 }, { kind: "DaemonSet", namespace: "ingress", name: "ingress-nginx", desired: 4, ready: 4 },
      { kind: "DaemonSet", namespace: "artemis", name: "artemis-agent", desired: 4, ready: 4 },
    ],
    jobs: [
      { namespace: "orders", name: "nightly-reconcile-29011", owner: "nightly-reconcile", active: 0, succeeded: 1, failed: 0, started: iso(now() - 30000), completed: iso(now() - 29400) },
      { namespace: "catalog", name: "reindex-search-29012", owner: "reindex-search", active: 0, succeeded: 0, failed: 2, started: iso(now() - 7200), completed: null },
      { namespace: "messaging", name: "digest-email-29013", owner: "digest-email", active: 1, succeeded: 0, failed: 0, started: iso(now() - 120), completed: null },
    ],
    cronjobs: [
      { namespace: "orders", name: "nightly-reconcile", schedule: "0 2 * * *", suspended: false, active: 0, last_schedule: iso(now() - 30000), last_successful: iso(now() - 29400), next_schedule: iso(now() + 56400) },
      { namespace: "catalog", name: "reindex-search", schedule: "0 */2 * * *", suspended: false, active: 0, last_schedule: iso(now() - 7200), last_successful: iso(now() - 86400), next_schedule: iso(now() + 1800) },
      { namespace: "messaging", name: "digest-email", schedule: "*/15 * * * *", suspended: false, active: 1, last_schedule: iso(now() - 120), last_successful: iso(now() - 1020), next_schedule: iso(now() + 780) },
    ],
    pvcs: [
      { namespace: "data", name: "data-postgres-0", storage_class: "managed-premium", phase: "Bound", requested_bytes: 100 * GiB, used_bytes: 81 * GiB, capacity_bytes: 100 * GiB, full_days: 24 },
      { namespace: "data", name: "data-redis-0", storage_class: "managed-premium", phase: "Bound", requested_bytes: 10 * GiB, used_bytes: 2 * GiB, capacity_bytes: 10 * GiB },
      { namespace: "data", name: "data-kafka-0", storage_class: "managed-premium", phase: "Bound", requested_bytes: 200 * GiB, used_bytes: 124 * GiB, capacity_bytes: 200 * GiB, full_days: 1.6 },
    ],
    pdbs: [{ namespace: "orders", name: "payments", expected: 3, current_healthy: 3, desired_healthy: 2, disruptions_allowed: 1 }, { namespace: "orders", name: "orders-api", expected: 3, current_healthy: 2, desired_healthy: 2, disruptions_allowed: 0 }],
    hpas: [
      { namespace: "storefront", name: "web-frontend", target_kind: "Deployment", target_name: "web-frontend", min: 3, max: 10, current: 3, desired: 3, able_to_scale: true, scaling_active: true, scaling_limited: false },
      { namespace: "orders", name: "payments", target_kind: "Deployment", target_name: "payments", min: 3, max: 3, current: 3, desired: 5, able_to_scale: true, scaling_active: true, scaling_limited: true },
    ],
    issues: [
      { namespace: "orders", pod: "orders-api-6c8d97b5f4-x2kfp", container: "orders-api", state: "waiting", reason: "CrashLoopBackOff", at: iso(now() - 900), exit_code: 137 },
      { namespace: "catalog", pod: "reindex-search-29012-q8x2c", container: "reindex", state: "terminated", reason: "Error", at: iso(now() - 6900), exit_code: 1 },
    ],
    rightsizing: w.pods.map((p) => ({
      namespace: p.namespace, pod: p.pod, container: p.owner, cpu_request: 0.5, cpu_limit: 1, cpu_avg: round((p.cpu_cores ?? 0.1) * 0.7, 3), cpu_peak: p.cpu_cores,
      memory_request_bytes: 384 * 1048576, memory_limit_bytes: p.memory_limit_bytes, memory_peak_bytes: p.memory_bytes,
      cpu_advice: advice(0.5, 1, p.cpu_cores), memory_advice: advice(384 * 1048576, p.memory_limit_bytes, p.memory_bytes),
    })),
    oom_killed: 1, crash_looping: 1, oom_events: [{ namespace: "orders", pod: "orders-api-6c8d97b5f4-x2kfp", container: "orders-api", kills: 14 }],
  };
}

export function network(params: URLSearchParams) {
  const r = rangeOf(params);
  const w = workloads(params);
  const busiest = w.pods.filter((p) => ["api-gateway", "web-frontend", "catalog"].includes(p.owner));
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()), rx_bytes_per_sec: 11.2e6, tx_bytes_per_sec: 7.5e6, errors_per_sec: 0.4,
    http_status: [{ name: "200", count: 688 }, { name: "304", count: 21 }, { name: "404", count: 9 }, { name: "502", count: 8.4 }],
    pods: w.pods.map((p, i) => {
      const s = SERVICES.find((x) => x.name === p.owner)!;
      return { namespace: p.namespace, pod: p.pod, rx_bytes_per_sec: Math.round(s.rps * 6000 / (1 + i % 3)), tx_bytes_per_sec: Math.round(s.rps * 4000 / (1 + i % 3)), errors_per_sec: s.err > 2 ? 0.1 : 0, http_rps: round(s.rps / 3, 1), http_error_pct: s.err, http_mean_ms: Math.round(s.p95 / 2.5) };
    }),
    receive: busiest.map((p, i) => series(`${p.namespace}/${p.pod}`, 1.44e6 / (1 + i * 0.35), r)), transmit: busiest.map((p, i) => series(`${p.namespace}/${p.pod}`, 0.96e6 / (1 + i * 0.35), r)),
  };
}

export function networkFlows() {
  const flows = EDGES.map(([source, destination, kind]) => {
    const src = SERVICES.find((s) => s.name === source);
    const dst = SERVICES.find((s) => s.name === destination);
    return {
      source: `${src?.namespace ?? "data"}/${source}`, source_kind: "service", source_namespace: src?.namespace ?? "data",
      destination: kind === "external" ? "external" : `${dst?.namespace ?? "data"}/${destination}`, destination_kind: kind === "external" ? "external" : "service", destination_namespace: kind === "external" ? "" : dst?.namespace ?? "data",
      sent_bytes_per_sec: Math.round((src?.rps ?? 50) * 3000), recv_bytes_per_sec: Math.round((src?.rps ?? 50) * 5000), connections: 8 + (src?.rps ?? 20) / 10 | 0, observed_at: "source",
      requests_per_sec: round((src?.rps ?? 20) * 0.7, 1), latency_ms: destination === "api.stripe.com" ? 1180 : destination === "postgres" ? 4 : destination === "redis" ? 1 : destination === "payments" ? 620 : 20 + destination.length * 4, retransmits_per_sec: destination === "api.stripe.com" ? 6.2 : 0.1, connect_failed_per_sec: destination === "api.stripe.com" ? 0.6 : 0,
    };
  });
  flows.push({ source: "ingress/ingress-nginx", source_kind: "service", source_namespace: "ingress", destination: "storefront/web-frontend", destination_kind: "service", destination_namespace: "storefront", sent_bytes_per_sec: 900000, recv_bytes_per_sec: 4.2e6, connections: 120, observed_at: "source", requests_per_sec: 182, latency_ms: 95, retransmits_per_sec: 0.2, connect_failed_per_sec: 0 });
  // An older system on the company network, which only its address tells.
  flows.push({ source: "orders/orders-api", source_kind: "service", source_namespace: "orders", destination: "unresolved", destination_kind: "unresolved", destination_namespace: "", sent_bytes_per_sec: 21000, recv_bytes_per_sec: 64000, connections: 3, observed_at: "source", requests_per_sec: 0, latency_ms: 0, retransmits_per_sec: 0, connect_failed_per_sec: 0 });
  return { workspace: WORKSPACE, range: "1h", generated_at: iso(now()), available: true, flows };
}

export function dns(params: URLSearchParams) {
  const w = workloads(params);
  return {
    workspace: WORKSPACE, range: "1h", generated_at: iso(now()), available: true,
    pods: w.pods.map((p, i) => ({ namespace: p.namespace, pod: p.pod, requests_per_sec: round(4 + (i % 5) * 2.5, 1), error_pct: p.owner === "payments" ? 3.2 : 0.2, nxdomain_pct: i % 7 === 0 ? 18 : 1, timeouts_per_sec: p.owner === "payments" ? 0.4 : 0, mean_latency_ms: p.owner === "payments" ? 38 : 2.1 })),
  };
}

export function hostDetail(params: URLSearchParams) {
  const r = rangeOf(params);
  const node = params.get("node") ?? "node-1";
  const i = Math.max(0, NODES.indexOf(node));
  const cpu = [42, 61, 38, 27][i];
  return {
    workspace: WORKSPACE, node, range: r.key, generated_at: iso(now()), kernel: "6.8.0-1021-azure", os: "Ubuntu 22.04.4 LTS", platform: "linux",
    cores: 8, cpu_pct: cpu, iowait_pct: i === 2 ? 6.4 : 0.8, steal_pct: 0.3, cpu_pressure_pct: i === 1 ? 12 : 2, memory_pressure_pct: i === 1 ? 4 : 0.2, io_pressure_pct: i === 2 ? 9 : 0.5, conntrack_pct: 8,
    load1: [2.8, 4.9, 2.1, 1.4][i], load5: [2.5, 4.4, 2.2, 1.2][i], load15: [2.2, 4, 2, 1.1][i],
    memory_total_bytes: 32 * GiB, memory_used_bytes: [18.5, 23.7, 21, 13][i] * GiB, memory_cached_bytes: 6 * GiB, memory_buffers_bytes: 0.4 * GiB, swap_total_bytes: 0, swap_used_bytes: 0,
    oom_kills: i === 1 ? 14 : 0, uptime_sec: 86400 * (20 + i), tcp_established: 1400 - i * 200, retrans_pct: 0.1 * (i + 1), files_open: 41000, files_max: 1048576, context_switches_per_sec: 38000,
    filesystems: [
      { mountpoint: "/", device: "/dev/sda1", fstype: "ext4", size_bytes: 128 * GiB, avail_bytes: (128 * (1 - [0.44, 0.52, 0.81, 0.35][i])) * GiB, used_pct: [44, 52, 81, 35][i], inodes_used_pct: 12, days_to_full: i === 2 ? 9 : null, read_only: false },
      { mountpoint: "/mnt", device: "/dev/sdb1", fstype: "ext4", size_bytes: 300 * GiB, avail_bytes: 260 * GiB, used_pct: 13, inodes_used_pct: 1, days_to_full: null, read_only: false },
    ],
    interfaces: [{ device: "eth0", rx_bps: 4.6e6 / (i + 1), tx_bps: 3.5e6 / (i + 1), rx_errors_per_sec: 0, tx_errors_per_sec: 0, rx_drops_per_sec: i === 1 ? 0.3 : 0, tx_drops_per_sec: 0 }],
    disks: [{ device: "sda", read_bps: 2.1e6, write_bps: 6.8e6, busy_pct: i === 2 ? 64 : 18 }, { device: "sdb", read_bps: 0.2e6, write_bps: 0.4e6, busy_pct: 3 }],
    cpu_modes: [series("user", cpu * 0.7, r), series("system", cpu * 0.2, r), series("iowait", i === 2 ? 6 : 1, r)],
    memory: [series("used", [18.5, 23.7, 21, 13][i] * GiB, r, { spread: 0.04 }), series("cached", 6 * GiB, r, { spread: 0.03 })],
    network: [series("rx", 4.6e6 / (i + 1), r), series("tx", 3.5e6 / (i + 1), r)], disk_io: [series("read", 2.1e6, r), series("write", 6.8e6, r)],
    load: [series("load1", [2.8, 4.9, 2.1, 1.4][i], r)], disk_usage: [series("/", [44, 52, 81, 35][i], r, { spread: 0.01 })],
    processes: 412, threads: 2310,
  };
}

export function podDetail(params: URLSearchParams) {
  const r = rangeOf(params);
  const w = workloads(params);
  const p = w.pods.find((x) => x.pod === params.get("pod")) ?? w.pods[0];
  const crash = Boolean(p.reason);
  const ev = events(params).events.filter((e) => e.pod === p.pod).slice(0, 4);
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()), namespace: p.namespace, pod: p.pod, node: p.node, phase: p.phase, reason: crash ? "CrashLoopBackOff" : "", qos: "Burstable", ready: !crash,
    owner_kind: "ReplicaSet", owner_name: `${p.owner}-6c8d9`, workload: p.owner, workload_kind: "Deployment", service_account: p.owner, created_at: iso(now() - 86400 * 2), started_at: iso(now() - (crash ? 600 : 86400 * 2)),
    host_network: false, volumes: ["config", "kube-api-access"],
    containers: [{
      name: p.owner, image: p.images[0], image_id: `sha256:${hexId(p.owner.length, 64)}`, ready: !crash, state: crash ? "waiting" : "running", reason: crash ? "CrashLoopBackOff" : "", started_at: iso(now() - 600),
      restarts: p.restarts, last_reason: crash ? "OOMKilled" : "", last_exit_code: crash ? 137 : null, last_terminated_at: crash ? iso(now() - 620) : null,
      cpu_request_cores: 0.5, cpu_limit_cores: 1, memory_request_bytes: 256 * 1048576, memory_limit_bytes: p.memory_limit_bytes, cpu_cores: p.cpu_cores, cpu_peak_cores: round((p.cpu_cores ?? 0.1) * 1.6, 3),
      memory_bytes: p.memory_bytes, memory_peak_bytes: crash ? p.memory_limit_bytes : Math.round((p.memory_bytes ?? 0) * 1.2), rss_bytes: Math.round((p.memory_bytes ?? 0) * 0.8), throttled_pct: p.owner === "payments" ? 7.5 : 0.4, oom_kills: crash ? 14 : 0,
    }],
    events: ev, dns: { requests_per_sec: 6.2, error_pct: 0.3, nxdomain_pct: 1.1, timeouts_per_sec: 0, mean_latency_ms: 2.4 },
    cpu: [series("cpu", p.cpu_cores ?? 0.1, r)], memory: [crash ? { name: "memory", points: series("memory", p.memory_bytes ?? 0, r).points.map((pt, k) => ({ t: pt.t, v: Math.round((p.memory_limit_bytes ?? 1) * (0.5 + ((k % 8) / 16))) })) } : series("memory", p.memory_bytes ?? 0, r, { spread: 0.05 })],
    throttled: [series("throttled", p.owner === "payments" ? 7.5 : 0.4, r)], network: [series("rx", 120000, r), series("tx", 90000, r)], network_errors: [series("errors", 0, r)],
    restarts: [{ name: "restarts", points: series("r", 1, r).points.map((pt, k, a) => ({ t: pt.t, v: crash ? Math.round(14 * k / a.length) : 0 })) }],
  };
}

export function podMetrics(params: URLSearchParams) {
  const d = podDetail(params);
  return { range: d.range, generated_at: d.generated_at, namespace: d.namespace, pod: d.pod, node: d.node, phase: d.phase, cpu_limit_cores: 1, memory_limit_bytes: d.containers[0].memory_limit_bytes, restarts: d.containers[0].restarts, cpu: d.cpu, memory: d.memory };
}

const MODULES = ["metrics", "logs", "traces", "profiles", "network", "security", "processes"];
export function agents() {
  return {
    generated_at: iso(now()), window: "5m",
    agents: [...NODES.map((name, i) => ({
      cluster: CLUSTER, name: `artemis-agent-${hexId(i + 3, 5)}`, role: "node", status: i === 2 ? "degraded" : "healthy", problems: i === 2 ? ["log spool above 80% (disk pressure on node-3)"] : [],
      last_seen: iso(now() - 8), version: "0.19.12", kernel: "6.8.0-1021-azure", cpu_cores: round(0.08 + i * 0.02, 3), memory_bytes: (180 + i * 15) * 1048576, memory_budget_bytes: 512 * 1048576, memory_limit_bytes: 768 * 1048576,
      started_at: iso(now() - 86400 * 6), series: 18000 + i * 1200, export_bytes_per_second: 180000, export_sent: 1_200_000, export_failed: i === 2 ? 40 : 0, export_dropped: 0, logs_dropped: i === 2 ? 120 : 0,
      log_spool_bytes: i === 2 ? 820 * 1048576 : 12 * 1048576, slowest_collector: "kubelet", slowest_seconds: 0.4, modules: MODULES.map((m) => ({ name: m, state: m === "profiles" && i === 3 ? "unsupported" : "up" })),
    })), {
      cluster: CLUSTER, name: "artemis-cluster-agent", role: "cluster", status: "healthy", problems: [], last_seen: iso(now() - 5), version: "0.19.12", kernel: "", cpu_cores: 0.05, memory_bytes: 140 * 1048576, memory_budget_bytes: 512 * 1048576, memory_limit_bytes: 768 * 1048576,
      started_at: iso(now() - 86400 * 6), series: 9000, export_bytes_per_second: 40000, export_sent: 400_000, export_failed: 0, export_dropped: 0, logs_dropped: 0, log_spool_bytes: 0, slowest_collector: "kube-state", slowest_seconds: 0.9, modules: [{ name: "kubernetes", state: "up" }, { name: "events", state: "up" }],
    }],
  };
}

export function agent(params: URLSearchParams) {
  const r = rangeOf(params);
  return {
    range: r.key, cpu: [series("cpu", 0.1, r)], memory: [series("memory", 190 * 1048576, r, { spread: 0.05 })], series: [series("series", 18000, r, { spread: 0.03 })],
    sent: [series("sent", 2000, r)], failures: [series("failures", 0.2, r, { spread: 1 })], collectors: [series("kubelet", 0.4, r), series("cadvisor", 0.3, r), series("ebpf", 0.2, r)],
    logs: [0, 1, 2, 3].map((k) => ({ time: iso(now() - k * 300), service: "artemis-agent", level: k === 1 ? "warn" : "info", namespace: "artemis", pod: params.get("name") ?? "artemis-agent", message: k === 1 ? "log spool at 82%, slowing log reads" : "exported batch: 4,812 series, 1,204 spans, 9,881 log lines", trace_id: "" })),
  };
}

export function hub() {
  const sig = (key: string, label: string, per: number, dropped = 0) => ({ key, label, measured: true, per_second: per, dropped_by_agents: dropped, dropped_by_store: 0, dropped_percent: round(dropped / (per * 3600) * 100, 3), recent_dropped_percent: 0, now_per_second: per, trend: series(key, per, { from: now() - 3600, to: now(), step: 60 }).points, reasons: dropped ? [{ name: "spool full", count: dropped }] : [], clusters: [{ name: CLUSTER, count: Math.round(per * 3600) }] });
  return {
    generated_at: iso(now()), window: "1h", recent_window: "5m", series: 92000,
    signals: [sig("metrics", "Metric samples", 6100), sig("logs", "Log lines", 980, 120), sig("traces", "Spans", 2400), sig("profiles", "Profiles", 2.1), sig("rum", "Browser events", 140)],
    components: [
      { pod: "artemis-hub-0", role: "hub", node: "node-1", memory_bytes: 1.4 * GiB, memory_limit_bytes: 4 * GiB, restarts: 0 },
      { pod: "artemis-metrics-0", role: "metrics", node: "node-2", memory_bytes: 3.1 * GiB, memory_limit_bytes: 8 * GiB, restarts: 0 },
      { pod: "artemis-logs-0", role: "logs", node: "node-3", memory_bytes: 2.2 * GiB, memory_limit_bytes: 6 * GiB, restarts: 1 },
      { pod: "artemis-traces-0", role: "traces", node: "node-4", memory_bytes: 2.6 * GiB, memory_limit_bytes: 6 * GiB, restarts: 0 },
    ],
    volumes: [
      { role: "metrics", claim: "data-artemis-metrics-0", used_bytes: 61 * GiB, capacity_bytes: 100 * GiB, used_percent: 61, guard: null },
      { role: "logs", claim: "data-artemis-logs-0", used_bytes: 168 * GiB, capacity_bytes: 200 * GiB, used_percent: 84, guard: { store: "logs", high_percent: 85, deleted_blocks: 12, deleted_bytes: 18 * GiB, last_deleted_at: iso(now() - 7200), stuck: false } },
      { role: "traces", claim: "data-artemis-traces-0", used_bytes: 70 * GiB, capacity_bytes: 150 * GiB, used_percent: 47, guard: null },
    ],
    alerts: [{ key: "logs-volume", severity: "warning", summary: "Log store at 84%: the guard deletes the oldest blocks at 85%" }],
  };
}

export function hubSettings() {
  const guard = { enabled: true, high_percent: 85, low_percent: 75, min_age_minutes: 60 };
  return {
    settings: { guards: { logs: guard, traces: guard, profiles: guard }, retention_hours: { logs: 168, traces: 72, profiles: 72 }, volume_gib: { metrics: 100, logs: 200, traces: 150 }, metric_retention_days: 30 },
    revision: 7, changed_by: "demo", changed_at: iso(now() - 86400 * 3), applied_revision: 7, message: "", last_seen_at: iso(now() - 20), poll_seconds: 30,
    volumes: [{ name: "data-artemis-logs-0", store: "logs", capacity_gib: 200, requested_gib: 200, max_growth_gib: 300, replicas: 1, resizing: false, expandable: true }], metric_retention: "30d",
  };
}
