// Demo answers for the admin pages: users and teams, Manage (workspaces,
// projects, agents, uptime checks, databases, notifications).
import { CLUSTER, PROJECT, SERVICES, hexId, iso, now } from "./core";

const user = (id: number, username: string, full_name: string, role: string, teams: string[], extra: Record<string, unknown> = {}) =>
  ({ id, username, full_name, email: `${username}@example.com`, role, active: true, siem: role === "admin", sso: id > 2, has_password: id <= 2, teams, ...extra });
export const USERS = [
  user(1, "demo", "Demo User", "admin", ["platform"]),
  user(2, "dewi", "Dewi Lestari", "operator", ["payments-team"]),
  user(3, "bima", "Bima Pratama", "operator", ["platform"]),
  user(4, "sari", "Sari Wulandari", "viewer", ["catalog-team"]),
  user(5, "andre", "Andre Gunawan", "operator", ["web"]),
  user(6, "putri", "Putri Maharani", "viewer", ["payments-team"], { active: false }),
];
export const TEAMS = [
  { id: 1, name: "platform", members: [1, 3] }, { id: 2, name: "payments-team", members: [2, 6] },
  { id: 3, name: "catalog-team", members: [4] }, { id: 4, name: "web", members: [5] },
];

export function projectAccess(path: string) {
  if (path === "/project-access") return { "1": { users: 3, teams: 2 }, "2": { users: 1, teams: 1 }, "3": { users: 2, teams: 0 } };
  const g = (principal_type: "user" | "team", id: number, name: string) => ({ principal_type, id, name, granted_by: "demo", granted_at: iso(now() - 86400 * 20) });
  return { users: [g("user", 2, "Dewi Lestari"), g("user", 3, "Bima Pratama")], teams: [g("team", 2, "payments-team")] };
}

const key = (id: number, project_id: number, kind: "web" | "mobile") => ({ id, project_id, hint: `ak_…${hexId(id, 4)}`, kind, created_by: "demo", created_at: iso(now() - 86400 * 30) });
const PROJECTS = [
  { id: 1, workspace_id: 1, kind: "agent", name: "Shop", cluster: CLUSTER, project: PROJECT, created_by: "demo", created_at: iso(now() - 86400 * 60), namespaces: ["storefront", "orders", "catalog", "identity", "messaging"], platform: "", keys: [key(1, 1, "web")], origins: ["https://shop.example.com"] },
  { id: 2, workspace_id: 1, kind: "web", name: "Shop web", cluster: CLUSTER, project: "shop-web", created_by: "demo", created_at: iso(now() - 86400 * 40), origins: ["https://shop.example.com"], keys: [key(2, 2, "web")] },
  { id: 3, workspace_id: 1, kind: "mobile", name: "Shop Android", cluster: CLUSTER, project: "shop-android", created_by: "demo", created_at: iso(now() - 86400 * 35), keys: [key(3, 3, "mobile")], settings: { hash_user_ids: true, journeys: [{ key: "checkout", name: "Checkout", steps: [{ name: "Cart", operations: ["CartScreen"] }, { name: "Payment", operations: ["PaymentSheet"] }] }] } },
  { id: 4, workspace_id: 2, kind: "agent", name: "Back office VMs", cluster: "office-vms", project: "backoffice", created_by: "demo", created_at: iso(now() - 86400 * 20), platform: "linux", namespaces: [] },
];

export function registry() {
  return {
    workspaces: [
      { id: 1, slug: "demo", name: "Demo shop", created_by: "demo", created_at: iso(now() - 86400 * 60), projects: PROJECTS.filter((p) => p.workspace_id === 1), teams: [{ team_id: "1", granted_by: "demo", granted_at: iso(now() - 86400 * 60) }, { team_id: "2", granted_by: "demo", granted_at: iso(now() - 86400 * 30) }] },
      { id: 2, slug: "office", name: "Back office", created_by: "demo", created_at: iso(now() - 86400 * 20), projects: PROJECTS.filter((p) => p.workspace_id === 2), teams: [{ team_id: "1", granted_by: "demo", granted_at: iso(now() - 86400 * 20) }] },
    ],
    unassigned: [{ cluster: CLUSTER, project: "kube-system", namespaces: ["kube-system"], pods: 14, services: 0, hosts: 4 }],
    kinds: ["agent", "web", "mobile", "azure"], hub_apps: { revision: "r12", applied_revision: "r12", last_seen_at: iso(now() - 30) },
    vitals: [{ key: "cold_start", label: "Cold start", unit: "ms", about: "Launch to first frame", good: 1000, poor: 2500 }, { key: "ttid", label: "Time to initial display", unit: "ms", about: "Screen shown", good: 500, poor: 1000 }],
    cluster_namespaces: { [CLUSTER]: [...new Set(SERVICES.map((s) => s.namespace))].map((name) => ({ name, pods: 3 * SERVICES.filter((s) => s.namespace === name).length, project: PROJECT })).concat([{ name: "kube-system", pods: 14, project: "" }, { name: "data", pods: 5, project: PROJECT }]) },
  };
}

