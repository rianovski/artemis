import assert from "node:assert/strict";
import test from "node:test";
import { activeIncidentFor, duration, filterIncidents, incidentStats, lasted, severityFromIssue, sortIncidents } from "./incidents.ts";
import type { ObsIncident } from "../api/observability.ts";

const T0 = Date.parse("2026-12-17T03:00:00Z");
const iso = (minutes: number) => new Date(T0 + minutes * 60_000).toISOString();
const incident = (id: number, over: Partial<ObsIncident>): ObsIncident => ({
  id, title: `incident ${id}`, service: "checkout", severity: "medium", status: "open", assignee: "", summary: "",
  timeline: [], created_by: "rian", created_at: iso(0), updated_at: iso(0), ...over,
});

test("stats count each status and take medians of the steps that happened", () => {
  const list = [
    incident(1, { status: "open", severity: "critical", created_at: iso(50) }),
    incident(2, { status: "acknowledged", severity: "high", created_at: iso(0), acknowledged_at: iso(4) }),
    incident(3, { status: "resolved", created_at: iso(0), acknowledged_at: iso(2), resolved_at: iso(30) }),
    incident(4, { status: "resolved", created_at: iso(0), acknowledged_at: iso(10), resolved_at: iso(90) }),
  ];
  const s = incidentStats(list, T0 + 60 * 60_000);
  assert.equal(s.open, 1);
  assert.equal(s.acknowledged, 1);
  assert.equal(s.resolved, 2);
  assert.deepEqual(s.active, { critical: 1, high: 1, medium: 0, low: 0 });
  assert.equal(s.mtta, 4 * 60_000); // median of 4, 2, 10
  assert.equal(s.mttr, 60 * 60_000); // median of 30 and 90
  assert.equal(s.oldestActive, 60 * 60_000);
});

test("stats on nothing say there is nothing to measure", () => {
  const s = incidentStats([], T0);
  assert.equal(s.mtta, null);
  assert.equal(s.mttr, null);
  assert.equal(s.oldestActive, null);
});

test("unacknowledged first, then worst and oldest; resolved last, newest first", () => {
  const list = [
    incident(1, { status: "resolved", resolved_at: iso(10) }),
    incident(2, { status: "acknowledged", severity: "critical" }),
    incident(3, { status: "open", severity: "low", created_at: iso(1) }),
    incident(4, { status: "open", severity: "critical", created_at: iso(5) }),
    incident(5, { status: "open", severity: "critical", created_at: iso(2) }),
    incident(6, { status: "resolved", resolved_at: iso(20) }),
  ];
  assert.deepEqual(sortIncidents(list).map((i) => i.id), [5, 4, 3, 2, 6, 1]);
});

test("durations read in the largest units that matter", () => {
  assert.equal(duration(45_000), "45s");
  assert.equal(duration(12 * 60_000), "12 min");
  assert.equal(duration(185 * 60_000), "3 h 5 min");
  assert.equal(duration(120 * 60_000), "2 h");
  assert.equal(duration(52 * 3_600_000), "2 d 4 h");
  assert.equal(duration(null), "–");
  assert.equal(duration(-5), "–");
});

test("an incident lasts until it is resolved, or until now", () => {
  assert.equal(lasted(incident(1, { status: "resolved", resolved_at: iso(30) }), T0 + 999 * 60_000), 30 * 60_000);
  assert.equal(lasted(incident(1, { status: "open" }), T0 + 7 * 60_000), 7 * 60_000);
});

test("Home finds the unresolved incident of an issue and maps its severity", () => {
  const list = [incident(1, { issue_id: "svc-a", status: "resolved" }), incident(2, { issue_id: "svc-a", status: "acknowledged" })];
  assert.equal(activeIncidentFor(list, "svc-a")?.id, 2);
  assert.equal(activeIncidentFor(list, "svc-b"), undefined);
  assert.equal(activeIncidentFor(null, "svc-a"), undefined);
  assert.equal(severityFromIssue("critical"), "critical");
  assert.equal(severityFromIssue("warning"), "high");
  assert.equal(severityFromIssue("info"), "low");
});

test("the filter narrows by status group, severity and text", () => {
  const list = [
    incident(1, { status: "open", severity: "critical", title: "Checkout 5xx" }),
    incident(2, { status: "resolved", severity: "low", assignee: "dana" }),
    incident(3, { status: "acknowledged", severity: "high", service: "orders" }),
  ];
  assert.deepEqual(filterIncidents(list, { status: "active", severity: "", text: "" }).map((i) => i.id), [1, 3]);
  assert.deepEqual(filterIncidents(list, { status: "all", severity: "low", text: "" }).map((i) => i.id), [2]);
  assert.deepEqual(filterIncidents(list, { status: "all", severity: "", text: "ORDERS" }).map((i) => i.id), [3]);
  assert.deepEqual(filterIncidents(list, { status: "all", severity: "", text: "dana" }).map((i) => i.id), [2]);
});
