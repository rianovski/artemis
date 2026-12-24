import assert from "node:assert/strict";
import type { ObsSloBudget } from "../api/observability.ts";
import { budgetBurn, budgetSentence } from "./sloBudget.ts";

const data = (bad: number[], slow = bad.map(() => 0)): ObsSloBudget => ({
  service: "shop", step_seconds: 100, target: { service: "shop", availability_target: 0.99, latency_target: 0.9, latency_threshold_ms: 500, window_days: 7, custom: false },
  steps: bad.map((b, i) => ({ t: (i + 1) * 100, requests: 1000, bad: b, slow: slow[i] })),
});
const say = (from: number, to: number) => `between ${from} and ${to}`;

// 10 steps of 1000 requests at 99%: 100 may fail.
const spike = budgetBurn(data([1, 1, 1, 60, 45, 1, 1, 0, 0, 0]), "availability");
assert.equal(spike.outAt, 500, "the budget ran out in the fifth step");
assert.ok(Math.abs(spike.spent - 1.1) < 1e-9);
assert.ok(Math.abs(spike.steps[2].left - 0.97) < 1e-9);
assert.deepEqual([spike.event?.from, spike.event?.to, spike.event?.bad], [300, 500, 105]);
assert.equal(budgetSentence(spike, say), "95% of what was spent went between 300 and 500.");

const steady = budgetBurn(data([5, 5, 5, 5, 5, 5, 5, 5, 5, 5]), "availability");
assert.equal(steady.outAt, null);
assert.match(budgetSentence(steady, say), /steady cause/);
assert.equal(budgetBurn(data([9, 9, 9, 9, 30, 9, 9, 9, 9, 9]), "availability").event?.from, 400, "one step stands out although most went elsewhere");
assert.equal(budgetSentence(budgetBurn(data([0, 0]), "availability"), say), "Nothing was spent in this window.");
assert.equal(budgetSentence(budgetBurn(data([]), "availability"), say), "No requests in this window.");
assert.ok(Math.abs(budgetBurn(data([0, 0], [100, 0]), "latency").steps[0].left - 0.5) < 1e-9);
