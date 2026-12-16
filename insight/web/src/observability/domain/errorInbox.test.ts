import assert from "node:assert/strict";
import type { ObsIssue } from "../api/observability.ts";
import { ago, issueServices, shortSpan, sortIssues } from "./errorInbox.ts";

assert.equal(shortSpan(3_000), "now");
assert.equal(shortSpan(42_000), "42s");
assert.equal(shortSpan(5 * 60_000), "5m");
assert.equal(shortSpan(3 * 3_600_000), "3h");
assert.equal(shortSpan(47 * 3_600_000), "47h", "under two days stays in hours");
assert.equal(shortSpan(3 * 86_400_000), "3d");
assert.equal(shortSpan(30 * 86_400_000), "4w");
const now = Date.parse("2026-11-14T00:00:00Z");
assert.equal(ago("2026-11-13T23:55:00Z", now), "5m ago");
assert.equal(ago("2026-11-13T23:59:58Z", now), "just now");
assert.equal(ago("garbage", now), "-");

const issue = (id: string, service: string, count: number, first: string, last: string): ObsIssue =>
  ({ id, service, operation: "", message: "", http_status: "", count, first_seen: first, last_seen: last, points: [] });
const list = [issue("a", "api", 5, "2026-11-13T10:00:00Z", "2026-11-13T23:00:00Z"), issue("b", "web", 50, "2026-11-12T10:00:00Z", "2026-11-13T20:00:00Z"), issue("c", "api", 5, "2026-11-13T22:00:00Z", "2026-11-13T22:30:00Z")];
assert.deepEqual(sortIssues(list).map((i) => i.id), ["b", "a", "c"], "most errors first, ties by id");
assert.deepEqual(sortIssues(list, "last").map((i) => i.id), ["a", "c", "b"]);
assert.deepEqual(sortIssues(list, "first").map((i) => i.id), ["c", "a", "b"], "newest issue first");
assert.deepEqual(issueServices(list), [["api", 2], ["web", 1]]);
