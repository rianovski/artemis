import assert from "node:assert/strict";
import { crashFreeSeries, deploymentRows, formatVital, ratePoints, recentCrashes, stackRows, vitalBandText, vitalState } from "./observabilityMobileVitals.ts";

{
  assert.equal(formatVital(2400, "ms"), "2.40 s");
  assert.equal(formatVital(442, "ms"), "442 ms");
  assert.equal(formatVital(0.2072, "percent"), "0.21%");
  assert.equal(formatVital(14.19, "percent"), "14.2%");
  assert.equal(formatVital(0, "percent"), "0%");
  assert.equal(formatVital(1.54, "s_per_hour"), "1.5 s/h");
  assert.equal(formatVital(34.5, "mb"), "35 MB");
  assert.equal(formatVital(null, "ms"), "-");
  assert.equal(vitalState("poor"), "bad");
  assert.equal(vitalState("needs_work"), "warn");
  assert.equal(vitalState("good"), undefined);
  assert.equal(vitalBandText({ good: 2000, poor: 5000, unit: "ms" }), "good ≤ 2.00 s · poor ≥ 5.00 s");
  assert.equal(vitalBandText({ unit: "mb" }), "", "memory has no bands");
  assert.equal(vitalBandText({ good: 2000, poor: 3000, unit: "ms", custom: true }), "good ≤ 2.00 s · poor ≥ 3.00 s · set for this app");
}

{
  const sessions = { "2.1": [{ t: 1, v: 10 }, { t: 2, v: 0 }, { t: 3, v: 4 }], "2.0": [{ t: 1, v: 2 }], old: [{ t: 1, v: 0 }] };
  const crashed = { "2.1": [{ t: 1, v: 1 }] };
  const series = crashFreeSeries(sessions, crashed);
  assert.deepEqual(series.map((s) => s.name), ["2.1", "2.0"], "busiest first, empty versions left out");
  assert.deepEqual(series[0].points, [{ t: 1, v: 90 }, { t: 3, v: 100 }], "a step without sessions has no point");
}

{
  const { keys, rows } = stackRows({ a: [{ t: 2, v: 5 }, { t: 1, v: 1 }], b: [{ t: 1, v: 3 }], c: [{ t: 1, v: 1 }] }, 2);
  assert.deepEqual(keys, ["a", "b", "Other"]);
  assert.deepEqual(rows, [{ t: 1, a: 1, b: 3, Other: 1 }, { t: 2, a: 5 }]);
  assert.deepEqual(stackRows({ a: [{ t: 1, v: 2 }] }).keys, ["a"], "no Other when everything fits");
}

{
  const rows = deploymentRows(
    [{ version: "2.1", screen_views: 40, ttid_cold: 2100, ttid_warm: 300, ttfd: 900 }],
    [{ version: "2.1", sessions: 12, crashed_sessions: 1, crashes: 1, crash_free: .92 }, { version: "2.0", sessions: 3, crashed_sessions: 0, crashes: 0, crash_free: 1 }],
    [{ first_version: "2.1", users: 2 }, { first_version: "2.1", users: null }, { first_version: "2.1", users: 5, since_history: true }, { first_version: "2.0", users: null }],
  );
  assert.deepEqual(rows.map((r) => [r.version, r.newIssues, r.peopleHit]), [["2.1", 2, 2], ["2.0", 1, null]], "since_history is not new; null people when nobody is named");
  assert.equal(rows[1].screenViews, 0, "a version counted but with no screens keeps its row");
}

{
  const issue = (id: string, kind: "crash" | "anr" | "error", last: string, status: "open" | "resolved" = "open") => ({ id, kind, last_seen: last, status });
  const list = recentCrashes([issue("a", "crash", "2026-11-12T08:00:00Z"), issue("b", "error", "2026-11-12T09:00:00Z"), issue("c", "anr", "2026-11-12T10:00:00Z"), issue("d", "crash", "2026-11-12T11:00:00Z", "resolved")]);
  assert.deepEqual(list.map((i) => i.id), ["c", "a"], "crashes and ANRs that are not closed, newest first");
  assert.equal(ratePoints(.10, .04), 6);
  assert.equal(ratePoints(.1, null), null);
}
