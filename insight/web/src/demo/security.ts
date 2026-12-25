// Demo answers for Security, SIEM and Azure.
import siemCatalog from "./siemRules.json";
import { CLUSTER, SERVICES, WORKSPACE, hexId, incident, iso, now, rangeOf, round, series } from "./core";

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
    scanners: { posture_at: iso(now() - 3600), posture_complete: true, vulndb_at: iso(now() - 7200), matched_at: iso(now() - 3500), images: 11, running_images: 14, threat_learning: 0, threat_watching: 9, threat: true },
    signals: [
      { key: "t1", namespace: "storefront", workload: "web-frontend", rule: "TD-003", title: "Program run from a temporary directory", severity: "high", count: 2 },
      { key: "t2", namespace: "orders", workload: "orders-api", rule: "TD-004", title: "Network tool run in a container", severity: "medium", count: 2 },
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

/** Weighed as the API weighs them (riskyWorkloads in security_overview.go). */
function riskiest() {
  const many = (n: number, what: string) => `${n} ${what}${n === 1 ? "" : "s"}`;
  return SERVICES.map((s, i) => {
    const vulns = VULNS.filter((v) => v.services.includes(s.name));
    const open = SIGNALS.filter((x) => x.workload === s.name && x.status !== "closed");
    const urgent = open.filter((x) => x.severity === "high" || x.severity === "critical").length;
    const kev = vulns.filter((v) => v.kev).length, fixable = vulns.filter((v) => v.severity === "critical").length, checks = failing(s.name, i).filter((c) => c.severity === "high").length, overdue = fixable;
    const exposed = s.namespace === "storefront" ? "internet" : "", weight = exposed ? 1.5 : 1;
    const parts = { known_exploited: 30 * kev * weight, fixable: 4 * fixable * weight, checks: 2 * checks * weight, signals: (25 * Math.min(urgent, 3) + 5 * Math.min(open.length - urgent, 3)) * weight, overdue: 3 * overdue * weight };
    return { namespace: s.namespace, workload: s.name, kind: "Deployment", score: Object.values(parts).reduce((a, b) => a + b, 0), parts, exposed, known_exploited: kev, fixable, misconfigurations: sev(0, checks, 2, 1), signals: open.length, overdue,
      reasons: [kev && many(kev, "known exploited CVE"), exposed && "Reachable from the internet", open.length && many(open.length, "open signal"), fixable && `${many(fixable, "critical CVE")} with a fix`, checks && many(checks, "critical or high check"), overdue && many(overdue, "overdue finding")].filter(Boolean) };
  }).filter((w) => w.score > 0).sort((a, b) => b.score - a.score);
}

/** A count per day over the last 30 days. */
const whole = (name: string, base: number, spread: number) => { const to = Math.floor(now() / 86400) * 86400, all = series(name, base, { from: to - 86400 * 30, to, step: 86400 }, { spread }); return { ...all, points: all.points.map((p) => ({ ...p, v: Math.round(p.v) })) }; };

export function securityOverview(params: URLSearchParams) {
  const r = rangeOf(params);
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()),
    sources: [
      { name: "vulnerabilities", label: "Image scan", state: "ok", at: iso(now() - 3500), note: "" }, { name: "posture", label: "Configuration", state: "ok", at: iso(now() - 3600), note: "" },
      { name: "runtime", label: "Runtime", state: "ok", at: iso(now() - 30), note: "" }, { name: "siem", label: "Signals", state: "ok", at: iso(now() - 60), note: "" },
    ],
    totals: { known_exploited: 1, exposed_known_exploited: 1, critical: 3, high: 11, misconfig_high: 6, cluster_high: 2, open_signals: openSignals(), overdue: 3, expiring_decisions: 1 },
    actions: [
      { kind: "kev", severity: "high", title: "Upgrade golang.org/x/net to 0.17.0", detail: "CVE-2023-44487 (HTTP/2 Rapid Reset) is known exploited and api-gateway is reachable from the internet", namespace: "storefront", workload: "api-gateway", workload_kind: "Deployment", target: "CVE-2023-44487", view: "vulnerabilities", exposed: "internet", reasons: ["Known exploited", "Internet-facing"] },
      { kind: "signal", severity: "high", title: "Several attack techniques on web-frontend", detail: "A shell started by the application, then a program run from /tmp", namespace: "storefront", workload: "web-frontend", workload_kind: "Deployment", target: "5", view: "signals", reasons: ["New behaviour"] },
      { kind: "misconfig", severity: "high", title: "Privileged container in notifications", detail: "privileged: true gives the container the node's kernel", namespace: "messaging", workload: "notifications", workload_kind: "Deployment", target: "C-0057", view: "misconfigurations", reasons: ["High severity"] },
      { kind: "overdue", severity: "critical", title: "CVE-2024-45337 overdue by 25 days", detail: "golang.org/x/crypto in payments, api-gateway, inventory", target: "CVE-2024-45337", view: "vulnerabilities", reasons: ["Past the 15-day policy"] },
    ],
    more_actions: 6,
    workloads: riskiest(),
    trend: { vulnerabilities: [whole("critical", 3, 0.5), whole("high", 11, 0.25)], misconfigurations: [whole("high", 6, 0.3)], detections: [whole("high", 2, 1), whole("medium", 4, 1)] },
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

// The rules are the product's own: siemRules.json is SiemRules (agent),
// siemBuiltinRules, SiemSources and siemTactics of
// insight/api/internal/observability/artemis as JSON. The signals tell one
// made-up break-in: from the shop's web app to a Linux host and its database, and from Azure to the ERP server.
const ruleOf = (id: string) => [...siemCatalog.agent, ...siemCatalog.built_in].find((r) => r.id === id)!;
const names = (matches: number, ...list: string[]) => list.map((name) => ({ name, count: matches }));
interface SignalSpec { namespace?: string; status?: string; matches: number; first: number; last?: number; binary?: string; parent?: string; users?: string[]; ips?: string[]; paths?: string[]; lines?: string[] }
const signal = (id: number, ruleId: string, workload: string, x: SignalSpec) => {
  const rule = ruleOf(ruleId), status = x.status ?? "open", cloud = ruleId.startsWith("SC-"), pod = x.namespace && !cloud ? `${workload}-${hexId(id, 5)}` : "", node = cloud ? "" : x.namespace ? "node-4" : workload;
  const last = x.last ?? 60;
  return {
    id, cluster: CLUSTER, namespace: x.namespace ?? "", workload, rule: rule.id, title: rule.title, severity: rule.severity, tactic: rule.tactic, technique_id: rule.technique_id, technique: rule.technique,
    status, resolution: status === "closed" ? "benign" : "", assignee: status === "review" ? "demo" : "", suppressed_until: null, first_seen: iso(now() - x.first), last_seen: iso(now() - last), matches: x.matches, suppressed_matches: 0,
    entities: { pods: pod ? names(x.matches, pod) : [], nodes: node ? names(x.matches, node) : [], binaries: x.binary ? names(x.matches, x.binary) : [], parents: x.parent ? names(x.matches, x.parent) : [], users: names(x.matches, ...(x.users ?? [])), ips: names(x.matches, ...(x.ips ?? [])), paths: names(x.matches, ...(x.paths ?? [])) },
    samples: (x.lines ?? [""]).map((line, k) => ({ time: iso(now() - last - k * 40), pod, node, binary: x.binary ?? "", parent: x.parent ?? "", line })),
    updated_at: iso(now() - last),
  };
};
const OUTSIDE = "203.0.113.45", INSIDE = "10.20.4.17", HOST_IP = "10.20.4.30", HOST = "vm-orders-1";
const OUTSIDE_2 = "198.51.100.23", ADMIN = "ops@shop.example", AZURE = "azure.demo", ERP = "vm-erp-1";
const SIGNALS = [
  signal(1, "SD-001", "orders-db", { matches: 6, first: 540, users: ["deploy"], ips: [HOST_IP], lines: [`datname="orders" user="deploy" app="psql" client="${HOST_IP}:41822" state="active"`] }),
  signal(2, "SH-006", HOST, { matches: 2, first: 780, last: 420, users: ["deploy"], lines: ["pam_unix(sudo:session): session opened for user root(uid=0) by deploy(uid=1001)"] }),
  signal(16, "TD-013", HOST, { matches: 1, first: 690, last: 690, paths: ["/srv/orders-admin/uploads/inv-8841.php"], lines: ["file=/srv/orders-admin/uploads/inv-8841.php server=/usr/sbin/php-fpm8.2"] }),
  signal(3, "SH-002", HOST, { matches: 1, first: 960, last: 960, users: ["deploy"], ips: [INSIDE], lines: [`Accepted password for deploy from ${INSIDE} port 51544 ssh2`, `Failed password for deploy from ${INSIDE} port 51502 ssh2`] }),
  signal(4, "SH-001", HOST, { matches: 64, first: 1260, last: 970, users: ["admin", "deploy", "root"], ips: [INSIDE], lines: [`Failed password for root from ${INSIDE} port 51382 ssh2`] }),
  signal(12, "SN-001", "web-frontend", { namespace: "storefront", matches: 1, first: 1320, last: 1320, lines: ["storefront/web-frontend opened connections to a private address outside the cluster"] }),
  signal(5, "SE-001", "web-frontend", { namespace: "storefront", status: "review", matches: 3, first: 1500, last: 1380, binary: "/tmp/.cache/agent", parent: "/bin/sh" }),
  signal(6, "TD-003", "web-frontend", { namespace: "storefront", matches: 2, first: 1560, last: 1400, binary: "/tmp/.cache/agent", parent: "/bin/sh" }),
  signal(7, "TD-002", "web-frontend", { namespace: "storefront", matches: 9, first: 1620, last: 1380, binary: "/bin/sh", parent: "/usr/local/bin/node" }),
  signal(8, "SA-002", "web-frontend", { namespace: "storefront", matches: 38, first: 1980, last: 1640, ips: [OUTSIDE], paths: ["/search"], lines: ['"GET /search?q=1%20union%20select%20null HTTP/1.1" 500'] }),
  signal(9, "SA-003", "web-frontend", { namespace: "storefront", matches: 220, first: 2280, last: 1960, ips: [OUTSIDE], paths: ["/.env", "/.git/config", "/wp-admin"], lines: ['"GET /.env HTTP/1.1" 404', '"GET /.git/config HTTP/1.1" 404'] }),
  signal(10, "TD-004", "orders-api", { namespace: "orders", status: "review", matches: 2, first: 5400, binary: "/usr/bin/curl", parent: "/bin/sh" }),
  signal(11, "TD-001", "catalog", { namespace: "catalog", status: "closed", matches: 3, first: 86400 * 2, last: 86400 * 2 - 600, binary: "/bin/sh", parent: "runc" }),
  signal(17, "SC-007", "Azure sign-in", { namespace: AZURE, matches: 1, first: 9300, last: 9300, users: [ADMIN], ips: [OUTSIDE_2], lines: [`event=azure_signin user=${ADMIN} ip=${OUTSIDE_2} country=NL status=succeeded`] }),
  signal(13, "SC-001", ERP, { namespace: AZURE, matches: 1, first: 9000, last: 9000, users: [ADMIN], ips: [OUTSIDE_2], lines: [`event=azure op=microsoft.authorization/roleassignments/write user=${ADMIN} ip=${OUTSIDE_2} role="Owner"`] }),
  signal(14, "SC-002", ERP, { namespace: AZURE, matches: 2, first: 8400, last: 8280, users: [ADMIN], ips: [OUTSIDE_2], lines: [`event=azure op=microsoft.compute/virtualmachines/runcommand/action user=${ADMIN} ip=${OUTSIDE_2} status=succeeded`] }),
  signal(15, "SW-004", ERP, { matches: 1, first: 8220, last: 8220, users: ["svc-backup"] }),
  signal(18, "ER-005", ERP, { matches: 4, first: 7500, last: 7320, users: ["RFC_REPORT"], lines: ["event=sap_rfc_table_read id=CUZ sid=PRD instance=D00 client=100 user=RFC_REPORT terminal=vm-erp-1 target=LFBK", "event=sap_rfc_table_read id=CUZ sid=PRD instance=D00 client=100 user=RFC_REPORT terminal=vm-erp-1 target=USR02"] }),
];
const openSignals = () => SIGNALS.filter((s) => s.status !== "closed").length;

/** Detections are counted, so every point is a whole number. */
function detections(name: string, base: number, r: ReturnType<typeof rangeOf>) {
  const line = series(name, base, r, { spread: 0.8 });
  return { ...line, points: line.points.map((p) => ({ ...p, v: Math.round(p.v ?? 0) })) };
}

export function siemSignals(params: URLSearchParams) {
  const r = rangeOf(params);
  return { workspace: WORKSPACE, range: r.key, generated_at: iso(now()), ingested_until: iso(now() - 30), signals: SIGNALS, trend: [detections("high", 1, r), detections("medium", 2, r)], trend_missing: [], rules: [...siemCatalog.agent, ...siemCatalog.built_in] };
}

/** The break-in as siem_path.go joins it: the node's address on the host, then the host's own address on the database. */
export function siemPaths(params: URLSearchParams) {
  const target = (key: string, kind: string, namespace: string, name: string) => {
    const own = SIGNALS.filter((s) => s.workload === name && s.namespace === namespace && s.status !== "closed").sort((a, b) => a.first_seen.localeCompare(b.first_seen));
    const severity = ["critical", "high", "medium", "low"].find((x) => own.some((s) => s.severity === x))!;
    return { key, kind, namespace, name, severity, from: own[0].first_seen, to: own.map((s) => s.last_seen).sort().at(-1)!, signals: own.map((s) => s.id) };
  };
  const targets = [target("storefront/web-frontend", "workload", "storefront", "web-frontend"), target(`/${HOST}`, "host", "", HOST), target("db:/orders-db", "database", "", "orders-db")];
  const erp = [target(`${AZURE}/Azure sign-in`, "cloud", AZURE, "Azure sign-in"), target(`${AZURE}/${ERP}`, "cloud", AZURE, ERP), target(`/${ERP}`, "host", "", ERP)];
  const ids = new Set([...targets, ...erp].flatMap((t) => t.signals));
  return {
    workspace: WORKSPACE, range: rangeOf(params).key, generated_at: iso(now()), alone: new Set(SIGNALS.filter((s) => !ids.has(s.id) && s.status !== "closed").map((s) => `${s.namespace}/${s.workload}`)).size, missing: [], cut: false,
    paths: [{
      severity: ["critical", "high", "medium", "low"].find((x) => targets.some((t) => t.severity === x))!, from: targets[0].from, to: targets[2].to, sources: [OUTSIDE], targets,
      moves: [{ from: targets[0].key, to: targets[1].key, evidence: "node", detail: INSIDE, at: targets[1].from }, { from: targets[1].key, to: targets[2].key, evidence: "login", detail: HOST_IP, at: targets[2].from }],
    }, {
      severity: ["critical", "high", "medium", "low"].find((x) => erp.some((t) => t.severity === x))!, from: erp[0].from, to: erp[2].to, sources: [OUTSIDE_2], targets: erp,
      moves: [{ from: erp[0].key, to: erp[1].key, evidence: "source", detail: OUTSIDE_2, at: erp[1].from }, { from: erp[1].key, to: erp[2].key, evidence: "machine", detail: ERP, at: erp[2].from }],
    }],
    signals: SIGNALS.filter((s) => ids.has(s.id)),
  };
}

export function siemSignal(params: URLSearchParams) {
  const s = SIGNALS.find((x) => x.id === Number(params.get("id"))) ?? SIGNALS[0];
  return {
    signal: s, rule: ruleOf(s.rule),
    events: [{ at: s.first_seen, actor: "artemis", kind: "created", detail: "Rule matched" }, ...(s.status === "review" ? [{ at: iso(now() - 1800), actor: "demo", kind: "assign", detail: "Assigned to demo" }] : [])],
    related: SIGNALS.filter((x) => x.id !== s.id && x.workload === s.workload),
  };
}

const found = (rule: string) => ({
  open_signals: SIGNALS.filter((s) => s.rule === rule && s.status !== "closed").length,
  signals_24h: SIGNALS.filter((s) => s.rule === rule && s.first_seen > iso(now() - 86400)).length,
});

export function siemRules() {
  return {
    workspace: WORKSPACE, generated_at: iso(now()), can_edit: false, sources: siemCatalog.sources, tactics: siemCatalog.tactics, windows: [5, 10, 15, 30, 60],
    agent_rules: siemCatalog.agent.map((r) => ({ ...r, ...found(r.id) })),
    rules: siemCatalog.built_in.map((r, i) => ({
      ...r, source_label: { threats: "Agent runtime detections", posture: "Configuration checks", network: "Network connections", azure: "Azure activity log", azure_signins: "Azure sign-ins" }[r.source] ?? siemCatalog.sources.find((x) => x.id === r.source)?.label ?? r.source,
      enabled: true, state: { rule: r.id, last_run: iso(now() - 60), last_ok: iso(now() - 60), failures: 0, duration_ms: 120 + i * 17, signals: 1 },
      ...found(r.id),
    })),
  };
}

export function siemRuleTest() {
  return { range: "24h", windows: 144, signals: 3, matches: 46, targets: [{ name: "messaging/notifications", count: 41 }, { name: "orders/orders-api", count: 5 }], samples: SIGNALS[0].samples, took_ms: 380 };
}

// --- Azure ---

const azCol = (key: string, label: string, unit: string) => ({ key, label, unit });
// The columns the server sends for each type (azure.go).
const AZ_KINDS = [
  { key: "appservice", label: "App Services", columns: [azCol("requests", "Requests", "per_second"), azCol("http5xx", "5xx", "per_second"), azCol("http4xx", "4xx", "per_second"), azCol("response", "Response time", "seconds"), azCol("memory", "Memory", "bytes"), azCol("cpu", "CPU time", "cores")] },
  { key: "appplan", label: "App Service plans", columns: [azCol("cpu", "CPU", "percent"), azCol("memory", "Memory", "percent"), azCol("http_queue", "HTTP queue", "count")] },
  { key: "sql", label: "SQL databases", columns: [azCol("cpu", "CPU", "percent"), azCol("storage", "Storage", "percent"), azCol("workers", "Workers", "percent"), azCol("sessions", "Sessions", "percent"), azCol("failed", "Failed connections", "per_second"), azCol("deadlocks", "Deadlocks", "per_second")] },
  { key: "redis", label: "Redis caches", columns: [azCol("cpu", "CPU", "percent"), azCol("memory", "Memory", "percent"), azCol("load", "Server load", "percent"), azCol("clients", "Clients", "count")] },
  { key: "vm", label: "Virtual machines", columns: [azCol("cpu", "CPU", "percent"), azCol("memory_free", "Free memory", "bytes"), azCol("net_in", "Network in", "bytes_per_second"), azCol("net_out", "Network out", "bytes_per_second"), azCol("available", "Available", "ratio")] },
  { key: "keyvault", label: "Key vaults", columns: [azCol("availability", "Availability", "percent"), azCol("latency", "API latency", "ms"), azCol("saturation", "Saturation", "percent")] },
];
const AZ_RES: Array<{ id: string; kind: string; name: string; values: Record<string, number>; storage_days_left?: number; grew?: Record<string, number> }> = [
  { id: "az-1", kind: "appservice", name: "shop-admin-portal", values: { requests: 12, http5xx: 0.02, http4xx: 0.3, response: 0.24, memory: 640e6, cpu: 0.31 } },
  { id: "az-2", kind: "appservice", name: "shop-webhooks", values: { requests: 4, http5xx: 0.48, http4xx: 0.1, response: 1.42, memory: 910e6, cpu: 0.18 }, grew: { http5xx: 30, response: 4 } },
  { id: "az-6", kind: "appservice", name: "shop-partner-api", values: { requests: 7.5, http5xx: 0, http4xx: 0.2, response: 0.31, memory: 480e6, cpu: 0.12 } },
  { id: "az-7", kind: "appplan", name: "plan-shop-prod", values: { cpu: 46, memory: 78, http_queue: 0 } },
  { id: "az-3", kind: "sql", name: "shop-reporting", values: { cpu: 72, storage: 64, workers: 12, sessions: 4, failed: 0, deadlocks: 0 }, storage_days_left: 41 },
  { id: "az-8", kind: "sql", name: "shop-billing", values: { cpu: 18, storage: 31, workers: 3, sessions: 2, failed: 0, deadlocks: 0 }, storage_days_left: 700 },
  { id: "az-5", kind: "redis", name: "shop-sessions", values: { cpu: 14, memory: 58, load: 22, clients: 180 } },
  { id: "az-4", kind: "vm", name: "vm-batch-01", values: { cpu: 38, memory_free: 5.2e9, net_in: 420e3, net_out: 310e3, available: 1 } },
  { id: "az-9", kind: "vm", name: "vm-batch-02", values: { cpu: 41, memory_free: 4.7e9, net_in: 380e3, net_out: 290e3, available: 1 } },
  { id: "az-10", kind: "keyvault", name: "kv-shop-prod", values: { availability: 100, latency: 21, saturation: 2 } },
];
export function azure() {
  return {
    generated_at: iso(now()), subscriptions: ["Shop Production"],
    kinds: AZ_KINDS.map((k) => ({ ...k, count: AZ_RES.filter((r) => r.kind === k.key).length })),
    resources: AZ_RES.map((r) => ({ ...r, resource_group: "rg-shop-prod", subscription: "Shop Production" })),
  };
}
export function azureCost() {
  return { through: iso(now() - 86400).slice(0, 10), kinds: [{ kind: "appplan", recent: 412.5, previous: 398.1 }, { kind: "sql", recent: 620, previous: 540.2 }, { kind: "vm", recent: 288.3, previous: 285 }, { kind: "redis", recent: 150, previous: 150 }].map((k) => ({ ...k, subscriptions: [{ name: "Shop Production", cost: k.recent }] })) };
}
export function azureResource(params: URLSearchParams) {
  const r = rangeOf(params);
  const res = AZ_RES.find((x) => x.id === params.get("id")) ?? AZ_RES[0];
  const kind = AZ_KINDS.find((k) => k.key === res.kind)!;
  return { range: r.key, resource: { ...res, resource_group: "rg-shop-prod", subscription: "Shop Production" }, columns: kind.columns, series: Object.fromEntries(Object.entries(res.values).map(([k, v]) => [k, [res.grew?.[k] ? incident(res.name, v, r, res.grew[k]) : series(res.name, v, r, ["available", "availability"].includes(k) ? { spread: 0 } : {})]])) };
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
