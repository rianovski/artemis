import assert from "node:assert/strict";
import type { ObsSiemRuleRow, ObsSiemSignal } from "../api/observability.ts";
import { EMPTY_RULE, ago, noisiestSignals, ruleDraftProblem, ruleCell, ruleFields, ruleHealth, siemFacets, siemSummary, signalFields, signalSource, signalTarget, sortRules, sortSignals, statusText, tacticCoverage, trendGaps } from "./observabilitySiem.ts";
import { matchesQuery, parseQuery } from "./observabilityQuery.ts";

const base: ObsSiemSignal = {
  id: 1, cluster: "c", namespace: "shop", workload: "api", rule: "TD-003", title: "Program run from a temporary directory", severity: "high",
  tactic: "Command and Control", technique_id: "T1105", technique: "Ingress Tool Transfer", status: "open", resolution: "", assignee: "",
  suppressed_until: null, first_seen: "2026-11-10T01:00:00Z", last_seen: "2026-11-10T05:00:00Z", matches: 12, suppressed_matches: 0,
  entities: { pods: [{ name: "api-1", count: 12 }], nodes: [], binaries: [{ name: "/tmp/yarn--1/node", count: 12 }], parents: [] }, updated_at: "2026-11-10T05:00:00Z",
};
const signals: ObsSiemSignal[] = [
  base,
  { ...base, id: 2, rule: "TD-008", title: "Known crypto-miner", severity: "critical", tactic: "Impact", assignee: "ana", status: "review", first_seen: "2026-11-09T01:00:00Z" },
  { ...base, id: 3, rule: "TD-004", severity: "medium", status: "closed", resolution: "benign", last_seen: "2026-11-10T06:00:00Z" },
];

assert.deepEqual(sortSignals(signals).map((s) => s.id), [2, 1, 3], "open first, then severity");

// One rule on one workload making nearly all the noise is one decision.
const loud = { ...base, id: 9, matches: 1678, entities: { ...base.entities, binaries: [{ name: "/bin/sh", count: 3 }, { name: "/tmp/x/node", count: 1675 }] } };
const noisy = noisiestSignals([...signals, loud, { ...base, id: 10, matches: 60, status: "closed" as const }]);
assert.deepEqual(noisy.map((n) => [n.signal.id, n.share, n.program]), [[9, 99, "/tmp/x/node"]], "open only, worst first, its main program");
assert.deepEqual(noisiestSignals(signals), [], "a dozen detections is not noise");
const summary = siemSummary(signals);
assert.deepEqual([summary.open, summary.critical, summary.high, summary.unassigned, summary.review, summary.closed], [2, 1, 1, 1, 1, 1]);
assert.equal(summary.oldestOpen, "2026-11-09T01:00:00Z");

// The Detections chart says what it leaves out, and nothing when it is whole.
const line = [{ name: "high", points: [{ t: 1, v: 1 }] }];
const day = (iso: string) => iso.slice(0, 10);
const from = "2026-12-23T12:05:00Z";
assert.deepEqual(trendGaps({ trend: line }, day), { unread: "", earlier: "" }, "an API without these fields");
assert.deepEqual(trendGaps({ trend: line, trend_missing: [], trend_rules_uncounted: false }, day), { unread: "", earlier: "" });
assert.equal(trendGaps({ trend: line, trend_missing: ["agents"] }, day).unread, "What the agents detected over time could not be read right now, so the chart leaves it out.");
assert.equal(trendGaps({ trend: line, trend_missing: ["rules"] }, day).unread, "What detection rules found over time could not be read right now, so the chart leaves it out.");
assert.equal(trendGaps({ trend: [], trend_missing: ["agents"] }, day).unread, "What the agents detected over time could not be read right now, so there is no chart.");
assert.equal(trendGaps({ trend: [], trend_missing: ["agents", "rules"] }, day).unread, "Detections over time could not be read right now, so there is no chart.");
assert.equal(trendGaps({ trend: line, trend_rules_uncounted: true, trend_rules_from: from }, day).earlier, "What detection rules found is on this chart from 2026-12-23 on. The time of earlier detections was not kept.");
assert.equal(trendGaps({ trend: line, trend_rules_uncounted: true }, day).earlier, "What detection rules found is not on this chart: the time of those detections was not kept.");
assert.equal(trendGaps({ trend: [], trend_rules_uncounted: true }, day).earlier, "", "no chart to add this to");

const facets = siemFacets(signals);
assert.deepEqual(facets.find((f) => f.key === "status")!.values.map((v) => v.value), ["open", "review", "closed"]);
assert.deepEqual(facets.find((f) => f.key === "severity")!.values.map((v) => v.value), ["critical", "high", "medium"]);
assert.equal(facets.find((f) => f.key === "assignee")!.labels!.none, "Unassigned");

const match = (q: string) => signals.filter((s) => matchesQuery(signalFields(s), parseQuery(q))).map((s) => s.id);
assert.deepEqual(match("status:open"), [1]);
assert.deepEqual(match("-status:closed severity:critical"), [2]);
assert.deepEqual(match("assignee:none"), [1, 3]);
assert.deepEqual(match("yarn"), [1, 2, 3], "free text reads the programs");

assert.equal(statusText(signals[2]), "Closed · benign");
assert.equal(statusText(signals[1]), "Under review");
assert.equal(ago("2026-11-10T05:00:00Z", Date.parse("2026-11-10T05:30:00Z")), "30 min");
assert.equal(ago("2026-11-07T05:00:00Z", Date.parse("2026-11-10T05:00:00Z")), "3 d");


