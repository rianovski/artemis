// Demo answers for metrics, dashboards, notebooks and the user-experience
// pages: web RUM, mobile and uptime checks.
import { CLUSTER, PROJECT, SERVICES, hexId, incident, iso, now, rangeOf, round, series, spike } from "./core";

// --- metrics ---

const METRICS: Array<[string, "counter" | "gauge" | "histogram", string]> = [
  ["http_server_requests_total", "counter", "apm"], ["http_server_duration_seconds", "histogram", "apm"], ["http_client_duration_seconds", "histogram", "apm"],
  ["container_cpu_usage_seconds_total", "counter", "pod"], ["container_memory_working_set_bytes", "gauge", "pod"], ["kube_pod_container_status_restarts_total", "counter", "pod"],
  ["node_cpu_seconds_total", "counter", "node"], ["node_memory_MemAvailable_bytes", "gauge", "node"], ["node_filesystem_avail_bytes", "gauge", "node"],
  ["pg_stat_database_xact_commit", "counter", "project"], ["redis_commands_processed_total", "counter", "project"], ["kafka_consumergroup_lag", "gauge", "project"],
  ["checkout_orders_total", "counter", "project"], ["payments_amount_usd_total", "counter", "project"], ["cart_items", "histogram", "project"],
];

/** Histograms weigh most, one series per bucket, as they do in real life. */
const SERIES: Record<string, number> = { http_server_duration_seconds: 4680, http_client_duration_seconds: 2910, http_server_requests_total: 412, container_cpu_usage_seconds_total: 216, container_memory_working_set_bytes: 216,
  kube_pod_container_status_restarts_total: 81, node_cpu_seconds_total: 256, node_filesystem_avail_bytes: 44, node_memory_MemAvailable_bytes: 4, pg_stat_database_xact_commit: 12, redis_commands_processed_total: 38,
  kafka_consumergroup_lag: 72, checkout_orders_total: 96, payments_amount_usd_total: 1840, cart_items: 330 };

export function metricsCatalog() {
  return { metrics: METRICS.map(([name, kind, scope], i) => ({ name, kind, scope, series: SERIES[name] ?? 40, last_seen: iso(now() - 15) })) };
}

export function metricLabels(params: URLSearchParams) {
  const metric = params.get("metric") ?? METRICS[0][0];
  return {
    metric, labels: ["service", "namespace", "pod", "status_code", "route"],
    values: { service: SERVICES.map((s) => s.name), namespace: [...new Set(SERVICES.map((s) => s.namespace))], status_code: ["200", "201", "404", "500", "504"], route: ["/charge", "/checkout", "/orders", "/products"], pod: SERVICES.map((s, i) => `${s.name}-${hexId(i + 900, 5)}`) },
    counts: { service: SERVICES.length, namespace: 5, status_code: 5, route: 4, pod: 27 },
  };
}

export function metricQuery(params: URLSearchParams, body: unknown) {
  const r = rangeOf(params);
  const query = (body ?? {}) as { metric?: string; group_by?: string[]; overlay?: string; filters?: { label: string; value: string }[] };
  const metric = query.metric ?? METRICS[0][0];
  const grouped = (query.group_by ?? []).length > 0;
  const base = metric.includes("bytes") ? 400 * 1048576 : metric.includes("duration") ? 0.35 : metric.includes("lag") ? 4800 : 120;
  // Failed requests happen where the demo's incident is, not in every service.
  const failed = (query.filters ?? []).some((f) => f.label === "status_code" && f.value.startsWith("5"));
  const only = (query.filters ?? []).find((f) => f.label === "service")?.value;
  const rows = only ? SERVICES.filter((s) => s.name === only) : grouped ? SERVICES.slice(0, 6) : [SERVICES[3]];
  const lines = rows.map((s, i) => failed ? incident(grouped ? s.name : metric, grouped && spike(s) === 1 ? 0.04 : 9 * (spike(s) / 3.2), r, spike(s) === 1 ? 1 : 12) : incident(grouped ? s.name : metric, base * (1 + Math.max(i, SERVICES.indexOf(s) % 6) * 0.3), r, metric.includes("duration") ? spike(s) : 1));
  const result: Record<string, unknown> = { query: body, range: r.key, series: lines, current: lines.map((l) => ({ name: l.name, value: l.points.at(-1)?.v ?? null })).sort((a, b) => (b.value ?? 0) - (a.value ?? 0)) };
  if (query.overlay === "anomaly") result.bands = lines.slice(0, 1).map((l) => ({ name: l.name, points: l.points.map((p) => ({ t: p.t, lo: p.v * 0.7, hi: p.v * 1.2 })), outside: 6 }));
  if (query.overlay === "forecast") result.forecast = lines.slice(0, 1).map((l) => ({ name: l.name, points: l.points.slice(-10).map((p, k) => ({ t: r.to + (k + 1) * r.step, v: p.v * (1 + k * 0.02) })) }));
  return result;
}

