// Demo answers for Security, SIEM and Azure.
import { CLUSTER, SERVICES, WORKSPACE, hexId, iso, now, rangeOf, round, series } from "./core";

const sev = (critical: number, high: number, medium: number, low: number) => ({ critical, high, medium, low });
const IMAGE = (s: string) => `registry.example.com/${s}:${s === "payments" ? "v2.14.0" : "v1.8.3"}`;

const VULNS = [
  { id: "CVE-2024-45337", package: "golang.org/x/crypto", version: "0.21.0", fixed: "0.31.0", severity: "critical", services: ["payments", "api-gateway", "inventory"], kev: false, epss: 0.42 },
  { id: "CVE-2023-44487", package: "golang.org/x/net", version: "0.15.0", fixed: "0.17.0", severity: "high", services: ["payments", "api-gateway"], kev: true, epss: 0.94 },
  { id: "CVE-2024-38819", package: "spring-webmvc", version: "6.1.11", fixed: "6.1.14", severity: "high", services: ["checkout"], kev: false, epss: 0.08 },
  { id: "CVE-2024-6345", package: "setuptools", version: "69.5.1", fixed: "70.0.0", severity: "high", services: ["orders-api", "notifications"], kev: false, epss: 0.11 },
  { id: "CVE-2024-21538", package: "cross-spawn", version: "7.0.3", fixed: "7.0.5", severity: "high", services: ["web-frontend", "catalog"], kev: false, epss: 0.03 },
  { id: "CVE-2024-2511", package: "openssl", version: "3.0.13", fixed: "3.0.14", severity: "medium", services: ["users", "notifications"], kev: false, epss: 0.01 },
];
const CONTROLS = [
  { control: "C-0013", title: "Non-root containers", severity: "medium", remediation: "Set runAsNonRoot: true", snippet: "securityContext:\n  runAsNonRoot: true" },
  { control: "C-0016", title: "Allow privilege escalation", severity: "medium", remediation: "Set allowPrivilegeEscalation: false", snippet: "securityContext:\n  allowPrivilegeEscalation: false" },
  { control: "C-0017", title: "Immutable container filesystem", severity: "low", remediation: "Set readOnlyRootFilesystem: true", snippet: "securityContext:\n  readOnlyRootFilesystem: true" },
  { control: "C-0270", title: "Ensure CPU limits are set", severity: "high", remediation: "Set resources.limits.cpu", snippet: "resources:\n  limits:\n    cpu: 500m" },
  { control: "C-0057", title: "Privileged container", severity: "high", remediation: "Remove privileged: true", snippet: "securityContext:\n  privileged: false" },
];
const failing = (s: string, i: number) => CONTROLS.filter((_, k) => (i + k) % 3 !== 0 && !(k === 4 && s !== "notifications"));

export function security(params: URLSearchParams) {
  const r = rangeOf(params);
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()), vulnerabilities: sev(3, 11, 24, 40), misconfigurations: sev(0, 6, 19, 12),
    workloads: SERVICES.map((s, i) => {
      const v = VULNS.filter((x) => x.services.includes(s.name));
      const f = failing(s.name, i);
      return { namespace: s.namespace, workload: s.name, kind: "Deployment", containers: [s.name], vulnerabilities: sev(v.filter((x) => x.severity === "critical").length, v.filter((x) => x.severity === "high").length, 2 + i % 3, 4), misconfigurations: sev(0, f.filter((x) => x.severity === "high").length, f.filter((x) => x.severity === "medium").length, f.filter((x) => x.severity === "low").length) };
    }),
    cluster_findings: sev(0, 2, 4, 1),
    runtime: [
      { namespace: "orders", workload: "payments", node: "", binary: "", execs: 63, new: false },
      { namespace: "messaging", workload: "notifications", node: "", binary: "", execs: 41, new: true },
      { namespace: "orders", workload: "orders-api", node: "", binary: "", execs: 27, new: false },
      { namespace: "storefront", workload: "web-frontend", node: "", binary: "", execs: 3, new: false },
      { namespace: "", workload: "", node: "node-4", binary: "/usr/bin/curl", execs: 2, new: true },
    ],
    runtime_by_type: [{ name: "process", count: 49 }, { name: "file", count: 12 }, { name: "network", count: 7 }], host_events: 18,
    activity: [series("process", 2, r, { spread: 0.8 }), series("network", 0.5, r, { spread: 0.8 })],
    scanners: { posture_at: iso(now() - 3600), posture_complete: true, vulndb_at: iso(now() - 7200), matched_at: iso(now() - 3500), images: 14, running_images: 11, threat_learning: 0, threat_watching: 9, threat: true },
    signals: [
      { key: "t1", namespace: "messaging", workload: "notifications", rule: "shell-in-container", title: "Shell started in a container", severity: "high", count: 41 },
      { key: "t2", namespace: "orders", workload: "orders-api", rule: "unexpected-network-tool", title: "Network tool run (curl)", severity: "medium", count: 2 },
    ],
    can_triage: false,
  };
}

