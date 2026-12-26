// Demo answers for APM pages beyond the basics: catalog, readiness, discovered
// services, profiling, endpoints, issues, dependencies, databases and queues.
import { ENDPOINTS, RANGE_S, endpointRows, latencyBuckets, ISSUES, SERVICES, WORKSPACE, EDGES, hexId, hot, incident, iso, now, rangeOf, round, series, spike, traces } from "./core";

const TEAMS: Record<string, string> = { storefront: "web", orders: "payments-team", catalog: "catalog-team", identity: "platform", messaging: "platform" };
const TIERS: Record<string, string> = { payments: "tier-1", checkout: "tier-1", "api-gateway": "tier-1", "orders-api": "tier-1", "web-frontend": "tier-1" };

export function catalog() {
  return {
    services: SERVICES.map((s) => ({
      service: s.name, team_id: TEAMS[s.namespace] ?? "platform", tier: TIERS[s.name] ?? "tier-2",
      repository_url: `https://github.com/example/${s.name}`, runbook_url: `https://runbooks.example.com/${s.name}`,
      description: `${s.name.replace("-", " ")} service of the demo shop`, updated_by: "demo", updated_at: iso(now() - 86400 * 9),
      namespace: s.namespace, environment: "production", rps: s.rps, error_pct: s.err, p95_ms: s.p95,
    })),
    tiers: ["tier-1", "tier-2", "tier-3"], can_edit: false,
  };
}

// The server's own checks and wording (api/internal/observability/artemis/scorecard.go).
const RULES: Array<[string, string]> = [
  ["owner", "production"], ["runbook", "production"], ["repository", "production"], ["tier", "production"], ["slo", "production"],
  ["logs", "observability"], ["log_traces", "observability"], ["version", "observability"], ["profiling", "observability"],
  ["no_critical_cve", "security"],
];
export function scorecards() {
  const services = SERVICES.map((s, i) => {
    const errors = s.err / 100;
    const answer: Record<string, [boolean | null, string]> = {
      owner: [true, TEAMS[s.namespace] ?? "platform"],
      runbook: [i % 4 !== 1, ""],
      repository: [true, ""],
      tier: [true, TIERS[s.name] ?? "tier-2"],
      slo: [errors <= 0.005, `${s.err.toFixed(2)}% errors in 1 hour`],
      logs: [true, `${(180000 - i * 13000).toLocaleString("en-US")} lines in 24 hours`],
      log_traces: s.name === "notifications" ? [false, "0 lines with a trace id"] : [true, `${(24000 - i * 1700).toLocaleString("en-US")} lines with a trace id`],
      version: i % 6 === 5 ? [false, ""] : [true, s.name === "payments" ? "v2.14.0" : "v1.8.3"],
      profiling: [i % 3 !== 2, ""],
      no_critical_cve: s.name === "web-frontend" ? [null, "workload not found"] : [i % 4 !== 3, i % 4 === 3 ? "1 critical" : "0 critical"],
    };
    const checks = RULES.map(([id, group]) => ({ id, group, pass: answer[id][0], detail: answer[id][1] }));
    return { service: s.name, passed: checks.filter((c) => c.pass).length, known: checks.filter((c) => c.pass !== null).length, checks };
  });
  services.sort((a, b) => a.passed / a.known - b.passed / b.known || a.service.localeCompare(b.service));
  return { workspace: WORKSPACE, generated_at: iso(now()), rules: RULES.map(([id, group]) => ({ id, group })), services };
}

export function usm(params: URLSearchParams) {
  const r = rangeOf(params);
  const extra = [
    { namespace: "kube-system", workload: "coredns", kind: "Deployment", pods: 2, rps: 140, error_pct: 0.4, mean_ms: 1.2, traced: false },
    { namespace: "ingress", workload: "ingress-nginx", kind: "DaemonSet", pods: 4, rps: 410, error_pct: 0.6, mean_ms: 18, traced: false },
    { namespace: "data", workload: "postgres", kind: "StatefulSet", pods: 1, rps: 210, error_pct: 0.1, mean_ms: 4, traced: false },
    { namespace: "data", workload: "redis", kind: "StatefulSet", pods: 1, rps: 420, error_pct: 0, mean_ms: 0.6, traced: false },
  ];
  const services = [...SERVICES.map((s) => ({ namespace: s.namespace, workload: s.name, kind: "Deployment", pods: 3, rps: s.rps, error_pct: s.err, mean_ms: Math.round(s.p95 / 2.4), traced: true })), ...extra];
  return { range: r.key, generated_at: iso(now()), services, untraced: extra.length, requests: services.slice(0, 6).map((s) => series(s.workload, s.rps, r)) };
}

