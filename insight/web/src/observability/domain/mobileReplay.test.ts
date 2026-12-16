import assert from "node:assert/strict";
import { frameAt, idleRanges, imageTypeOf, resourcesOf, safeColor, skipIdle, timeline, touchesAt, type ReplaySegmentData } from "./mobileReplay.ts";

const box = (id: number, x = 0) => ({ id, t: "shape", x, y: 0, w: 10, h: 10 });
const segments: ReplaySegmentData[] = [
  { records: [
    { t: 1000, k: "viewport", w: 1080, h: 2400, d: 2.75 },
    { t: 1000, k: "full", wf: [box(1), box(2)] },
    { t: 1200, k: "inc", add: [box(3)], ord: [1, 3, 2] },
    { t: 1400, k: "inc", upd: [box(2, 50)], rem: [1] },
    { t: 1500, k: "touch", a: "down", x: 5, y: 6 },
  ], resources: { "0123456789abcdef0123456789abcdef": "UklGRg==", "bad key": "x", "abcdefabcdefabcdefabcdefabcdefab": "<script>" } },
  { records: [
    { t: 9000, k: "viewport", w: 1080, h: 2400, d: 2.75 },
    { t: 9000, k: "full", wf: [box(7)] },
  ] },
];
const records = timeline(segments);

assert.equal(frameAt(records, 999), null, "nothing before the first snapshot");
assert.deepEqual(frameAt(records, 1000)!.wireframes.map((w) => w.id), [1, 2]);
assert.deepEqual(frameAt(records, 1200)!.wireframes.map((w) => w.id), [1, 3, 2], "an added box lands where the order puts it");
const later = frameAt(records, 1450)!;
assert.deepEqual(later.wireframes.map((w) => w.id), [3, 2]);
assert.equal(later.wireframes[1].x, 50, "an update replaces the box");
assert.equal(later.density, 2.75);
assert.deepEqual(frameAt(records, 9500)!.wireframes.map((w) => w.id), [7], "a new full snapshot starts over");

assert.deepEqual(touchesAt(records, 1600).map((t) => t.a), ["down"]);
assert.deepEqual(touchesAt(records, 2500), [], "a touch fades");

const idle = idleRanges(records);
assert.deepEqual(idle, [[2000, 8500]]);
assert.equal(skipIdle(3000, idle), 8500);
assert.equal(skipIdle(1500, idle), 1500);

assert.deepEqual(Object.keys(resourcesOf(segments)), ["0123456789abcdef0123456789abcdef"], "only hashed keys and base64 values become images");
assert.equal(imageTypeOf("iVBORw0KGgoAAAA"), "image/png", "iOS sends PNG");
assert.equal(imageTypeOf("UklGRiQAAABXRUJQ"), "image/webp", "Android sends WebP");
assert.equal(safeColor("#ff0000ff"), "#ff0000ff");
assert.equal(safeColor("red; background:url(x)"), undefined);
