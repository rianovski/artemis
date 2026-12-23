import assert from "node:assert/strict";
import test from "node:test";
import { FILL_MAX, FILL_MIN, rowsToFill } from "./fillRows.ts";

test("a list is as long as the facets beside it", () => {
  const n = rowsToFill(400, 3000, 120, 38);
  assert.equal(n, 65);
  assert.ok(400 + n * 38 + 120 <= 3000 && 400 + (n + 1) * 38 + 120 > 3000);
});

test("short facets keep a whole page, endless ones are bounded, an unmeasured row is the default", () => {
  assert.equal(rowsToFill(400, 600, 120, 38), FILL_MIN);
  assert.equal(rowsToFill(400, 90_000, 120, 38), FILL_MAX);
  assert.equal(rowsToFill(400, 3000, 120, 0), FILL_MIN);
});