const FRAMES: Record<string, string[]> = {
  go: ["runtime.main", "main.main", "net/http.(*Server).Serve", "net/http.(*conn).serve", "app/handlers.(*Charge).ServeHTTP", "app/stripe.(*Client).CreateCharge", "net/http.(*Client).Do", "crypto/tls.(*Conn).Handshake", "encoding/json.Marshal", "app/db.(*Store).SavePayment", "database/sql.(*DB).ExecContext", "runtime.mallocgc", "runtime.gcBgMarkWorker"],
  java: ["java.lang.Thread.run", "org.springframework.web.servlet.DispatcherServlet.doDispatch", "shop.checkout.CheckoutController.confirm", "shop.checkout.PaymentClient.charge", "okhttp3.RealCall.execute", "com.fasterxml.jackson.databind.ObjectMapper.writeValueAsString", "shop.checkout.InventoryClient.reserve", "org.hibernate.internal.SessionImpl.flush", "java.util.HashMap.resize", "jdk.internal.misc.Unsafe.park", "java.lang.String.format", "sun.nio.ch.SocketDispatcher.read", "G1 Young Generation"],
  python: ["<module>", "uvicorn.main.run", "starlette.routing.Router.__call__", "orders.api.create_order", "orders.db.save", "psycopg.Cursor.execute", "pydantic.main.BaseModel.model_validate", "json.dumps", "orders.events.publish", "kafka.producer.send", "orders.api.list_orders", "sqlalchemy.orm.Query.all", "gc.collect"],
  nodejs: ["(root)", "processTicksAndRejections", "express.Router.handle", "catalog.routes.getProducts", "catalog.cache.get", "ioredis.Redis.sendCommand", "JSON.stringify", "catalog.render.productCard", "react-dom/server.renderToString", "zlib.gzipSync", "v8.gc", "catalog.search.query", "undici.fetch"],
  dotnet: ["System.Threading.ThreadPool.Worker", "Microsoft.AspNetCore.Server.Kestrel.HttpProtocol.Process", "Users.Api.MeController.Get", "Users.Data.UserStore.Find", "Npgsql.NpgsqlCommand.ExecuteReader", "System.Text.Json.JsonSerializer.Serialize", "Users.Auth.TokenService.Refresh", "System.Security.Cryptography.RSA.SignData", "System.GC.Collect", "Users.Api.LoginController.Post", "BCrypt.Net.BCrypt.Verify", "System.String.Concat", "System.Linq.Enumerable.ToList"],
};

export function profiling(params: URLSearchParams) {
  const r = rangeOf(params);
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()), services: SERVICES.map((s) => s.name),
    cpu: SERVICES.map((s) => incident(s.name, 0.1 + s.rps / 300, r, s.name === "payments" ? 1.6 : 1)),
    types: [{ key: "cpu", label: "CPU", unit: "nanoseconds" }, { key: "alloc_space", label: "Allocated memory", unit: "bytes" }, { key: "inuse_space", label: "Memory in use", unit: "bytes" }, { key: "wall", label: "Wall time", unit: "nanoseconds" }],
    namespaces: Object.fromEntries(SERVICES.map((s) => [s.name, s.namespace])), kinds: Object.fromEntries(SERVICES.map((s) => [s.name, "application"])),
  };
}

export function profile(params: URLSearchParams) {
  const r = rangeOf(params);
  const s = SERVICES.find((x) => x.name === params.get("service")) ?? SERVICES[3];
  const names = FRAMES[s.language] ?? FRAMES.go;
  // A small flame graph: root, then three branches with their own children.
  // After payments' CPU rose, one function at the bottom of the main path takes it all.
  const cut = /^abs:(\d+)-(\d+)$/.exec(params.get("range") ?? "");
  const more = cut && s.name === "payments" && hot((Number(cut[1]) + Number(cut[2])) / 2) ? 6000 : 0;
  const total = 10000 + more;
  // Nanoseconds of CPU in a minute, as the CPU chart shows it.
  const scale = Math.round((0.1 + s.rps / 300) / (s.name === "payments" ? 1.6 : 1) * 6e6);
  const nodes = [
    { level: 0, start: 0, total: 10000, self: 0, name: 0 },
    { level: 1, start: 0, total: 9400, self: 100, name: 1 },
    { level: 2, start: 0, total: 9200, self: 200, name: 2 },
    { level: 3, start: 0, total: 8800, self: 300, name: 3 },
    { level: 4, start: 0, total: 5200, self: 400, name: 4 },
    { level: 5, start: 0, total: 3100, self: 600, name: 5 },
    { level: 6, start: 0, total: 1800, self: 900, name: 6 },
    { level: 7, start: 0, total: 900, self: 900, name: 7 },
    { level: 6, start: 1800, total: 700, self: 700, name: 8 },
    { level: 5, start: 3100, total: 1700, self: 400, name: 9 },
    { level: 6, start: 3100, total: 1300, self: 1300, name: 10 },
    { level: 4, start: 5200, total: 2400, self: 1500, name: 8 },
    { level: 5, start: 6700, total: 900, self: 900, name: 11 },
    { level: 4, start: 7600, total: 1200, self: 1200, name: 12 },
    { level: 1, start: 9400, total: 600, self: 600, name: 12 },
  ].map((n) => (n.start ? { ...n, start: n.start + more } : { ...n, total: n.total + more, self: n.self + (n.level === 7 ? more : 0) }));
  const self = new Map<number, number>();
  const tot = new Map<number, number>();
  for (const n of nodes) { self.set(n.name, (self.get(n.name) ?? 0) + n.self); tot.set(n.name, Math.max(tot.get(n.name) ?? 0, n.total)); }
  const functions = [...self.entries()].filter(([, v]) => v > 0).sort((a, b) => b[1] - a[1]).map(([i, v]) => ({
    name: names[i], self_pct: round(v / total * 100, 1), total_pct: round((tot.get(i) ?? v) / total * 100, 1), baseline_self_pct: round(v / total * 100 * (i === 7 ? 0.4 : 0.95), 1), self_cores: round(v / total * 0.8, 3),
  }));
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()), service: s.name, names, nodes: nodes.map((n) => ({ ...n, start: n.start * scale, total: n.total * scale, self: n.self * scale })), total: total * scale, functions,
    cpu: [incident(s.name, 0.1 + s.rps / 300, r, s.name === "payments" ? 1.6 : 1)],
    type: { key: params.get("type") || "cpu", label: "CPU", unit: "nanoseconds" }, pods: [0, 1, 2].map((n) => `${s.name}-${hexId(n + 1, 5)}`), hosts: ["node-1", "node-2", "node-3"], seconds: 60, throttle_pct: s.name === "payments" ? 7.5 : 0.4,
  };
}

