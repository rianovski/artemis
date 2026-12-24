import assert from "node:assert/strict";
import type { ObsJob, ObsPod, ObsPvc } from "../api/observability.ts";
import { jobFailures, failureSuperseded, cpuShare, isNearLimit, pillCounts, podHas, podLines, podStatus, pvcAtRisk, pvcFullIn, sortPods, sortPvcs } from "./k8sPods.ts";

const pod = (name: string, over: Partial<ObsPod> = {}): ObsPod => ({ namespace: "ns", pod: name, phase: "Running", cpu_cores: 0.1, cpu_limit_cores: 1, memory_bytes: 100, memory_limit_bytes: 1000, restarts: 0, ...over });

const pods = [pod("a"), pod("b", { phase: "Pending", cpu_cores: null }), pod("c", { restarts: 3, memory_bytes: 950 }), pod("d", { phase: "CrashLoop", cpu_limit_cores: null, cpu_cores: 2 })];

assert.equal(cpuShare(pods[0]), 0.1);
assert.equal(cpuShare(pods[3]), null, "no limit, no share");
assert.equal(isNearLimit(pods[2]), true, "memory at 95% of its limit");
assert.equal(podStatus(pods[3]), "other");
assert.equal(podHas(pods[2], "restarted"), true);
assert.deepEqual(pillCounts(pods), { running: 2, pending: 1, failed: 0, succeeded: 0, other: 1, restarted: 1, "near-limit": 1 });

assert.deepEqual(sortPods(pods, "cpu", undefined).map((p) => p.pod), ["d", "a", "c", "b"], "highest CPU first, missing last");
assert.deepEqual(sortPods(pods, "cpu", 1).map((p) => p.pod), ["a", "c", "d", "b"], "missing still last ascending");
assert.deepEqual(sortPods(pods, "restarts", undefined).map((p) => p.pod)[0], "c");
assert.deepEqual(sortPods([pod("z", { namespace: "a" }), pod("a", { namespace: "b" })], undefined, undefined).map((p) => p.pod), ["z", "a"], "namespace first, then pod");

// A workload's chart takes its pods' own lines, named by pod, even when they are not in the top 10.
const line = (name: string) => ({ name, points: [{ t: 1, v: 0.002 }] });
const mine = [{ namespace: "ns", pod: "api-7c9d8f6b5-x2k4q" }];
assert.deepEqual(podLines(mine, [line("ns/api-7c9d8f6b5-x2k4q"), line("other/api-7c9d8f6b5-x2k4q"), line("ns/web-1")], []).map((l) => l.name), ["api-7c9d8f6b5-x2k4q"]);
assert.deepEqual(podLines(mine, undefined, [line("api-7c9d8f6b5-x2k4q"), line("web-1")]).map((l) => l.name), ["api-7c9d8f6b5-x2k4q"]);

{ // a CronJob run that failed but was followed by a successful run is not an open failure
  const job = (name: string, owner: string, started: string, failed: number, succeeded: number): ObsJob =>
    ({ namespace: "ns", name, owner, active: 0, succeeded, failed, started, completed: null });
  const jobs = [job("a-1", "a", "2026-11-12T17:20:00Z", 1, 0), job("a-2", "a", "2026-11-14T11:50:00Z", 0, 1),
    job("b-1", "b", "2026-11-14T11:00:00Z", 0, 1), job("b-2", "b", "2026-11-14T11:30:00Z", 1, 0), job("one-off", "", "2026-11-14T11:00:00Z", 1, 0)];
  assert.equal(failureSuperseded(jobs[0], jobs), true);
  assert.equal(failureSuperseded(jobs[3], jobs), false, "the latest run failed");
  assert.deepEqual(jobFailures(jobs), { open: 2, superseded: 1 });
}

{ // a volume that fills fast leads the list although a fuller one stands still
  const pvc = (name: string, used: number | null, full_days?: number): ObsPvc =>
    ({ namespace: "db", name, storage_class: "", phase: "Bound", requested_bytes: 100, used_bytes: used, capacity_bytes: 100, full_days });
  const rows = [pvc("still", 70), pvc("unknown", null), pvc("full", 90), pvc("fast", 60, 0.5), pvc("slow", 75, 40)];
  assert.deepEqual(sortPvcs(rows).map((p) => p.name), ["fast", "full", "slow", "still", "unknown"]);
  assert.deepEqual(rows.map(pvcFullIn), ["not filling", null, "not filling", "full in 12 h", "full in 40 d"]);
  assert.equal(pvcAtRisk(rows[4]), false);
}
