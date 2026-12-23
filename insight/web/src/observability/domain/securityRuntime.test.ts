import assert from "node:assert/strict";
import type { ObsRuntimePrograms, ObsRuntimeRow } from "../api/observability.ts";
import { byRuntime, namesCover, needsNames, programsOf, programsText } from "./securityRuntime.ts";

const pod = (workload: string): ObsRuntimeRow => ({ namespace: "shop", workload, node: "", binary: "", execs: 10 });
const host: ObsRuntimeRow = { namespace: "", workload: "", node: "vm-1", binary: "/usr/sbin/sshd", execs: 3 };
const programs = (n: number) => Array.from({ length: n }, (_, i) => ({ name: `/bin/p${i}`, count: 100 - i }));
const names = (workload: string, n: number, more?: number): ObsRuntimePrograms => ({ window_seconds: 3600, workloads: [{ namespace: "shop", workload, programs: programs(n), more }] });

// Only a workload's row has names to read: a host's names its program itself.
assert.equal(needsNames(undefined), false);
assert.equal(needsNames([host]), false);
assert.equal(needsNames([host, pod("api")]), true);

// A few programs, the others behind "+N more".
const split = (n: number, more?: number) => { const p = programsOf(pod("api"), names("api", n, more)); return p && [p.shown.length, p.rest.length, p.unnamed]; };
assert.deepEqual(split(1), [1, 0, 0]);
assert.deepEqual(split(3), [3, 0, 0]);
assert.deepEqual(split(4), [4, 0, 0], "one more is shown, not counted");
assert.deepEqual(split(5), [3, 2, 0]);
assert.deepEqual(split(12, 7), [3, 9, 7]);

// The container runtime's own come last, however often it runs: they say nothing about the workload.
const redis: ObsRuntimePrograms = { window_seconds: 86400, workloads: [{ namespace: "shop", workload: "redis",
  programs: ["/proc/self/fd/6", "/bin/bash", "/pause", "/bin/timeout", "/health/ping.sh"].map((name, i) => ({ name, count: 90 - i })) }] };
assert.deepEqual(programsOf(pod("redis"), redis)?.shown.map((p) => p.name), ["/bin/bash", "/bin/timeout", "/health/ping.sh"]);
assert.deepEqual(programsOf(pod("redis"), redis)?.rest.map((p) => p.name), ["/proc/self/fd/6", "/pause"]);
assert.equal(redis.workloads[0].programs[0].name, "/proc/self/fd/6", "the answer itself keeps its order");
assert.deepEqual(["/proc/self/fd/7", "/app/pause", "/proc/self/exe", "/tmp/proc/self/fd/6"].map(byRuntime), [true, false, false, false]);

// A workload with nothing logged is not one whose names are unknown.
assert.equal(programsOf(pod("redis"), names("api", 2)), null);
assert.equal(programsOf({ namespace: "other", workload: "api" }, names("api", 2)), null, "the same name in another namespace");

const cover = (window_seconds: number, range: string) => namesCover({ window_seconds, workloads: [] }, range);
assert.equal(cover(900, "15m"), "the last 15 minutes");
assert.equal(cover(3600, "1h"), "the last hour");
assert.equal(cover(86400, "24h"), "the last 24 hours");
assert.equal(cover(86400, "7d"), "the last 24 hours", "a longer range names its last day");
assert.equal(cover(86400, `abs:0-${3 * 86400}`), "the last 24 hours of this range");
assert.equal(cover(5400, "abs:1000-6400"), "this range", "all of a picked range");

// The table's filter finds a program behind "+N more" too.
assert.match(programsText(pod("api"), names("api", 9)) ?? "", /\/bin\/p8$/);
assert.equal(programsText(pod("redis"), names("api", 9)), undefined, "the cell's own text");
assert.equal(programsText(pod("api"), null), undefined);
assert.equal(programsText({ ...host, new: true }, null), "/usr/sbin/sshd New");