const callKind = (target: string) => (target === "postgres" ? "database" : target === "kafka" || target === "redis" ? (target === "kafka" ? "queue" : "database") : target.includes(".") ? "http" : "service");
const callSystem = (target: string) => (target === "postgres" ? "postgresql" : target === "redis" ? "redis" : target === "kafka" ? "kafka" : "http");

export function serviceCalls(params: URLSearchParams) {
  const name = params.get("service") ?? "payments";
  const eps = ENDPOINTS[name] ?? ["GET /"];
  const calls = EDGES.filter(([src]) => src === name).map(([, target]) => ({
    kind: callKind(target), system: callSystem(target), peer_id: target, peer: target,
    endpoints: eps.slice(0, 2).map((endpoint, i) => ({
      endpoint, operation: target === "postgres" ? "INSERT payments" : target === "redis" ? "GET" : `POST /${target}`, requests: 1200 - i * 300, joined: 1100 - i * 300,
      calls_per_request: target === "postgres" ? 3 : 1, median_ms: target === "api.stripe.com" ? 980 : target === "postgres" ? 4 : 35, time_per_request_ms: target === "api.stripe.com" ? 1010 : 40, share_pct: target === "api.stripe.com" ? 82 : 9, example: hexId(i + 77, 32),
    })),
  }));
  return { service: name, generated_at: iso(now()), endpoints: eps.length, pending: 0, unjoined: [], calls };
}

export function endpoint(params: URLSearchParams) {
  const r = rangeOf(params);
  const s = SERVICES.find((x) => x.name === params.get("service")) ?? SERVICES[3];
  const name = params.get("endpoint") ?? (ENDPOINTS[s.name] ?? ["GET /"])[0];
  const span = RANGE_S[r.key] ?? 3600, rows = endpointRows(s, span), row = rows.find((x) => x.name === name) ?? rows[0], { rps, error_pct: err, p95_ms: p95 } = row;
  const t = traces(new URLSearchParams(`service=${s.name}`)).traces;
  const calls = EDGES.filter(([src]) => src === s.name).map(([, target]) => ({ name: target === "postgres" ? "INSERT payments" : `POST ${target}`, kind: callKind(target), system: callSystem(target), calls_per_request: target === "postgres" ? 3 : 1, median_ms: target === "api.stripe.com" ? 980 : 12, time_per_request_ms: target === "api.stripe.com" ? 1010 : 30 }));
  return {
    range: r.key, generated_at: iso(now()), service: s.name, endpoint: name, rps, error_pct: err, p50_ms: Math.round(p95 * 0.4), p95_ms: p95, p99_ms: Math.round(p95 * 1.7),
    requests: [series("requests", rps, r)], error_pct_series: [incident("errors", err, r, spike(s), 0.4)],
    latency: [incident("p50", p95 * 0.4, r, spike(s)), incident("p95", p95, r, spike(s)), incident("p99", p95 * 1.7, r, spike(s))],
    calls, calls_capped: false, traces: t.slice(0, 10), error_traces: t.filter((x) => x.errors).slice(0, 10),
    latency_buckets: latencyBuckets(p95, rps * span),
    recent_from: iso(now() - 3600), recent_to: iso(now()), slow_traces: t.slice(0, 5), failing_traces: t.filter((x) => x.errors).slice(0, 5),
    status_codes: { series: [series("200", rps, r), incident("504", rps * err / 100, r, spike(s), 0.4)], codes: [{ code: "200", class: "2xx", rps: round(rps * (1 - err / 100), 1), requests: row.requests - row.errors }, { code: "504", class: "5xx", rps: round(rps * err / 100, 2), requests: row.errors }] },
  };
}

export function endpointBreakdown(params: URLSearchParams) {
  const name = params.get("service") ?? "payments";
  const calls = EDGES.filter(([src]) => src === name).map(([, target]) => {
    const slow = target === "api.stripe.com";
    return { name: target === "postgres" ? "SELECT payments WHERE order_id = ?" : `POST ${target}`, kind: callKind(target), system: callSystem(target), requests: 1100, calls_per_request: target === "postgres" ? 3 : 1, median_ms: slow ? 980 : 4, time_per_request_ms: slow ? 1010 : 14, share_pct: slow ? 78 : 6, max_per_request: target === "postgres" ? 7 : 1, example: hexId(31, 32), peer_id: target, peer: target };
  });
  return {
    service: name, endpoint: params.get("endpoint") ?? "", generated_at: iso(now()), from: iso(now() - 3600), to: iso(now()), sampled: 1200, joined: 1100, partial: false,
    request_ms: 1290, self_ms: 120, calls,
    repeated: name === "orders-api" || name === "payments" ? [{ name: "SELECT order_items WHERE order_id = ?", kind: "database", system: "postgresql", requests: 240, max_calls: 18, max_total_ms: 96, example: hexId(44, 32) }] : [],
  };
}

