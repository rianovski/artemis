import assert from "node:assert/strict";
import { queueOutlook } from "./queueOutlook.ts";

assert.equal(queueOutlook(null, 1, 1), null);
assert.equal(queueOutlook(100, null, 1), null, "a missing rate is not zero");
assert.equal(queueOutlook(0, 0, 0)?.trend, "clear");
assert.deepEqual(queueOutlook(500, 10, 0), { trend: "stopped", wait: null, perMinute: 600, clearIn: null });
assert.equal(queueOutlook(120, 64, 63)?.trend, "clear", "under five seconds of messages");
const growing = queueOutlook(4800, 64, 48)!;
assert.deepEqual([growing.trend, growing.wait, growing.perMinute], ["growing", 100, 960]);
const draining = queueOutlook(1200, 10, 20)!;
assert.deepEqual([draining.trend, draining.wait, draining.clearIn], ["draining", 60, 120]);
assert.equal(queueOutlook(1200, 20, 19.5)?.trend, "steady");
