import assert from "node:assert/strict";
import { CONFIDENCE_HINT, CONFIDENCE_LABEL, confidenceById, isJoined, joinedSummary, needsConnected, originTraceId, plainTraceId, serviceCount } from "./observabilityStitch.ts";

const span = (attributes: Record<string, string>, service = "a") => ({ attributes, service });

assert.equal(needsConnected([span({})]), false);
assert.equal(needsConnected([span({ "http.method": "GET" })]), false);
assert.equal(needsConnected([span({}), span({ "artemis.conn.key": "k" })]), true);
assert.equal(needsConnected([span({ "thread.id": "7" })]), true);
assert.equal(needsConnected([]), false);

assert.equal(plainTraceId("stitched:abc"), "abc");
assert.equal(plainTraceId("abc"), "abc");
assert.equal(originTraceId(span({ "artemis.origin_trace_id": "def" }), { trace_id: "stitched:abc" }), "def");
assert.equal(originTraceId(span({}), { trace_id: "stitched:abc" }), "abc");

const trace = { spans: [{ service: "a" }, { service: "b" }, { service: "b" }], stitched: { spans_added: 2, partial: false, links: [{ child_span: "x", parent_span: "r", confidence: "thread" as const }, { child_span: "y", parent_span: "x", confidence: "connection-nat" as const }] } };
assert.equal(confidenceById(trace).get("y"), "connection-nat");
assert.equal(confidenceById({}).size, 0);
assert.equal(isJoined(trace), true);
assert.equal(isJoined({ stitched: { spans_added: 0, partial: false, links: [] } }), false);
assert.equal(isJoined({}), false);
assert.equal(serviceCount(trace.spans), 2);
assert.equal(joinedSummary(trace), "Joined 2 spans from 2 services");

// A wakeup link is labelled and explained like the others.
assert.equal(CONFIDENCE_LABEL.wakeup, "woke the request's thread");
assert.equal(CONFIDENCE_LABEL.inferred, "only request in the pod");
assert.match(CONFIDENCE_HINT.inferred, /background task/);
assert.match(CONFIDENCE_HINT.wakeup, /I\/O thread/);

{
  const { normalizeTraceId } = await import("./observabilityStitch.ts");
  const full = "01bb1fe8aec860cc0fceaa8bf5c6332f";
  assert.equal(normalizeTraceId(full), full);
  assert.equal(normalizeTraceId("1bb1fe8aec860cc0fceaa8bf5c6332f"), full);
  assert.equal(normalizeTraceId("  01BB1FE8AEC860CC0FCEAA8BF5C6332F "), full);
  assert.equal(normalizeTraceId(`00-${full}-00f067aa0ba902b7-01`), full);
  assert.equal(normalizeTraceId("01bb1fe8-aec8-60cc-0fce-aa8bf5c6332f"), full);
  assert.equal(normalizeTraceId(`stitched:${full}`), full);
  assert.equal(normalizeTraceId("0fceaa8bf5c6332f"), "00000000000000000fceaa8bf5c6332f");
  assert.equal(normalizeTraceId("checkout"), null);
  assert.equal(normalizeTraceId("01bb1fe8 aec860cc 0fceaa8b f5c6332f"), full);
}
