import assert from "node:assert/strict";
import test from "node:test";
import { previewMonitor, previewSentence } from "./monitorPreview.ts";

const line = (name: string, ...values: number[]) => ({ name, points: values.map((v, i) => ({ t: i * 60, v })) });

test("a rise counts once it has lasted", () => {
  const s = [line("a", 1, 9, 1, 9, 9, 9, 1)];
  assert.equal(previewMonitor(s, 60, null, 5, 0).critical, 2);
  const held = previewMonitor(s, 60, null, 5, 3);
  assert.equal(held.critical, 1);
  assert.equal(held.trouble, 180);
});

test("a warning that turns critical is one critical", () => {
  const p = previewMonitor([line("a", 1, 3, 9, 3, 1, 3, 1)], 60, 2, 5, 0);
  assert.deepEqual([p.critical, p.warn, p.trouble], [1, 1, 240]);
  assert.deepEqual(p.peak, { group: "a", value: 9, t: 120 });
});

test("a hole in the data ends a run, and overlapping groups count their time once", () => {
  const gap = { name: "a", points: [{ t: 0, v: 9 }, { t: 60, v: 9 }, { t: 600, v: 9 }] };
  assert.equal(previewMonitor([gap], 60, null, 5, 0).critical, 2);
  const both = previewMonitor([line("a", 9, 9), line("b", 9, 9)], 60, null, 5, 0);
  assert.deepEqual([both.critical, both.trouble], [2, 120]);
});

test("the sentence says what would have happened", () => {
  assert.equal(previewSentence(previewMonitor([line("a", 1)], 60, 2, 5, 0), "24 hours"), "With these thresholds it would have stayed quiet for the last 24 hours.");
  assert.equal(previewSentence({ critical: 1, warn: 3, trouble: 9000, peak: null }, "7 days"), "With these thresholds it would have gone critical once and warned 3 times in the last 7 days, for about 2.5 h in all.");
});
