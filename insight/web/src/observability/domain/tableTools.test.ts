import assert from "node:assert/strict";
import { cellNumber, compareCells, parseFilter, rowMatches } from "./tableTools.ts";

assert.equal(cellNumber("488 ms"), 488);
assert.equal(cellNumber("1.2 s"), 1200);
assert.equal(cellNumber("3,140"), 3140);
assert.equal(cellNumber("61.1k"), 61100);
assert.equal(cellNumber("2 GB"), 2 * 1024 ** 3);
assert.equal(cellNumber("100.0%"), 100);
assert.equal(cellNumber("300m"), 0.3);
// Durations in words sort with the short units: 3.8 days is longer than 18 h.
assert.equal(cellNumber("3.8 days\nlatency budget"), 3.8 * 8.64e7);
assert.equal(cellNumber("18 h"), 18 * 3.6e6);
assert.equal(cellNumber("2 weeks"), 2 * 6.048e8);
assert.equal(cellNumber("-"), undefined);
assert.equal(cellNumber("< 0.01"), 0.01);
// A version or a name is text, not a number.
assert.equal(cellNumber("2.2.0.8"), null);
assert.equal(cellNumber("be-inbound"), null);

const sorted = (cells: string[], dir: 1 | -1) => [...cells].sort((a, b) => compareCells(a, b, dir));
assert.deepEqual(sorted(["0.02", "< 0.01", "0.00"], -1), ["0.02", "< 0.01", "0.00"]);
assert.deepEqual(sorted(["1.2 s", "-", "488 ms", "90 ms"], 1), ["90 ms", "488 ms", "1.2 s", "-"]);
assert.deepEqual(sorted(["1.2 s", "-", "488 ms", "90 ms"], -1), ["1.2 s", "488 ms", "90 ms", "-"]);
assert.deepEqual(sorted(["svc-10", "svc-2", "Svc-1"], 1), ["Svc-1", "svc-2", "svc-10"]);

assert.deepEqual(parseFilter('booking -error status:"5xx"'), [
  { column: undefined, text: "booking", exclude: false },
  { column: undefined, text: "error", exclude: true },
  { column: "status", text: "5xx", exclude: false },
]);
const heads = ["Service", "Status", "p95"];
assert.equal(rowMatches(["be-booking", "Critical", "488 ms"], heads, parseFilter("booking")), true);
assert.equal(rowMatches(["be-booking", "Critical", "488 ms"], heads, parseFilter("-booking")), false);
assert.equal(rowMatches(["be-booking", "Critical", "488 ms"], heads, parseFilter("stat:crit")), true);
assert.equal(rowMatches(["be-booking", "Critical", "488 ms"], heads, parseFilter("service:crit")), false);
// A word before ":" that is no column is searched as written.
assert.equal(rowMatches(["GET /api/x", "OK", "1 ms"], heads, parseFilter("http://x")), false);
assert.equal(rowMatches(["at 09:30", "OK", "1 ms"], heads, parseFilter("09:30")), true);
