import { test } from "node:test";
import assert from "node:assert/strict";
import { issueTitle } from "./observabilityIssue.ts";

test("an issue is named by its message, else its status with the status's name", () => {
  assert.equal(issueTitle({ message: "timeout", http_status: "504" }), "timeout");
  assert.equal(issueTitle({ message: "", http_status: "502" }), "HTTP 502 Bad Gateway");
  assert.equal(issueTitle({ http_status: "418" }), "HTTP 418");
  assert.equal(issueTitle({}), "Failed request (no status or message recorded)");
});

assert.equal(issueTitle({ message: "401", http_status: "401" }), "HTTP 401 Unauthorized", "a bare status message reads like a status");
assert.equal(issueTitle({ message: "4011 rows" }), "4011 rows");