const q = (metric: string, extra: Record<string, unknown> = {}) => ({ metric, aggregation: "sum", function: "rate", group_by: ["service"], filters: [], ...extra });
const DASHBOARDS = [
  {
    id: 1, name: "Checkout health", created_by: "demo", updated_by: "demo", updated_at: iso(now() - 86400 * 2), can_edit: false,
    variables: [{ name: "service", label: "service", default: "" }],
    widgets: [
      { title: "Orders per minute", type: "stat", query: q("checkout_orders_total", { group_by: [] }), x: 0, y: 0, w: 3, h: 2 },
      { title: "Payment errors", type: "stat", query: q("http_server_requests_total", { group_by: [], filters: [{ label: "status_code", op: "=~", value: "5.." }] }), x: 3, y: 0, w: 3, h: 2 },
      { title: "Requests by service", type: "line", query: q("http_server_requests_total"), x: 0, y: 2, w: 6, h: 4 },
      { title: "p95 latency", type: "line", query: q("http_server_duration_seconds", { function: "p95" }), x: 6, y: 0, w: 6, h: 6 },
      { title: "Slowest services", type: "toplist", query: q("http_server_duration_seconds", { function: "p95" }), x: 0, y: 6, w: 6, h: 4 },
      { title: "Notes", type: "note", query: q("checkout_orders_total"), text: "Payments moved to v2.14.0 today. Watch the Stripe timeout.", x: 6, y: 6, w: 6, h: 2 },
      { title: "Payment errors (logs)", type: "log_stream", query: q("checkout_orders_total"), search: "service:payments level:error", x: 6, y: 8, w: 6, h: 4 },
    ],
  },
  {
    id: 2, name: "Cluster capacity", created_by: "demo", updated_by: "demo", updated_at: iso(now() - 86400 * 6), can_edit: false,
    widgets: [
      { title: "CPU by pod", type: "line", query: q("container_cpu_usage_seconds_total", { group_by: ["pod"] }), x: 0, y: 0, w: 6, h: 4 },
      { title: "Memory by pod", type: "line", query: q("container_memory_working_set_bytes", { aggregation: "max", function: "none", group_by: ["pod"] }), x: 6, y: 0, w: 6, h: 4 },
      { title: "Restarts", type: "table", query: q("kube_pod_container_status_restarts_total", { group_by: ["pod"] }), x: 0, y: 4, w: 12, h: 4 },
    ],
  },
  {
    id: 3, name: "Kafka and queues", created_by: "demo", updated_by: "demo", updated_at: iso(now() - 86400 * 12), can_edit: false,
    widgets: [{ title: "Consumer lag", type: "line", query: q("kafka_consumergroup_lag", { aggregation: "max", function: "none", group_by: ["group"] }), x: 0, y: 0, w: 12, h: 4 }],
  },
];
export function dashboards() { return { dashboards: DASHBOARDS, can_create: false }; }
export function dashboard(params: URLSearchParams) { return { dashboard: DASHBOARDS.find((d) => d.id === Number(params.get("id"))) ?? DASHBOARDS[0], can_edit: false }; }

const NOTEBOOKS = [
  {
    id: 1, title: "Postmortem draft: payments 504s", created_by: "demo", updated_by: "demo", updated_at: iso(now() - 600),
    cells: [
      { type: "text", text: "## What happened\nAfter payments v2.14.0 the Stripe client timeout dropped from 5 s to 1.2 s. Charges that took longer started failing with 504, and checkout returned 502." },
      { type: "metric", text: "Requests answered with 504", chart_type: "line", query: q("http_server_requests_total", { filters: [{ label: "status_code", op: "=", value: "504" }] }) },
      { type: "logs", text: "What payments logged", service: "payments", level: "error" },
      { type: "traces", text: "Failed charges", service: "payments", errors: true },
      { type: "text", text: "## Next steps\n- Roll back to v2.13.2 or raise the timeout\n- Add a monitor on Stripe latency" },
    ],
  },
  { id: 2, title: "Orders DB lock waits", created_by: "demo", updated_by: "demo", updated_at: iso(now() - 86400), cells: [{ type: "text", text: "Lock waits on `orders` while nightly reconcile runs." }, { type: "metric", chart_type: "line", query: q("pg_stat_database_xact_commit", { group_by: [] }) }] },
];
export function notebooks() { return { notebooks: NOTEBOOKS.map(({ cells, ...n }) => ({ ...n, cells: cells.length, blocks: cells.map((c) => c.type), excerpt: cells.find((c) => c.type === "text")?.text })), can_create: false }; }
export function notebook(params: URLSearchParams) { return { notebook: NOTEBOOKS.find((n) => n.id === Number(params.get("id"))) ?? NOTEBOOKS[0], can_edit: false }; }

// --- web RUM ---

