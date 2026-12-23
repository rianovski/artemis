import assert from "node:assert/strict";
import { breakdownBasis, dependencyLabel, notJoinedReason, repeatedFinding, repeatedInTrace, serviceCallsNote } from "./observabilityBreakdown.ts";

const ms = (v: number) => `${v.toFixed(0)} ms`;

// The basis names how many requests joined, and says so when some calls may be missing.
assert.match(breakdownBasis({ sampled: 20, joined: 12, partial: false }), /^From 12 of the last hour's 20 sampled requests/);
assert.match(breakdownBasis({ sampled: 1, joined: 1, partial: true }), /1 sampled request,.*Some calls may be missing/);
assert.match(breakdownBasis({ sampled: 6, joined: 5, partial: false, pending: true }), /6 sampled requests.*still being joined/);

// Nothing joined: no request stored, or a runtime that cannot be joined.
assert.equal(notJoinedReason({ sampled: 0, joined: 0 }), "No request to this endpoint was stored in the last hour.");
assert.match(notJoinedReason({ sampled: 6, joined: 0 }), /6 sampled requests.*Async runtimes/);

// A repeated database statement is N+1, with its worst request.
const db = repeatedFinding({ name: "SELECT items", kind: "database", system: "postgresql", requests: 3, max_calls: 42, max_total_ms: 812, example: "a".repeat(32) }, ms);
assert.equal(db.title, "N+1 queries: SELECT items (postgresql)");
assert.equal(db.evidence, "3 joined requests made this call 5 times or more; the worst made it 42 times, 812 ms in total.");
assert.match(db.steps[0], /one query/);

// Another repeated call is named by its target.
const svc = repeatedFinding({ name: "GET /price", kind: "service", system: "pricing", requests: 1, max_calls: 7, max_total_ms: 70, example: "b".repeat(32) }, ms);
assert.equal(svc.title, "Repeated calls: GET /price on pricing");
assert.match(svc.evidence, /^1 joined request made/);

// A request's repeated statements are found down to the next server span, not past it.
{
  const span = (id: string, parent: string, service: string, kind: string, name: string, attributes: Record<string, string> = {}, duration_ms = 10) =>
    ({ id, parent_id: parent, service, kind, name, attributes, duration_ms });
  const spans = [
    span("req", "", "orders", "server", "GET /orders", {}, 900),
    ...[0, 1, 2, 3, 4, 5].map((i) => span(`q${i}`, "req", "orders", "client", "SELECT items", { "db.system.name": "postgresql" }, 20)),
    span("call", "req", "orders", "client", "GET"),
    span("inv", "call", "inventory", "server", "GET /stock"),
    // inventory's own N+1 belongs to inventory's request, not to orders'.
    ...[0, 1, 2, 3, 4].map((i) => span(`s${i}`, "inv", "inventory", "client", "SELECT stock", { "db.system": "mysql" }, 2)),
    ...[0, 1, 2, 3].map((i) => span(`r${i}`, "req", "orders", "client", "GET", { "server.address": "10.0.0.1" })),
  ];
  const found = repeatedInTrace(spans);
  assert.deepEqual(found.map((r) => [r.service, r.kind, r.system, r.name, r.count, r.totalMs, r.firstId]), [
    ["orders", "database", "postgresql", "SELECT items", 6, 120, "q0"],
    ["inventory", "database", "mysql", "SELECT stock", 5, 10, "s0"],
  ]);
}

// Dependencies are named without addresses; the note says what is still joining.
assert.equal(dependencyLabel({ kind: "service", system: "inventory (same pod)", peer: "inventory", peer_id: "inventory" }), "inventory");
assert.equal(dependencyLabel({ kind: "database", system: "postgresql", peer: "PostgreSQL", peer_id: "ep-1" }), "PostgreSQL");
assert.equal(dependencyLabel({ kind: "http", system: "", peer: "", peer_id: "" }), "Unnamed endpoint");
assert.equal(serviceCallsNote({ endpoints: 5, pending: 2, unjoined: ["GET /c"] }),
  "From the joined requests of the 5 busiest endpoints in the last hour. 2 are still being joined and will appear at the next refresh. 1 had requests that could not be joined to calls (GET /c).");
