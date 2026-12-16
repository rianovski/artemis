import assert from "node:assert/strict";
import type { ObsFinding } from "../api/observability.ts";
import { apdexLabel, apdexTrend, findingActions, sortTraces } from "./observabilityInsights.ts";

assert.equal(apdexLabel(0.97), "Excellent");
assert.equal(apdexLabel(0.85), "Good");
assert.equal(apdexLabel(0.4), "Unacceptable");
assert.equal(apdexLabel(null), "No data");
assert.equal(apdexTrend(0.9, 0.85).direction, "up");
assert.equal(apdexTrend(0.8, 0.85).text, "down 0.05 on the range before");
assert.equal(apdexTrend(0.9, 0.905).direction, "flat");
assert.equal(apdexTrend(0.9, null).direction, "none");

const trace = (id: string, start: string, duration_ms: number) => ({ trace_id: id, root_service: "s", root_name: "GET /", start, duration_ms, matched_spans: 1, spans: 1, errors: 0 });
const traces = [trace("fast-new", "2026-11-10T10:05:00Z", 20), trace("slow-old", "2026-11-10T10:00:00Z", 900), trace("err-old", "2026-11-10T09:00:00Z", 30), trace("err-slow", "2026-11-10T09:30:00Z", 400)];
const errors = new Set(["err-old", "err-slow"]);
assert.deepEqual(sortTraces(traces, errors, "relevant").map((t) => t.trace_id), ["err-slow", "err-old", "slow-old", "fast-new"]);
assert.deepEqual(sortTraces(traces, errors, "newest").map((t) => t.trace_id), ["fast-new", "slow-old", "err-slow", "err-old"]);
assert.deepEqual(sortTraces(traces, errors, "slowest").map((t) => t.trace_id), ["slow-old", "err-slow", "err-old", "fast-new"]);
assert.equal(traces[0].trace_id, "fast-new", "the input is not reordered");

const finding = (more: Partial<ObsFinding>): ObsFinding => ({ id: "x", severity: "warning", kind: "k", title: "t", detail: "d", evidence: "e", target: { type: "service", name: "s" }, ...more });
assert.deepEqual(findingActions(finding({ kind: "endpoint_failing", target: { type: "endpoint", name: "GET /a" }, trace: { type: "trace", id: "t1" } })).map((a) => a.kind), ["trace", "endpoint"]);
assert.equal(findingActions(finding({ target: { type: "dependency", id: "pg-1a2b", name: "PostgreSQL 1" } }))[0].kind, "tab");
assert.equal(findingActions(finding({ kind: "n_plus_one", target: { type: "endpoint", name: "GET /a" }, trace: { type: "trace", id: "t2" } }))[0].label, "Open the worst request");
assert.equal(findingActions(finding({ target: { type: "dependency", id: "payments", name: "payments" } }))[0].kind, "dependency");
assert.equal(findingActions(finding({ target: { type: "pod", name: "p", namespace: "ns" } }))[0].kind, "pod");
assert.equal(findingActions(finding({ target: { type: "error", id: "abc" } }))[0].kind, "issue");
assert.deepEqual(findingActions(finding({ target: { type: "service", name: "s" } })), []);
