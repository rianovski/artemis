import assert from "node:assert/strict";
import { averageOf, groupedSeries, jobOf, profiledRows } from "./profilingGroups.ts";

assert.equal(jobOf("be-job-20m-29910720", "job"), "be-job-20m");
assert.equal(jobOf("be-booking", "application"), "be-booking");
// A version-like suffix shorter than a run's minute stamp stays.
assert.equal(jobOf("svc-2024", undefined), "svc-2024");

const kinds = { "be-job-20m-29910720": "job", "be-job-20m-29910740": "job", "be-booking": "application", alloy: "platform" };
const rows = profiledRows(["be-job-20m-29910740", "be-booking", "alloy", "be-job-20m-29910720"], kinds);
assert.equal(rows.length, 3);
const job = rows.find((r) => r.name === "be-job-20m")!;
assert.deepEqual(job.members, ["be-job-20m-29910720", "be-job-20m-29910740"]);
assert.equal(job.open, "be-job-20m-29910740");
assert.equal(rows.find((r) => r.name === "be-booking")!.open, "be-booking");

const lines = groupedSeries(rows, [
  { name: "be-job-20m-29910720", points: [{ t: 1, v: 0.2 }, { t: 2, v: 0.4 }] },
  { name: "be-job-20m-29910740", points: [{ t: 2, v: 0.1 }, { t: 3, v: 0.3 }] },
  { name: "be-booking", points: [{ t: 1, v: 1 }] },
]);
const jobLine = lines.find((l) => l.name === "be-job-20m")!;
assert.deepEqual(jobLine.points.map((p) => p.t), [1, 2, 3]);
assert.ok(Math.abs(jobLine.points[1].v - 0.5) < 1e-9);
assert.ok(Math.abs(averageOf(jobLine) - 1 / 3) < 1e-9);
assert.equal(averageOf(undefined), 0);
// A row without a CPU line has no line, rather than an empty one.
assert.equal(lines.some((l) => l.name === "alloy"), false);
