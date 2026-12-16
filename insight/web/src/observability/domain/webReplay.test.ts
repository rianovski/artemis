import assert from "node:assert/strict";
import { missingSeqs, batches, replayEvents, seekOffset } from "./webReplay.ts";

const e = (type: number, timestamp: number) => ({ type, timestamp });
const events = replayEvents([
  { seq: 1, start: 20, end: 30, events: [e(3, 25), e(3, 21)] },
  { seq: 0, start: 0, end: 15, events: [e(3, 1), e(4, 10), e(2, 10), e(3, 12)] },
  { seq: 1, start: 20, end: 30, events: [e(3, 25)] },
]);
assert.deepEqual(events.map((x) => x.timestamp), [10, 10, 12, 21, 25], "starts at the first page load, in time order, each segment once");
assert.deepEqual(events.slice(0, 2).map((x) => x.type), [4, 2], "Meta stays before its snapshot");
assert.deepEqual(replayEvents([{ seq: 0, start: 0, end: 1, events: [e(3, 1)] }]), [], "nothing to draw without a snapshot");

assert.deepEqual(batches([5, 0, 1, 2, 3, 4, 4], 4), [[0, 3], [4, 5]]);
assert.deepEqual(batches([], 6), []);

const long = [e(4, 1_000_000), e(2, 1_000_000), e(3, 1_060_000)];
assert.equal(seekOffset(long, 1_030_000), 20_000, "ten seconds before the event");
assert.equal(seekOffset(long, 1_002_000), 0);
assert.equal(seekOffset(long, 5_000_000), null, "an event outside the recording does not move it");
assert.equal(seekOffset([], 1), null);

import { fitFrame, playClock, replayMarks, viewportOf } from "./webReplay.ts";
const meta = (t: number, width = 412, height = 915) => ({ type: 4, timestamp: t, data: { href: "x", width, height } });
assert.deepEqual(viewportOf([meta(1)]), { width: 412, height: 915 });
assert.deepEqual(viewportOf([e(3, 1)]), { width: 1280, height: 800 }, "a desktop page when the recording does not say");
assert.deepEqual(fitFrame(800, 600, { width: 1280, height: 800 }), { width: 800, height: 500 }, "landscape keeps its ratio");
assert.deepEqual(fitFrame(800, 600, { width: 412, height: 915 }), { width: 800, height: 600 }, "a phone page is capped and letterboxed");

const click = (t: number) => ({ type: 3, timestamp: t, data: { source: 2, type: 2 } });
const move = (t: number) => ({ type: 3, timestamp: t, data: { source: 1 } });
assert.deepEqual(replayMarks([meta(1000), e(2, 1000), click(2000), click(2100), move(2500), meta(5000), e(2, 5000)], [3000, 99_000], 500),
  [{ offset: 1000, kind: "click" }, { offset: 2000, kind: "error" }, { offset: 4000, kind: "page" }],
  "clicks, later page loads and errors inside the recording; close clicks fold");
assert.equal(playClock(0), "0:00");
assert.equal(playClock(65_400), "1:05");
assert.equal(playClock(3_725_000), "1:02:05");

import { loadPlan } from "./webReplay.ts";
const seg = (seq: number, full = false) => ({ seq, start: 1000 + seq * 10, full });
assert.deepEqual(loadPlan([seg(3), seg(4, true), seg(5), seg(6), seg(7), seg(8)], 3).map((p) => [p.from, p.to, p.since, p.until]),
  [[3, 4, 1030, 1040], [5, 7, 1050, 1070], [8, 8, 1080, 1080]], "the first request stops at the first full snapshot");
assert.deepEqual(loadPlan([seg(1), seg(0, true), seg(1)], 6).map((p) => [p.from, p.to]), [[0, 0], [1, 1]]);
assert.deepEqual(loadPlan([seg(0), seg(1)], 6).map((p) => [p.from, p.to]), [[0, 1]], "no full snapshot: plain batches");
assert.deepEqual(loadPlan([], 6), []);

// A part that never arrived: what follows it waits for the next page load, so rrweb never applies changes to a page it does not have.
{
  const ev = (type: number, timestamp: number) => ({ type, timestamp });
  const lost = missingSeqs([0, 2, 3, 0]);
  assert.deepEqual([...lost], [1]);
  const got = replayEvents([
    { seq: 0, start: 0, end: 9, events: [ev(4, 1), ev(2, 1), ev(3, 5)] },
    { seq: 2, start: 20, end: 29, events: [ev(3, 21), ev(3, 22)] },
    { seq: 3, start: 30, end: 39, events: [ev(3, 31), ev(4, 33), ev(2, 33), ev(3, 35)] },
  ], lost);
  assert.deepEqual(got.map((e) => e.timestamp), [1, 1, 5, 33, 33, 35]);
  // A rrweb checkout (a full snapshot without a page load) also picks it up again.
  const checkout = replayEvents([
    { seq: 0, start: 0, end: 9, events: [ev(4, 1), ev(2, 1)] },
    { seq: 2, start: 20, end: 29, events: [ev(3, 21), ev(2, 25), ev(3, 26)] },
  ], new Set([1]));
  assert.deepEqual(checkout.map((e) => e.timestamp), [1, 1, 25, 26]);
  // Nothing listed is missing when the seqs run on.
  assert.equal(missingSeqs([4, 5, 6]).size, 0);
}
