import assert from "node:assert/strict";
import { cpuShift, shiftTimes } from "./cpuShift.ts";

const line = (of: (i: number) => number, n = 60) => Array.from({ length: n }, (_, i) => ({ t: 1000 + i * 60, v: of(i) }));
const wave = (i: number) => 0.01 * Math.sin(i);

const step = cpuShift(line((i) => (i < 35 ? 0.1 : 0.2) + wave(i)))!;
assert.equal(step.at, 1000 + 35 * 60);
assert.equal(shiftTimes(step), "2.0×");
assert.equal(cpuShift(line((i) => 0.3 + wave(i))), null, "a steady line");
assert.equal(cpuShift(line((i) => 0.3 + 0.15 * Math.sin(i / 5))), null, "waves are not a step");
assert.equal(cpuShift(line((i) => 0.3 + (i % 20 === 7 ? 1 : 0))), null, "short peaks are not a step");
assert.equal(cpuShift(line((i) => (i < 35 ? 0.001 : 0.004))), null, "too little CPU to matter");
assert.equal(cpuShift(line((i) => (i < 58 ? 0.1 : 0.5))), null, "two points at the end may be a peak");
assert.equal(shiftTimes(cpuShift(line((i) => (i < 30 ? 0.4 : 0.1)))!), "−75%");
assert.equal(shiftTimes(cpuShift(line((i) => (i < 30 ? 0 : 0.5)))!), "from nothing");
assert.equal(cpuShift([]), null);
