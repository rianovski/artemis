import assert from "node:assert/strict";
import test from "node:test";
import { DEFAULT_EXPECTED_MS, LoadProgress, pieceShare } from "./loadProgress.ts";

function memoryStorage() {
  const data = new Map<string, string>();
  return { getItem: (k: string) => data.get(k) ?? null, setItem: (k: string, v: string) => { data.set(k, v); }, data };
}

test("a wave moves as each section lands, and reaches 100 only when all have", () => {
  let now = 0;
  const p = new LoadProgress({ now: () => now });
  const a = p.begin("logs"), b = p.begin("facets"), c = p.begin("chart");
  assert.equal(p.snapshot().percent, 0);
  now = 500;
  const early = p.snapshot().percent;
  assert.ok(early > 0 && early < 50, `time alone moves the bar a little: ${early}`);
  p.end(a);
  const one = p.snapshot();
  assert.equal(one.done, 1);
  assert.ok(one.percent > early && one.percent < 100);
  p.end(b);
  assert.ok(p.snapshot().percent > one.percent);
  now = 60_000;
  assert.ok(p.snapshot().percent < 100, "a section still loading never shows the wave complete");
  p.end(c);
  assert.deepEqual({ ...p.snapshot(), startedAt: 0 }, { active: true, percent: 100, done: 3, total: 3, startedAt: 0 });
});

test("a section joining the wave does not move the bar back", () => {
  let now = 0;
  const p = new LoadProgress({ now: () => now });
  const a = p.begin("a");
  now = 1000;
  p.end(a);
  p.begin("b");
  const before = p.snapshot().percent;
  p.begin("c");
  p.begin("d");
  assert.ok(p.snapshot().percent >= before);
});

test("a new wave starts once the last one finished", () => {
  let now = 0;
  const p = new LoadProgress({ now: () => now });
  p.end(p.begin("a"));
  assert.equal(p.snapshot().percent, 100);
  now = 10;
  p.begin("b");
  const snap = p.snapshot();
  assert.equal(snap.total, 1);
  assert.equal(snap.percent, 0);
  assert.equal(snap.startedAt, 10);
});

test("each section learns how long it takes, kept in the browser", () => {
  let now = 0;
  const storage = memoryStorage();
  const p = new LoadProgress({ now: () => now, storage });
  assert.equal(p.expectedMs("traces"), DEFAULT_EXPECTED_MS);
  const id = p.begin("traces");
  now = 4000;
  p.end(id);
  assert.equal(p.expectedMs("traces"), 4000);
  // A later page load reads it back.
  assert.equal(new LoadProgress({ storage }).expectedMs("traces"), 4000);
  // An answer from memory teaches nothing.
  const quick = p.begin("traces");
  now += 5;
  p.end(quick);
  assert.equal(p.expectedMs("traces"), 4000);
});

test("a broken store is ignored", () => {
  const storage = { getItem: () => "{not json", setItem: () => { throw new Error("full"); } };
  let now = 0;
  const p = new LoadProgress({ storage, now: () => now });
  const id = p.begin("x");
  now = 200;
  p.end(id);
  assert.equal(p.snapshot().percent, 100);
});

test("one piece's share eases towards, and never reaches, its whole", () => {
  assert.equal(pieceShare(0, 1000), 0);
  assert.ok(pieceShare(1000, 1000) > 0.7 && pieceShare(1000, 1000) < 0.92);
  assert.ok(pieceShare(1e9, 1000) <= 0.92);
  assert.ok(pieceShare(500, 1000) < pieceShare(1500, 1000));
});

test("settle forgets a finished wave only", () => {
  const p = new LoadProgress({ now: () => 0 });
  const a = p.begin("a");
  p.settle();
  assert.equal(p.snapshot().total, 1);
  p.end(a);
  p.settle();
  assert.equal(p.snapshot().active, false);
});
