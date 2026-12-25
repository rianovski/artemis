import assert from "node:assert/strict";
import test from "node:test";
import { hostUse } from "./hostUse.ts";

test("pods add up per workload, and the rest of the machine is other work and free room", () => {
  const u = hostUse([{ workload: "a", value: 1 }, { workload: "b", value: 3 }, { workload: "a", value: 1 }, { workload: "c", value: null }], 6, 8)!;
  assert.deepEqual(u.parts, [{ name: "b", value: 3, pods: 1 }, { name: "a", value: 2, pods: 2 }]);
  assert.deepEqual([u.more, u.other, u.free], [0, 1, 2]);
});
test("the smallest workloads are one part, and pods measured above the machine's own number do not go below free 0", () => {
  const u = hostUse(["a", "b", "c"].map((workload, i) => ({ workload, value: 3 - i })), 5, 6, 1)!;
  assert.deepEqual([u.parts.length, u.more, u.other, u.free], [1, 3, 0, 0]);
  assert.equal(hostUse([], null, 8), null);
  assert.equal(hostUse([], 1, 0), null);
});