const PAGES = ["/", "/product/:id", "/cart", "/checkout", "/checkout/confirm", "/account", "/search"];
const BROWSERS = ["Chrome 131", "Safari 18", "Edge 131", "Firefox 133", "Samsung Internet 27"];
const OSES = ["Windows 11", "macOS 15", "iOS 18", "Android 15"];

function rumEvent(i: number) {
  const failed = i % 3 === 0;
  return {
    time: iso(now() - i * 53), app: "shop-web", kind: failed ? "resource" : "error", message: failed ? "POST /api/checkout 502" : "TypeError: Cannot read properties of undefined (reading 'total')",
    page: PAGES[i % PAGES.length], trace_id: hexId(i + 600, 32), session: hexId(i % 9 + 40, 16), detail: failed ? "" : "at CartSummary (cart.tsx:88:21)", status: failed ? 502 : undefined, duration_ms: failed ? 1610 : undefined,
    browser: BROWSERS[i % BROWSERS.length], os: OSES[i % OSES.length],
  };
}

export function rum(params: URLSearchParams) {
  const r = rangeOf(params);
  const events = Array.from({ length: 30 }, (_, i) => rumEvent(i));
  const times = (count: number, from: number) => Array.from({ length: 24 }, (_, i) => ({ t: now() - (r.to - r.from) + (i * (r.to - r.from)) / 24, v: i / 24 < from ? 0 : Math.round((count / (24 * (1 - from))) * (0.8 + ((i * 7) % 5) / 10)) }));
  const problem = (kind: string, name: string, status: number | undefined, sessions: number, count: number, from: number, pages: Array<[string, number]>, browsers: Array<[string, number]>, k: number) => ({
    kind, app: "shop-web", name, status, sessions, count, first_seen: iso(now() - (r.to - r.from) * (1 - from)), last_seen: iso(now() - k * 41), points: times(count, from), trace_id: hexId(k + 600, 32), session: hexId(k % 9 + 40, 16),
    pages: pages.map(([page, n]) => ({ name: page, count: n })), browsers: browsers.map(([browser, n]) => ({ name: browser, count: n })),
  });
  return {
    problems: [
      problem("request", "POST /api/checkout", 502, 318, 371, 0.6, [["/checkout", 352], ["/cart", 19]], [["Chrome 131", 141], ["Safari 18", 70], ["Edge 131", 47]], 1),
      problem("exception", "TypeError: Cannot read properties of undefined (reading 'total')", undefined, 288, 331, 0.6, [["/checkout/confirm", 214], ["/checkout", 117]], [["Chrome 131", 126], ["Safari 18", 64], ["Edge 131", 42]], 2),
      problem("exception", "ReferenceError: Can't find variable: structuredClone", undefined, 57, 74, 0, [["/product/:id", 48], ["/search", 26]], [["Safari 18", 54], ["Chrome 131", 3]], 4),
      problem("request", "GET /images/banner-winter.webp", 404, 38, 41, 0, [["/", 41]], [["Chrome 131", 17], ["Safari 18", 9]], 7),
      problem("exception", "ResizeObserver loop completed with undelivered notifications.", undefined, 12, 15, 0, [["/product/:id", 9], ["/", 6]], [["Chrome 131", 7], ["Edge 131", 5]], 9),
    ], problems_since: iso(now() - (r.to - r.from)),
    failed_total: 412, workspace: { cluster: CLUSTER, project: PROJECT }, range: r.key, generated_at: iso(now()), apps: ["shop-web", "admin-portal"],
    vitals: [{ name: "LCP", p75: 2380, unit: "ms", rating: "good" }, { name: "INP", p75: 240, unit: "ms", rating: "needs-improvement" }, { name: "CLS", p75: 0.04, unit: "", rating: "good" }, { name: "FCP", p75: 1320, unit: "ms", rating: "good" }, { name: "TTFB", p75: 610, unit: "ms", rating: "needs-improvement" }],
    counts: [{ name: "view", count: 48200 }, { name: "action", count: 91000 }, { name: "exception", count: 420 }, { name: "resource", count: 210000 }, { name: "long_task", count: 3900 }],
    activity: [series("views", 800, r), incident("errors", 11, r, 2.5, 0.4)],
    exceptions: events.filter((e) => e.kind === "error"), failed_requests: events.filter((e) => e.kind === "resource"),
    sessions: [series("sessions", 140, r)], page_views: [series("page views", 800, r)],
    vital_trend: [series("LCP", 2380, r, { spread: 0.1 }), incident("INP", 240, r, 1.3, 0.1)],
    top_pages: PAGES.map((name, i) => ({ name, count: Math.round(18000 / (i + 1)) })),
    browsers: BROWSERS.map((name, i) => ({ name, count: Math.round(9000 / (i + 1)) })), systems: OSES.map((name, i) => ({ name, count: Math.round(10000 / (i + 1)) })),
  };
}

