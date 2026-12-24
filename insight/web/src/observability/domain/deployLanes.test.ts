import assert from "node:assert/strict";
import type { ObsVersion } from "../api/observability.ts";
import { deployLanes, deployVerdict, isSteady } from "./deployLanes.ts";

const from = Date.parse("2026-11-13T00:00:00Z"), to = Date.parse("2026-11-13T10:00:00Z");
const v = (service: string, version: string, first: string, last: string, error: number | null, p95: number | null, deployed = true): ObsVersion =>
  ({ service, version, first_seen: `2026-11-13T${first}:00Z`, last_seen: `2026-11-13T${last}:00Z`, deployed, requests: 10, error_pct: error, p95_ms: p95 });

const lanes = deployLanes([
  v("api", "1.0", "00:00", "05:00", 0.5, 200, false), v("api", "1.1", "05:00", "10:00", 2.0, 210),
  v("web", "a", "01:00", "08:00", 0, 100, false), v("web", "b", "08:00", "10:00", 0, 120),
], from, to);

assert.deepEqual(lanes.map((l) => l.service), ["api", "web"], "the lane that got worse first");
assert.deepEqual(lanes[0].versions.map((s) => s.version), ["1.1", "1.0"], "newest version first");
assert.equal(lanes[0].versions[0].errorDelta, 1.5);
assert.equal(lanes[0].versions[0].regressed, true, "errors up 1.5 points");
assert.equal(lanes[0].versions[1].errorDelta, null, "the oldest has nothing to compare with");
assert.equal(lanes[0].versions[1].from, 0, "a version from before the range starts at its left edge");
assert.equal(lanes[0].versions[0].from, 50);
assert.equal(lanes[0].versions[0].to, 100);
assert.equal(lanes[1].versions[0].regressed, false, "p95 up 20% is within bounds");

assert.deepEqual(deployVerdict(lanes[0]), { version: "1.1", before: "1.0", worse: true, errors: [0.5, 2], p95: [200, 210] });
assert.equal(deployVerdict(lanes[1])?.worse, false);
const one = deployLanes([v("old", "1", "00:00", "10:00", 1, 10, false), v("new", "1", "03:00", "10:00", 1, 10)], from, to);
assert.deepEqual(one.map((l) => [l.service, isSteady(l), deployVerdict(l)]), [["new", false, null], ["old", true, null]], "a first deploy is a change with nothing to compare");

// Versions running before the range: first seen is the range start for all, give or take a scrape.
const quiet = (service: string, version: string, sec: string, extra: Partial<ObsVersion> = {}): ObsVersion =>
  ({ service, version, first_seen: `2026-11-13T00:00:${sec}Z`, last_seen: "2026-11-13T10:00:00Z", deployed: false, requests: null, error_pct: null, p95_ms: null, ...extra });
const held = deployLanes([
  quiet("fe", "1623244", "04"), quiet("fe", "1613561", "01"),
  quiet("be", "1615840", "01"), quiet("be", "1623245", "04"),
  quiet("gw", "2.6.2", "09", { requests: 344 }),
  quiet("pod", "9", "01"), quiet("pod", "1", "04", { pods: 1 }),
], from, to);
assert.deepEqual(held.find((l) => l.service === "fe")!.versions.map((s) => s.version), ["1623244", "1613561"], "the higher build first");
assert.deepEqual(held.find((l) => l.service === "be")!.versions.map((s) => s.version), ["1623245", "1615840"], "seconds of scrape time do not decide");
assert.deepEqual(held.find((l) => l.service === "pod")!.versions.map((s) => s.version), ["1", "9"], "the one with pods is current");
assert.equal(held[0].service, "gw", "with no deploy, the busiest lane first");

{
  // Two versions already running (no deploy in range) are not "worse after a deploy".
  const { deployLanes: lanesOf } = await import("./deployLanes.ts");
  const base = { service: "svc", first_seen: "2026-11-18T00:00:00Z", last_seen: "2026-11-18T01:00:00Z", requests: 10, source: "span" };
  const lanes = lanesOf([{ ...base, version: "1", error_pct: 0, p95_ms: 100, deployed: false }, { ...base, version: "2", error_pct: 5, p95_ms: 300, deployed: false }] as never, 0, Date.parse("2026-11-18T02:00:00Z"));
  assert.equal(lanes[0].regressed, false);
}
