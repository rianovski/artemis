// The made-up shop the demo build shows: one cluster, nine services and an
// incident in payments. Shared by every part of the demo API.

export const CLUSTER = "demo-prod";
export const PROJECT = "shop";
export const WORKSPACE = { cluster: CLUSTER, project: PROJECT };
export interface DemoService { name: string; namespace: string; language: string; rps: number; err: number; p95: number; kind?: "application" | "platform" }
export const SERVICES: DemoService[] = [
  { name: "web-frontend", namespace: "storefront", language: "nodejs", rps: 182, err: 0.4, p95: 210 },
  { name: "api-gateway", namespace: "storefront", language: "go", rps: 240, err: 1.1, p95: 340 },
  { name: "checkout", namespace: "orders", language: "java", rps: 38, err: 2.4, p95: 620 },
  { name: "payments", namespace: "orders", language: "go", rps: 31, err: 6.8, p95: 1480 },
  { name: "orders-api", namespace: "orders", language: "python", rps: 64, err: 0.9, p95: 450 },
  { name: "inventory", namespace: "catalog", language: "go", rps: 96, err: 0.2, p95: 95 },
  { name: "catalog", namespace: "catalog", language: "nodejs", rps: 150, err: 0.1, p95: 120 },
  { name: "users", namespace: "identity", language: "dotnet", rps: 54, err: 0.3, p95: 160 },
  { name: "notifications", namespace: "messaging", language: "python", rps: 12, err: 0.5, p95: 280 },
];

export const RANGES = ["15m", "1h", "6h", "24h", "7d"];
export const RANGE_S: Record<string, number> = { "15m": 900, "1h": 3600, "6h": 21600, "24h": 86400, "7d": 604800 };

// --- small helpers ---

export const now = () => Math.floor(Date.now() / 1000);
export const iso = (s: number) => new Date(s * 1000).toISOString();
export const round = (v: number, d = 2) => Math.round(v * 10 ** d) / 10 ** d;
/** A repeatable wobble in [-1, 1] for a name at a time, so a refresh moves smoothly. */
export function wave(seed: string, t: number): number {
  let h = 0;
  for (const c of seed) h = (h * 31 + c.charCodeAt(0)) | 0;
  const a = (h % 97) / 97;
  return 0.55 * Math.sin(t / 900 + a * 6.28) + 0.3 * Math.sin(t / 211 + a * 3.1) + 0.15 * Math.sin(t / 47 + a * 9.7);
}
export function rangeOf(params: URLSearchParams): { from: number; to: number; step: number; key: string } {
  const key = params.get("range") ?? "1h";
  const span = RANGE_S[key] ?? 3600;
  const step = Math.max(15, Math.round(span / 60 / 15) * 15);
  const to = Math.floor(now() / step) * step;
  return { from: to - span, to, step, key };
}
/** An incident in payments: the last ~25 minutes run hot. */
export const INCIDENT_S = 25 * 60;
export const hot = (t: number) => t > now() - INCIDENT_S;
export function series(name: string, base: number, r: { from: number; to: number; step: number }, opts: { spread?: number; spike?: number } = {}) {
  const points = [];
  for (let t = r.from; t <= r.to; t += r.step) {
    const v = base * (1 + (opts.spread ?? 0.18) * wave(name, t)) * (opts.spike && hot(t) ? opts.spike : 1);
    points.push({ t, v: round(Math.max(0, v), 3) });
  }
  return { name, points };
}
/** A series that sits at value during the incident and at value / spike before it. */
export function incident(name: string, value: number, r: { from: number; to: number; step: number }, k: number, spread = 0.18) {
  return series(name, value / k, r, { spread, spike: k });
}
export const spike = (s: DemoService) => (s.name === "payments" ? 3.2 : s.name === "checkout" ? 1.8 : 1);
export const header = (s: DemoService) => ({
  name: s.name, namespace: s.namespace, environment: "production", rps: s.rps, error_pct: s.err, p95_ms: s.p95,
  slo_error_ratio_1h: round(s.err / 100, 4), slo_slow_ratio_1h: round(s.p95 > 1000 ? 0.08 : 0.01, 4),
  traced: true, outbound_rps: round(s.rps * 0.6, 1), language: s.language, kind: s.kind ?? "application",
});
/** Like Kubernetes' own random parts: one per ReplicaSet, one per pod, and no vowels in either. */
export const kubeHash = (seed: number, len: number) => [...hexId(seed, len)].map((c) => "bc2d456789fghjkm"[parseInt(c, 16)]).join("");
export function hexId(seed: number, len: number) {
  let out = "";
  let x = seed * 2654435761;
  while (out.length < len) { x = (x * 1103515245 + 12345) >>> 0; out += x.toString(16).padStart(8, "0"); }
  return out.slice(0, len);
}

// --- the made-up data ---

export const EDGES: Array<[string, string, string]> = [
  ["web-frontend", "api-gateway", "service"], ["api-gateway", "catalog", "service"], ["api-gateway", "checkout", "service"],
  ["api-gateway", "users", "service"], ["checkout", "payments", "service"], ["checkout", "orders-api", "service"],
  ["checkout", "inventory", "service"], ["orders-api", "notifications", "service"], ["payments", "postgres", "database"],
  ["orders-api", "postgres", "database"], ["catalog", "redis", "cache"], ["users", "postgres", "database"],
  ["notifications", "kafka", "queue"], ["payments", "api.stripe.com", "external"],
];

