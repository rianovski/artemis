import assert from "node:assert/strict";
import { childCover, initiallyCollapsed, slowSpans, waterfallRows, zoomWindow } from "./waterfallTree.ts";

const s = (id: string, depth: number, duration_ms = 1, self_ms?: number) => ({ id, depth, duration_ms, self_ms });
// root
// ├ a
// │ ├ a1
// │ └ a2
// └ b
const spans = [s("root", 0, 100, 10), s("a", 1, 50, 5), s("a1", 2, 20, 20), s("a2", 2, 25, 25), s("b", 1, 40, 40)];

const all = waterfallRows(spans, new Set());
assert.deepEqual(all.map((r) => r.span.id), ["root", "a", "a1", "a2", "b"]);
assert.deepEqual(all.map((r) => r.children), [2, 2, 0, 0, 0]);
assert.deepEqual(all.map((r) => r.descendants), [4, 2, 0, 0, 0]);
assert.deepEqual(all.map((r) => r.last), [true, false, false, true, true]);
// a1 sits under a, which has a later sibling (b): its level-1 guide keeps going.
assert.deepEqual(all[2].guides, [false, true]);
assert.deepEqual(all[4].guides, [false]);

// Folding a hides its subtree only.
assert.deepEqual(waterfallRows(spans, new Set(["a"])).map((r) => r.span.id), ["root", "a", "b"]);

// A filter keeps the path down to a match.
assert.deepEqual(waterfallRows(spans, new Set(), (x) => x.id === "a2").map((r) => r.span.id), ["root", "a", "a2"]);
assert.deepEqual(waterfallRows(spans, new Set(), () => false), []);

// Orphan roots (parent outside the trace) are siblings at depth 0.
const roots = waterfallRows([s("r1", 0), s("c", 1), s("r2", 0)], new Set());
assert.deepEqual(roots.map((r) => r.last), [false, true, true]);

// Slow: own time in the top tenth and at least 1 ms.
assert.deepEqual([...slowSpans(spans)], ["b"]);
assert.equal(slowSpans([s("x", 0, 0.2, 0.2)]).size, 0);

assert.equal(initiallyCollapsed(spans).size, 0);
assert.deepEqual([...initiallyCollapsed(spans, 3)], []);
assert.deepEqual([...initiallyCollapsed([s("r", 0), s("a", 1), s("b", 2), s("c", 3)], 3)], ["b"]);

assert.deepEqual(zoomWindow(0.6, 0.2), { from: 0.2, to: 0.6 });
assert.equal(zoomWindow(0.5, 0.501), null);
assert.deepEqual(zoomWindow(-1, 2), { from: 0, to: 1 });

// Child cover: direct children only, merged, clipped to the parent.
{
  const t = (id: string, depth: number, start_ms: number, duration_ms: number) => ({ id, depth, start_ms, duration_ms });
  const cover = childCover([t("r", 0, 0, 100), t("a", 1, 10, 30), t("a1", 2, 12, 5), t("b", 1, 30, 20), t("c", 1, 90, 40)]);
  assert.deepEqual(cover.get("r"), [[10, 50], [90, 100]]);
  assert.deepEqual(cover.get("a"), [[12, 17]]);
  assert.equal(cover.get("b"), undefined);
}
