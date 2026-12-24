import assert from "node:assert/strict";
import { treemap, withRest } from "./treemap.ts";

const items = [6, 6, 4, 3, 2, 2, 1, 0].map((value, i) => ({ key: `m${i}`, value }));
const rects = treemap(items, 600, 400);
assert.equal(rects.length, 7, "an item without a value has no tile");
for (const r of rects) {
  assert.ok(Math.abs(r.w * r.h - (r.item.value / 24) * 240000) < 1e-6, `${r.item.key} has its share of the area`);
  assert.ok(r.x >= -1e-6 && r.y >= -1e-6 && r.x + r.w <= 600 + 1e-6 && r.y + r.h <= 400 + 1e-6, `${r.item.key} stays inside`);
  assert.ok(Math.max(r.w / r.h, r.h / r.w) < 4, `${r.item.key} is no sliver`);
}
for (const a of rects) for (const b of rects) if (a !== b)
  assert.ok(a.x + a.w <= b.x + 1e-6 || b.x + b.w <= a.x + 1e-6 || a.y + a.h <= b.y + 1e-6 || b.y + b.h <= a.y + 1e-6, "tiles do not overlap");
assert.deepEqual(treemap([], 10, 10), []);
assert.deepEqual(treemap([{ key: "a", value: 5 }], 10, 20, 3, 4).map(({ x, y, w, h }) => [x, y, w, h]), [[3, 4, 10, 20]]);

const cut = withRest(items, 4, (left, value) => ({ key: `${left.length} more`, value }));
assert.deepEqual(cut.map((i) => [i.key, i.value]), [["m0", 6], ["m1", 6], ["m2", 4], ["4 more", 8]]);
assert.equal(withRest(items.slice(0, 3), 4, (left, value) => ({ key: "", value })).length, 3);