/** What the workloads of `runtime` started, as their exec log would say. */
export function securityPrograms() {
  const programs = (...rows: [string, number][]) => rows.map(([name, count]) => ({ name, count }));
  return {
    window_seconds: 3600,
    workloads: [
      { namespace: "orders", workload: "payments", programs: programs(["/usr/bin/pg_isready", 30], ["/bin/sh", 18], ["/app/payments", 3], ["/usr/bin/id", 2], ["/proc/self/fd/6", 9], ["/pause", 1]) },
      { namespace: "messaging", workload: "notifications", programs: programs(["/bin/sh", 21], ["/usr/bin/wget", 17], ["/app/notifications", 3]) },
      { namespace: "orders", workload: "orders-api", programs: programs(["/usr/bin/curl", 24], ["/app/orders-api", 2], ["/pause", 1]) },
      { namespace: "storefront", workload: "web-frontend", programs: programs(["/usr/local/bin/node", 2], ["/pause", 1]) },
    ],
  };
}

export function securityWorkload(params: URLSearchParams) {
  const name = params.get("workload") ?? "payments";
  const s = SERVICES.find((x) => x.name === name) ?? SERVICES[3];
  const i = SERVICES.indexOf(s);
  const controls = failing(s.name, i).map((c) => ({ key: `${s.name}|${c.control}`, control: c.control, title: c.title, severity: c.severity, remediation: c.remediation }));
  const vulnerabilities = VULNS.filter((v) => v.services.includes(s.name)).map((v) => ({ key: `${s.name}|${v.id}`, container: s.name, id: v.id, package: v.package, version: v.version, fixed: v.fixed, severity: v.severity }));
  return { namespace: s.namespace, workload: s.name, kind: "Deployment", controls, vulnerabilities, counts: sev(vulnerabilities.filter((v) => v.severity === "critical").length, vulnerabilities.filter((v) => v.severity === "high").length, 2, 4) };
}

const placements = (services: string[]) => services.map((name) => { const s = SERVICES.find((x) => x.name === name)!; return { namespace: s.namespace, workload: s.name, workload_kind: "Deployment", container: s.name, image_id: `sha256:${hexId(s.name.length, 64)}`, tag: IMAGE(s.name) }; });

