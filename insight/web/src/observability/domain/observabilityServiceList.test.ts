import assert from "node:assert/strict";
import type { ObsServiceRow } from "../api/observability.ts";
import { environmentsOf, healthCounts, healthOf, nextSort, shapeServices } from "./observabilityServiceList.ts";

const row = (name: string, rps: number | null, err: number | null, p95: number | null, environment = "prod", traced?: boolean): ObsServiceRow => ({
  name, namespace: "ns", environment, rps, error_pct: err, p95_ms: p95, slo_error_ratio_1h: null, slo_slow_ratio_1h: null, traced,
});

const rows = [row("web", 2, 10, 300), row("api", 6, 0, 800, "dev"), row("auth", 1, 2, null), row("idle", 0, null, null, "", false)];

assert.equal(healthOf(rows[0]), "failing");
assert.equal(healthOf(rows[1]), "healthy");
assert.equal(healthOf(rows[2]), "degraded");
assert.equal(healthOf(rows[3]), "quiet");
assert.deepEqual(healthCounts(rows), { failing: 1, degraded: 1, healthy: 1, outbound: 0, quiet: 1 });
assert.equal(healthOf({ ...rows[3], outbound_rps: 0.9 }), "outbound", "a worker that only calls others is busy, not idle");
assert.equal(healthOf({ ...row("cms", 0, null, null), outbound_rps: 1.9 }), "outbound");
assert.equal(healthOf({ ...rows[1], outbound_rps: 3 }), "healthy", "calls out do not change a serving row");
assert.deepEqual(environmentsOf(rows), ["prod", "dev"], "most used first, blanks left out");

assert.deepEqual(shapeServices(rows, {}).map((r) => r.name), ["web", "auth", "api", "idle"], "worst error rate first by default");
assert.deepEqual(shapeServices(rows, { sort: "p95", dir: 1 }).map((r) => r.name), ["web", "api", "auth", "idle"], "missing numbers sink either way");
assert.deepEqual(shapeServices(rows, { sort: "p95", dir: -1 }).map((r) => r.name), ["api", "web", "auth", "idle"]);
assert.deepEqual(shapeServices(rows, { sort: "name" }).map((r) => r.name), ["api", "auth", "idle", "web"]);
assert.deepEqual(shapeServices(rows, { health: "failing" }).map((r) => r.name), ["web"]);
assert.deepEqual(shapeServices(rows, { env: "dev" }).map((r) => r.name), ["api"]);
assert.deepEqual(shapeServices(rows, { q: "AU" }).map((r) => r.name), ["auth"], "search ignores case");

assert.deepEqual(nextSort({}, "error"), { sort: "error", dir: 1 }, "clicking the default column flips it");
assert.deepEqual(nextSort({ sort: "p95", dir: -1 }, "name"), { sort: "name", dir: 1 });
assert.deepEqual(nextSort({}, "rps"), { sort: "rps", dir: -1 });
