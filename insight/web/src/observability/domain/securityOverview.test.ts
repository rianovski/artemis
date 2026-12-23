import assert from "node:assert/strict";
import type { ObsOverviewAction, ObsOverviewSource, ObsOverviewTotals } from "../api/observability.ts";
import { actionGo, missingNote, overviewSummary, securityTabOf, sourceNotices } from "./securityOverview.ts";

// The tab: its own, else where its posture view or open check lives (older links), else Overview.
assert.equal(securityTabOf({}), "overview");
assert.equal(securityTabOf({ tab: "threats" }), "threats");
assert.equal(securityTabOf({ tab: "nonsense" }), "overview", "an unknown tab opens the Overview");
assert.equal(securityTabOf({ posture: "misconfigurations" }), "misconfigurations", "a link from before the tabs");
assert.equal(securityTabOf({ posture: "cluster" }), "misconfigurations");
assert.equal(securityTabOf({ check: "AE-017" }), "misconfigurations", "an open check lives under Misconfigurations");
assert.equal(securityTabOf({ posture: "images" }), "vulnerabilities");
assert.equal(securityTabOf({ tab: "decisions", posture: "cluster" }), "decisions", "the tab wins");

const action = (view: ObsOverviewAction["view"], target?: string): ObsOverviewAction => ({ kind: "kev", severity: "critical", title: "t", detail: "d", view, target, reasons: [] });
assert.deepEqual(actionGo(action("vulnerabilities", "CVE-2024-3094")), { tab: "vulnerabilities", entity: { kind: "cve", id: "CVE-2024-3094" } }, "a vulnerability opens its CVE");
assert.deepEqual(actionGo(action("signals", "42")), { signal: 42 }, "a signal opens on the Signals page");
assert.deepEqual(actionGo(action("signals", "x")), { tab: "threats" }, "a signal without an id falls back to Threats");
assert.deepEqual(actionGo(action("cluster")), { tab: "misconfigurations", posture: "cluster" });
assert.deepEqual(actionGo(action("decisions")), { tab: "decisions" });

assert.equal(missingNote([]), "");
assert.equal(missingNote(["sla"]), "Fix windows could not be read right now, so the lists below leave it out.");
assert.equal(missingNote(["kev"]), "The list of known exploited vulnerabilities (CISA KEV) could not be read right now, so the lists below leave it out.");
assert.equal(missingNote(["vulnerabilities", "cluster", "signals"]), "The vulnerability ranking, cluster objects and security signals could not be read right now, so the lists below leave them out.");

const source = (name: string, state: ObsOverviewSource["state"]): ObsOverviewSource => ({ name, label: name, state, at: null, note: "" });
assert.deepEqual(sourceNotices([source("posture", "ok"), source("threat", "off"), source("vulnerabilities", "stopped"), source("signals", "stale")]).map((s) => s.name),
  ["vulnerabilities", "signals", "threat"], "worst first, healthy ones left out");

const none: ObsOverviewTotals = { known_exploited: 0, exposed_known_exploited: 0, critical: 0, high: 0, misconfig_high: 0, cluster_high: 0, open_signals: 0, overdue: 0, expiring_decisions: 0 };
assert.deepEqual(overviewSummary(none), []);
assert.deepEqual(overviewSummary({ ...none, known_exploited: 3, exposed_known_exploited: 2, open_signals: 1, overdue: 1200, expiring_decisions: 1 }),
  ["3 known exploited vulnerabilities (2 reached from outside)", "1 signal not closed", "1,200 findings past the fix window", "1 accepted risk ending within 14 days"]);
