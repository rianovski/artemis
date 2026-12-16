import assert from "node:assert/strict";
import type { ObsDependency, ObsEndpoint } from "../api/observability.ts";
import { countText, endpointErrorRate, mapSide, sortEndpoints, spentText } from "./observabilityServiceTables.ts";

assert.equal(spentText(3960), "1h 6m");
assert.equal(spentText(2934), "48m 54s");
assert.equal(spentText(3.21), "3.2 s");
assert.equal(spentText(0.42), "420 ms");
assert.equal(spentText(null), "-");
assert.equal(countText(3140), "3.14k");
assert.equal(countText(61100), "61.1k");
assert.equal(countText(353), "353");

const ep = (name: string, more: Partial<ObsEndpoint>): ObsEndpoint => ({ name, rps: null, error_pct: null, p95_ms: null, ...more });
const rows = [ep("GET /a", { requests: 3140, total_s: 3960, errors: 2 }), ep("POST /b", { requests: 6110, total_s: 2934, errors: 0, rps: 2 }), ep("GET /c", { rps: 1, error_pct: 5 })];
assert.deepEqual(sortEndpoints(rows, "total_s").map((r) => r.name), ["GET /a", "POST /b", "GET /c"]);
assert.deepEqual(sortEndpoints(rows, "requests").map((r) => r.name), ["POST /b", "GET /a", "GET /c"]);
assert.equal(endpointErrorRate(rows[0])!.toFixed(3), "0.064");
assert.equal(endpointErrorRate(rows[2]), 5, "falls back to the five-minute rate");

const dep = (service: string, kind: ObsDependency["kind"], rps: number, error_pct: number): ObsDependency => ({ service, kind, rps, error_pct });
const side = [dep("redis-a", "database", 1, 0), dep("redis-b", "database", 3, 10), dep("users", "service", 46, 0.5), dep("orders", "service", 2, 0)];
assert.deepEqual(mapSide(side, false).map((n) => n.label), ["users", "redis-b", "orders", "redis-a"]);
const grouped = mapSide(side, true);
assert.deepEqual(grouped.map((n) => n.label), ["2 services", "2 databases"]);
assert.equal(grouped[1].rps, 4);
assert.equal(grouped[1].error_pct, 7.5, "errors weighted by traffic");
assert.deepEqual(mapSide([dep("pg", "database", 1, 0)], true).map((n) => n.label), ["pg"], "a lone peer is never a group");
console.log("Observability service tables test: PASS");