// Detection-rule signals (S1): source facet, hosts and cluster objects, users and addresses in the search.
{
  const host = { ...base, id: 20, rule: "SH-002", namespace: "", workload: "vm-db1", title: "SSH login after repeated failures",
    entities: { pods: [], nodes: [], binaries: [], parents: [], users: [{ name: "deploy", count: 1 }], ips: [{ name: "203.0.113.9", count: 6 }], paths: [] } };
  const binding = { ...base, id: 21, rule: "SP-002", namespace: "", workload: "crb-*" };
  assert.equal(signalSource("TD-003"), "Runtime");
  assert.equal(signalSource("CR-12"), "Custom rule");
  assert.deepEqual(signalTarget(host), { kind: "host", name: "vm-db1", label: "host" });
  assert.equal(signalTarget(binding).kind, "cluster");
  assert.equal(signalTarget(base).kind, "workload");
  const azure = { ...base, rule: "SC-002", namespace: "azure.shop", workload: "vm-erp-1" };
  assert.deepEqual(signalTarget(azure), { kind: "cloud", name: "vm-erp-1", label: "Azure" });
  assert.equal(signalFields(azure).namespace, "none", "the made-up namespace is not shown");
  const all = [...signals, host, binding];
  const facets2 = siemFacets(all);
  assert.deepEqual(facets2.find((f) => f.key === "source")!.values.map((v) => v.value).sort(), ["Hosts", "Posture change", "Runtime"]);
  assert.equal(facets2.find((f) => f.key === "namespace")!.labels!.none, "Hosts, cluster and cloud");
  const find = (q: string) => all.filter((s) => matchesQuery(signalFields(s), parseQuery(q))).map((s) => s.id);
  assert.deepEqual(find("203.0.113.9"), [20], "free text reads addresses");
  assert.deepEqual(find("source:Hosts"), [20]);
  assert.deepEqual(find("namespace:none"), [20, 21]);
}
{
  const now = Date.parse("2026-12-15T10:00:00Z");
  const row = (over: Partial<ObsSiemRuleRow>): ObsSiemRuleRow => ({
    id: "SH-001", title: "SSH password guessing", severity: "medium", tactic: "Credential Access", technique_id: "T1110", technique: "Brute Force",
    what: "", why: "", check: [], contain: [], benign: "", kind: "threshold", source: "hosts", window_minutes: 10, threshold: 20, logic: "", default_on: true,
    built_in: true, source_label: "Host logs", enabled: true, open_signals: 0, signals_24h: 0, ...over,
  });
  assert.equal(ruleHealth(row({ enabled: false }), now).text, "Off");
  assert.equal(ruleHealth(row({}), now).text, "Waiting");
  assert.equal(ruleHealth(row({ state: { rule: "SH-001", last_ok: "2026-12-15T09:55:00Z", failures: 0, duration_ms: 10, signals: 0 } }), now).text, "Running");
  assert.equal(ruleHealth(row({ state: { rule: "SH-001", last_ok: "2026-12-15T09:00:00Z", failures: 0, duration_ms: 10, signals: 0 } }), now).text, "Late");
  assert.equal(ruleHealth(row({ state: { rule: "SH-001", last_ok: "2026-12-15T09:55:00Z", failures: 1, last_error: "busy", duration_ms: 10, signals: 0 } }), now).text, "Failing");
  const paused = ruleHealth(row({ state: { rule: "SH-001", failures: 3, paused_until: "2026-12-15T10:05:00Z", last_error: "timeout", duration_ms: 10, signals: 0 } }), now);
  assert.equal(paused.text, "Paused");
  assert.match(paused.detail!, /3 failed runs in a row; tries again in 5 min\. timeout/);
  const custom = row({ id: "CR-2", title: "A custom", built_in: false });
  assert.deepEqual(sortRules([custom, row({ id: "SP-001" }), row({ id: "SE-001" })]).map((r) => r.id), ["SE-001", "SP-001", "CR-2"]);
  assert.deepEqual(sortRules([row({ id: "SA-001" }), row({ id: "SP-001", signals_24h: 2 }), row({ id: "SE-001", open_signals: 1 })]).map((r) => r.id), ["SE-001", "SP-001", "SA-001"]);
  assert.equal(ruleCell(row({ severity: "high", open_signals: 2 }), now), "bad");
  assert.equal(ruleCell(row({ enabled: false, severity: "low", open_signals: 1 }), now), "low"); // turned off, still to triage
  assert.equal(ruleCell(row({ enabled: false }), now), "off");
  assert.equal(ruleCell(row({}), now), "quiet");
  assert.equal(ruleCell(row({ state: { rule: "SH-001", last_ok: "2026-12-15T09:00:00Z", failures: 0, duration_ms: 10, signals: 0 } }), now), "problem");
  assert.deepEqual(tacticCoverage([row({ open_signals: 3 }), row({ id: "SH-002", enabled: false })], ["Discovery", "Credential Access"]).map((c) => [c.tactic, c.rules.length, c.on, c.open]),
    [["Discovery", 0, 0, 0], ["Credential Access", 2, 1, 3]]);
  assert.equal(ruleFields(custom).origin, "custom");
  const windows = [5, 10, 15, 30, 60];
  assert.equal(ruleDraftProblem({ ...EMPTY_RULE, title: "Card declined", query: "\"card declined\"" }, windows), "");
  assert.match(ruleDraftProblem({ ...EMPTY_RULE, title: "x", query: "a" }, windows), /title/);
  assert.match(ruleDraftProblem({ ...EMPTY_RULE, title: "Card", query: " " }, windows), /search is empty/);
  assert.match(ruleDraftProblem({ ...EMPTY_RULE, title: "Card", query: "a", threshold: 0 }, windows), /threshold/);
  assert.match(ruleDraftProblem({ ...EMPTY_RULE, title: "Card", query: "a", technique_id: "1110" }, windows), /technique id/);
}

console.log("Observability SIEM test: PASS");