export function rumExplorer() {
  const sessions = Array.from({ length: 24 }, (_, i) => ({
    id: hexId(i + 40, 16), app: "shop-web", first_seen: iso(now() - i * 160 - 600), last_seen: iso(now() - i * 160), events: 30 + (i * 7) % 60, errors: i % 4 === 0 ? 2 : 0, failed_requests: i % 3 === 0 ? 1 : 0,
    pages: PAGES.slice(0, 2 + (i % 5)), browser: BROWSERS[i % BROWSERS.length], os: OSES[i % OSES.length], trace_id: hexId(i + 700, 32),
  }));
  const pages = PAGES.map((url, i) => ({ url, app: "shop-web", events: Math.round(20000 / (i + 1)), sessions: Math.round(5000 / (i + 1)), errors: url.startsWith("/checkout") ? 210 : 12, failed_requests: url.startsWith("/checkout") ? 380 : 4, vitals: rum(new URLSearchParams()).vitals }));
  return { range: "1h", lines: 3800, truncated: false, without_session: 12, apps: ["shop-web", "admin-portal"], sessions, pages, events: Array.from({ length: 60 }, (_, i) => rumEvent(i)), event_counts: { views: 48200, actions: 91000, errors: 640, resources: 210000 }, events_capped: true };
}

// --- mobile ---

const APP = "shop-android";
const VERSIONS = ["4.12.0", "4.11.2", "4.11.1"];
const SCREENS = ["HomeScreen", "ProductScreen", "CartScreen", "CheckoutScreen", "PaymentSheet", "OrderStatusScreen"];
const DEVICES = ["Samsung Galaxy A54", "Pixel 8", "Xiaomi Redmi Note 13", "Oppo A78", "Samsung Galaxy S24"];
const bd = (names: string[], base: number) => names.map((name, i) => ({ name, sessions: Math.round(base / (i + 1)), crashes: Math.round(12 / (i + 1)), crash_free: round(0.996 - i * 0.002, 4) }));

function mobileSession(i: number) {
  return {
    id: hexId(i + 1200, 16), app: APP, version: VERSIONS[i % 3], os: `Android ${14 + (i % 2)}`, device: DEVICES[i % DEVICES.length], first_seen: iso(now() - i * 240 - 900), last_seen: iso(now() - i * 240),
    events: 40 + i * 3, crashes: i % 11 === 0 ? 1 : 0, errors: i % 4 === 0 ? 2 : 0, failed_requests: i % 3 === 0 ? 1 : 0, anrs: i % 17 === 0 ? 1 : 0, replay: i % 2 === 0, screens: 3 + (i % 4), actions: 12 + i, frustrations: i % 5 === 0 ? 2 : 0, duration_ms: (180 + i * 30) * 1000,
    user: i % 3 ? `user-${1000 + i}` : undefined, country: ["Indonesia", "Malaysia", "Singapore", "Philippines"][i % 4], city: ["Jakarta", "Surabaya", "Kuala Lumpur", "Singapore", "Manila"][i % 5], network: i % 3 ? "wifi" : "cellular", carrier: ["Telkomsel", "XL", "Indosat"][i % 3],
    manufacturer: DEVICES[i % DEVICES.length].split(" ")[0], device_type: "phone", locale: "id-ID", timezone: "Asia/Jakarta", initial_screen: "HomeScreen", last_screen: SCREENS[(i + 2) % SCREENS.length], framework: "android",
  };
}

function mobileEvent(i: number) {
  const kinds = ["view", "action", "error", "resource", "crash"];
  const kind = kinds[i % kinds.length];
  return { time: iso(now() - i * 31), app: APP, kind, session: hexId((i % 20) + 1200, 16), screen: SCREENS[i % SCREENS.length], message: kind === "crash" ? "java.lang.IllegalStateException: PaymentSheet result missing" : kind === "error" ? "HTTP 502 POST /api/checkout" : kind === "resource" ? "GET /api/products" : kind === "action" ? "tap: Pay now" : SCREENS[i % SCREENS.length], status: kind === "resource" ? 200 : kind === "error" ? 502 : undefined, duration_ms: kind === "resource" ? 220 : undefined, trace_id: kind === "error" ? hexId(i + 800, 32) : "" };
}

