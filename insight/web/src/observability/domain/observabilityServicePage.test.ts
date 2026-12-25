import assert from "node:assert/strict";
import type { ObsDependency, ObsEndpoint, ObsFinding } from "../api/observability.ts";
import { ALONE_NOTE, ownerName, serviceKindLabel, allCapturedAlone, capturedAlone, opensFullPage, serviceHealth, rangeNumbers, topEndpointsByTime, topFindings, topPeers } from "./observabilityServicePage.ts";

const finding = (id: string, severity: ObsFinding["severity"]): ObsFinding => ({ id, severity, kind: "x", title: id, detail: "", evidence: "", target: { type: "service" } });

// The pill follows the worst finding; notes alone are healthy.
assert.equal(serviceHealth([finding("a", "info"), finding("b", "critical")], 1, 0).label, "Critical");
assert.equal(serviceHealth([finding("a", "info"), finding("b", "warning")], 1, 0).label, "Warning");
assert.equal(serviceHealth([finding("a", "info")], 1, 0).label, "Healthy");
assert.equal(serviceHealth([], 0.4, 0).label, "Healthy");
assert.equal(serviceHealth([], 0, 0).label, "No traffic");
assert.equal(serviceHealth([], null, null).label, "No traffic");
// No change found, but it keeps failing: never healthy beside an amber error rate.
assert.equal(serviceHealth([], 1, 2.4).label, "Warning");
assert.equal(serviceHealth([], 1, 8).label, "Critical");
// Without findings the error rate stands in; loading is not a verdict.
assert.equal(serviceHealth(null, 1, 7).label, "Critical");
assert.equal(serviceHealth(null, 1, 2).label, "Warning");
assert.equal(serviceHealth(null, 1, 0.2).label, "Healthy");
assert.equal(serviceHealth(null, 1, 7, true).label, "Checking");
assert.equal(serviceHealth(null, 1, 7, true).tone, "idle");

// The two most urgent findings, stable inside a severity.
const found = [finding("n1", "info"), finding("w1", "warning"), finding("c1", "critical"), finding("w2", "warning")];
assert.deepEqual(topFindings(found, 2).map((f) => f.id), ["c1", "w1"]);
assert.deepEqual(topFindings(null, 2), []);
assert.deepEqual(topFindings(found, 9).map((f) => f.id), ["c1", "w1", "w2", "n1"]);

// Endpoints by total time; those without a figure come last; five at most.
const ep = (name: string, total_s: number | null | undefined, rps: number): ObsEndpoint => ({ name, total_s, rps } as unknown as ObsEndpoint);
assert.deepEqual(topEndpointsByTime([ep("a", 1, 9), ep("b", 50, 1), ep("c", undefined, 99), ep("d", 50, 5)], 3).map((e) => e.name), ["d", "b", "a"]);
assert.equal(topEndpointsByTime(Array.from({ length: 9 }, (_, i) => ep(`e${i}`, i, 1)), 5).length, 5);

// Peers by traffic.
const peer = (service: string, rps: number | null): ObsDependency => ({ service, rps } as unknown as ObsDependency);
assert.deepEqual(topPeers([peer("x", 1), peer("y", 5), peer("z", null), peer("w", 3)], 3).map((p) => p.service), ["y", "w", "x"]);

// Modified and middle clicks skip the preview.
assert.equal(opensFullPage({ ctrlKey: false, metaKey: false, shiftKey: false, button: 0 }), false);
assert.equal(opensFullPage({ ctrlKey: true, metaKey: false, shiftKey: false, button: 0 }), true);
assert.equal(opensFullPage({ ctrlKey: false, metaKey: true, shiftKey: false }), true);
assert.equal(opensFullPage({ ctrlKey: false, metaKey: false, shiftKey: false, button: 1 }), true);

// One agent span is "alone"; an application's own SDK, or many spans, is not.
assert.equal(capturedAlone([{ resource: { "telemetry.sdk.name": "artemis-sensor" } }]), true);
assert.equal(capturedAlone([{}]), true);
assert.equal(capturedAlone([{ resource: { "telemetry.sdk.name": "opentelemetry" } }]), false);
assert.equal(capturedAlone([{}, {}]), false);
assert.equal(capturedAlone([]), false);
assert.equal(allCapturedAlone([1, 1, 1]), true);
assert.equal(allCapturedAlone([1, 2]), false);
assert.equal(allCapturedAlone([1, undefined]), false);
assert.equal(allCapturedAlone([]), false);
assert.ok(ALONE_NOTE.startsWith("This request was captured on its own."));

assert.equal(serviceKindLabel("job"), "CronJob");
assert.equal(serviceKindLabel("platform"), "Platform");
assert.equal(serviceKindLabel("application"), "Application");
assert.equal(serviceKindLabel(undefined), "Application");
assert.equal(ownerName("t1", new Map([["t1", "Lab"]])), "Lab");
assert.equal(ownerName("t9", new Map()), "t9");
assert.equal(ownerName(undefined, new Map()), "");

// A quiet service: no request in the current window, a few earlier in the range.
{
  const ep = (requests: number, errors: number, p95: number | null): ObsEndpoint => ({ name: "GET /x", rps: null, error_pct: null, p95_ms: null, requests, errors, range_p95_ms: p95 });
  const got = rangeNumbers([ep(3, 1, 69), ep(1, 0, 240)], "1h");
  assert.ok(got);
  assert.equal(got.rps, 4 / 3600);
  assert.equal(got.error_pct, 25);
  assert.equal(got.p95_ms, 240);
  assert.equal(rangeNumbers([ep(0, 0, null)], "1h"), null);
  assert.equal(rangeNumbers([ep(2, 0, null)], "custom"), null);
}
