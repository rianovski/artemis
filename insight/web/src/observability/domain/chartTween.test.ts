import assert from "node:assert/strict";
import test from "node:test";
import { blendRows, canTween, easeOut, type TweenRow } from "./chartTween.ts";

const from: TweenRow[] = [{ t: 0, a: 10 }, { t: 15, a: 20, band: [0, 4] }, { t: 30, a: 30, band: [2, 6] }];
const to: TweenRow[] = [{ t: 15, a: 40, band: [2, 8] }, { t: 30, a: 50, band: [4, 10] }, { t: 45, a: 70, band: [6, 12] }];

test("a refresh that moved on eases; a new range or first answer does not", () => {
  assert.equal(canTween(from, to), true);
  assert.equal(canTween([], to), false);
  assert.equal(canTween(from, [{ t: 100, a: 1 }, { t: 200, a: 2 }]), false);
  assert.equal(canTween(from, from), false);
});

test("halfway, shared times are halfway and a new time grows from the old end", () => {
  const mid = blendRows(from, to, 0.5);
  assert.deepEqual(mid.map((row) => row.t), [15, 30, 37.5]);
  assert.equal(mid[0].a, 30);
  assert.equal(mid[1].a, 40);
  assert.deepEqual(mid[1].band, [3, 8]);
  // The new point starts at the line's last value, 30, on its way to 70.
  assert.equal(mid[2].a, 50);
  assert.deepEqual(mid[2].band, [4, 9]);
});

test("the ends are the answers themselves", () => {
  assert.equal(blendRows(from, to, 1), to);
  const start = blendRows(from, to, 0);
  assert.deepEqual(start.map((row) => row.a), [20, 30, 30]);
  assert.deepEqual(start.map((row) => row.t), [15, 30, 30]);
});

test("a gap stays a gap and a value without a past snaps", () => {
  const mid = blendRows([{ t: 0, a: 1 }, { t: 15, a: null }], [{ t: 0, a: 3 }, { t: 15, a: 5, b: 9 }], 0.5);
  assert.equal(mid[0].a, 2);
  assert.equal(mid[1].a, 5);
  assert.equal(mid[1].b, 9);
});

test("ease-out runs from 0 to 1", () => {
  assert.equal(easeOut(0), 0);
  assert.equal(easeOut(1), 1);
  assert.ok(easeOut(0.5) > 0.5);
});