export function agentClusters() {
  return {
    clusters: [
      {
        platform: "kubernetes", cluster: CLUSTER, desired_state: "run", auto_update: true, update_to: "", changed_by: "demo", changed_at: iso(now() - 86400 * 6), reported_state: "run", version: "0.19.12",
        workloads: [{ kind: "DaemonSet", name: "artemis-agent", image: "registry.example.com/artemis-agent:0.19.12", desired: 4, ready: 4, updated: 4 }, { kind: "Deployment", name: "artemis-cluster-agent", image: "registry.example.com/artemis-agent:0.19.12", desired: 1, ready: 1, updated: 1 }],
        message: "", last_seen_at: iso(now() - 15), namespace_policy: { mode: "exclude", namespaces: ["kube-system"], revision: 3 }, applied_namespace_revision: 3,
        seen_namespaces: registry().cluster_namespaces[CLUSTER],
      },
      {
        platform: "hosts", cluster: "office-vms", desired_state: "run", auto_update: false, update_to: "", changed_by: "demo", changed_at: iso(now() - 86400 * 20), reported_state: "run", version: "0.19.11", workloads: [], message: "", last_seen_at: iso(now() - 40),
        hosts: [
          { name: "erp-01", os: "linux", os_version: "Ubuntu 22.04", arch: "amd64", version: "0.19.11", platform: "linux", docker: true, iis: false, iis_sites: [], state: "run", message: "", enrolled_at: iso(now() - 86400 * 20), last_seen_at: iso(now() - 40), apm: [{ kind: "unit", name: "erp.service", lang: "java", service: "erp", on: true }] },
          { name: "files-01", os: "windows", os_version: "Windows Server 2022", arch: "amd64", version: "0.19.11", platform: "windows", docker: false, iis: true, iis_sites: ["Intranet"], state: "run", message: "", enrolled_at: iso(now() - 86400 * 18), last_seen_at: iso(now() - 50), apm: [{ kind: "pool", name: "IntranetPool", lang: "dotnet", service: "intranet", on: false }] },
        ],
        host_apm: { "erp.service": { on: true, lang: "java" } },
      },
    ],
    latest: { version: "0.19.12", image: "registry.example.com/artemis-agent:0.19.12" }, poll_seconds: 30, host_latest: { version: "0.19.12" }, control_plane: true,
  };
}

export function agentApm() {
  return {
    cluster: CLUSTER, policy: { revision: 2, namespaces: ["orders", "storefront", "catalog"], overrides: {} }, applied_revision: 2, webhook: "ok",
    workloads: SERVICES.map((s) => ({ namespace: s.namespace, kind: "Deployment", name: s.name, pods: 3, tracer: s.language === "go" ? "manual (OpenTelemetry SDK)" : "auto", action: "", current: 3 })),
    restart: null, restart_done: null, restart_queue: [], restart_failures: [],
    detected: SERVICES.map((s) => ({ namespace: s.namespace, kind: "Deployment", name: s.name, container: s.name, runtime: s.language })), detected_read: true,
    namespaces: registry().cluster_namespaces[CLUSTER], version: "0.19.12", last_seen_at: iso(now() - 15), languages: ["java", "nodejs", "python", "dotnet"],
    planned: SERVICES.filter((s) => s.language !== "go").map((s) => ({ namespace: s.namespace, kind: "Deployment", name: s.name, language: s.language, source: "detected" })),
  };
}

export function syntheticChecks() {
  const c = (id: number, name: string, url: string) => ({ id, cluster: CLUSTER, project: PROJECT, name, url, interval_seconds: 60, max_response_ms: 1000, status_below: 400, cert_min_days: 14, created_by: "demo", created_at: iso(now() - 86400 * 30) });
  return {
    checks: [c(1, "Storefront home", "https://shop.example.com/"), c(2, "Checkout API", "https://api.example.com/checkout/health"), c(3, "Payments webhook", "https://api.example.com/payments/webhook"), c(4, "Login", "https://shop.example.com/login"), c(5, "Search", "https://shop.example.com/search?q=shoes")],
    revision: "r5", applied_revision: "r5",
    sources: [{ id: 1, name: "Platform Gatus", url: "https://gatus.example.com", cluster: CLUSTER, project: PROJECT, groups: ["storefront"], has_token: true, created_by: "demo", created_at: iso(now() - 86400 * 25) }],
  };
}

