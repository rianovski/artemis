import assert from "node:assert/strict";
import type { ObsWorkspace } from "../api/observability.ts";
import { agentProjectId, appKeysOf, appKeyState, clusterProjectTree, coversText, groupOf, namespaceAssignments, namespaceChoices, namespaceMoves, groupWorkspaces, hubAppsLine, projectLabel, projectPair, setupViewFor, slugify, takesMobile, takesWebRum, UNASSIGNED, workspaceKey } from "./observabilityWorkspaces.ts";

const base = { namespaces: [], pods: 0, services: 0, hosts: 0 };
const list: ObsWorkspace[] = [
  { ...base, cluster: "demo-prod", project: "demo-prod", registered: false, reporting: true },
  { ...base, cluster: "mobile", project: "demo-shop-android", registered: true, reporting: false, kind: "mobile", project_name: "DemoShop Android", workspace_slug: "demo-shop", workspace_name: "DemoShop" },
  { ...base, cluster: "demo-shop-dev", project: "demo-shop-dev", registered: true, reporting: true, kind: "agent", project_name: "demo-shop-dev", workspace_slug: "demo-shop", workspace_name: "DemoShop" },
  { ...base, cluster: "shop-k3s", project: "shop-platform", registered: true, reporting: true, kind: "agent", project_name: "Platform", workspace_slug: "acme", workspace_name: "Acme Platform" },
];

{
  const groups = groupWorkspaces(list);
  assert.deepEqual(groups.map((g) => g.name), ["Acme Platform", "DemoShop", "Unassigned"], "workspaces by name, Unassigned last");
  assert.deepEqual(groups[1]!.projects.map(projectLabel), ["demo-shop-dev", "DemoShop Android"]);
  assert.equal(groupOf(groups, "mobile/demo-shop-android")?.key, "demo-shop");
  assert.equal(groupOf(groups, "demo-prod/demo-prod")?.key, UNASSIGNED);
  assert.equal(workspaceKey(list[0]!), "demo-prod/demo-prod");
  console.log("Observability workspace grouping: PASS");
}

{
  assert.equal(projectLabel(list[3]!), "Platform (shop-platform · shop-k3s)", "a named cluster project keeps its pair");
  assert.equal(projectLabel(list[0]!), "demo-prod · demo-prod", "an unassigned pair reads as before");
  assert.equal(slugify("  Demo / Workshop "), "demo-workshop");
  assert.equal(slugify("a".repeat(70)), "a".repeat(63));
  assert.equal(projectPair("mobile", "Orders Android"), "mobile/orders-android");
  assert.equal(projectPair("web", "!!!"), "");
  assert.equal(projectPair("agent", "x", "demo-shop-dev"), "demo-shop-dev/demo-shop-dev", "project label defaults to the cluster");
  assert.equal(projectPair("agent", "x", "shared", "payments"), "shared/payments");
  assert.equal(setupViewFor("mobile"), "mobile");
  assert.equal(setupViewFor("web"), "rum");
  assert.equal(setupViewFor("agent"), null);
  console.log("Observability project pairs: PASS");
}

{
  const now = Date.parse("2026-11-12T10:00:00Z");
  assert.equal(appKeyState({}, now), "active");
  assert.equal(appKeyState({ expires_at: "2026-11-13T00:00:00Z" }, now), "expiring", "a key on its way out still works");
  assert.equal(appKeyState({ expires_at: "2026-11-12T09:00:00Z" }, now), "expired");
  assert.equal(appKeyState({ expires_at: "2026-11-13T00:00:00Z", revoked_at: "2026-11-12T09:00:00Z" }, now), "revoked", "revoked wins");
}

{
  const now = Date.parse("2026-11-12T10:00:00Z");
  const recent = "2026-11-12T09:59:30Z";
  assert.equal(hubAppsLine(undefined, now), null);
  assert.equal(hubAppsLine({ revision: "a", applied_revision: "a", last_seen_at: recent }, now)?.tone, "ok");
  assert.equal(hubAppsLine({ revision: "b", applied_revision: "a", last_seen_at: recent }, now)?.tone, "waiting");
  assert.match(hubAppsLine({ revision: "b", applied_revision: "", last_seen_at: recent }, now)?.text ?? "", /newer hub/, "an older hub never reports a revision");
  assert.equal(hubAppsLine({ revision: "b", applied_revision: "a", last_seen_at: "2026-11-12T09:00:00Z" }, now)?.tone, "warning");
  assert.equal(hubAppsLine({ revision: "b", applied_revision: "a", last_seen_at: null }, now)?.tone, "warning");
}

