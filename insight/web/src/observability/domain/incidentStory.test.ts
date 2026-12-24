import assert from "node:assert/strict";
import type { ObsEvent, ObsIncident } from "../api/observability.ts";
import { incidentReport, incidentStory, lastChange, storyMarks, worstTone, relative, storyRange, storyWindow } from "./incidentStory.ts";

const T = Date.parse("2026-12-24T10:00:00Z");
const iso = (min: number) => new Date(T + min * 60_000).toISOString();
const incident: ObsIncident = {
  id: 7, title: "payments: errors *up*", service: "payments", severity: "critical", status: "resolved", assignee: "arif", summary: "Calls time out.\nOne order in twelve.",
  created_by: "rian", created_at: iso(0), updated_at: iso(40), acknowledged_at: iso(4), resolved_at: iso(40),
  timeline: [{ time: iso(0), by: "rian", kind: "opened", text: "critical" }, { time: iso(4), by: "arif", kind: "acknowledged" }, { time: iso(20), by: "arif", kind: "note", text: "Rolled back" }, { time: iso(40), by: "arif", kind: "resolved" }],
};
const event = (min: number, kind: string, severity: string, title: string, over: Partial<ObsEvent> = {}): ObsEvent => ({ time: iso(min), kind, severity, title, detail: "", service: "", ...over });

const w = storyWindow(incident, T + 5 * 3_600_000);
assert.deepEqual([w.from, w.to, w.ended], [T - 3_600_000, T + 55 * 60_000, T + 40 * 60_000]);
assert.equal(storyRange(w), `abs:${T / 1000 - 3600}-${T / 1000 + 3300}`);
// A running one ends now, in whole minutes; a long one stops after a day.
assert.equal(storyRange(storyWindow({ ...incident, status: "open", resolved_at: undefined }, T + 90_500)), `abs:${T / 1000 - 3600}-${T / 1000 + 60}`);
assert.equal(storyWindow({ ...incident, status: "open" }, T + 90 * 3_600_000).to, T + 23 * 3_600_000);

const story = incidentStory(incident, w, [
  event(-3, "deploy", "info", "payments v2 started serving", { service: "payments" }),
  event(-1, "deploy", "info", "catalog v9 started serving", { service: "catalog" }),
  event(-90, "deploy", "info", "too early", { service: "payments" }),
  event(9, "k8s", "warn", "Pod payments-abc12 BackOff"),
  event(5, "k8s", "warn", "Pod payments-abc12 BackOff"),
  event(6, "k8s", "info", "Deployment payments-worker scaled", { reason: "ScalingReplicaSet" }),
], [
  { monitor_id: 1, monitor: "Error rate", group: "payments", from: "ok", to: "critical", value: 7, at: iso(1) },
  { monitor_id: 1, monitor: "Error rate", group: "payments", from: "critical", to: "no_data", value: null, at: iso(2) },
]);
assert.deepEqual(story.map((s) => [s.lane, s.title, s.count, s.own]), [
  ["change", "payments v2 started serving", 1, true],
  ["change", "catalog v9 started serving", 1, false],
  ["team", "rian opened it as critical", 1, true],
  ["trouble", "Error rate (payments): critical", 1, true],
  ["team", "arif acknowledged it", 1, true],
  ["trouble", "Pod payments-abc12 BackOff", 2, true],
  ["change", "Deployment payments-worker scaled", 1, false],
  ["team", "arif noted", 1, true],
  ["team", "arif resolved it", 1, true],
]);
// Its own release is named before a later one of another service.
assert.equal(lastChange(story, w)?.title, "payments v2 started serving");
assert.equal(lastChange(story.filter((s) => !s.own), w)?.title, "catalog v9 started serving");
assert.equal(lastChange([], w), null);
// Pods scaled by a release are not the change; scaled on their own they are.
const scaled = event(-2, "k8s", "info", "Deployment payments ScalingReplicaSet", { reason: "ScalingReplicaSet" });
assert.equal(lastChange(incidentStory(incident, w, [event(-3, "deploy", "info", "payments v2 started serving", { service: "payments" }), scaled], []), w)?.title, "payments v2 started serving");
assert.equal(lastChange(incidentStory(incident, w, [scaled], []), w)?.title, "Deployment payments ScalingReplicaSet");
assert.equal(relative(T - 180_000, T), "3 min before");
assert.equal(relative(T + 10_000, T), "as it was opened");

const report = incidentReport(incident, w, story, T);
assert.match(report, /^# Incident 7: payments: errors \\\*up\\\*\n/);
assert.match(report, /- Resolved: 2026-12-24 10:40 UTC, after 40 min/);
assert.match(report, /- Last change before it: payments v2 started serving, 3 min before/);
assert.match(report, /- 2026-12-24 10:05 UTC Pod payments-abc12 BackOff \(2 times, last 10:09 UTC\)/);
assert.match(report, /arif noted: Rolled back/);
assert.match(report, /Calls time out\.\n\nOne order in twelve\./);

// Marks a minute apart are one in the worst tone; one half an hour later stands alone.
const near = incidentStory(incident, w, [event(-40, "k8s", "warning", "a"), event(-39, "k8s", "critical", "b"), event(-10, "k8s", "warning", "c")], []).filter((s) => s.lane === "trouble");
assert.deepEqual(storyMarks(near, w).map((m) => m.map((s) => s.title)), [["a", "b"], ["c"]]);
assert.equal(worstTone(storyMarks(near, w)[0]!), "bad");