export function securityPriorities(params: URLSearchParams) {
  const r = rangeOf(params);
  const fix_first = VULNS.filter((v) => v.severity !== "medium").map((v) => ({
    id: v.id, severity: v.severity, package: v.package, version: v.version, fixed: v.fixed, other_versions: 0, images: v.services.length, workloads: placements(v.services),
    ...(v.kev ? { kev: { date_added: "2023-10-10", due_date: "2023-10-31", known_ransomware_use: "Unknown", required_action: "Apply updates per vendor instructions.", name: "HTTP/2 Rapid Reset" } } : {}),
    epss: { probability: v.epss, percentile: round(0.5 + v.epss / 2, 2), date: iso(now()).slice(0, 10) },
    score: Math.round((v.severity === "critical" ? 80 : 60) + v.epss * 20 + (v.kev ? 15 : 0)), reasons: [v.kev ? "Known exploited" : "", v.services.includes("api-gateway") ? "Reachable from the internet" : "", `Fix available: ${v.fixed}`].filter(Boolean),
    exposed: v.services.includes("api-gateway") || v.services.includes("web-frontend") ? "internet" : "",
  })).sort((a, b) => b.score - a.score);
  const images = SERVICES.map((s) => {
    const v = VULNS.filter((x) => x.services.includes(s.name));
    return {
      image_id: `sha256:${hexId(s.name.length, 64)}`, tag: IMAGE(s.name), containers: [s.name], workloads: placements([s.name]), counts: sev(v.filter((x) => x.severity === "critical").length, v.filter((x) => x.severity === "high").length, 2, 4),
      fixable: v.length, known_exploited: v.filter((x) => x.kev).length, upgrades: v.map((x) => ({ package: x.package, from: x.version, to: x.fixed, fixes: 1, severity: x.severity, ids: [x.id] })), score: v.length * 20, exposed: s.namespace === "storefront" ? "internet" : "",
    };
  }).filter((x) => x.fixable > 0).sort((a, b) => b.score - a.score);
  return { workspace: WORKSPACE, range: r.key, generated_at: iso(now()), fix_first, images, total: fix_first.length, suppressed: 0, sources: { vulnerabilities: "ok", kev: "ok", epss: "ok", exposure: "ok" } };
}

export function securityTrend(params: URLSearchParams) {
  const r = rangeOf(params);
  const aged = VULNS.slice(0, 3).map((v, i) => ({ namespace: "orders", workload: v.services[0], vuln: v.id, severity: v.severity, package: v.package, fixed: v.fixed, first_seen: iso(now() - 86400 * (40 - i * 8)), estimated: false, age_days: 40 - i * 8, due_days: v.severity === "critical" ? 15 : 30, overdue_days: 40 - i * 8 - (v.severity === "critical" ? 15 : 30), kev: v.kev }));
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()), open: [series("critical", 3, r, { spread: 0.05 }), series("high", 11, r, { spread: 0.05 })],
    policy: { critical_days: 15, high_days: 30, kev_days: 14 }, tracking_since: iso(now() - 86400 * 90), estimated: 0,
    open_now: sev(3, 11, 24, 40), overdue: sev(1, 2, 0, 0), overdue_kev: 1, decided: 2,
    ages: [{ label: "< 7 d", critical: 1, high: 4 }, { label: "7-30 d", critical: 1, high: 5 }, { label: "> 30 d", critical: 1, high: 2 }],
    new: sev(1, 3, 6, 9), fixed: sev(2, 5, 8, 4), mean_days_to_fix: { critical: 9, high: 21, medium: 44, low: null }, oldest_overdue: aged.filter((a) => a.overdue_days > 0),
  };
}

export function securityOverview(params: URLSearchParams) {
  const r = rangeOf(params);
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()),
    sources: [
      { name: "vulnerabilities", label: "Image scan", state: "ok", at: iso(now() - 3500), note: "" }, { name: "posture", label: "Configuration", state: "ok", at: iso(now() - 3600), note: "" },
      { name: "runtime", label: "Runtime", state: "ok", at: iso(now() - 30), note: "" }, { name: "siem", label: "Signals", state: "ok", at: iso(now() - 60), note: "" },
    ],
    totals: { known_exploited: 1, exposed_known_exploited: 1, critical: 3, high: 11, misconfig_high: 6, cluster_high: 2, open_signals: 3, overdue: 3, expiring_decisions: 1 },
    actions: [
      { kind: "kev", severity: "high", title: "Upgrade golang.org/x/net to 0.17.0", detail: "CVE-2023-44487 (HTTP/2 Rapid Reset) is known exploited and api-gateway is reachable from the internet", namespace: "storefront", workload: "api-gateway", workload_kind: "Deployment", target: "CVE-2023-44487", view: "vulnerabilities", exposed: "internet", reasons: ["Known exploited", "Internet-facing"] },
      { kind: "signal", severity: "high", title: "Shell started in notifications", detail: "41 shells in the last hour from /bin/sh", namespace: "messaging", workload: "notifications", workload_kind: "Deployment", target: "1", view: "signals", reasons: ["New behaviour"] },
      { kind: "misconfig", severity: "high", title: "Privileged container in notifications", detail: "privileged: true gives the container the node's kernel", namespace: "messaging", workload: "notifications", workload_kind: "Deployment", target: "C-0057", view: "misconfigurations", reasons: ["High severity"] },
      { kind: "overdue", severity: "critical", title: "CVE-2024-45337 overdue by 25 days", detail: "golang.org/x/crypto in payments, api-gateway, inventory", target: "CVE-2024-45337", view: "vulnerabilities", reasons: ["Past the 15-day policy"] },
    ],
    more_actions: 6,
    workloads: SERVICES.slice(0, 6).map((s, i) => ({ namespace: s.namespace, workload: s.name, kind: "Deployment", score: 90 - i * 12, reasons: i === 0 ? ["Internet-facing", "Known exploited"] : ["Fixable high"], exposed: s.namespace === "storefront" ? "internet" : "", known_exploited: i < 2 ? 1 : 0, fixable: 3 - (i % 3), misconfigurations: sev(0, 1, 2, 1), signals: s.name === "notifications" ? 1 : 0, overdue: i < 3 ? 1 : 0 })),
    trend: { vulnerabilities: [series("critical", 3, r, { spread: 0.05 }), series("high", 11, r, { spread: 0.05 })], misconfigurations: [series("high", 6, r, { spread: 0.03 })], detections: [series("signals", 1, r, { spread: 0.8 })] },
    missing: [], can_triage: false, can_siem: true,
  };
}