export function serviceMap(params: URLSearchParams) {
  const nodes = [
    ...SERVICES.map((s) => ({
      id: s.name, name: s.name, system: "", namespace: s.namespace, kind: "service",
      health: s.err >= 5 ? "critical" : s.err >= 1 ? "warn" : "ok", rps: s.rps, error_pct: s.err, p95_ms: s.p95,
    })),
    { id: "postgres", name: "postgres", system: "postgresql", kind: "database", health: "warn", rps: 210, error_pct: 0.2, p95_ms: 38 },
    { id: "redis", name: "redis", system: "redis", kind: "cache", health: "ok", rps: 420, error_pct: 0, p95_ms: 2 },
    { id: "kafka", name: "kafka", system: "kafka", kind: "queue", health: "ok", rps: 12, error_pct: 0, p95_ms: 6 },
    { id: "api.stripe.com", name: "api.stripe.com", system: "", kind: "external", health: "warn", rps: 29, error_pct: 4.1, p95_ms: 1320 },
  ];
  const rpsOf = (id: string) => nodes.find((n) => n.id === id)?.rps ?? 10;
  const edges = EDGES.map(([source, target, kind]) => ({
    source, target, kind, rps: round(Math.min(rpsOf(source), rpsOf(target)) * 0.7, 1),
    error_pct: target === "payments" || target === "api.stripe.com" ? 5.6 : 0.3,
    p95_ms: target === "payments" ? 1460 : target === "postgres" ? 40 : 120,
  }));
  return { workspace: WORKSPACE, range: params.get("range") ?? "1h", generated_at: iso(now()), nodes, edges };
}

export function overview(params: URLSearchParams) {
  const r = rangeOf(params);
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()),
    tiles: {
      services: SERVICES.length, rps: SERVICES.reduce((a, s) => a + s.rps, 0), error_pct: 1.6, worst_p95_ms: 1480,
      pods: 27, pods_not_running: 1, restarts: 14, deployments_unavailable: 1, probes_up: 6, probes_down: 1,
    },
    services: SERVICES.map(header),
    traffic: SERVICES.map((s) => series(s.name, s.rps, r)),
    errors: SERVICES.map((s) => incident(s.name, s.err, r, spike(s), 0.2)),
    latency: SERVICES.map((s) => incident(s.name, s.p95, r, spike(s))),
  };
}

export const ENDPOINTS: Record<string, string[]> = {
  "web-frontend": ["GET /", "GET /product/:id", "GET /cart", "POST /cart/items"],
  "api-gateway": ["GET /api/products", "POST /api/checkout", "GET /api/me", "GET /api/orders"],
  checkout: ["POST /checkout", "GET /checkout/:id", "POST /checkout/:id/confirm"],
  payments: ["POST /charge", "POST /refund", "GET /payment/:id"],
  "orders-api": ["POST /orders", "GET /orders/:id", "GET /orders"],
  inventory: ["GET /stock/:sku", "POST /reserve"],
  catalog: ["GET /products", "GET /products/:id", "GET /search"],
  users: ["GET /users/me", "POST /login", "POST /token/refresh"],
  notifications: ["POST /send", "consume order.created"],
};

/**
 * A service's requests split over its endpoints: the first takes most of them,
 * and most of the failures, so that together they are the service's own numbers.
 */
export function endpointRows(s: DemoService, span: number) {
  const eps = ENDPOINTS[s.name] ?? ["GET /"], rest = eps.length - 1;
  return eps.map((name, i) => {
    const share = !rest ? 1 : i === 0 ? 0.8 : 0.2 * (rest - i + 1) / (rest * (rest + 1) / 2);
    const error_pct = round(s.err * (!rest ? 1 : i === 0 ? 1.15 : 0.4), 2), p95_ms = Math.round(s.p95 * (i === 0 ? 1.05 : 0.6 - i * 0.1));
    const requests = Math.round(s.rps * share * span), hotFor = Math.min(span, INCIDENT_S);
    return { name, rps: round(s.rps * share, 1), error_pct, p95_ms, requests, errors: Math.round(s.rps * share * error_pct / 100 * (hotFor + (span - hotFor) / spike(s))), total_s: Math.round(requests * p95_ms * 0.4 / 1000) };
  });
}
const BUCKETS = [25, 50, 100, 250, 500, 1000, 2500, null];
/** Requests per latency bucket: few are slower than the p95 it goes with. */
export const latencyBuckets = (p95: number, requests: number) => {
  // The median sits at 0.4 of the p95 everywhere in the demo.
  const below = (ms: number) => 1 / (1 + Math.exp(-3.2 * Math.log(ms / (p95 * 0.4))));
  return BUCKETS.map((upper_ms, i) => ({ upper_ms, count: Math.round(requests * ((upper_ms === null ? 1 : below(upper_ms)) - (i ? below(BUCKETS[i - 1]!) : 0))) }));
};

export function serviceDetail(params: URLSearchParams) {
  const s = SERVICES.find((x) => x.name === params.get("service")) ?? SERVICES[0];
  const r = rangeOf(params);
  const span = RANGE_S[r.key] ?? 3600;
  const dep = (name: string, kind: string) => ({ service: name, kind, rps: round(s.rps * 0.5, 1), error_pct: name === "payments" ? 6.2 : 0.4, p95_ms: name === "payments" ? 1400 : 90 });
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()), service: header(s),
    requests: [series("requests", s.rps, r)],
    error_pct: [incident("errors", s.err, r, spike(s), 0.4)],
    latency: [incident("p50", s.p95 * 0.4, r, spike(s)), incident("p95", s.p95, r, spike(s)), incident("p99", s.p95 * 1.7, r, spike(s))],
    endpoints: endpointRows(s, span),
    latency_buckets: latencyBuckets(s.p95, s.rps * span),
    upstream: EDGES.filter(([, t]) => t === s.name).map(([src]) => dep(src, "service")),
    downstream: EDGES.filter(([src]) => src === s.name).map(([, t, k]) => dep(t, k)),
    probes: null, health_checks: null, outgoing_operations: [],
    deployments: [
      { service: s.name, version: s.name === "payments" ? "v2.14.0" : "v1.8.3", source: "image", at: iso(now() - (s.name === "payments" ? 1800 : 86400 * 2)), first_seen: iso(now() - 1800), last_seen: iso(now()), deployed: s.name === "payments", pods: 3, requests: 120000, error_pct: s.err, p95_ms: s.p95, checked: true, faulty: s.name === "payments", evidence: null },
    ],
    compare: null, heatmap: null,
  };
}

