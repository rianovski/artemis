import assert from "node:assert/strict";
import { coverageText, mergePages, pageTime, sampleText } from "./listPages.ts";

assert.deepEqual(mergePages([[{ id: "a" }, { id: "b" }], [{ id: "b" }, { id: "c" }]], (x) => x.id).map((x) => x.id), ["a", "b", "c"], "a trace on the boundary of two pages once");

const now = Date.parse("2026-12-07T08:00:00Z");
assert.equal(coverageText({ older: false, from: "2026-12-07T07:00:00Z", range_start: "2026-12-07T07:00:00Z" }, now), "Covers the whole range.");
assert.equal(coverageText(null, now), "");
const text = coverageText({ older: true, from: "2026-12-07T07:45:00Z", range_start: "2026-12-07T07:00:00Z" }, now);
assert.match(text, /^Covers back to \d\d:45:00; older entries remain\.$/);

assert.match(pageTime("2026-12-01T07:45:00Z", "2026-11-30T08:00:00Z", now), /1 Dec/, "a range over a day names the day");

assert.equal(sampleText({ sampled: false }), "Every match in the range.");
assert.equal(sampleText({ sampled: true, slices: 20, finer: true }), "A sample spread over the whole range: up to 10 from each of 20 equal parts.");
assert.match(sampleText({ sampled: true, slices: 32, finer: false }), /Narrow the range/);

assert.match(sampleText({ sampled: false, slices: 21, failed: 2 }), /^2 of 21 parts/, "a list with unread parts does not call itself complete");
