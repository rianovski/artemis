import assert from "node:assert/strict";
import { durationScale, inBox, slowest, standouts, type ScatterTrace } from "./traceScatter.ts";

const trace = (i: number, ms: number, name: string, errors = 0, slowIn = "db"): ScatterTrace => ({ trace_id: String(i), start: new Date(1000 * i).toISOString(), duration_ms: ms, errors, root_service: "gw", root_name: name, services: [{ service: "gw", self_ms: 1 }, { service: slowIn, self_ms: ms - 1 }] });

const scale = durationScale([3, 40, 1500]);
assert.deepEqual([scale.min, scale.max, scale.ticks], [2, 2000, [10, 100, 1000]]);
assert.equal(scale.at(2), 0);
assert.equal(scale.at(2000), 1);
assert.ok(Math.abs(scale.ms(scale.at(77)) - 77) < 1e-6);
const narrow = durationScale([90, 110]);
assert.ok(narrow.min < 90 && narrow.max > 110 && narrow.max / narrow.min >= 10);
assert.ok(durationScale([]).max > durationScale([]).min);

assert.equal(inBox(trace(5, 100, "GET /"), { from: 4000, to: 6000, min: 50, max: 200 }), true);
assert.equal(inBox(trace(5, 300, "GET /"), { from: 4000, to: 6000, min: 50, max: 200 }), false);

const slow = Array.from({ length: 6 }, (_, i) => trace(i, 1500, i ? "POST /charge" : "GET /", i ? 1 : 0, "payments"));
const fast = Array.from({ length: 30 }, (_, i) => trace(i + 10, 50, i % 10 ? "GET /" : "POST /charge"));
const all = [...slow, ...fast];
assert.equal(slowest(all).length, 5);
assert.deepEqual(slowest(all.slice(0, 10)), [], "too few");
assert.deepEqual(standouts(slow, fast).map((s) => [s.label, s.value, s.inside, s.of, s.outside, s.ofRest]), [["most time in", "payments", 6, 6, 0, 30], ["status", "error", 5, 6, 0, 30], ["resource", "POST /charge", 5, 6, 3, 30]]);
assert.deepEqual(standouts(fast.slice(0, 15), fast.slice(15)), [], "nothing sets them apart");
assert.deepEqual(standouts(slow.slice(0, 2), fast), []);
const unread = fast.map((t) => ({ ...t, services: undefined }));
assert.ok(!standouts(slow, unread).some((s) => s.label === "most time in"), "the others' breakdown was not read");