export const ISSUES = [
  { service: "payments", operation: "POST /charge", message: "upstream timeout calling api.stripe.com after 1200ms", http_status: "504", count: 1842, age: 1500, spike: 4 },
  { service: "checkout", operation: "POST /checkout/:id/confirm", message: "PaymentDeclinedException: payment service returned 504", http_status: "502", count: 911, age: 1450, spike: 3 },
  { service: "orders-api", operation: "POST /orders", message: "psycopg.errors.LockNotAvailable: could not obtain lock on row in relation \"orders\"", http_status: "500", count: 133, age: 86400 * 3, spike: 1 },
  { service: "api-gateway", operation: "GET /api/me", message: "context deadline exceeded (Client.Timeout exceeded while awaiting headers)", http_status: "503", count: 77, age: 86400, spike: 1 },
  { service: "notifications", operation: "consume order.created", message: "KeyError: 'email' in template render", http_status: "", count: 21, age: 86400 * 5, spike: 1 },
];

/** The points as whole numbers that add up to total. */
function whole(points: Array<{ t: number; v: number }>, total: number) {
  const sum = points.reduce((a, p) => a + p.v, 0) || 1;
  let before = 0;
  return points.map((p) => { const from = Math.round((before / sum) * total); before += p.v; return { t: p.t, v: Math.round((before / sum) * total) - from }; });
}

export function errors(params: URLSearchParams) {
  const r = rangeOf(params);
  const issues = ISSUES.map((i, n) => ({
    id: `iss-${n + 1}`, service: i.service, operation: i.operation, message: i.message, http_status: i.http_status, count: i.count,
    first_seen: iso(now() - i.age), last_seen: iso(now() - 20), status: "open",
    // A spiking issue barely shows before the incident began.
    points: whole(series(i.message, 1, r, { spread: 0.5, spike: i.spike }).points.map((p) => ({ t: p.t, v: i.spike > 1 && !hot(p.t) ? p.v * 0.03 : p.v })), i.count),
  }));
  return { workspace: WORKSPACE, range: r.key, generated_at: iso(now()), capped: false, total: issues.reduce((a, i) => a + i.count, 0), services: 5, issues, can_triage: false };
}

export const LOG_TEMPLATES: Array<[string, string, string]> = [
  ["payments", "error", "charge failed: upstream timeout calling api.stripe.com (1200ms) order_id=%"],
  ["checkout", "error", "confirm checkout %: payment service returned 504, rolling back reservation"],
  ["checkout", "warn", "retrying payment call (attempt 2/3) for checkout %"],
  ["api-gateway", "info", "GET /api/products 200 34ms"],
  ["catalog", "info", "cache hit ratio 0.94 over last 60s"],
  ["orders-api", "warn", "slow query 812ms: UPDATE orders SET status=$1 WHERE id=$2"],
  ["inventory", "info", "reserved 2 units sku=SKU-%"],
  ["users", "info", "token refreshed for user %"],
  ["notifications", "info", "sent order confirmation email order_id=%"],
  ["payments", "warn", "circuit breaker half-open for api.stripe.com"],
  ["web-frontend", "info", "GET /product/% 200 88ms"],
];

export function logs(params: URLSearchParams) {
  const r = rangeOf(params);
  const terms = (params.get("search") ?? params.get("q") ?? "").toLowerCase().split(/\s+/).filter(Boolean);
  const term = (key: string) => terms.find((t) => t.startsWith(`${key}:`))?.slice(key.length + 1);
  const want = params.get("service") || term("service");
  const level = params.get("level") || term("level");
  const search = terms.filter((t) => !/^(service|level):/.test(t)).map((t) => t.replace(/^\w+:/, "")).join(" ");
  const lines = [];
  const base = Math.floor(now() / 5) * 5;
  for (let i = 0; lines.length < 120 && i < 600; i++) {
    const [service, lvl, text] = LOG_TEMPLATES[(i * 7 + (i >> 2)) % LOG_TEMPLATES.length];
    if (want && service !== want) continue;
    if (level && lvl !== level) continue;
    const t = base - i * 11;
    if ((lvl === "error") && !hot(t) && i % 3) continue;
    const s = SERVICES.find((x) => x.name === service)!;
    const message = text.replace("%", String(40000 + ((i * 37) % 9000)));
    if (search && !`${service} ${message}`.toLowerCase().includes(search)) continue;
    lines.push({ time: iso(t), service, level: lvl, namespace: s.namespace, pod: `${service}-7d9f${hexId(i % 3 + service.length, 5)}`, message, trace_id: lvl === "error" ? hexId(i + 7, 32) : "" });
  }
  const volume = [
    series("info", 900, r, { spread: 0.25 }),
    series("warn", 60, r, { spread: 0.4, spike: 1.6 }),
    { name: "error", points: series("error", 25, r, { spread: 0.5, spike: 4 }).points.map((p) => ({ t: p.t, v: hot(p.t) ? p.v : round(p.v * 0.1) })) },
  ];
  return { workspace: WORKSPACE, range: r.key, generated_at: iso(now()), lines, truncated: false, volume, volume_by_level: true, services: SERVICES.map((s) => s.name) };
}

