import assert from "node:assert/strict";
import type { ObsAgentCluster } from "../api/observability.ts";
import { applyState, draftProblem, isSent, namespaceRows, policyFor, policySummary, samePolicy, unmonitored, validNamespace } from "./observabilityNamespaces.ts";

const base: ObsAgentCluster = {
  cluster: "shop-prod", desired_state: "run", auto_update: true, update_to: "", changed_by: "", changed_at: null,
  reported_state: "run", version: "v0.15.7", workloads: [], message: "", last_seen_at: null,
};

// The table says what is sent in one line.
assert.equal(policySummary({ mode: "all", namespaces: [], revision: 0 }), "All namespaces");
assert.equal(policySummary({ mode: "include", namespaces: ["a"], revision: 1 }), "Only 1 namespace");
assert.equal(policySummary({ mode: "exclude", namespaces: ["a", "b"], revision: 1 }), "All but 2 namespaces");

// A controller that never reported a revision predates the feature.
assert.equal(applyState(base), "default");
assert.equal(applyState({ ...base, namespace_policy: { mode: "include", namespaces: ["a"], revision: 2 } }), "unsupported");
assert.equal(applyState({ ...base, namespace_policy: { mode: "include", namespaces: ["a"], revision: 2 }, applied_namespace_revision: 1 }), "waiting");
assert.equal(applyState({ ...base, namespace_policy: { mode: "include", namespaces: ["a"], revision: 2 }, applied_namespace_revision: 2 }), "applied");

// Rows: seen plus chosen-but-unseen, system namespaces last.
const rows = namespaceRows([{ name: "kube-system", pods: 9, system: true }, { name: "shop", pods: 3 }], ["gone", "shop"]);
assert.deepEqual(rows.map((r) => `${r.name}:${r.unseen}:${r.system}`), ["gone:true:false", "shop:false:false", "kube-system:false:true"]);

// System namespaces are never sent; include/exclude invert the choice.
assert.equal(isSent({ mode: "all", namespaces: [] }, "kube-system", true), false);
assert.equal(isSent({ mode: "include", namespaces: ["shop"] }, "shop", false), true);
assert.equal(isSent({ mode: "include", namespaces: ["shop"] }, "api", false), false);
assert.equal(isSent({ mode: "exclude", namespaces: ["shop"] }, "shop", false), false);

// Under "include", new namespaces nobody chose are flagged.
assert.deepEqual(unmonitored({ mode: "include", namespaces: ["shop"], revision: 1 }, [{ name: "shop", pods: 1 }, { name: "new-app", pods: 2 }, { name: "kube-system", pods: 1, system: true }]), ["new-app"]);
assert.deepEqual(unmonitored({ mode: "exclude", namespaces: ["shop"], revision: 1 }, [{ name: "new-app", pods: 2 }]), []);

assert.ok(draftProblem("include", []));
assert.equal(draftProblem("exclude", []), null);
assert.equal(validNamespace("shop-prod"), true);
assert.equal(validNamespace("Shop"), false);
assert.equal(validNamespace("-shop"), false);

{
  const names = ["a", "b", "c"];
  assert.deepEqual(policyFor(names, new Set(["a", "c"]), false), { mode: "include", namespaces: ["a", "c"] });
  assert.deepEqual(policyFor(names, new Set(["a", "c"]), true), { mode: "exclude", namespaces: ["b"] });
  assert.deepEqual(policyFor(names, new Set(names), true), { mode: "all", namespaces: [] });
  assert.ok(samePolicy({ mode: "include", namespaces: ["c", "a"] }, { mode: "include", namespaces: ["a", "c"] }));
  assert.ok(!samePolicy({ mode: "include", namespaces: ["a"] }, { mode: "exclude", namespaces: ["a"] }));
  console.log("Observability namespace policy from the sent set: PASS");
}