export function issue(params: URLSearchParams) {
  const r = rangeOf(params);
  const base = ISSUES.find((i) => i.message === params.get("message")) ?? ISSUES[0];
  const n = ISSUES.indexOf(base);
  const t = traces(new URLSearchParams(`service=${base.service}&errors=1`)).traces;
  const stack = base.service === "payments"
    ? "goroutine 412 [running]:\napp/stripe.(*Client).CreateCharge(0xc0001a2000, {0x1b2e0c0, 0xc000412000})\n\t/src/app/stripe/client.go:88 +0x1f4\napp/handlers.(*Charge).ServeHTTP(0xc00012e000, {0x1b31e40, 0xc0003f0000}, 0xc000418000)\n\t/src/app/handlers/charge.go:57 +0x3a1\nnet/http.serverHandler.ServeHTTP(...)\n\t/usr/local/go/src/net/http/server.go:3137"
    : "Traceback (most recent call last):\n  File \"/app/orders/api.py\", line 142, in create_order\n    db.save(order)\n  File \"/app/orders/db.py\", line 61, in save\n    cur.execute(UPDATE_STATUS, (order.status, order.id))\npsycopg.errors.LockNotAvailable: could not obtain lock on row in relation \"orders\"";
  // Every request to the operation: payments' new version took half of them, and all of its timeouts.
  const newest = base.service === "payments" ? "v2.14.0" : "v1.8.3";
  const pods = [0, 1, 2].map((k) => `${base.service}-${hexId(k + 1, 5)}`);
  if (params.get("part") === "traffic") {
    const all = base.count * 9;
    return { traffic: { counted: all, breakdowns: [
      { key: "version", values: base.service === "payments" ? [{ name: newest, count: Math.round(all * 0.52) }, { name: "v2.13.2", count: Math.round(all * 0.48) }] : [{ name: newest, count: all }] },
      { key: "pod", values: pods.map((name, k) => ({ name, count: Math.round(all * [0.35, 0.33, 0.32][k]) })) },
      { key: "route", values: [{ name: base.operation, count: all }] },
    ] } };
  }
  // An issue that began inside the range has no errors before it did.
  const points = series(base.message, base.count / 60, r, { spread: 0.5, spike: base.spike }).points.map((p) => (p.t < now() - base.age ? { ...p, v: 0 } : p));
  const detail = {
    range: r.key, generated_at: iso(now()), capped: false, counted: base.count,
    issue: { id: `iss-${n + 1}`, service: base.service, operation: base.operation, message: base.message, http_status: base.http_status, count: base.count, first_seen: iso(now() - base.age), last_seen: iso(now() - 20), points },
    breakdowns: [
      { key: "version", values: base.service === "payments" ? [{ name: newest, count: Math.round(base.count * 0.97) }, { name: "v2.13.2", count: Math.round(base.count * 0.03) }] : [{ name: newest, count: base.count }] },
      { key: "pod", values: pods.map((name) => ({ name, count: Math.round(base.count / 3) })) },
      { key: "route", values: [{ name: base.operation, count: base.count }] },
    ],
    samples: t.slice(0, 8), exception_type: base.service === "payments" ? "*url.Error" : "LockNotAvailable", exception_message: base.message, stacktrace: stack, sample_trace_id: t[0]?.trace_id ?? hexId(1, 32),
    source: { repository: `https://github.com/example/${base.service}`, commit: hexId(n + 9, 40) },
  };
  // The API answers the detail together with the issue's triage state.
  return { detail, state: { status: "open", updated_by: "", updated_at: iso(now() - base.age) }, can_edit: false };
}

export function databases(params: URLSearchParams) {
  const r = rangeOf(params);
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()),
    postgres: [
      { instance: "postgres-orders", namespace: "data", system: "postgresql", up: true, connections: 142, max_connections: 200, tps: 610, cache_hit_pct: 98.7, locks: 38, deadlocks: 2, longest_tx_seconds: 41, blocked: 4, queries_per_sec: 1850, avg_latency_ms: 3.8 },
      { instance: "postgres-users", namespace: "data", system: "postgresql", up: true, connections: 48, max_connections: 200, tps: 120, cache_hit_pct: 99.6, locks: 3, deadlocks: 0, longest_tx_seconds: 2, blocked: 0, queries_per_sec: 340, avg_latency_ms: 1.2 },
    ],
    pg_databases: [
      { instance: "postgres-orders", name: "orders", size_bytes: 48e9, tps: 420, rollback_pct: 1.8 },
      { instance: "postgres-orders", name: "payments", size_bytes: 21e9, tps: 190, rollback_pct: 3.1 },
      { instance: "postgres-users", name: "users", size_bytes: 6e9, tps: 120, rollback_pct: 0.2 },
    ],
    statements: STATEMENTS.map(({ time_ms_per_sec: _t, ...s }) => s),
    redis: [{ instance: "redis-cache", namespace: "data", up: true, ops_per_sec: 4200, hit_pct: 94.2, memory_bytes: 1.99e9, max_memory_bytes: 2e9, clients: 180, evicted_per_sec: 3.5 }],
    pg_tps: [incident("postgres-orders", 610, r, 1.2), series("postgres-users", 120, r)], redis_ops: [series("redis-cache", 4200, r)],
    mysql: [{ instance: "mysql-legacy", namespace: "data", system: "mysql", up: true, connections: 22, max_connections: 151, tps: null, cache_hit_pct: 97.1, locks: 0, deadlocks: null, longest_tx_seconds: 1, blocked: 0, queries_per_sec: 96, avg_latency_ms: 2.4 }],
    mysql_qps: [series("mysql-legacy", 96, r)],
  };
}

