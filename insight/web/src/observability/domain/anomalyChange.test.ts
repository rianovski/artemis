import assert from "node:assert/strict";
import type { ObsAnomaly, ObsVersion } from "../api/observability.ts";
import { byService, lastRelease, withChange } from "./anomalyChange.ts";
import { explainAnomaly } from "./observabilityExplain.ts";

const NOW = Date.parse("2026-12-24T12:00:00Z");
const v = (service: string, version: string, minutesAgo: number, deployed = true): ObsVersion =>
  ({ service, version, first_seen: new Date(NOW - minutesAgo * 60_000).toISOString(), last_seen: "", deployed, requests: 1, error_pct: 0, p95_ms: 1 });
const a = (service: string, signal: string, z: number): ObsAnomaly => ({ service, signal, z, current: 2, baseline: 1, change_pct: 100, last_week: null });

const versions = [v("pay", "1", 9000, false), v("pay", "2", 300), v("pay", "3", 30), v("cart", "7", 400)];
assert.equal(lastRelease("pay", versions, NOW)?.version, "3");
assert.equal(lastRelease("cart", versions, NOW), null, "older than six hours");

const all = [a("cart", "errors", 4), a("pay", "latency", 5), a("pay", "errors", -7)];
assert.deepEqual(byService(all).map((l) => l.map((x) => `${x.service}/${x.signal}`)), [["pay/errors", "pay/latency"], ["cart/errors"]]);

const pay = withChange(explainAnomaly(all[2]!), "pay", versions, all, NOW)!;
assert.deepEqual(pay.causes.slice(0, 2), ["3 started serving 30 min ago.", "cart is off its pattern too: one may be failing because of the other."]);
assert.ok(!pay.causes.some((c) => c.startsWith("A new version")), "said once");
const alone = explainAnomaly(a("cart", "errors", 4))!;
assert.deepEqual(withChange(alone, "cart", versions, [a("cart", "errors", 4)], NOW), alone, "nothing known, nothing added");
