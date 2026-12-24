import assert from "node:assert/strict";
import { monitorLanes, troubleShare } from "./monitorHistory.ts";
import type { ObsMonitor, ObsMonitorEvent, ObsMonitorStatus } from "../api/observability.ts";

const at = (t: number) => new Date(t * 1000).toISOString();
const monitor = (id: number, groups: Array<[string, ObsMonitorStatus, number]>, enabled = true): ObsMonitor => ({
  id, name: `m${id}`, template: "error_rate", service: "", pattern: "", warn: 1, critical: 2, for_minutes: 5, enabled, created_by: "", updated_by: "", updated_at: at(0),
  evaluated_at: at(1000), evaluation_failed: false, status: "ok", groups: groups.map(([group, status, since]) => ({ group, status, value: 1, since: at(since) })),
});
const change = (monitor_id: number, group: string, from: ObsMonitorStatus, to: ObsMonitorStatus, t: number): ObsMonitorEvent => ({ monitor_id, monitor: "", group, from, to, value: 1, at: at(t) });

// Newest first, as the server sends them; two groups at once show the worst.
const events = [change(1, "a", "critical", "ok", 800), change(1, "b", "ok", "warn", 600), change(1, "a", "ok", "critical", 400)];
const [lane] = monitorLanes([monitor(1, [["a", "ok", 800], ["b", "warn", 600]])], events, 0, 1000);
assert.deepEqual(lane.spans, [{ from: 0, to: 400, status: "ok" }, { from: 400, to: 800, status: "critical" }, { from: 800, to: 1000, status: "warn" }]);
assert.equal(lane.changes, 3);
assert.equal(troubleShare(lane), 0.6);

// A group without a change is known only since its status began; a monitor that is off has no lane.
const lanes = monitorLanes([monitor(2, [["x", "ok", 700]]), monitor(3, [["x", "ok", 0]], false), monitor(4, [])], [], 0, 1000);
assert.deepEqual(lanes.map((l) => [l.id, l.spans]), [[2, [{ from: 700, to: 1000, status: "ok" }]], [4, []]]);
assert.equal(troubleShare(lanes[1]), null);

// A pod that was critical and then deleted does not keep the lane red.
assert.deepEqual(monitorLanes([monitor(1, [["a", "ok", 0]])], [change(1, "gone", "ok", "critical", 300)], 0, 1000)[0].spans, [{ from: 0, to: 1000, status: "ok" }]);

// A change before the window sets how it starts.
assert.deepEqual(monitorLanes([monitor(1, [["a", "warn", 100]])], [change(1, "a", "ok", "warn", 100)], 500, 1000)[0].spans, [{ from: 500, to: 1000, status: "warn" }]);

console.log("Monitor history test: PASS");
