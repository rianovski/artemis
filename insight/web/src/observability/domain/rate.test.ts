import assert from "node:assert/strict";
import test from "node:test";
import { rate } from "./rate.ts";

test("a rate shows the digits its size deserves", () => {
  assert.deepEqual([1850, 340.4, 64, 12.34, 2.1, 0.5, 0.0344, 0.0002, 0, null].map(rate), ["1,850", "340", "64", "12.3", "2.1", "0.5", "0.034", "< 0.001", "0", "-"]);
});
