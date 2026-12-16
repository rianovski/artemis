import assert from "node:assert/strict";
import { criticalPath, traceGraph } from "./observabilityCritical.ts";

// root 0–100 calls a (10–40) and b (20–90) in parallel; b calls db (30–80).
// The request waited on b, and inside b on db; a ran beside it for free.
const spans = [
  { id: "r", parent_id: "", service: "web", name: "GET /", start_ms: 0, duration_ms: 100, error: false, self_ms: 30 },
  { id: "a", parent_id: "r", service: "auth", name: "check", start_ms: 10, duration_ms: 30, error: false, self_ms: 30 },
  { id: "b", parent_id: "r", service: "orders", name: "list", start_ms: 20, duration_ms: 70, error: true, self_ms: 20 },
  { id: "q", parent_id: "b", service: "orders", name: "SELECT", start_ms: 30, duration_ms: 50, error: false, self_ms: 50 },
];
const cp = criticalPath(spans);
assert.equal(cp.total, 100);
assert.equal(cp.byId.get("a"), undefined, "the parallel call is off the path");
assert.equal(cp.byId.get("q"), 50);
assert.equal(cp.byId.get("b"), 20);
assert.equal(cp.byId.get("r"), 30);
assert.equal(cp.byService[0].service, "orders");
assert.equal(cp.byService[0].ms, 70);

const peer = (s: { name: string }) => (s.name === "SELECT" ? { kind: "db", name: "postgres" } : null);
const g = traceGraph(spans, peer, cp);
const byId = new Map(g.nodes.map((n) => [n.id, n]));
assert.equal(byId.get("service:web")?.layer, 0);
assert.equal(byId.get("service:orders")?.layer, 1);
assert.equal(byId.get("db:postgres")?.layer, 2);
assert.equal(g.layers, 3);
assert.ok(g.edges.find((e) => e.from === "service:web" && e.to === "service:orders")?.critical);
assert.equal(g.edges.find((e) => e.from === "service:web" && e.to === "service:auth")?.critical, false);
assert.equal(g.edges.find((e) => e.to === "service:orders")?.errors, 1);
assert.equal(criticalPath([]).total, 0);
