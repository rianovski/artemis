import assert from "node:assert/strict";
import { bucketLabel, ownKey, explorerQuery, funnelRates, groupsFor, measuresFor, vizsFor } from "./observabilityMobileExplorer.ts";

{
  assert.ok(!vizsFor("actions").includes("distribution"), "actions have no duration");
  assert.ok(vizsFor("resources").includes("distribution"));
  assert.deepEqual(measuresFor("sessions").map(([m]) => m), ["sessions", "users"], "a session is counted once");
  assert.deepEqual(measuresFor("views").map(([m]) => m), ["count", "sessions", "users", "p75", "p95"]);
  assert.ok(groupsFor("resources").some(([k]) => k === "status"));
  assert.ok(!groupsFor("views").some(([k]) => k === "status"), "status is a resource's");
}

{
  assert.deepEqual(explorerQuery({}), { type: "sessions", viz: "list", measure: "sessions" });
  assert.deepEqual(explorerQuery({ type: "actions", viz: "distribution", measure: "p75" }), { type: "actions", viz: "list", measure: "count" }, "impossible choices fall back");
  assert.deepEqual(explorerQuery({ type: "views", viz: "geomap", group: "screen" }), { type: "views", viz: "geomap", measure: "count", group: "country" });
  assert.deepEqual(explorerQuery({ type: "views", viz: "toplist", group: "screen" }).group, "screen");
  assert.equal(explorerQuery({ type: "views", viz: "list", group: "screen" }).group, undefined, "a list has no group");
  assert.deepEqual(explorerQuery({ type: "views", viz: "funnel", steps: ["a", "b", "c", "d", "e", "f", "g"] }).steps, ["a", "b", "c", "d", "e", "f"]);
  assert.deepEqual(explorerQuery({ with: ["crash"] }).with, ["crash"]);
  assert.equal(explorerQuery({ type: "views", with: ["crash"] }).with, undefined, "the toggles are the session list's");
}

{
  assert.equal(bucketLabel({ from: 0, to: 100 }), "0–100 ms");
  assert.equal(bucketLabel({ from: 500, to: 1000 }), "500 ms–1 s");
  assert.equal(bucketLabel({ from: 1000, to: 2500 }), "1–2.5 s");
  assert.equal(bucketLabel({ from: 10000, to: null }), "10 s+");
  const rates = funnelRates([{ name: "Home", sessions: 10 }, { name: "Cart", sessions: 4 }, { name: "Paid", sessions: 0 }, { name: "Done", sessions: 0 }]);
  assert.deepEqual(rates.map((r) => [r.ofFirst, r.ofPrevious]), [[1, null], [.4, .4], [0, 0], [0, null]], "no share of a step nobody reached");
}

{
  assert.equal(ownKey("region"), "custom.region");
  assert.equal(ownKey("flag.new_checkout"), "flag.new_checkout", "a flag keeps its own key");
}
