import assert from "node:assert/strict";
import type { ObsContainerIssue } from "../api/observability.ts";
import { containerProblems } from "./containerIssues.ts";

const row = (pod: string, reason: string, state = "waiting", at: string | null = null, exit_code: number | null = null): ObsContainerIssue => ({ namespace: "ns", pod, container: "app", state, reason, at, exit_code });

const merged = containerProblems([
  row("web-1", "ImagePullBackOff"), row("web-1", "ErrImagePull"),
  row("api-1", "Error", "terminated", "2026-11-14T04:05:00Z", 1), row("api-1", "CrashLoopBackOff"),
  row("job-1", "Error", "terminated", "2026-11-14T03:00:00Z", 2),
]);
assert.equal(merged.length, 3, "one row per container");
assert.deepEqual(merged.map((p) => p.pod), ["api-1", "web-1", "job-1"], "crash loops lead, then image pulls, then past exits");
assert.equal(merged[0].reason, "CrashLoopBackOff");
assert.deepEqual(merged[0].lastExit, { reason: "Error", at: "2026-11-14T04:05:00Z", code: 1 }, "the last exit rides along");
assert.equal(merged[1].reason, "ErrImagePull");
assert.deepEqual(merged[1].also, ["ImagePullBackOff"]);
assert.equal(merged[1].lastExit, null);
assert.equal(merged[2].reason, "Error", "a container that only exited keeps its exit as the reason");
assert.equal(merged[2].waiting, false);
assert.deepEqual(merged[2].lastExit, { reason: "Error", at: "2026-11-14T03:00:00Z", code: 2 }, "its exit code and time stay readable");