export function securityCluster() {
  return {
    findings: [
      { key: "cl1", object: "ClusterRoleBinding/ci-deployer", kind: "ClusterRoleBinding", control: "C-0035", title: "Cluster-admin binding", severity: "high", remediation: "Bind a narrower role to ci-deployer" },
      { key: "cl2", object: "ClusterRole/metrics-reader", kind: "ClusterRole", control: "C-0015", title: "List Kubernetes secrets", severity: "high", remediation: "Drop secrets from the role's resources" },
      { key: "cl3", object: "MutatingWebhookConfiguration/legacy-injector", kind: "MutatingWebhookConfiguration", control: "C-0039", title: "Validate admission controller (mutating)", severity: "medium", remediation: "Review the webhook" },
      { key: "cl4", object: "ClusterRole/system:aggregate-to-edit", kind: "ClusterRole", control: "C-0015", title: "List Kubernetes secrets", severity: "info", remediation: "", default: true },
    ],
  };
}

export function securityChecks() {
  return {
    checks: CONTROLS.map((c, k) => ({ ...c, workloads: SERVICES.filter((s, i) => failing(s.name, i).some((x) => x.control === c.control)).length, namespaces: 3 + (k % 2), decided: k === 2 ? 1 : 0 })),
    workloads: SERVICES.length, findings: 37, hardening: { controls: ["C-0013", "C-0016", "C-0017"], snippet: "securityContext:\n  runAsNonRoot: true\n  allowPrivilegeEscalation: false\n  readOnlyRootFilesystem: true", workloads: 8, findings: 21 },
  };
}

export function securityCheck(params: URLSearchParams) {
  const c = CONTROLS.find((x) => x.control === params.get("control")) ?? CONTROLS[0];
  const ws = SERVICES.filter((s, i) => failing(s.name, i).some((x) => x.control === c.control));
  return { check: { ...c, workloads: ws.length, namespaces: 3, decided: 0 }, workloads: ws.map((s) => ({ key: `${s.name}|${c.control}`, namespace: s.namespace, workload: s.name, kind: "Deployment" })) };
}

export function securityDecisions() {
  return { decisions: [{ key: "vuln|messaging|notifications|CVE-2024-2511", status: "accepted", reason: "Not reachable: openssl only used by the build stage", expires_at: iso(now() + 86400 * 5), updated_by: "demo", updated_at: iso(now() - 86400 * 25) }] };
}

export function vulnerability(params: URLSearchParams) {
  const v = VULNS.find((x) => x.id === params.get("id")) ?? VULNS[0];
  return { id: v.id, severity: v.severity, packages: v.services.map((s) => ({ image_id: `sha256:${hexId(s.length, 64)}`, package: v.package, version: v.version, fixed: v.fixed, severity: v.severity })), affected: placements(v.services) };
}

