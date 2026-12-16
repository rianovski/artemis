import assert from "node:assert/strict";
import { test } from "node:test";
import { blankCheck, checkConditions, failureLines, probeRowKey, siteSummary, sourceLabel, checkOutages, durationStats, recentOutages, probePoints, uptimeSegments, uptimeSummary } from "./observabilitySynthetics.ts";

const at = (pdc: boolean, drc: boolean) => ({ locations: [{ location: "pdc", up: pdc, duration_ms: 1 }, { location: "drc", up: drc, duration_ms: null }] });

test("says where a check is down", () => {
  assert.equal(siteSummary(at(false, true)), "down from PDC only");
  assert.equal(siteSummary(at(false, false)), "down everywhere");
  assert.equal(siteSummary(at(true, true)), "");
  assert.equal(siteSummary({ locations: [{ location: "pdc", up: false, duration_ms: null }] }), "");
  assert.equal(siteSummary({ locations: [] }), "");
});

test("names the failed condition per site", () => {
  assert.deepEqual(failureLines([
    { location: "pdc", conditions: ["[STATUS] (503) < 400"], errors: [], at: "" },
    { conditions: [], errors: ["dial tcp: connection refused"], at: "" },
    { location: "drc", conditions: [], errors: [], at: "" },
  ]), ["PDC: [STATUS] (503) < 400", "dial tcp: connection refused", "DRC: failed"]);
});

test("shows the conditions a check will run", () => {
  const check = blankCheck("demo-shop-dev", "demo-shop-dev");
  assert.deepEqual(checkConditions({ ...check, url: "https://sit.shop.example.com" }), ["[STATUS] < 400", "[RESPONSE_TIME] < 5000", "[CERTIFICATE_EXPIRATION] > 168h"]);
  assert.deepEqual(checkConditions({ ...check, url: "http://app.example.com", status_below: 0 }), ["[RESPONSE_TIME] < 5000"]);
});

test("badges and keys rows by who runs them", () => {
  assert.equal(sourceLabel({ source: "external", source_name: "lab" }), "External Gatus · lab");
  assert.equal(sourceLabel({ source: "gatus" }), "Managed");
  assert.notEqual(probeRowKey({ source: "external", source_name: "a", name: "x" }), probeRowKey({ source: "gatus", name: "x" }));
});

test("finds failed stretches, newest first, open while still failing", () => {
  const p = (t: number, v: number) => ({ t, v });
  const list = checkOutages([p(1, 100), p(2, 50), p(3, 0), p(4, 100), p(5, 100), p(6, 0)]);
  assert.deepEqual(list, [{ start: 6, end: null, lowest: 0, points: 1 }, { start: 2, end: 4, lowest: 0, points: 2 }]);
  assert.deepEqual(checkOutages([p(1, 100), p(2, 100)]), []);
});

test("duration percentiles", () => {
  assert.deepEqual(durationStats([]), { p50: null, p95: null, max: null });
  const s = durationStats(Array.from({ length: 100 }, (_, i) => ({ v: i + 1 })));
  assert.deepEqual(s, { p50: 51, p95: 96, max: 100 });
});

test("external checks draw from their last runs", () => {
  const series = [{ name: "web", points: [{ t: 1, v: 100 }] }];
  assert.deepEqual(probePoints({ name: "web", source: "gatus" }, series, []), { success: [{ t: 1, v: 100 }], duration: [], runs: null });
  const ext = probePoints({ name: "web", source: "external", history: [{ at: "2026-11-16T11:00:00Z", ok: true, duration_ms: 45 }, { at: "2026-11-16T11:01:00Z", ok: false, duration_ms: 900 }] }, series, []);
  assert.equal(ext.runs, 2);
  assert.deepEqual(ext.success.map((p) => p.v), [100, 0]);
  assert.deepEqual(ext.duration.map((p) => p.v), [45, 900]);
});

test("uptime bar segments keep their span and worst point", () => {
  const pts = Array.from({ length: 48 }, (_, i) => ({ t: i * 60, v: i === 5 ? 50 : i === 30 ? 0 : 100 }));
  const seg = uptimeSegments(pts);
  assert.equal(seg.length, 24);
  assert.deepEqual(seg[2], { from: 240, to: 300, worst: 50, state: "warn" });
  assert.equal(seg[15].state, "bad");
  assert.equal(uptimeSummary(seg), "2 of 24 periods had failures");
  assert.equal(uptimeSummary(uptimeSegments(pts.slice(0, 4))), "Passed in all 4 periods");
  assert.equal(uptimeSummary([]), "No results");
});

{
  const pt = (t: number, v: number) => ({ t, v });
  const success = [
    { name: "a", points: [pt(1, 100), pt(2, 0), pt(3, 100), pt(4, 100)] },
    { name: "b", points: [pt(1, 100), pt(2, 100), pt(3, 50), pt(4, 0)] },
    { name: "c", points: [pt(1, 100), pt(2, 100)] },
  ];
  const probes = ["a", "b", "c"].map((name) => ({ name, source: "agent" as const }));
  const log = recentOutages(probes, success, []);
  assert.deepEqual(log.map((o) => [o.name, o.outage.start, o.outage.end]), [["b", 3, null], ["a", 2, 3]], "still failing first");
  assert.equal(recentOutages(probes, success, [], 1).length, 1);
}

{
  const pt = (t: number, v: number) => ({ t, v });
  const tail = [pt(0, 100), pt(3600, 100), pt(7200, 80)];
  assert.equal(checkOutages(tail)[0].end, null, "no status: still failing");
  assert.equal(checkOutages(tail, false)[0].end, null, "down now: still failing");
  assert.equal(checkOutages(tail, true)[0].end, 10800, "up now: ended with the last bucket");
}