export function mobile() {
  return {
    range: "1h", lines: 82000, truncated: false, apps: [APP, "shop-ios"], recent_apps: [APP], sessions: 9400, crashes: 41, errors: 880, failed_requests: 1210, crash_free: 0.9957, app_start_p50_ms: 820, app_start_p95_ms: 2400,
    versions: bd(VERSIONS, 6000), systems: bd(["Android 15", "Android 14", "Android 13"], 5000), devices: bd(DEVICES, 3000),
    audience: { countries: bd(["Indonesia", "Malaysia", "Singapore", "Philippines"], 6000), cities: bd(["Jakarta", "Surabaya", "Bandung", "Kuala Lumpur"], 3000), locales: bd(["id-ID", "en-US", "ms-MY"], 6000), timezones: bd(["Asia/Jakarta", "Asia/Kuala_Lumpur"], 6000), resolutions: bd(["1080x2400", "1080x2340", "720x1600"], 4000), device_types: bd(["phone", "tablet"], 9000), manufacturers: bd(["Samsung", "Xiaomi", "Oppo", "Google"], 4000), carriers: bd(["Telkomsel", "XL", "Indosat"], 3000), networks: bd(["wifi", "cellular"], 6000), install_sources: bd(["Google Play", "Galaxy Store"], 8000) },
    screens: SCREENS.map((name, i) => ({ name, app: APP, views: Math.round(20000 / (i + 1)), p75_ms: 300 + i * 120, errors: name === "CheckoutScreen" ? 320 : 20 })),
    crash_groups: [
      { type: "IllegalStateException", message: "PaymentSheet result missing", app: APP, version: "4.12.0", count: 28, sessions: 26, last_seen: iso(now() - 120), stack: "java.lang.IllegalStateException: PaymentSheet result missing\n\tat shop.checkout.PaymentActivity.onResult(PaymentActivity.kt:142)", deobfuscated: "done" },
      { type: "OutOfMemoryError", message: "Failed to allocate 8388620 bytes", app: APP, version: "4.11.2", count: 9, sessions: 9, last_seen: iso(now() - 1800), stack: "java.lang.OutOfMemoryError\n\tat android.graphics.BitmapFactory.decodeStream", deobfuscated: "done" },
    ],
    session_list: Array.from({ length: 20 }, (_, i) => mobileSession(i)), events: Array.from({ length: 50 }, (_, i) => mobileEvent(i)),
    anrs: 6, anr_free: 0.9994, freezes: 31, graphql_errors: 0,
    startup: { cold_count: 3100, cold_p50_ms: 820, cold_p95_ms: 2400, warm_count: 8800, warm_p50_ms: 240, warm_p95_ms: 610, process_ms: 180, application_ms: 420, first_frame_ms: 220 },
    screen_perf: SCREENS.map((name, i) => ({ name, app: APP, views: Math.round(20000 / (i + 1)), ttid_p75_ms: 280 + i * 90, ttfd_p75_ms: 600 + i * 150, time_spent_p50_ms: 12000 + i * 3000, slow_frames: 0.02 + i * 0.01, frozen_frames: i === 3 ? 0.012 : 0, errors: name === "CheckoutScreen" ? 320 : 20, crashes: name === "PaymentSheet" ? 28 : 0, rage_taps: name === "CheckoutScreen" ? 44 : 2 })),
    operations: [["POST /api/checkout", 502], ["GET /api/products", 0], ["GET /api/cart", 0], ["POST /api/login", 0]].map(([name, err], i) => ({ name, type: "http", app: APP, requests: 9000 / (i + 1) | 0, failed: err ? 380 : Math.round(24 / (i + 1)), graphql_errors: 0, error_rate: err ? 0.042 : 0.0027, p75_ms: err ? 1500 : 210, p95_ms: err ? 1700 : 420, top_error: err ? "HTTP 502" : undefined, sample_trace: hexId(i + 50, 32) })),
    networks: [{ type: "wifi", requests: 60000, failed: 500, error_rate: 0.0083, p75_ms: 220 }, { type: "cellular", requests: 30000, failed: 710, error_rate: 0.0237, p75_ms: 480 }],
    attributes: [{ key: "plan", values: [{ value: "free", sessions: 7000, users: 5200, crashes: 30, crash_free: 0.995, anrs: 4, errors: 600, failed_requests: 900 }, { value: "plus", sessions: 2400, users: 1900, crashes: 11, crash_free: 0.996, anrs: 2, errors: 280, failed_requests: 310 }] }],
    custom_events: [{ name: "add_to_cart", count: 12000, failed: 0, sessions: 5100, p95_ms: null, failing_with: null }, { name: "pay_now", count: 2400, failed: 380, sessions: 2200, p95_ms: 1700, top_error: "HTTP 502", failing_with: [{ name: "HTTP 502", count: 360 }] }],
    frustrations: [{ kind: "rage_tap", screen: "CheckoutScreen", target: "Pay now", count: 44, sessions: 31 }, { kind: "dead_tap", screen: "ProductScreen", target: "Size chart", count: 12, sessions: 10 }],
    device: { memory_warnings: 120, low_memory_sessions: 80, low_battery_sessions: 410, hot_sessions: 22, low_storage_sessions: 60, offline_sessions: 300, offline_p50_ms: 14000, exits: [{ name: "user", count: 8000 }, { name: "crash", count: 41 }, { name: "anr", count: 6 }] },
    journeys: [{ key: "checkout", name: "Checkout", started: 3200, completed: 2400, steps: [{ name: "Cart", sessions: 3200, failed: 0, p75_ms: 300 }, { name: "Checkout", sessions: 2900, failed: 40, p75_ms: 800 }, { name: "Payment", sessions: 2700, failed: 300, p75_ms: 1600 }, { name: "Confirmed", sessions: 2400, failed: 0, p75_ms: 400 }] }],
    releases: VERSIONS.map((version, i) => ({ version, sessions: Math.round(6000 / (i + 1)), first_seen: iso(now() - 86400 * (2 + i * 7)), crash_free: [0.994, 0.998, 0.997][i], anr_free: 0.999, failed_request_rate: [0.041, 0.012, 0.013][i], ttid_p75_ms: [610, 540, 550][i], cold_start_p50_ms: [840, 800, 810][i], regressions: i === 0 ? ["crash-free down 0.4 pt", "failed requests up 3x"] : [] })),
    insights: [
      { severity: "critical", kind: "release", title: "4.12.0 crashes more than 4.11.2", detail: "Crash-free sessions 99.4% vs 99.8%, mostly PaymentSheet result missing", tab: "issues" },
      { severity: "warning", kind: "network", title: "Checkout fails 4.2% of the time", detail: "POST /api/checkout answers 502 since 25 minutes ago", tab: "network" },
    ],
  };
}