export function health(params: URLSearchParams) {
  const since = iso(now() - INCIDENT_S);
  const issues = [
    {
      id: "h-payments", severity: "critical", entity: { kind: "service", namespace: "orders", name: "payments" }, title: "Errors up 6x on payments", since,
      sources: ["errors", "latency", "monitor", "network", "deployments"],
      signals: [
        { source: "errors", severity: "critical", title: "Error rate 6.8%", detail: "POST /charge fails with 504 from api.stripe.com", since, value: 6.8, change_pct: 540, view: "errors" },
        { source: "latency", severity: "warning", title: "p95 1.48 s", detail: "Up from 420 ms an hour ago", since, value: 1480, change_pct: 252, view: "apm" },
        { source: "monitor", severity: "critical", title: "Payments error rate", detail: "POST /charge at 6.8%, critical from 5%", reason: "error_rate", since, value: 6.8, view: "monitors", ref: "1" },
        { source: "network", severity: "warning", title: "Cannot connect to an address outside the cluster", detail: "36 connections a minute are refused or time out, over the last 5 minutes", reason: "connect_failing", since, value: 0.6, view: "network" },
      ],
      changes: [{ time: iso(now() - 1800), kind: "deploy", title: "payments v2.14.0 rolled out", detail: "3 of 3 pods on the new image" }],
    },
    {
      id: "h-checkout", severity: "warning", entity: { kind: "service", namespace: "orders", name: "checkout" }, title: "Checkout confirmations failing", since,
      sources: ["errors", "monitor"], signals: [{ source: "errors", severity: "warning", title: "Error rate 2.4%", detail: "502 when payments answers 504", since, value: 2.4, change_pct: 180, view: "errors" },
        { source: "monitor", severity: "warning", title: "Checkout p95 latency", detail: "POST /checkout/:id/confirm at 1,200 ms, warns from 800 ms", reason: "latency_p95", since, value: 1200, view: "monitors", ref: "2" }], changes: [],
    },
    {
      id: "h-pod", severity: "warning", entity: { kind: "pod", namespace: "orders", name: "orders-api-6c8d97b5f4-x2kfp" }, title: "Pod restarting (CrashLoopBackOff)", since: iso(now() - 5400),
      sources: ["workloads"], signals: [{ source: "workloads", severity: "warning", title: "14 restarts", detail: "OOMKilled: memory limit 512 MiB", reason: "OOMKilled", since: iso(now() - 5400), value: 14, view: "kubernetes" }], changes: [],
    },
    {
      id: "h-erp", severity: "warning", entity: { kind: "azure", name: "vm-erp-1" }, title: "Command run on a virtual machine through Azure", since: iso(now() - 8400),
      sources: ["security"], signals: [{ source: "security", severity: "warning", title: "Command run on a virtual machine through Azure", detail: "SC-002 · 2 detections", reason: "SC-002", since: iso(now() - 8400), value: 2, view: "siem", ref: "14" }], changes: [],
    },
    {
      id: "h-queue", severity: "warning", entity: { kind: "queue", name: "email.send" }, title: "Falling behind: a new message waits 7 minutes", since,
      sources: ["queue"], signals: [{ source: "queue", severity: "warning", title: "Falling behind: a new message waits 7 minutes", detail: "1240 messages wait on rabbitmq; 3.2/s arrive and 2.6/s are read, so the backlog keeps growing", reason: "queue_behind", since, value: 477, view: "queues" }], changes: [],
    },
    {
      id: "h-web", severity: "warning", entity: { kind: "service", name: "shop-web" }, title: "9% of visitors get a failed request", since,
      sources: ["app"], signals: [{ source: "app", severity: "warning", title: "9% of visitors get a failed request", detail: "52 of 580 sessions in the last 15 minutes", reason: "web_failed_sessions", since, value: 9, view: "rum" }], changes: [],
    },
    {
      id: "h-volume", severity: "warning", entity: { kind: "volume", namespace: "data", name: "data-kafka-0" }, title: "Volume filling fast", since: iso(now() - 5 * 3600),
      sources: ["volume"], signals: [{ source: "volume", severity: "warning", title: "Volume filling fast", detail: "62% full now, and full in about 1.6 days at the last 6 hours' rate", reason: "pvc_full", since: iso(now() - 5 * 3600), value: 1.6, view: "kubernetes" }], changes: [],
    },
    {
      id: "h-pg", severity: "info", entity: { kind: "service", name: "postgres" }, title: "Lock waits on orders table", since: iso(now() - 86400),
      sources: ["databases"], signals: [{ source: "databases", severity: "info", title: "Lock waits 2.1 s/min", detail: "UPDATE orders SET status", since: iso(now() - 86400), view: "databases" }], changes: [],
    },
  ];
  const src = (key: string, label: string, checked: number, unit: string, found: number) => ({ key, label, status: "ok", checked, unit, found });
  return {
    workspace: WORKSPACE, range: params.get("range") ?? "1h", generated_at: iso(now()), status: "critical",
    counts: { critical: 1, warning: 6, info: 1 }, issues,
    sources: [src("errors", "Errors", 9, "services", 2), src("latency", "Latency", 9, "services", 1), src("workloads", "Workloads", 27, "pods", 1), src("databases", "Databases", 4, "instances", 1), src("queue", "Queues", 7, "queues", 1), src("monitor", "Monitors", 6, "monitors", 2), src("connects", "Connections", 27, "pods", 1), src("app", "Web and mobile apps", 4, "apps", 1), src("volume", "Volumes", 3, "volumes", 1), src("security", "Security", 14, "open signals", 1), src("synthetics", "Checks", 7, "checks", 0)],
    releases: [{ time: iso(now() - 1800), kind: "deploy", title: "payments v2.14.0", detail: "Rolled out to orders/payments" }],
  };
}