export function advisory(params: URLSearchParams) {
  const v = VULNS.find((x) => x.id === params.get("id")) ?? VULNS[0];
  return {
    id: v.id, aliases: [`GHSA-${hexId(v.id.length, 4)}-${hexId(3, 4)}-${hexId(4, 4)}`], summary: `${v.package} before ${v.fixed} is vulnerable`, details: `A flaw in ${v.package} lets a remote attacker cause denial of service or bypass checks. Upgrade to ${v.fixed} or later.`,
    published: "2024-06-01T00:00:00Z", modified: "2024-11-12T00:00:00Z", cvss_vector: v.severity === "critical" ? "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H" : "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H", cwes: ["CWE-400"],
    epss: { probability: v.epss, percentile: round(0.5 + v.epss / 2, 2), date: iso(now()).slice(0, 10) },
    ...(v.kev ? { kev: { date_added: "2023-10-10", due_date: "2023-10-31", known_ransomware_use: "Unknown", required_action: "Apply updates per vendor instructions.", name: "HTTP/2 Rapid Reset" } } : {}),
    references: [{ type: "ADVISORY", url: `https://nvd.nist.gov/vuln/detail/${v.id}` }], affected: [{ ecosystem: "Go", name: v.package, fixed: [v.fixed] }],
    sources: { osv: "ok", nvd: "cached", epss: "ok", kev: "ok" }, fetched_at: iso(now() - 600),
  };
}

export function image(params: URLSearchParams) {
  const s = SERVICES.find((x) => params.get("image")?.includes(x.name)) ?? SERVICES[3];
  const v = VULNS.filter((x) => x.services.includes(s.name));
  return { image_id: params.get("image") ?? `sha256:${hexId(s.name.length, 64)}`, placements: placements([s.name]), vulnerabilities: v.map((x) => ({ id: x.id, package: x.package, version: x.version, fixed: x.fixed, severity: x.severity })), counts: sev(v.filter((x) => x.severity === "critical").length, v.filter((x) => x.severity === "high").length, 2, 4) };
}

// --- SIEM ---

const SIEM_RULES = [
  { id: "shell-in-container", title: "Shell started in a container", severity: "high", tactic: "Execution", technique_id: "T1059", technique: "Command and Scripting Interpreter", what: "An interactive shell ran inside an application container.", why: "Application images rarely need a shell; attackers use one after gaining access.", check: ["Who exec'd into the pod?", "Was there a deploy at the time?"], contain: ["Isolate the pod with a NetworkPolicy", "Rotate the workload's secrets"], benign: "Engineers debugging with kubectl exec." },
  { id: "unexpected-network-tool", title: "Network tool run", severity: "medium", tactic: "Discovery", technique_id: "T1046", technique: "Network Service Discovery", what: "curl, wget or nc ran in a container that never ran it before.", why: "Often the first step of reconnaissance or data exfiltration.", check: ["Which URL did it reach?"], contain: ["Block egress for the workload"], benign: "Health checks or init scripts." },
  { id: "brute-force-login", title: "Many failed logins", severity: "medium", tactic: "Credential Access", technique_id: "T1110", technique: "Brute Force", what: "More than 50 failed logins from one address in 10 minutes.", why: "Password guessing against user accounts.", check: ["Is the address known?"], contain: ["Rate-limit or block the address"], benign: "A misconfigured client retrying." },
];
const signal = (id: number, rule: (typeof SIEM_RULES)[number], workload: string, namespace: string, status: string, matches: number, age: number) => ({
  id, cluster: CLUSTER, namespace, workload, rule: rule.id, title: rule.title, severity: rule.severity, tactic: rule.tactic, technique_id: rule.technique_id, technique: rule.technique,
  status, resolution: status === "closed" ? "benign" : "", assignee: status === "review" ? "demo" : "", suppressed_until: null, first_seen: iso(now() - age), last_seen: iso(now() - 60), matches, suppressed_matches: 0,
  entities: { pods: [{ name: `${workload}-${hexId(id, 5)}`, count: matches }], nodes: [{ name: "node-4", count: matches }], binaries: [{ name: rule.id === "shell-in-container" ? "/bin/sh" : "/usr/bin/curl", count: matches }], parents: [{ name: "runc", count: matches }], users: [{ name: "root", count: matches }], ips: rule.id === "brute-force-login" ? [{ name: "203.0.113.45", count: matches }] : [] },
  samples: [0, 1, 2].map((k) => ({ time: iso(now() - 60 - k * 200), pod: `${workload}-${hexId(id, 5)}`, node: "node-4", binary: rule.id === "shell-in-container" ? "/bin/sh" : "/usr/bin/curl", parent: "runc", line: rule.id === "shell-in-container" ? "sh -c 'cat /etc/secrets/smtp'" : "curl -s http://169.254.169.254/latest/meta-data/" })),
  updated_at: iso(now() - 60),
});
const SIGNALS = [
  signal(1, SIEM_RULES[0], "notifications", "messaging", "open", 41, 3000),
  signal(2, SIEM_RULES[1], "orders-api", "orders", "review", 2, 5400),
  signal(3, SIEM_RULES[2], "users", "identity", "open", 220, 1200),
  signal(4, SIEM_RULES[0], "catalog", "catalog", "closed", 3, 86400 * 2),
];

