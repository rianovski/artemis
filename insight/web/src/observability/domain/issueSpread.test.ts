import assert from "node:assert/strict";
import test from "node:test";
import { releaseBefore, spreadFinding, spreadGroups } from "./issueSpread.ts";

const v = (o: Record<string, number>) => Object.entries(o).map(([name, count]) => ({ name, count }));

test("a version with most errors and half the traffic stands out, before the pods that run it", () => {
  const errors = [{ key: "pod", values: v({ a: 50, b: 48, c: 2 }) }, { key: "version", values: v({ "2": 98, "1": 2 }) }];
  const traffic = { counted: 1000, breakdowns: [{ key: "version", values: v({ "2": 500, "1": 500 }) }, { key: "pod", values: v({ a: 250, b: 250, c: 500 }) }] };
  assert.deepEqual(spreadFinding(errors, 100, traffic), { kind: "stands-out", key: "version", name: "2", share: 0.98, traffic: 0.5 });
});

test("one bad pod is named when the version says nothing", () => {
  const errors = [{ key: "version", values: v({ "2": 100 }) }, { key: "pod", values: v({ a: 95, b: 5 }) }];
  const traffic = { counted: 300, breakdowns: [{ key: "version", values: v({ "2": 300 }) }, { key: "pod", values: v({ a: 100, b: 100, c: 100 }) }] };
  const f = spreadFinding(errors, 100, traffic);
  assert.equal(f?.kind === "stands-out" && f.name, "a");
});

test("errors that follow the traffic are even; without traffic, or with few errors, nothing is claimed", () => {
  const errors = [{ key: "pod", values: v({ a: 34, b: 33, c: 33 }) }];
  const traffic = { counted: 900, breakdowns: [{ key: "pod", values: v({ a: 300, b: 300, c: 300 }) }] };
  assert.deepEqual(spreadFinding(errors, 100, traffic), { kind: "even", keys: ["pod"] });
  assert.equal(spreadFinding(errors, 100, null), null);
  assert.equal(spreadFinding([{ key: "pod", values: v({ a: 5 }) }], 5, traffic), null);
  assert.equal(spreadFinding([{ key: "version", values: v({ "2": 100 }) }], 100, { counted: 900, breakdowns: [{ key: "version", values: v({ "2": 900 }) }] }), null);
});

test("shares are of everything counted, not of the values listed", () => {
  const [g] = spreadGroups([{ key: "pod", values: v({ a: 50 }) }], 200, { counted: 1000, breakdowns: [{ key: "pod", values: v({ b: 10 }) }] });
  assert.deepEqual(g.rows, [{ name: "a", count: 50, share: 0.25, traffic: null }]);
});

test("an issue belongs to the release it first showed up after", () => {
  const versions = [{ service: "pay", version: "2", first_seen: "2026-01-01T10:00:00Z", deployed: true }, { service: "pay", version: "1", first_seen: "2025-12-01T10:00:00Z", deployed: false }];
  assert.equal(releaseBefore("pay", "2026-01-01T10:05:00Z", false, versions)?.minutes, 5);
  assert.equal(releaseBefore("pay", "2026-01-01T11:05:00Z", false, versions), null);
  assert.equal(releaseBefore("pay", "2026-01-01T10:05:00Z", true, versions), null);
  assert.equal(releaseBefore("cart", "2026-01-01T10:05:00Z", false, versions), null);
});
