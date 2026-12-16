import assert from "node:assert/strict";
import { test } from "node:test";
import { shortCommit, sourceOfResource } from "./observabilitySource.ts";

const repo = "https://git.example.com/Platform/_git/orders-api";

test("reads OpenTelemetry's vcs keys", () => {
  assert.deepEqual(sourceOfResource({ "vcs.ref.head.revision": "ABCDEF1234", "vcs.repository.url.full": `${repo}.git` }), { repository: repo, commit: "abcdef1234" });
});

test("reads a Datadog tracer's git keys", () => {
  assert.equal(sourceOfResource({ "git.commit.sha": "0123456789abcdef0123456789abcdef01234567", "git.repository_url": repo })?.commit.length, 40);
});

test("refuses a branch name or a missing repository", () => {
  assert.equal(sourceOfResource({ "vcs.ref.head.revision": "main", "vcs.repository.url.full": repo }), null);
  assert.equal(sourceOfResource({ "vcs.ref.head.revision": "abcdef1" }), null);
  assert.equal(sourceOfResource(undefined), null);
});

test("shortens a commit", () => {
  assert.equal(shortCommit("abcdef1234567"), "abcdef1");
});