const totals = (k: number) => ({
  from: iso(now() - 3600 * k), to: iso(now() - 3600 * (k - 1)), sessions: Math.round(9400 / k), users: Math.round(6800 / k), crashed_sessions: Math.round(40 / k), anr_sessions: 6, crash_free: round(0.9957 + (k - 1) * 0.0005, 4), anr_free: 0.9994,
  events: { view: 48000, action: 91000, error: 880, resource: 120000 }, crashes: Math.round(41 / k), errors: 880, anrs: 6, requests: 120000, failed_requests: Math.round(1210 / k), screen_views: 48000, actions: 91000,
  app_start_cold: { p50_ms: 820, p75_ms: 1300, p95_ms: 2400 }, app_start_warm: { p50_ms: 240, p75_ms: 380, p95_ms: 610 }, request_duration: { p50_ms: 180, p75_ms: 260, p95_ms: 900 },
});
export function mobileCounts(params: URLSearchParams) {
  const r = rangeOf(params);
  const pts = (base: number, k = 1) => incident("m", base, r, k).points;
  return {
    range: r.key, generated_at: iso(now()), current: totals(1), previous: totals(2),
    versions: VERSIONS.map((version, i) => ({ version, sessions: Math.round(6000 / (i + 1)), crashed_sessions: [26, 9, 5][i], crashes: [28, 9, 5][i], crash_free: [0.994, 0.998, 0.997][i] })), distinct_capped: false,
    series: { step_seconds: r.step, events: { view: pts(800), action: pts(1500), error: pts(14, 2.5) }, failed_requests: pts(20, 3), sessions: { [APP]: pts(150) }, crashed_sessions: { [APP]: pts(0.7, 2) } },
  };
}

export function mobileFacets() {
  const f = (key: string, label: string, values: string[]) => ({ key, label, measure: "sessions", values: values.map((value, i) => ({ value, count: Math.round(6000 / (i + 1)) })) });
  return { range: "1h", facets: [f("version", "Version", VERSIONS), f("os", "OS", ["Android 15", "Android 14"]), f("device", "Device", DEVICES), f("country", "Country", ["Indonesia", "Malaysia", "Singapore"]), f("network", "Network", ["wifi", "cellular"])] };
}

const VITALS = [
  { key: "anr_rate", label: "ANR rate", unit: "percent", about: "Sessions with an app that stopped answering", good: 0.24, poor: 0.47, value: 0.12, previous: 0.1 },
  { key: "cold_start", label: "Cold start", unit: "ms", about: "Launch to first frame", good: 1000, poor: 2500, value: 1300, previous: 1250 },
  { key: "ttid", label: "Time to initial display", unit: "ms", about: "Screen shown", good: 500, poor: 1000, value: 610, previous: 540 },
  { key: "slow_frames", label: "Slow frames", unit: "percent", about: "Frames over 16 ms", good: 5, poor: 15, value: 7.2, previous: 6.9 },
  { key: "memory", label: "Memory", unit: "mb", about: "Peak memory per session", good: 300, poor: 600, value: 280, previous: 275 },
];
const rate = (v: { value: number; good: number; poor: number; unit: string }) => (v.value <= v.good ? "good" : v.value <= v.poor ? "needs_work" : "poor");

export function mobileSummary(params: URLSearchParams) {
  const r = rangeOf(params);
  const res = (name: string, i: number, bad = false) => ({ name, type: "http", calls: 9000 / (i + 1) | 0, failed: bad ? 380 : 10, error_rate: bad ? 0.042 : 0.004, prev_error_rate: bad ? 0.009 : 0.004, sessions: 2000, avg_ms: bad ? 1400 : 200 + i * 60, prev_avg_ms: bad ? 600 : 200, avg_bytes: 12000 });
  return {
    range: r.key, generated_at: iso(now()), step_seconds: r.step, distinct_capped: false,
    vitals: VITALS.map((v) => ({ ...v, rating: rate(v), points: series(v.key, v.value, r, { spread: 0.03 }).points })),
    screen_views: Object.fromEntries(VERSIONS.map((v, i) => [v, series(v, 400 / (i + 1), r).points])),
    versions: VERSIONS.map((version, i) => ({ version, screen_views: 30000 / (i + 1) | 0, ttid_cold: [610, 540, 550][i], ttid_warm: 240, ttfd: [900, 820, 830][i] })),
    failing: [res("POST /api/checkout", 0, true), res("GET /api/recommendations", 3)], slowest: [res("POST /api/checkout", 0, true), res("GET /api/products", 1), res("GET /api/cart", 2)],
  };
}