const STATEMENTS: Array<{ instance: string; database: string; query_id: string; text: string; calls_per_sec: number; mean_ms: number; time_share_pct: number; rows_per_call: number; time_ms_per_sec: number; grew?: number }> = [
  { instance: "postgres-orders", database: "orders", query_id: "q-8812", text: "UPDATE orders SET status = $1, updated_at = now() WHERE id = $2", calls_per_sec: 64, mean_ms: 18.4, time_share_pct: 33, rows_per_call: 1, time_ms_per_sec: 1178, grew: 3.1 },
  { instance: "postgres-orders", database: "orders", query_id: "q-1204", text: "SELECT * FROM order_items WHERE order_id = $1", calls_per_sec: 410, mean_ms: 1.1, time_share_pct: 13, rows_per_call: 4.2, time_ms_per_sec: 451 },
  { instance: "postgres-orders", database: "payments", query_id: "q-5531", text: "INSERT INTO payments (order_id, amount, currency, provider_ref) VALUES ($1, $2, $3, $4)", calls_per_sec: 31, mean_ms: 6.2, time_share_pct: 5, rows_per_call: 1, time_ms_per_sec: 192 },
  { instance: "postgres-orders", database: "orders", query_id: "q-7720", text: "SELECT id, status, total FROM orders WHERE customer_id = $1 ORDER BY created_at DESC LIMIT $2", calls_per_sec: 88, mean_ms: 9.7, time_share_pct: 24, rows_per_call: 20, time_ms_per_sec: 854 },
  { instance: "postgres-users", database: "users", query_id: "q-3390", text: "SELECT * FROM users WHERE id = $1", calls_per_sec: 290, mean_ms: 0.6, time_share_pct: 5, rows_per_call: 1, time_ms_per_sec: 174 },
  { instance: "postgres-orders", database: "payments", query_id: "q-6045", text: "SELECT * FROM payments WHERE order_id = $1 FOR UPDATE", calls_per_sec: 31, mean_ms: 22.8, time_share_pct: 20, rows_per_call: 1, time_ms_per_sec: 707, grew: 2.4 },
];

export function dbQueries(params: URLSearchParams) {
  const r = rangeOf(params);
  return { workspace: WORKSPACE, range: r.key, generated_at: iso(now()), truncated: false, queries: STATEMENTS.map((q) => ({ ...q, trend: (q.grew ? incident(q.query_id, q.time_ms_per_sec, r, q.grew) : series(q.query_id, q.time_ms_per_sec, r)).points })) };
}

export function dbQuery(params: URLSearchParams) {
  const r = rangeOf(params);
  const q = STATEMENTS.find((x) => x.query_id === params.get("query_id")) ?? STATEMENTS[0];
  const plan = { operation: "Update on orders", details: { "Total Cost": 8.3 }, children: [{ operation: "Index Scan using orders_pkey on orders", details: { "Index Cond": "(id = $2)", "Rows": 1 } }] };
  return {
    range: r.key, generated_at: iso(now()), query_id: q.query_id, text: q.text,
    samples: Array.from({ length: 12 }, (_, i) => ({ time: iso(now() - i * 140), database: q.database, user: "orders_app", state: i % 4 ? "active" : "idle in transaction", duration_ms: round(q.mean_ms * (0.5 + (i % 5) * 0.4), 1), wait_event: i % 3 ? "" : "Lock:transactionid", trace_id: hexId(i + 300, 32), span_id: hexId(i + 900, 16) })),
    waits: [{ name: "Lock:transactionid", count: 410 }, { name: "IO:DataFileRead", count: 120 }, { name: "CPU", count: 380 }], wait_unit: "ms",
    plan, plan_time: iso(now() - 600), services: [{ name: "orders-api", count: 800 }, { name: "checkout", count: 120 }], commented_service: "orders-api",
    // A query that grew got slower, not busier: it waits for a lock.
    metrics: [series("calls_per_sec", q.calls_per_sec, r), incident("mean_ms", q.mean_ms, r, q.grew ?? 1), incident("time_ms_per_sec", q.time_ms_per_sec, r, q.grew ?? 1), series("rows_per_call", q.rows_per_call, r, { spread: 0 })],
    plans: [{ signature: "a1f3", first_seen: iso(now() - 86400 * 20), last_seen: iso(now()), count: 9100, cost: 8.3, plan }],
  };
}