export function workloads(params: URLSearchParams) {
  const r = rangeOf(params);
  const pods = SERVICES.flatMap((s, i) => [0, 1, 2].map((n) => {
    const crash = s.name === "orders-api" && n === 2;
    return {
      namespace: s.namespace, pod: crash ? "orders-api-6c8d97b5f4-x2kfp" : `${s.name}-${s.name === "orders-api" ? "6c8d97b5f4" : kubeHash(i + 1, 10)}-${kubeHash(i + n * 11 + 3, 5)}`,
      phase: crash ? "Running" : "Running", cpu_cores: round(0.05 + (s.rps / 600) * (1 + 0.2 * n), 3), cpu_limit_cores: 1,
      memory_bytes: (crash ? 498 : 180 + i * 20) * 1048576, memory_limit_bytes: 512 * 1048576, restarts: crash ? 14 : 0,
      node: `node-${(i + n) % 4 + 1}`, owner: s.name, owner_kind: "Deployment", images: [`registry.example.com/${s.name}:${s.name === "payments" ? "v2.14.0" : "v1.8.3"}`],
      ...(crash ? { reason: "OOMKilled" } : {}),
    };
  }));
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()), pods,
    deployments: SERVICES.map((s) => ({ namespace: s.namespace, name: s.name, desired: 3, available: s.name === "orders-api" ? 2 : 3, unavailable: s.name === "orders-api" ? 1 : 0 })),
    cpu: SERVICES.map((s) => series(s.name, 0.1 + s.rps / 300, r)),
    memory: SERVICES.map((s, i) => series(s.name, (500 + i * 60) * 1048576, r, { spread: 0.05 })),
    pod_cpu: pods.map((p) => series(`${p.namespace}/${p.pod}`, p.cpu_cores, r)),
    pod_memory: pods.map((p) => series(`${p.namespace}/${p.pod}`, p.memory_bytes, r, { spread: 0.05 })),
  };
}

export function traces(params: URLSearchParams) {
  const want = params.get("service");
  const onlyErrors = params.get("errors") === "1";
  const list = [];
  for (let i = 0; i < 120; i++) {
    const at = now() - i * 29.5;
    const s = SERVICES[i % SERVICES.length];
    if (want && s.name !== want) continue;
    const failing = hot(at) && (s.name === "payments" || (s.name === "checkout" && i % 2 === 0));
    if (onlyErrors && !failing) continue;
    list.push({
      trace_id: hexId(i + 101, 32), root_service: i % 3 ? "api-gateway" : "web-frontend", root_name: (ENDPOINTS[s.name] ?? ["GET /"])[0],
      start: iso(at), duration_ms: Math.round((s.p95 / (hot(at) ? 1 : spike(s))) * (0.35 + ((i * 7) % 11) * 0.09)), matched_spans: 1, spans: 6 + (i % 9), errors: failing ? 2 : 0,
      span_name: (ENDPOINTS[s.name] ?? ["GET /"])[0], status: failing ? "504" : "200",
    });
  }
  return { workspace: WORKSPACE, range: params.get("range") ?? "1h", generated_at: iso(now()), traces: list, sampled: list.length, matched: list.length };
}

export function trace(params: URLSearchParams) {
  const id = params.get("trace_id") ?? hexId(1, 32);
  const span = (n: number, parent: string, service: string, name: string, start: number, dur: number, error = false, kind = "server") => ({
    id: hexId(n + 900, 16), parent_id: parent ? hexId(Number(parent) + 900, 16) : "", service, name, kind, start_ms: start, duration_ms: dur, error,
    status_message: error ? "upstream timeout" : "", attributes: { "http.route": name, ...(error ? { "http.status_code": "504" } : {}) }, events: [], depth: 0,
  });
  const spans = [
    span(1, "", "api-gateway", "POST /api/checkout", 0, 1630, true),
    span(2, "1", "checkout", "POST /checkout/:id/confirm", 12, 1600, true),
    span(3, "2", "inventory", "POST /reserve", 20, 42),
    span(4, "2", "payments", "POST /charge", 70, 1520, true),
    span(5, "4", "payments", "SELECT payments", 80, 14, false, "client"),
    span(6, "4", "payments", "POST api.stripe.com/v1/charges", 100, 1200, true, "client"),
    span(7, "2", "orders-api", "POST /orders", 1595, 0, false),
  ].filter((s) => s.duration_ms > 0);
  const depth = new Map<string, number>();
  // A span's own time: what its children do not cover.
  const own = spans.map((s) => Math.max(0, s.duration_ms - spans.filter((c) => c.parent_id === s.id).reduce((sum, c) => sum + c.duration_ms, 0)));
  for (const s of spans) { const d = s.parent_id ? (depth.get(s.parent_id) ?? 0) + 1 : 0; depth.set(s.id, d); s.depth = d; }
  return { trace_id: id, start: iso(now() - 120), duration_ms: 1630, spans: spans.map((s, k) => ({ ...s, self_ms: own[k] })), hidden_spans: 0, logs: logs(new URLSearchParams("level=error")).lines.slice(0, 3).map((l) => ({ ...l, trace_id: id })) };
}

