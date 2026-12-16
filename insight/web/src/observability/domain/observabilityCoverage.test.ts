import assert from "node:assert/strict";
import { cappedNote, coverageLabel, isNewIssue } from "./observabilityCoverage.ts";

// A range measured from its first moment says nothing; otherwise it says where the data begins.
assert.equal(coverageLabel(undefined), null);
assert.equal(coverageLabel("not a date"), null);
assert.equal(coverageLabel("2026-11-10T13:38:00Z", "UTC"), "Data since 10 Nov, 13:38");

assert.equal(cappedNote(false, "Error tracking"), null);
assert.equal(cappedNote(true, "Error tracking"), "Error tracking covers the newest 7 days of this range.");

// "New issues" follows the selected range, not a fixed hour.
const now = "2026-11-11T12:00:00Z";
const ago = (hours: number) => new Date(Date.parse(now) - hours * 3600_000).toISOString();
assert.equal(isNewIssue({ first_seen: ago(3) }, "24h", now), true);
assert.equal(isNewIssue({ first_seen: ago(3) }, "1h", now), false, "first seen before this range began");
assert.equal(isNewIssue({ first_seen: ago(23.9) }, "24h", now), false, "already there at the start of the range");
assert.equal(isNewIssue({ first_seen: ago(100) }, "7d", now), true);

// An issue first counted when measuring began is not new, whatever the range.
assert.equal(isNewIssue({ first_seen: ago(22), since_coverage: true }, "7d", now, ago(22)), false);
// Before the data began nothing is known; after the first step an issue is new.
assert.equal(isNewIssue({ first_seen: ago(21.9) }, "7d", now, ago(22)), false);
assert.equal(isNewIssue({ first_seen: ago(20) }, "7d", now, ago(22)), true);
// An absolute range works from its own bounds.
const abs = `abs:${Math.floor((Date.parse(now) - 6 * 3600_000) / 1000)}-${Math.floor(Date.parse(now) / 1000)}`;
assert.equal(isNewIssue({ first_seen: ago(2) }, abs, now), true);
assert.equal(isNewIssue({ first_seen: ago(8) }, abs, now), false);