export function mobileVital(params: URLSearchParams) {
  const r = rangeOf(params);
  const v = VITALS.find((x) => x.key === params.get("vital")) ?? VITALS[1];
  const row = (name: string, k: number) => ({ name, value: round(v.value * k, 1), previous: v.previous, rating: rate({ ...v, value: v.value * k }), events: 3000, poor: Math.round(200 * k), poor_share: round(6 * k, 1) });
  return {
    range: r.key, generated_at: iso(now()), vital: { ...v, rating: rate(v), points: series(v.key, v.value, r, { spread: 0.03 }).points }, events: 12000, poor: 700, poor_share: 5.8,
    screens: SCREENS.slice(0, 4).map((s, i) => row(s, 1 + i * 0.15)), versions: VERSIONS.map((s, i) => row(s, 1.1 - i * 0.05)),
    poor_sessions: Array.from({ length: 8 }, (_, i) => ({ session: hexId(i + 1200, 16), app: APP, version: VERSIONS[0], screen: SCREENS[i % 4], device: DEVICES[i % 5], worst: round(v.poor * 1.4, 0), count: 2 + (i % 3), last: iso(now() - i * 300) })), distinct_capped: false,
  };
}

const MOBILE_ISSUES = [
  { kind: "crash", type: "IllegalStateException", message: "PaymentSheet result missing", frame: "shop.checkout.PaymentActivity.onResult(PaymentActivity.kt:142)", count: 28, new_in: "4.12.0" },
  { kind: "error", type: "HttpException", message: "HTTP 502 POST /api/checkout", frame: "shop.net.Api.checkout(Api.kt:77)", count: 380 },
  { kind: "anr", type: "ANR", message: "Input dispatching timed out (CartScreen)", frame: "shop.cart.CartAdapter.onBindViewHolder(CartAdapter.kt:58)", count: 6 },
  { kind: "crash", type: "OutOfMemoryError", message: "Failed to allocate 8388620 bytes", frame: "android.graphics.BitmapFactory.decodeStream", count: 9 },
] as const;
function mobileIssueRow(n: number, r: { from: number; to: number; step: number }) {
  const m = MOBILE_ISSUES[n];
  return {
    id: `mi-${n + 1}`, app: APP, kind: m.kind, type: m.type, message: m.message, frame: m.frame, count: m.count, sessions: Math.round(m.count * 0.9), users: Math.round(m.count * 0.8), first_seen: iso(now() - (n === 0 ? 86400 * 2 : 86400 * 9)), last_seen: iso(now() - 60 * (n + 1)),
    first_version: n === 0 ? "4.12.0" : "4.11.1", latest_version: "4.12.0", ...("new_in" in m ? { new_in: m.new_in } : {}), status: "open", points: series(m.message, m.count / 60, r, { spread: 0.6 }).points, deobfuscated: "done",
  };
}
export function mobileIssues(params: URLSearchParams) {
  const r = rangeOf(params);
  return { range: r.key, generated_at: iso(now()), truncated: false, history_from: iso(now() - 86400 * 30), issues: MOBILE_ISSUES.map((_, n) => mobileIssueRow(n, r)) };
}
export function mobileIssue(params: URLSearchParams) {
  const r = rangeOf(params);
  const n = Math.max(0, MOBILE_ISSUES.findIndex((_, k) => `mi-${k + 1}` === params.get("id")));
  const issue = mobileIssueRow(n, r);
  const nc = (names: string[]) => names.map((name, i) => ({ name, count: Math.round(issue.count / (i + 1.5)) }));
  return {
    detail: {
      range: r.key, generated_at: iso(now()), truncated: false, issue, breakdowns: [{ key: "version", values: nc(["4.12.0"]) }, { key: "device", values: nc(DEVICES.slice(0, 3)) }, { key: "os", values: nc(["Android 15", "Android 14"]) }],
      attributes: [{ key: "plan", values: nc(["free", "plus"]) }], users: nc(["user-1003", "user-1017", "user-1042"]),
      stack: `${issue.type}: ${issue.message}\n\tat ${issue.frame}\n\tat android.app.Activity.dispatchActivityResult(Activity.java:8950)\n\tat android.app.ActivityThread.deliverResults(ActivityThread.java:5583)`,
      samples: Array.from({ length: 6 }, (_, i) => ({ time: iso(now() - i * 400), app: APP, session: hexId(i + 1200, 16), version: "4.12.0", device: DEVICES[i % 5], os: "Android 15", screen: "PaymentSheet", message: issue.message, user: `user-${1000 + i}` })),
      breadcrumbs: Array.from({ length: 8 }, (_, i) => mobileEvent(i)), breadcrumb_session: hexId(1200, 16),
    },
    can_edit: false,
  };
}

