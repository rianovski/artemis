import assert from "node:assert/strict";
import { test } from "node:test";
import { layoutStack } from "./observabilityGraph.ts";

const options = { width: 320, columns: 3, boxHeight: 50, gap: 10, rowGap: 12, rankGap: 40 };
const edge = (from: string, to: string) => ({ from, to });

test("callers sit above what they call, and every box fits the width", () => {
  const s = layoutStack(["db", "web", "api", "a", "b", "c", "d"], [edge("web", "api"), edge("api", "a"), edge("api", "b"), edge("api", "c"), edge("api", "d"), edge("a", "db"), edge("web", "db")], options);
  const y = (id: string) => s.at.get(id)!.y;
  assert.ok(y("web") < y("api") && y("api") < y("a") && y("a") < y("db"));
  assert.equal(new Set(["a", "b", "c", "d"].map(y)).size, 2, "four boxes wrap into two rows");
  for (const p of s.at.values()) assert.ok(p.x >= 0 && p.x + s.boxWidth <= 320);
  const spots = [...s.at.values()].map((p) => `${p.x}:${p.y}`);
  assert.equal(new Set(spots).size, spots.length, "no two boxes share a spot");
  const route = s.routes.get("web\0db")!;
  assert.deepEqual([route[0].y, route.at(-1)!.y], [y("web") + 50, y("db")]);
});

test("calls in a circle and boxes without calls are drawn too", () => {
  const s = layoutStack(["a", "b", "alone"], [edge("a", "b"), edge("b", "a"), edge("a", "a"), edge("a", "gone")], options);
  assert.equal(s.at.size, 3);
  assert.equal(s.routes.size, 2);
  assert.ok(s.at.get("alone")!.y > s.at.get("b")!.y);
  assert.equal(s.height, 230);
});