/** Detections are counted, so every point is a whole number. */
function detections(name: string, base: number, r: ReturnType<typeof rangeOf>) {
  const line = series(name, base, r, { spread: 0.8 });
  return { ...line, points: line.points.map((p) => ({ ...p, v: Math.round(p.v ?? 0) })) };
}

export function siemSignals(params: URLSearchParams) {
  const r = rangeOf(params);
  return { workspace: WORKSPACE, range: r.key, generated_at: iso(now()), ingested_until: iso(now() - 30), signals: SIGNALS, trend: [detections("high", 1, r), detections("medium", 2, r)], trend_missing: [], rules: SIEM_RULES };
}

export function siemSignal(params: URLSearchParams) {
  const s = SIGNALS.find((x) => x.id === Number(params.get("id"))) ?? SIGNALS[0];
  return {
    signal: s, rule: SIEM_RULES.find((r) => r.id === s.rule)!,
    events: [{ at: s.first_seen, actor: "artemis", kind: "created", detail: "Rule matched" }, ...(s.status === "review" ? [{ at: iso(now() - 1800), actor: "demo", kind: "assign", detail: "Assigned to demo" }] : [])],
    related: SIGNALS.filter((x) => x.id !== s.id && x.workload === s.workload),
  };
}

export function siemRules() {
  return {
    workspace: WORKSPACE, generated_at: iso(now()), can_edit: false,
    sources: [{ id: "process", label: "Process starts", scope: "workload", heavy: false, custom: false }, { id: "logs", label: "Logs", scope: "workload", heavy: true, custom: true }, { id: "auth", label: "Sign-ins", scope: "host", heavy: false, custom: true }],
    tactics: ["Execution", "Discovery", "Credential Access", "Persistence", "Exfiltration"], windows: [5, 10, 15, 30, 60],
    rules: SIEM_RULES.map((r, i) => ({
      ...r, kind: i === 2 ? "threshold" : "new_value", source: i === 2 ? "auth" : "process", window_minutes: 10, threshold: i === 2 ? 50 : 1, logic: i === 2 ? "count by ip > 50" : "binary not seen in 7 days", default_on: true, built_in: true,
      source_label: i === 2 ? "Sign-ins" : "Process starts", enabled: true, state: { rule: r.id, last_run: iso(now() - 60), last_ok: iso(now() - 60), failures: 0, duration_ms: 120 + i * 40, signals: 1 }, open_signals: SIGNALS.filter((s) => s.rule === r.id && s.status !== "closed").length, signals_24h: SIGNALS.filter((s) => s.rule === r.id).length,
    })),
  };
}

export function siemRuleTest() {
  return { range: "24h", windows: 144, signals: 3, matches: 46, targets: [{ name: "messaging/notifications", count: 41 }, { name: "orders/orders-api", count: 5 }], samples: SIGNALS[0].samples, took_ms: 380 };
}

// --- Azure ---