export function events(params: URLSearchParams) {
  const ev = (age: number, kind: string, severity: string, title: string, detail: string, service: string, reason = "", pod = "") =>
    ({ time: iso(now() - age), kind, severity, title, detail, service, ...(service || kind === "synthetic_down" ? {} : { namespace: "orders" }), reason, ...(pod ? { pod, object_kind: "Pod" } : {}) });
  return {
    workspace: WORKSPACE, range: params.get("range") ?? "1h", generated_at: iso(now()),
    // Newest first, with the server's own kinds, severities and wording
    // (api/internal/observability/artemis/events.go).
    events: [
      ev(300, "synthetic_down", "bad", "checkout-api failed", "synthetic check failing", ""),
      ev(600, "terminated", "bad", "orders-api-6c8d97b5f4-x2kfp OOMKilled", "container orders-api · orders", "", "OOMKilled", "orders-api-6c8d97b5f4-x2kfp"),
      ev(600, "restart", "warn", "orders-api-6c8d97b5f4-x2kfp restart 3×", "container orders-api · orders", "", "", "orders-api-6c8d97b5f4-x2kfp"),
      ev(900, "k8s", "warn", "Pod orders-api-6c8d97b5f4-x2kfp BackOff", "Back-off restarting failed container (4×)", "", "BackOff", "orders-api-6c8d97b5f4-x2kfp"),
      ev(1450, "anomaly", "warn", "checkout: unusual errors", "+200% against the 24-hour average", "checkout", "errors"),
      ev(1500, "anomaly", "warn", "payments: unusual errors", "+656% against the 24-hour average", "payments", "errors"),
      ev(1795, "k8s", "info", "Deployment payments ScalingReplicaSet", "Scaled up replica set payments-5f7c9 to 3", "", "ScalingReplicaSet"),
      ev(1800, "deploy", "info", "payments v2.14.0 started serving", "new version seen in traces", "payments"),
    ],
  };
}

export function facets(kind: "logs" | "traces") {
  const services = SERVICES.map((s, i) => ({ value: s.name, count: Math.round(s.rps * 40 / (i + 1)) }));
  const list = kind === "logs"
    ? [{ key: "service", values: services }, { key: "level", values: [{ value: "info", count: 52000 }, { value: "warn", count: 3100 }, { value: "error", count: 1900 }] }, { key: "namespace", values: ["storefront", "orders", "catalog", "identity", "messaging"].map((value, i) => ({ value, count: 9000 - i * 1500 })) }]
    : [{ key: "service", values: services }, { key: "status", values: [{ value: "ok", count: 48000 }, { value: "error", count: 1400 }] }, { key: "env", values: [{ value: "production", count: 49400 }] }];
  return { range: "1h", generated_at: iso(now()), facets: list };
}

export function logPatterns() {
  // Errors began with the incident; confirmation e-mails stopped soon after.
  const hotFrom = 24 - Math.round(INCIDENT_S / 150);
  const shape = (service: string, level: string, i: number, k: number) => (level === "error" ? (k < hotFrom ? 0 : 1) : service === "notifications" ? (k < hotFrom + 2 ? 1 : 0) : service === "checkout" && level === "warn" ? (k < hotFrom ? 0.15 : 1) : 1) * (0.85 + ((k * 7 + i * 3) % 5) * 0.07);
  const spread = (count: number, service: string, level: string, i: number) => { const parts = Array.from({ length: 24 }, (_, k) => shape(service, level, i, k)), sum = parts.reduce((a, b) => a + b, 0); return parts.map((v) => Math.round((v / sum) * count)); };
  const patterns = LOG_TEMPLATES.map(([service, level, text], i) => ({
    timeline: spread(Math.round((level === "error" ? 900 : level === "warn" ? 400 : 6000) / (i % 4 + 1)), service, level, i),
    pattern: text.replace("%", "<*>"), count: Math.round((level === "error" ? 900 : level === "warn" ? 400 : 6000) / (i % 4 + 1)), level, services: [service],
    sample: text.replace("%", "40123"), last_seen: iso(now() - i * 9), first_seen: iso(now() - 3600), pods: 3, with_trace: level === "error" ? 120 : 0,
  }));
  patterns.sort((a, b) => b.count - a.count);
  return { range: "1h", generated_at: iso(now()), covered_from: iso(now() - 3600), lines: patterns.reduce((a, p) => a + p.count, 0), truncated: false, patterns };
}

export function spans(params: URLSearchParams) {
  const list = traces(params).traces.map((t, i) => ({
    trace_id: t.trace_id, span_id: hexId(i + 500, 16), service: SERVICES[i % SERVICES.length].name, name: t.span_name, kind: "server",
    status: t.errors ? "error" : "ok", start: t.start, duration_ms: t.duration_ms,
  }));
  return { range: params.get("range") ?? "1h", generated_at: iso(now()), spans: list, sampled: list.length, matched: list.length };
}