export function dbInstance(params: URLSearchParams) {
  const r = rangeOf(params);
  const instance = params.get("instance") ?? "postgres-orders";
  const root = (pid: string, text: string, wait: number, children: unknown[] = []) => ({ pid, query_id: "q-8812", text, user: "orders_app", application: "orders-api", database: "orders", state: "idle in transaction", wait_event: "Lock:transactionid", wait_ms: wait, tx_ms: wait + 2000, children });
  return {
    range: r.key, generated_at: iso(now()), instance, namespace: "data", system: "postgresql", up: true, max_connections: 200,
    connections: [
      { state: "active", user: "orders_app", application: "orders-api", database: "orders", count: 38, longest_tx_seconds: 41 },
      { state: "idle", user: "orders_app", application: "orders-api", database: "orders", count: 64, longest_tx_seconds: null },
      { state: "idle in transaction", user: "payments_app", application: "payments", database: "payments", count: 12, longest_tx_seconds: 18 },
      { state: "active", user: "checkout_app", application: "checkout", database: "orders", count: 28, longest_tx_seconds: 3 },
    ],
    waits: [{ name: "Lock:transactionid", count: 410 }, { name: "IO:DataFileRead", count: 120 }, { name: "LWLock:WALWrite", count: 44 }],
    blocking: [{ time: iso(now() - 300), blocked: 4, roots: [root("48211", "UPDATE orders SET status = $1 WHERE id = $2", 12000, [root("48230", "UPDATE orders SET status = $1 WHERE id = $2", 8000)])] }],
    blocking_passes: 60, tables_total: 18,
    tables: [
      { database: "orders", schema: "public", name: "orders", size_bytes: 21e9, index_bytes: 6e9, live_rows: 48e6, dead_rows: 3.1e6, dead_pct: 6.1, last_autovacuum: iso(now() - 7200), last_vacuum: null, seq_scans_per_sec: 0.2, idx_scans_per_sec: 610 },
      { database: "orders", schema: "public", name: "order_items", size_bytes: 14e9, index_bytes: 4e9, live_rows: 190e6, dead_rows: 2e6, dead_pct: 1, last_autovacuum: iso(now() - 3600), last_vacuum: null, seq_scans_per_sec: 0, idx_scans_per_sec: 410 },
      { database: "payments", schema: "public", name: "payments", size_bytes: 9e9, index_bytes: 2e9, live_rows: 31e6, dead_rows: 9e6, dead_pct: 22.5, last_autovacuum: iso(now() - 86400 * 3), last_vacuum: null, seq_scans_per_sec: 1.4, idx_scans_per_sec: 90 },
    ],
    replication: { is_replica: false, lag_seconds: null },
    setup: [
      { name: "pg_stat_statements", title: "Query statistics", ok: true, value: "on", fix: "", time: iso(now()) },
      { name: "track_io_timing", title: "I/O timing", ok: false, value: "off", fix: "ALTER SYSTEM SET track_io_timing = on;", time: iso(now()) },
    ],
    agent_version: "0.19.12",
    connections_by_state: [series("active", 66, r), series("idle", 64, r, { spread: 0.05 }), series("idle in transaction", 12, r, { spike: 2 })],
    active_by_wait: [incident("Lock:transactionid", 9, r, 3), series("CPU", 14, r), series("IO", 4, r)], tps: [series("tps", 610, r)],
  };
}

export function dbQueryMatch() {
  return { queries: STATEMENTS.slice(0, 2).map(({ time_ms_per_sec: _x, ...s }) => s), exact: true, traced: true };
}

export function queues(params: URLSearchParams) {
  const r = rangeOf(params);
  return {
    workspace: WORKSPACE, range: r.key, generated_at: iso(now()),
    rabbitmq: [
      { instance: "rabbitmq", vhost: "/", queue: "email.send", ready: 1240, unacked: 40, consumers: 2, publish_per_sec: 3.2, deliver_per_sec: 2.6, redeliver_per_sec: 0.4, oldest_age_seconds: 380 },
      { instance: "rabbitmq", vhost: "/", queue: "invoice.render", ready: 3, unacked: 1, consumers: 4, publish_per_sec: 2.1, deliver_per_sec: 2.1, redeliver_per_sec: 0, oldest_age_seconds: 4 },
      { instance: "rabbitmq", vhost: "/", queue: "refund.process", ready: 0, unacked: 0, consumers: 1, publish_per_sec: 0.3, deliver_per_sec: 0.3, redeliver_per_sec: 0, oldest_age_seconds: 0 },
      { instance: "rabbitmq", vhost: "/", queue: "email.send.dlq", ready: 18, unacked: 0, consumers: 0, publish_per_sec: 0.01, deliver_per_sec: 0, redeliver_per_sec: 0, oldest_age_seconds: 1500 },
    ],
    kafka: [
      { instance: "kafka", group: "notifications", topic: "order.created", lag: 4800, members: 2, produce_per_sec: 64, consume_per_sec: 51 },
      { instance: "kafka", group: "analytics", topic: "order.created", lag: 120, members: 3, produce_per_sec: 64, consume_per_sec: 63 },
      { instance: "kafka", group: "inventory-sync", topic: "stock.changed", lag: 0, members: 2, produce_per_sec: 18, consume_per_sec: 18 },
    ],
    backlog: [incident("email.send", 1240, r, 2.6, 0.1), series("invoice.render", 3, r)],
    lag: [incident("notifications/order.created", 4800, r, 9, 0.05), series("analytics/order.created", 120, r)],
  };
}

export function watchdog() {
  return {
    workspace: WORKSPACE, generated_at: iso(now()), checked: SERVICES.length * 3,
    anomalies: [
      { service: "payments", signal: "errors", current: 6.8, baseline: 0.9, z: 7.4, change_pct: 656, last_week: 0.84 },
      { service: "payments", signal: "latency", current: 1480, baseline: 420, z: 5.2, change_pct: 252, last_week: 400 },
      { service: "checkout", signal: "errors", current: 2.4, baseline: 0.8, z: 4.1, change_pct: 200, last_week: 0.76 },
    ],
    watch: [{ service: "orders-api", signal: "latency", current: 450, baseline: 380, z: 2.2, change_pct: 18, last_week: 370 }],
  };
}

const silence = (id: number, name: string, covers: Record<string, unknown>) => ({
  id, name, monitor_id: 0, service: "", host: "", labels: {}, starts_at: null, ends_at: null, repeats: false, timezone: "", days: [], from: "", to: "",
  created_by: "demo", updated_by: "demo", updated_at: iso(now() - 86400), active: false, ...covers,
});