export function managedDatabases() {
  const d = (id: number, name: string, engine: string, host: string, status: string, message = "") => ({ id, cluster: CLUSTER, project: PROJECT, name, engine, host, port: engine === "mysql" ? 3306 : engine === "mssql" ? 1433 : 5432, database: name.split("-")[1] ?? name, tls: engine !== "mysql", tls_verify: false, username: "artemis_monitor", admin_user: "", key_current: true, status, message, checked_at: iso(now() - 60), created_by: "demo", created_at: iso(now() - 86400 * 30) });
  return { databases: [d(1, "postgres-orders", "postgres", "orders-db.example.internal", "ok"), d(2, "postgres-users", "postgres", "users-db.example.internal", "ok"), d(3, "mysql-legacy", "mysql", "legacy-db.example.internal", "error", "track_io_timing is off: query timings are estimates")] };
}

export function enrollTokens() {
  return { tokens: [{ kind: "cluster", id: 1, cluster: CLUSTER, validity_days: 7, created_by: "demo", created_at: iso(now() - 86400 * 60), expires_at: iso(now() - 86400 * 53), used_at: iso(now() - 86400 * 59), revoked_at: null, cert_not_after: iso(now() + 86400 * 300) }, { kind: "hosts", id: 2, cluster: "office-vms", validity_days: 30, created_by: "demo", created_at: iso(now() - 86400 * 20), expires_at: iso(now() + 86400 * 10), used_at: iso(now() - 86400 * 18), revoked_at: null, cert_not_after: null }] };
}

export function notifySettings() {
  return { enabled: true, revision: 4, updated_by: "demo", updated_at: iso(now() - 86400 * 10), server_enabled: true, control_plane: true, teams: ["platform", "payments-team", "catalog-team", "web"], routes: [{ team_id: "payments-team", chat_id: "-1001234567890", updated_by: "demo", updated_at: iso(now() - 86400 * 10) }, { team_id: "platform", chat_id: "-1009876543210" }] };
}

export function notifyChannels() {
  const c = (id: number, name: string, kind: string, target: string, teams: string[], all_alerts: boolean, enabled = true, signed = false) =>
    ({ id, name, kind, target, teams, all_alerts, enabled, secret_set: kind !== "email", signed, updated_by: "demo", updated_at: iso(now() - 86400 * id) });
  return { email_ready: true, channels: [
    c(2, "On-call", "pagerduty", "us", ["platform", "payments-team"], false), c(3, "Payments leads", "email", "dewi@example.com, putri@example.com", ["payments-team"], false),
    c(4, "Platform bot", "telegram", "-1001234567890", ["platform"], true, false), c(1, "Shop alerts", "slack", "", ["platform", "payments-team", "web"], true), c(5, "Ticket intake", "webhook", "tickets.example.com", ["platform"], false, true, true),
  ] };
}

export function notifyOutbox() {
  const m = (id: number, monitor: string, group: string, severity: string, status: string, age: number, channel = "slack", channel_name = "Shop alerts") => ({ id, monitor, group, cluster: CLUSTER, project: PROJECT, team: "payments-team", channel, channel_name, severity, title: `${monitor}: ${group}`, body: `${monitor} is ${severity} for ${group}`, status, attempts: 1, last_error: "", created_at: iso(now() - age), sent_at: status === "sent" ? iso(now() - age + 2) : null });
  return { messages: [m(1, "Payments error rate", "POST /charge", "critical", "sent", 1500), m(4, "Payments error rate", "POST /charge", "critical", "sent", 1500, "pagerduty", "On-call"), m(2, "Checkout p95 latency", "POST /checkout/:id/confirm", "warn", "sent", 1400), m(3, "Pod restarts", "orders/orders-api-6c8d97b5f4-x2kfp", "critical", "sent", 3600)] };
}

export function grants() {
  return { grants: [{ team_id: "1", cluster: CLUSTER, project: PROJECT, granted_by: "demo", granted_at: iso(now() - 86400 * 60) }, { team_id: "2", cluster: CLUSTER, project: PROJECT, granted_by: "demo", granted_at: iso(now() - 86400 * 30) }] };
}