export function slos(params: URLSearchParams) {
  const r = rangeOf(params);
  const rows = SERVICES.map((s) => {
    const avail = round(1 - s.err * (s.name === "payments" ? 0.004 : 0.0015), 5);
    const left = round(Math.max(-0.4, 1 - (1 - avail) / 0.005), 3);
    const slowLeft = s.p95 > 500 ? -0.2 : 0.7;
    const status = Math.min(left, slowLeft) <= 0 ? "breached" : left < 0.25 ? "warning" : "ok";
    return {
      service: s.name, kind: "application",
      target: { service: s.name, availability_target: 0.995, latency_target: 0.99, latency_threshold_ms: 500, window_days: 7, custom: false },
      availability_7d: avail, latency_7d: s.p95 > 500 ? 0.988 : 0.997, availability_budget_left: left, latency_budget_left: slowLeft,
      burn_1h: round(s.err / 0.5 * (s.name === "payments" ? 1 : 0.3), 2), burn_6h: round(s.err / 0.5 * 0.4, 2), slow_burn_1h: s.p95 > 500 ? 3.1 : 0.4, slow_burn_6h: s.p95 > 500 ? 1.4 : 0.3,
      requests: Math.round(s.rps * 604800), bad_requests: Math.round(s.rps * 604800 * (1 - avail)), allowed_bad: Math.round(s.rps * 604800 * 0.005),
      exhaust_hours: null, latency_exhaust_hours: null, status,
    };
  });
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()), availability_target: 0.995, latency_target: 0.99, latency_threshold_ms: 500,
    services: rows, burn: SERVICES.slice(0, 4).map((s) => incident(s.name, s.err / 0.5, r, spike(s), 0.3)), thresholds_ms: [100, 250, 500, 1000, 2000], windows_days: [7, 28, 30], can_edit: false,
  };
}

/** Payments and checkout lost their budget in the incident; the others spend a little all the time, more by day. */
export function sloBudget(params: URLSearchParams) {
  const row = slos(new URLSearchParams()).services.find((s) => s.service === params.get("service"));
  if (!row) return { service: params.get("service") ?? "", target: slos(new URLSearchParams()).services[0].target, step_seconds: 14400, steps: [] };
  const n = 42, step = 14400, end = Math.floor(now());
  const load = Array.from({ length: n }, (_, i) => 1 + 0.55 * Math.sin(((end - (n - 1 - i) * step) / 86400) * 2 * Math.PI - 1.2));
  const hit = Array.from({ length: n }, (_, i) => load[i] * (0.7 + ((i * 7919) % 10) / 16) * (spike(SERVICES.find((s) => s.name === row.service)!) > 1 ? (i === n - 1 ? 34 : i === 17 ? 11 : 0.5) : 1));
  const sum = (v: number[]) => v.reduce((a, b) => a + b, 0);
  const share = (v: number[], total: number, i: number) => Math.round((v[i] / sum(v)) * total);
  return { service: row.service, target: row.target, step_seconds: step,
    steps: load.map((_, i) => ({ t: end - (n - 1 - i) * step, requests: share(load, row.requests, i), bad: share(hit, row.bad_requests, i), slow: share(hit, row.requests * (1 - row.latency_7d), i) })) };
}

export function deployments(params: URLSearchParams) {
  const r = rangeOf(params);
  const versions = SERVICES.flatMap((s) => {
    const current = { service: s.name, version: s.name === "payments" ? "v2.14.0" : "v1.8.3", first_seen: iso(now() - (s.name === "payments" ? 1800 : 172800)), last_seen: iso(now()), deployed: s.name === "payments", requests: Math.round(s.rps * 3600), error_pct: s.err, p95_ms: s.p95, source: "image", pods: 3 };
    return s.name === "payments"
      ? [current, { ...current, version: "v2.13.2", deployed: false, first_seen: iso(now() - 604800), last_seen: iso(now() - 1790), requests: Math.round(s.rps * 1800), error_pct: 0.9, p95_ms: 410 }]
      : [current];
  });
  // The new version takes over where it was rolled out.
  const rolled = now() - 1800;
  const live = (name: string, on: (t: number) => boolean) => { const all = series(name, 31, r); return { ...all, points: all.points.map((p) => ({ ...p, v: on(p.t) ? p.v : 0 })) }; };
  return { workspace: WORKSPACE, range: r.key, generated_at: iso(now()), versions, traffic: [live("v2.14.0", (t) => t >= rolled), live("v2.13.2", (t) => t < rolled)] };
}

export function hosts(params: URLSearchParams) {
  const r = rangeOf(params);
  const list = [1, 2, 3, 4].map((n) => ({
    node: `node-${n}`, platform: "linux", disk_full_days: n === 3 ? 9 : null, cores: 8, cpu_pct: [42, 61, 38, 27][n - 1], memory_pct: [58, 74, 66, 41][n - 1], memory_total_bytes: 32 * 1073741824,
    disk_pct: [44, 52, 81, 35][n - 1], load1: [2.8, 4.9, 2.1, 1.4][n - 1], net_rx_bytes_per_sec: 4.2e6 / n, net_tx_bytes_per_sec: 3.1e6 / n, tcp_retrans_pct: 0.1 * n, uptime_seconds: 86400 * (20 + n), pods: [7, 8, 6, 6][n - 1], kernel: "6.8.0-1021-azure",
  }));
  return { workspace: WORKSPACE, range: r.key, generated_at: iso(now()), hosts: list, cpu: list.map((h) => series(h.node, h.cpu_pct ?? 0, r)), memory: list.map((h) => series(h.node, h.memory_pct ?? 0, r, { spread: 0.05 })) };
}