export function monitors() {
  const m = (id: number, name: string, template: string, service: string, critical: number, status: string, warn: number | null, groups: Array<[string, string, number]>) => ({
    id, name, template, service, pattern: "", warn, critical, for_minutes: 5, enabled: true, created_by: "demo", updated_by: "demo", updated_at: iso(now() - 86400 * 4),
    evaluated_at: iso(now() - 30), evaluation_failed: false, status, channels: id === 1 ? [1, 2] : [], groups: groups.map(([group, st, value]) => ({ group, status: st, value, since: iso(now() - (st === "ok" ? 86400 * 9 : 1500)), ...(group.startsWith("node-3") ? { silenced_by: "Disk swap on node-3" } : {}) })),
  });
  return {
    monitors: [
      m(1, "Payments error rate", "error_rate", "payments", 5, "critical", 2, [["POST /charge", "critical", 6.8], ["POST /refund", "ok", 0.2]]),
      m(2, "Checkout p95 latency", "latency_p95", "checkout", 1500, "warn", 800, [["POST /checkout/:id/confirm", "warn", 1200]]),
      m(3, "Pod restarts", "pod_restarts", "", 5, "critical", 2, [["orders/orders-api-6c8d97b5f4-x2kfp", "critical", 14]]),
      m(4, "API gateway availability", "error_rate", "api-gateway", 5, "ok", 2, [["all", "ok", 1.1]]),
      m(5, "Disk filling up", "disk_used", "", 90, "warn", 80, [["node-3:/var/lib", "warn", 81]]),
      m(6, "Messages wait too long", "queue_wait", "", 1800, "warn", 300, [["rabbitmq/email.send", "warn", 477], ["kafka/notifications on order.created", "ok", 94], ["kafka/analytics on order.created", "ok", 2]]),
    ],
    events: [
      { monitor_id: 1, monitor: "Payments error rate", group: "POST /charge", from: "ok", to: "critical", value: 6.1, at: iso(now() - 1500) },
      { monitor_id: 2, monitor: "Checkout p95 latency", group: "POST /checkout/:id/confirm", from: "ok", to: "warn", value: 980, at: iso(now() - 1560) },
      { monitor_id: 3, monitor: "Pod restarts", group: "orders/orders-api-6c8d97b5f4-x2kfp", from: "warn", to: "critical", value: 6, at: iso(now() - 3600) },
      { monitor_id: 3, monitor: "Pod restarts", group: "orders/orders-api-6c8d97b5f4-x2kfp", from: "ok", to: "warn", value: 3, at: iso(now() - 6100) },
      { monitor_id: 6, monitor: "Messages wait too long", group: "kafka/notifications on order.created", from: "warn", to: "ok", value: 240, at: iso(now() - 28000) },
      { monitor_id: 5, monitor: "Disk filling up", group: "node-3:/var/lib", from: "ok", to: "warn", value: 80.2, at: iso(now() - 34000) },
      { monitor_id: 6, monitor: "Messages wait too long", group: "kafka/notifications on order.created", from: "ok", to: "warn", value: 390, at: iso(now() - 37000) },
      { monitor_id: 2, monitor: "Checkout p95 latency", group: "POST /checkout/:id/confirm", from: "critical", to: "ok", value: 410, at: iso(now() - 61000) },
      { monitor_id: 2, monitor: "Checkout p95 latency", group: "POST /checkout/:id/confirm", from: "ok", to: "critical", value: 1720, at: iso(now() - 64000) },
    ],
    templates: [
      { key: "error_rate", label: "Error rate", unit: "percent", grouped_by: "endpoint", service: true, pattern: false, default_warn: 2, default_critical: 5, default_for_minutes: 5 },
      { key: "latency_p95", label: "p95 latency", unit: "ms", grouped_by: "endpoint", service: true, pattern: false, default_warn: 800, default_critical: 1500, default_for_minutes: 5 },
      { key: "pod_restarts", label: "Pod restarts", unit: "", grouped_by: "pod", service: false, pattern: false, default_critical: 5, default_for_minutes: 10 },
      { key: "disk_used", label: "Disk used", unit: "percent", grouped_by: "filesystem", service: false, pattern: false, default_warn: 80, default_critical: 90, default_for_minutes: 15 },
      { key: "connect_failures", label: "Connections that are refused or time out", unit: "per second", grouped_by: "pod", service: false, pattern: false, default_warn: 0.1, default_critical: 1, default_for_minutes: 10 },
      { key: "host_disk_forecast", label: "Host disk, as full as it will be in 24 hours", unit: "percent", grouped_by: "host", service: false, pattern: false, default_warn: 95, default_critical: 100, default_for_minutes: 30 },
      { key: "pvc_forecast", label: "Persistent volume, as full as it will be in 24 hours", unit: "percent", grouped_by: "pvc", service: false, pattern: false, default_warn: 95, default_critical: 100, default_for_minutes: 30 },
      { key: "web_error_sessions", label: "Web sessions with a JavaScript error", unit: "percent", grouped_by: "service", service: true, pattern: false, default_warn: 5, default_critical: 20, default_for_minutes: 5 },
      { key: "web_lcp", label: "Web page load: largest paint (LCP p75)", unit: "ms", grouped_by: "service", service: true, pattern: false, default_warn: 2500, default_critical: 4000, default_for_minutes: 10 },
      { key: "queue_wait", label: "Queue: how long a new message waits", unit: "seconds", grouped_by: "queue", service: false, pattern: false, default_warn: 300, default_critical: 1800, default_for_minutes: 5 },
      { key: "queue_unread", label: "Queue: messages arriving that nobody reads", unit: "messages", grouped_by: "queue", service: false, pattern: false, default_warn: 1, default_critical: 1000, default_for_minutes: 5 },
    ],
    can_edit: false,
    silence_labels: ["namespace", "pod", "workload"],
    silences: [
      { ...silence(1, "Disk swap on node-3", { host: "node-3" }), starts_at: iso(now() - 1800), ends_at: iso(now() + 5400), active: true, until: iso(now() + 5400) },
      { ...silence(2, "Quiet hours for batch jobs", { labels: { namespace: "batch-*" } }), repeats: true, timezone: "Asia/Jakarta", days: [0, 1, 2, 3, 4, 5, 6], from: "22:00", to: "07:00", next: iso(now() + 36000) },
      { ...silence(3, "Weekly payments release", { service: "payments" }), repeats: true, timezone: "Asia/Jakarta", days: [2], from: "13:00", to: "14:00", next: iso(now() + 86400 * 3) },
    ],
    channels: [
      { id: 0, name: "Teams chat", kind: "group", all_alerts: true, enabled: true }, { id: 1, name: "Shop alerts", kind: "slack", all_alerts: true, enabled: true },
      { id: 2, name: "On-call", kind: "pagerduty", all_alerts: false, enabled: true }, { id: 3, name: "Payments leads", kind: "email", all_alerts: false, enabled: true },
    ],
  };
}