const AZ_KINDS = [
  { key: "app_service", label: "App Service", columns: [{ key: "requests", label: "Requests/s", unit: "per_second" }, { key: "http5xx", label: "5xx/s", unit: "per_second" }, { key: "response_ms", label: "Response time", unit: "ms" }, { key: "cpu", label: "CPU", unit: "percent" }] },
  { key: "sql", label: "SQL Database", columns: [{ key: "dtu", label: "DTU", unit: "percent" }, { key: "storage", label: "Storage", unit: "percent" }, { key: "deadlocks", label: "Deadlocks", unit: "count" }] },
  { key: "storage", label: "Storage account", columns: [{ key: "used", label: "Used", unit: "bytes" }, { key: "transactions", label: "Transactions/s", unit: "per_second" }, { key: "latency", label: "E2E latency", unit: "ms" }] },
  { key: "redis", label: "Cache for Redis", columns: [{ key: "load", label: "Server load", unit: "percent" }, { key: "memory", label: "Memory", unit: "percent" }, { key: "hits", label: "Hit ratio", unit: "percent" }] },
];
const AZ_RES = [
  { id: "az-1", kind: "app_service", name: "shop-admin-portal", values: { requests: 12, http5xx: 0.1, response_ms: 240, cpu: 31 } },
  { id: "az-2", kind: "app_service", name: "shop-webhooks", values: { requests: 4, http5xx: 0.4, response_ms: 610, cpu: 18 } },
  { id: "az-3", kind: "sql", name: "shop-reporting", values: { dtu: 72, storage: 64, deadlocks: 0 } },
  { id: "az-4", kind: "storage", name: "shopassets", values: { used: 820e9, transactions: 140, latency: 18 }, storage_days_left: 140 },
  { id: "az-5", kind: "redis", name: "shop-sessions", values: { load: 22, memory: 58, hits: 97 } },
];
export function azure() {
  return {
    generated_at: iso(now()), subscriptions: ["Shop Production"],
    kinds: AZ_KINDS.map((k) => ({ ...k, count: AZ_RES.filter((r) => r.kind === k.key).length })),
    resources: AZ_RES.map((r) => ({ ...r, resource_group: "rg-shop-prod", subscription: "Shop Production" })),
  };
}
export function azureCost() {
  return { through: iso(now() - 86400).slice(0, 10), kinds: [{ kind: "app_service", recent: 412.5, previous: 398.1 }, { kind: "sql", recent: 620, previous: 540.2 }, { kind: "storage", recent: 88.3, previous: 85 }, { kind: "redis", recent: 150, previous: 150 }].map((k) => ({ ...k, subscriptions: [{ name: "Shop Production", cost: k.recent }] })) };
}
export function azureResource(params: URLSearchParams) {
  const r = rangeOf(params);
  const res = AZ_RES.find((x) => x.id === params.get("id")) ?? AZ_RES[0];
  const kind = AZ_KINDS.find((k) => k.key === res.kind)!;
  return { range: r.key, resource: { ...res, resource_group: "rg-shop-prod", subscription: "Shop Production" }, columns: kind.columns, series: Object.fromEntries(Object.entries(res.values).map(([k, v]) => [k, [series(k, v, r)]])) };
}
export function azureEndpoints() {
  return { range: "1h", source: "insights", endpoints: [["GET", "/admin/orders"], ["POST", "/admin/refunds"], ["GET", "/admin/reports"]].map(([method, route], i) => ({ method, route, requests: 9000 / (i + 1) | 0, rps: round(2.5 / (i + 1), 2), error_pct: i === 1 ? 1.4 : 0.1, p50_ms: 120 + i * 60, p95_ms: 380 + i * 200, p99_ms: 800 + i * 300 })) };
}
export function azureCatalog() {
  return { generated_at: iso(now()), kinds: AZ_KINDS.map((k) => ({ key: k.key, label: k.label })), resources: AZ_RES.map((r) => ({ id: r.id, kind: r.kind, type: `Microsoft.Web/${r.kind}`, name: r.name, resource_group: "rg-shop-prod", subscription_id: "00000000-0000-0000-0000-000000000000", subscription: "Shop Production", location: "southeastasia", state: "Running" })) };
}
export function azureSelection(params: URLSearchParams) {
  return { workspace_id: Number(params.get("workspace_id") ?? 1), project_id: Number(params.get("project_id") ?? 0), resources: azureCatalog().resources.slice(0, 3) };
}
