import assert from "node:assert/strict";
import test from "node:test";
import { flameLabelFit, flameRows } from "./flameLayout.ts";

const span = (id: string, parent_id: string, start_ms: number, duration_ms: number) => ({ id, parent_id, start_ms, duration_ms });

test("parallel siblings get their own rows instead of drawing over each other", () => {
  const { row, rows } = flameRows([
    span("root", "", 0, 400),
    span("a", "root", 10, 100),
    span("b", "root", 50, 100),  // overlaps a
    span("c", "root", 200, 50),  // after a, reuses its row
  ]);
  assert.equal(row.get("root"), 0);
  assert.equal(row.get("a"), 1);
  assert.equal(row.get("b"), 3); // row 2 stays empty: b is a's sibling, not its child
  assert.equal(row.get("c"), 1);
  assert.equal(rows, 4);
});

test("children sit below their parent, even when the parent was pushed down", () => {
  const { row } = flameRows([
    span("root", "", 0, 400),
    span("a", "root", 0, 300),
    span("b", "root", 100, 200),
    span("b1", "b", 120, 50),
  ]);
  assert.equal(row.get("b"), 3);
  assert.equal(row.get("b1"), 4);
});

test("touching spans share a row; orphans and cycles still get one", () => {
  const { row } = flameRows([
    span("root", "", 0, 100),
    span("a", "root", 0, 50),
    span("b", "root", 50, 50),
    span("orphan", "missing", 10, 5),
    span("x", "y", 0, 1),
    span("y", "x", 0, 1),
  ]);
  assert.equal(row.get("a"), row.get("b"));
  assert.ok(row.has("orphan") && row.has("x") && row.has("y"));
});

test("whatever sits directly under a bar is its own descendant (gateway fan-out)", () => {
  // root → web → three parallel calls, each with its own nested chain.
  const spans = [
    span("root", "", 0, 400), span("web", "root", 2, 396),
    span("a", "web", 10, 120), span("a1", "a", 12, 100), span("a2", "a1", 14, 80),
    span("b", "web", 20, 100), span("b1", "b", 22, 60),
    span("c", "web", 40, 200), span("c1", "c", 45, 150),
    span("d", "web", 300, 50), span("d1", "d", 305, 20),
  ];
  const { row } = flameRows(spans);
  const parent = new Map(spans.map((s) => [s.id, s.parent_id]));
  const isAncestor = (anc: string, id: string) => { for (let p = parent.get(id); p; p = parent.get(p)) if (p === anc) return true; return false; };
  for (const top of spans) for (const under of spans) {
    if ((row.get(under.id) ?? 0) !== (row.get(top.id) ?? 0) + 1) continue;
    const overlaps = under.start_ms < top.start_ms + top.duration_ms && under.start_ms + under.duration_ms > top.start_ms;
    if (overlaps) assert.ok(isAncestor(top.id, under.id), `${under.id} sits under ${top.id} but is not its descendant`);
  }
  assert.equal(row.get("d"), row.get("a")); // d runs after a's block, so it reuses a's row
});

test("labels only where they fit", () => {
  assert.equal(flameLabelFit(12), "none");
  assert.equal(flameLabelFit(60), "name");
  assert.equal(flameLabelFit(200), "full");
});