export function serviceInsights(params: URLSearchParams) {
  const name = params.get("service") ?? "";
  const s = SERVICES.find((x) => x.name === name) ?? SERVICES[0];
  const findings = s.name === "payments" ? [
    { id: "f1", severity: "critical", kind: "errors", title: "POST /charge fails 7.8% of the time", detail: "504 from api.stripe.com after the 1200 ms client timeout", evidence: "1,842 errors in the last 25 min", target: { type: "endpoint", name: "POST /charge" }, started_at: iso(now() - INCIDENT_S) },
    { id: "f2", severity: "warning", kind: "version", title: "Started after v2.14.0", detail: "Error rate went from 0.9% to 6.8% within 5 minutes of the rollout", evidence: "v2.13.2 → v2.14.0", target: { type: "version", name: "v2.14.0" }, started_at: iso(now() - 1800) },
  ] : s.name === "checkout" ? [
    { id: "f3", severity: "warning", kind: "dependency", title: "POST /checkout/:id/confirm fails when payments does", detail: "It answers 502 when payments returns 504", evidence: "911 errors in the last 25 min", target: { type: "service", name: "payments" }, started_at: iso(now() - INCIDENT_S) },
  ] : [];
  const r = rangeOf(params);
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()), service: s.name, findings, checked: ["errors", "latency", "deployments", "pods"], unavailable: [],
    status_codes: { series: [series("2xx", s.rps * (1 - s.err / 100), r), incident("5xx", s.rps * s.err / 100, r, spike(s), 0.4)], capped: false },
    top_status_endpoints: s.err > 1 ? [{ endpoint: (ENDPOINTS[s.name] ?? ["GET /"])[0], code: "504", class: "5xx", rps: round(s.rps * 0.8 * s.err * 1.15 / 100, 2), requests: endpointRows(s, INCIDENT_S)[0].errors }] : [],
    apdex: { score: round(s.p95 > 1000 ? 0.71 : 0.96, 2), satisfied: 9000, tolerating: 600, total: 10000, t_ms: 500, previous: 0.95, series: incident("apdex", s.p95 > 1000 ? 0.71 : 0.96, r, s.p95 > 1000 ? 0.75 : 1, 0.02).points },
  };
}

export function processes(params: URLSearchParams) {
  const node = params.get("node") ?? "";
  const procs = SERVICES.flatMap((s, i) => [0, 1].map((n) => ({
    node: `node-${(i + n) % 4 + 1}`, pid: 1000 + i * 40 + n, name: s.language === "java" ? "java" : s.language === "nodejs" ? "node" : s.language === "python" ? "python3" : s.language === "dotnet" ? "dotnet" : s.name,
    command: `/app/${s.name} --port 8080`, user: "app", namespace: s.namespace, pod: `${s.name}-${hexId(i * 3 + n + 1, 5)}`,
    cpu_pct: round(4 + s.rps / 20 + n * 3, 1), rss_bytes: (120 + i * 25) * 1048576, threads: 12 + i * 3, started_at: now() - 86400 * 2,
  }))).filter((p) => !node || p.node === node);
  return { workspace: WORKSPACE, node, generated_at: iso(now()), processes: procs, counts: [1, 2, 3, 4].map((n) => ({ node: `node-${n}`, count: procs.filter((p) => p.node === `node-${n}`).length })) };
}

export function serviceLinks(params: URLSearchParams) {
  const d = serviceDetail(params);
  const s = SERVICES.find((x) => x.name === d.service.name)!;
  return {
    workspace: WORKSPACE, range: d.range, generated_at: d.generated_at, service: d.service, callers: d.upstream, dependencies: d.downstream,
    workloads: [{ namespace: s.namespace, name: s.name, kind: "Deployment", pods: 3, running: s.name === "orders-api" ? 2 : 3, desired: 3, available: s.name === "orders-api" ? 2 : 3 }],
    pods: [0, 1, 2].map((n) => ({ namespace: s.namespace, pod: `${s.name}-${hexId(n + 1, 5)}`, node: `node-${n + 1}`, phase: "Running", restarts: 0, owner: s.name })),
    nodes: [1, 2, 3].map((n) => ({ node: `node-${n}`, pods: 1 })), operations: [],
    catalog: { service: s.name, team_id: "platform", tier: s.namespace === "orders" ? "tier-1" : "tier-2", repository_url: "", runbook_url: "", description: "" },
  };
}

export function traceFlow(params: URLSearchParams) {
  const m = serviceMap(params);
  const nodes = m.nodes.map((n) => ({ id: n.id, name: n.name, kind: n.kind, inferred: n.kind !== "service", spans: Math.round((n.rps ?? 1) * 10), errors: Math.round((n.rps ?? 1) * (n.error_pct ?? 0) / 10), avg_ms: Math.round((n.p95_ms ?? 50) * 0.5) }));
  const edges = m.edges.map((e) => ({ from: e.source, to: e.target, calls: Math.round((e.rps ?? 1) * 10), traces: Math.round((e.rps ?? 1) * 8), errors: Math.round((e.rps ?? 1) * (e.error_pct ?? 0) / 10), avg_ms: Math.round((e.p95_ms ?? 50) * 0.5) }));
  return { range: m.range, generated_at: m.generated_at, matched: 400, sampled: 200, nodes, edges, traces: traces(params).traces.map(traceCost) };
}

/** Each listed trace's time split over the services it crossed, for the latency breakdown bars. */
function traceCost(t: { trace_id: string; root_service: string; root_name: string; duration_ms: number; spans: number; errors: number }, i: number) {
  const owner = SERVICES.find((s) => (ENDPOINTS[s.name] ?? []).includes(t.root_name))?.name ?? "api-gateway";
  const path = [...new Set([t.root_service, "api-gateway", owner, t.errors ? "payments" : "users"])];
  const weights = path.map((name, k) => (name === "payments" && t.errors ? 6 : name === owner ? 4 : 1 + ((i + k) % 3) * 0.6));
  const total = weights.reduce((sum, w) => sum + w, 0);
  return { trace_id: t.trace_id, spans: t.spans, errors: t.errors, services: path.map((service, k) => ({ service, self_ms: Math.round((t.duration_ms * weights[k]!) / total) })) };
}