// Web RUM lives in web projects and in cluster projects it was joined to.
assert.equal(takesWebRum({ kind: "web" }), true);
assert.equal(takesWebRum({ kind: "agent" }), false, "a cluster takes none until it holds a key or a site");
assert.equal(takesWebRum({ kind: "agent", origins: ["https://shop.example.com"] }), true);
assert.equal(takesWebRum({ kind: "agent", keys: [{}] }), true);
assert.equal(takesWebRum({ kind: "mobile", keys: [{}] }), false);
assert.equal(takesWebRum({ kind: "agent", keys: [{ kind: "mobile" }] }), false, "a cluster's mobile key is not web RUM");

// A mobile app lives in a mobile project or in a cluster project it was joined to.
assert.equal(takesMobile({ kind: "mobile" }), true);
assert.equal(takesMobile({ kind: "agent", keys: [{ kind: "web" }], settings: { hash_user_ids: true } }), false, "web RUM and user hashing are not a mobile app");
assert.equal(takesMobile({ kind: "agent", keys: [{ kind: "mobile" }] }), true);
assert.equal(takesMobile({ kind: "agent", settings: { r8_project: "Team/App" } }), true, "its settings stay after its keys are revoked");
assert.equal(takesMobile({ kind: "web", keys: [{ kind: "web" }] }), false);
{
  const cluster = { kind: "agent" as const, keys: [{ id: 1, kind: "web" as const }, { id: 2, kind: "mobile" as const }, { id: 3 }] };
  assert.deepEqual(appKeysOf(cluster, "web").map((k) => k.id), [1, 3], "a cluster's keys of one app; an unmarked key is web");
  assert.deepEqual(appKeysOf(cluster, "mobile").map((k) => k.id), [2]);
  assert.deepEqual(appKeysOf({ kind: "mobile", keys: [{ id: 4 }] }, "mobile").map((k) => k.id), [4]);
  assert.deepEqual(appKeysOf({ kind: "mobile", keys: [{ id: 4 }] }, "web"), []);
}

{
  const project = (id: number, name: string, project: string, namespaces: string[], cluster = "demo-shop-dev") =>
    ({ id, workspace_id: 1, kind: "agent" as const, name, cluster, project, created_by: "", created_at: "", namespaces });
  const a = project(1, "Project A", "project-a", ["ns-1", "ns-2", "ns-3"]);
  const b = project(2, "Project B", "project-b", ["ns-4", "ns-5"]);
  const fallback = project(3, "DemoShop dev", "demo-shop-dev", []);
  const web = { id: 4, workspace_id: 1, kind: "web" as const, name: "Web", cluster: "web", project: "web", created_by: "", created_at: "" };
  const seen = {
    "demo-shop-dev": [
      { name: "ns-1", pods: 3 }, { name: "ns-2", pods: 1 }, { name: "ns-4", pods: 2 },
      { name: "ns-6", pods: 4, project: "project-b" }, { name: "ns-3", pods: 1, project: "project-c" },
      { name: "ns-7", pods: 1 }, { name: "kube-system", pods: 9, system: true },
    ],
  };
  const tree = clusterProjectTree([a, b, fallback, web], seen);
  assert.equal(tree.length, 1, "web projects are not clusters");
  const of = (name: string) => tree[0]!.projects.find((p) => p.project.name === name)!.namespaces.map((n) => `${n.name}:${n.by}`);
  assert.deepEqual(of("Project A"), ["ns-1:chosen", "ns-2:chosen"], "a label moves ns-3 away from what was chosen");
  assert.deepEqual(of("Project B"), ["ns-4:chosen", "ns-5:chosen", "ns-6:label"], "chosen but not seen yet is kept, a labelled one joins");
  assert.deepEqual(of("DemoShop dev"), ["ns-7:default"], "the rest goes to the cluster's default project");
  assert.deepEqual(tree[0]!.unregistered.map((n) => `${n.name}>${n.project}`), ["ns-3>project-c"]);
  assert.deepEqual(clusterProjectTree([a, b], seen)[0]!.unassigned.map((n) => n.name), ["ns-7"], "no default project: the rest is unassigned");

  const choices = namespaceChoices(b, [a, b, fallback], seen["demo-shop-dev"]);
  assert.deepEqual(choices.map((c) => `${c.name}:${c.state}${c.owner ? ">" + c.owner : ""}`),
    ["ns-1:other>Project A", "ns-2:other>Project A", "ns-3:label>project-c", "ns-4:mine", "ns-5:mine", "ns-6:label>project-b", "ns-7:free"]);
  console.log("Observability projects by namespace: PASS");
}