/** A monitor's groups over time, each ending at the value its row shows. */
export function monitorHistory(params: URLSearchParams) {
  const r = rangeOf(params);
  const { monitors: all, templates } = monitors();
  const template = params.get("template") ?? "", service = params.get("service") ?? "";
  const own = all.filter((m) => m.template === template && (!service || m.service === service)).flatMap((m) => m.groups.map((g) => {
    if (template === "disk_used") return { name: g.group, points: series(g.group, 1, r, { spread: 0.004 }).points.map((p) => ({ t: p.t, v: round(g.value * p.v - ((r.to - p.t) / 3600) * 0.12, 1) })) };
    if (template === "pod_restarts") return { name: g.group, points: series(g.group, 1, r).points.map((p) => ({ t: p.t, v: Math.max(0, g.value - Math.floor((r.to - p.t) / 550)) })) };
    return g.status === "ok" ? series(g.group, g.value, r) : incident(g.group, g.value, r, template === "latency_p95" ? 2.6 : template === "queue_wait" ? 5 : 8);
  }));
  const t = templates.find((x) => x.key === template);
  const rows = own.length || !t ? own : [series(`every ${t.grouped_by}`, (t.default_warn ?? t.default_critical) * 0.3, r)];
  return { range: r.key, step_seconds: r.step, drawable: true, groups: rows.length, series: rows };
}

export function traceAnalytics(params: URLSearchParams) {
  const r = rangeOf(params);
  const by = params.get("group_by") ?? "service";
  const measure = params.get("measure") ?? "count";
  const unit = measure.startsWith("p") ? "ms" : measure === "error_rate" ? "%" : "";
  const rows = SERVICES.slice(0, 7);
  const val = (s: (typeof rows)[number]) => (unit === "ms" ? s.p95 : unit === "%" ? s.err : s.rps * 60);
  return { range: r.key, capped: false, group_by: by, measure, unit, series: rows.map((s) => incident(s.name, val(s), r, unit ? spike(s) : 1)), totals: rows.map((s) => ({ name: s.name, value: round(val(s), 1) })) };
}

export function logAnalytics(params: URLSearchParams) {
  const r = rangeOf(params);
  const by = params.get("group_by") ?? "service";
  const groups = by === "level" ? [["info", 900], ["warn", 60], ["error", 25]] as const : SERVICES.map((s) => [s.name, s.rps * 2] as const);
  return { range: r.key, group_by: by, series: groups.map(([n, v]) => series(n, v, r)), totals: groups.map(([name, v]) => ({ name, count: Math.round(v * 60) })) };
}

export function spanPercentile() { return { percentile: 97, p50_ms: 380, p95_ms: 1400, p99_ms: 1900 }; }

export function source(params: URLSearchParams) {
  const file = params.get("file") ?? "app/stripe/client.go";
  const line = Number(params.get("line") ?? 88);
  const python = file.endsWith(".py");
  const lines = python ? [
    "def save(order):",
    "    with pool.connection() as conn, conn.cursor() as cur:",
    "        cur.execute(\"SET LOCAL lock_timeout = '2s'\")",
    "        # Waits for the nightly reconcile job, which locks the same rows.",
    "        cur.execute(UPDATE_STATUS, (order.status, order.id))",
    "        conn.commit()",
  ] : [
    "func (c *Client) CreateCharge(ctx context.Context, req ChargeRequest) (*Charge, error) {",
    "\tctx, cancel := context.WithTimeout(ctx, c.timeout) // 1200ms since v2.14.0",
    "\tdefer cancel()",
    "\tbody, _ := json.Marshal(req)",
    "\tresp, err := c.http.Do(newRequest(ctx, \"POST\", \"/v1/charges\", body))",
    "\tif err != nil {",
    "\t\treturn nil, fmt.Errorf(\"upstream timeout calling api.stripe.com after %s: %w\", c.timeout, err)",
    "\t}",
  ];
  return { path: file, url: `https://github.com/example/${python ? "orders-api" : "payments"}/blob/main/${file}#L${line}`, exact: true, start: Math.max(1, line - 4), lines };
}