export function mobileExplorer(params: URLSearchParams) {
  const r = rangeOf(params);
  const type = params.get("type") ?? "sessions";
  const viz = params.get("viz") ?? "list";
  return {
    range: r.key, generated_at: iso(now()), type, viz, group: params.get("group") ?? "", measure: params.get("measure") ?? "count", step_seconds: r.step, distinct_capped: false, sampled: false, lines: 82000, truncated: false,
    types: [{ key: "sessions", label: "Sessions" }, { key: "views", label: "Views" }, { key: "actions", label: "Actions" }, { key: "errors", label: "Errors" }, { key: "resources", label: "Resources" }, { key: "long_tasks", label: "Long tasks" }, { key: "vitals", label: "Vitals" }, { key: "journeys", label: "Journeys" }],
    series: [series("count", 400, r)], rows: SCREENS.map((name, i) => ({ name, value: Math.round(9000 / (i + 1)), count: Math.round(9000 / (i + 1)), sessions: Math.round(3000 / (i + 1)), p75: 300 + i * 100 })),
    sessions: Array.from({ length: 20 }, (_, i) => { const s = mobileSession(i); return { id: s.id, app: APP, start: s.first_seen, end: s.last_seen, time_spent_ms: s.duration_ms, views: s.screens, errors: s.errors, crashes: s.crashes, actions: s.actions, frustrations: s.frustrations, initial_screen: "HomeScreen", last_screen: s.last_screen, device: s.device, os: s.os, network: s.network, version: s.version, country: s.country, user: s.user, replay: s.replay, traced: true }; }),
    events: Array.from({ length: 50 }, (_, i) => mobileEvent(i)),
    buckets: [0, 200, 500, 1000, 2000].map((from, i, a) => ({ from, to: a[i + 1] ?? null, count: [3000, 4200, 1800, 600, 140][i] })),
    funnel: [{ name: "Cart", sessions: 3200 }, { name: "Checkout", sessions: 2900 }, { name: "Payment", sessions: 2700 }, { name: "Confirmed", sessions: 2400 }],
  };
}

export function emptyReplay(params: URLSearchParams) { return { app: params.get("app") ?? APP, session: params.get("session_id") ?? "", segments: [], truncated: false }; }

// --- uptime checks ---

const PROBES: Array<[string, string, boolean, number, number]> = [
  ["Storefront home", "https://shop.example.com/", true, 99.98, 180], ["Checkout API", "https://api.example.com/checkout/health", false, 97.2, 1240],
  ["Payments webhook", "https://api.example.com/payments/webhook", true, 99.9, 90], ["Login", "https://shop.example.com/login", true, 100, 210],
  ["Search", "https://shop.example.com/search?q=shoes", true, 99.95, 340], ["Admin portal", "https://admin.example.com/", true, 99.99, 260], ["Status page", "https://status.example.com/", true, 100, 70],
];
export function synthetics(params: URLSearchParams) {
  const r = rangeOf(params);
  const LOC = ["Jakarta", "Singapore", "Frankfurt"];
  return {
    workspace: { cluster: CLUSTER, project: PROJECT }, range: r.key, generated_at: iso(now()),
    probes: PROBES.map(([name, target, up, uptime, ms], i) => ({
      name, module: "http_2xx", target, up, // One of three sites failing since the incident, over the range asked for.
      uptime_pct: up ? uptime : round(100 - (34 * Math.min(1500, r.to - r.from)) / (r.to - r.from), 1), duration_ms: ms, http_status: up ? 200 : 504, cert_expires_in_days: [62, 62, 62, 62, 62, 14, 120][i], source: i < 5 ? "gatus" : "agent", group: i < 3 ? "checkout" : "storefront",
      locations: LOC.map((location, k) => ({ location, up: up || k > 0, duration_ms: ms + k * 40 })), failing: up ? [] : [{ location: "Jakarta", conditions: ["[STATUS] (504) < 400", "[RESPONSE_TIME] (1240) < 1000"], errors: [], at: iso(now() - 60) }],
      conditions: ["[STATUS] < 400", "[RESPONSE_TIME] < 1000"],
    })),
    duration: PROBES.map(([name, , up, , ms]) => (up ? series(name, ms, r) : incident(name, ms, r, 4))), success: PROBES.map(([name, , up]) => ({ name, points: series(name, 1, r).points.map((p) => ({ t: p.t, v: up ? 100 : p.t > now() - 1500 ? 66 : 100 })) })),
  };
}
