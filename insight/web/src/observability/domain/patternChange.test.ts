import assert from "node:assert/strict";
import type { ObsLogPattern } from "../api/observability.ts";
import { changedPatterns, patternChange, patternChanges } from "./patternChange.ts";

const line = (of: (i: number) => number) => Array.from({ length: 24 }, (_, i) => of(i));
const at = (timeline: number[]) => patternChange(timeline, 0, 2400);

assert.deepEqual(at(line((i) => (i < 16 ? 0 : 40 + (i % 3)))), { kind: "new", at: 1600, times: 0 });
assert.deepEqual(at(line((i) => (i < 16 ? 30 + (i % 3) : 0))), { kind: "stopped", at: 1600, times: 0 });
const more = at(line((i) => (i < 12 ? 10 : 40)))!;
assert.deepEqual([more.kind, more.at, more.times], ["more", 1200, 4]);
assert.equal(at(line(() => 20)), null, "steady");
assert.equal(at(line((i) => (i < 12 ? 20 : 30))), null, "half as many again is traffic");
assert.equal(at(line((i) => (i < 12 ? 40 : 10))), null, "less of it is not an event");
assert.equal(at(line((i) => (i === 5 ? 200 : 1))), null, "one burst");
assert.equal(at(line((i) => (i === 20 ? 3 : 0))), null, "too few lines");
assert.equal(patternChange(undefined, 0, 1), null);

const pattern = (name: string, level: string, timeline: number[]): ObsLogPattern => ({ pattern: name, level, count: timeline.reduce((a, b) => a + b, 0), services: [], sample: "", last_seen: "", timeline });
const patterns = [pattern("busy", "info", line((i) => (i < 16 ? 0 : 900))), pattern("steady", "error", line(() => 9)), pattern("grew", "error", line((i) => (i < 12 ? 10 : 40))), pattern("began", "error", line((i) => (i < 16 ? 0 : 40)))];
const changes = patternChanges({ range: "1h", lines: 1, truncated: false, patterns, covered_from: "1970-01-01T00:00:00Z", generated_at: "1970-01-01T00:40:00Z" });
assert.equal(changes.get("began")!.at, 1600);
assert.deepEqual(changedPatterns(patterns, changes).map((c) => c.pattern.pattern), ["began", "grew", "busy"]);
