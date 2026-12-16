import assert from "node:assert/strict";
import { coverageText } from "./observabilityQuery.ts";

const now = 1_800_000_000;
assert.equal(coverageText("7d", now - 7 * 86400 + 600, now), "in 7 days", "covers the range");
assert.equal(coverageText("7d", null, now), "in 7 days", "nothing to read");
assert.match(coverageText("7d", now - 7 * 3600, now), /^since /, "seven hours of a week");
assert.equal(coverageText("1h", now - 3500, now), "in 1 hour", "within a tenth");