{
  assert.equal(agentProjectId("Demo Shop SIT", "demo-shop-dev", true), "demo-shop-sit");
  assert.equal(agentProjectId("Demo Shop SIT", "demo-shop-dev", false), "demo-shop-dev");
  const p = (id: number, project: string) => ({ id, workspace_id: 1, kind: "agent" as const, name: project, cluster: "c1", project, created_by: "", created_at: "" });
  const owner = (name: string, by: "label" | "chosen" | "default") => ({ name, pods: 1, project: "x", by });
  assert.equal(coversText(p(1, "c1"), [owner("a", "default"), owner("b", "default")]), "2 namespaces: a, b", "the cluster's own project lists what reaches it");
  assert.equal(coversText(p(1, "c1"), [owner("a", "default"), owner("b", "default")], (n) => n === "a"), "1 namespace: a", "an unsent namespace is left out");
  assert.equal(coversText(p(2, "sit"), [owner("a", "chosen"), owner("b", "label"), owner("c", "chosen"), owner("d", "chosen")]), "4 namespaces: a, b, c +1");
  assert.equal(coversText(p(2, "sit"), [owner("a", "chosen"), owner("b", "chosen")], (n) => n === "a"), "1 namespace: a · 1 not sent");
  assert.equal(coversText(p(2, "sit"), [owner("a", "chosen")], () => false), "No namespace sent · 1 not sent");
  assert.equal(coversText(p(2, "sit"), []), "No namespace yet");
  console.log("Observability project covers: PASS");
}

{
  const p = (id: number, project: string, namespaces?: string[]) => ({ id, workspace_id: 1, kind: "agent" as const, name: project, cluster: "c1", project, namespaces, created_by: "", created_at: "" });
  const own = p(1, "c1"), a = p(2, "a", ["ns-1", "ns-2"]), b = p(3, "b", ["ns-3"]);
  const seen = [{ name: "ns-1", pods: 2 }, { name: "ns-2", pods: 1 }, { name: "ns-3", pods: 1 }, { name: "ns-4", pods: 5 }, { name: "ns-5", pods: 1, project: "b" }, { name: "kube-system", pods: 9, system: true }];
  assert.deepEqual(namespaceAssignments("c1", [own, a, b], seen).map((n) => `${n.name}:${n.projectId}${n.label ? "!" : ""}`),
    ["ns-1:2", "ns-2:2", "ns-3:3", "ns-4:0", "ns-5:3!"]);
  // ns-2 swaps from a to b, ns-3 from b to a, ns-4 joins a, ns-1 back to the cluster's own.
  const moves = namespaceMoves([a, b], new Map([["ns-1", 0], ["ns-2", 3], ["ns-3", 2], ["ns-4", 2]]));
  assert.deepEqual(moves, { shrink: [{ id: 2, namespaces: [] }, { id: 3, namespaces: [] }], grow: [{ id: 2, namespaces: ["ns-3", "ns-4"] }, { id: 3, namespaces: ["ns-2"] }] });
  assert.deepEqual(namespaceMoves([a, b], new Map([["ns-1", 2], ["ns-2", 2], ["ns-3", 3]])), { shrink: [], grow: [] }, "nothing changed");
  console.log("Observability namespace moves: PASS");
}
