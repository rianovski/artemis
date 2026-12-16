import assert from "node:assert/strict";
import type { ObsProject, ObsRegisteredWorkspace } from "../api/observability.ts";
import { hostsStatus, SETUP_ITEMS, addedStatus, apmCoverage, apmStatus, inWorkspace, isSetupItem, setupLink, setupStatus, workspaceForLink } from "./observabilitySetupCatalog.ts";

const item = (id: string) => SETUP_ITEMS.find((i) => i.id === id)!;
const project = (id: number, kind: ObsProject["kind"], cluster: string, name: string, keys: ObsProject["keys"] = []): ObsProject =>
  ({ id, workspace_id: 1, kind, name, cluster, project: name, created_by: "", created_at: "", keys });
const key = (revoked = false) => ({ id: 1, project_id: 1, hint: "aem_1234", created_by: "", created_at: "", ...(revoked ? { revoked_at: "2026-11-01T00:00:00Z" } : {}) });
const ws = (projects: ObsProject[]): ObsRegisteredWorkspace => ({ id: 7, slug: "demo-shop", name: "DemoShop", created_by: "", created_at: "", projects, teams: [] });

const demoShop = ws([
  project(1, "agent", "demo-shop-dev", "demo-shop-dev"),
  project(2, "agent", "demo-shop-prod", "demo-shop-prod"),
  project(3, "web", "web", "demo-shop-web", [key()]),
  project(4, "mobile", "mobile", "demo-shop-android", [key(true)]),
]);
const reporting = new Set(["demo-shop-dev/demo-shop-dev", "web/demo-shop-web"]);

assert.deepEqual(setupStatus(item("kubernetes"), demoShop, reporting), { tone: "ok", text: "1 of 2 clusters reporting" });
assert.deepEqual(setupStatus(item("web-rum"), demoShop, reporting), { tone: "ok", text: "1 web app reporting" });
assert.deepEqual(setupStatus(item("mobile"), demoShop, reporting), { tone: "warn", text: "1 app · one has no key" }, "a revoked key is no key");
assert.deepEqual(setupStatus(item("web-rum"), demoShop, new Set()), { tone: "warn", text: "1 web app · no data yet" });
assert.deepEqual(setupStatus(item("web-rum"), ws([]), reporting), { tone: "none", text: "Not set up" });
assert.deepEqual(setupStatus(item("web-rum"), undefined, reporting), { tone: "none", text: "Not set up" });
assert.equal(setupStatus(item("apm-sdk"), demoShop, reporting).tone, "info", "a guide has no status");

assert.equal(workspaceForLink([demoShop], "7", null), demoShop);
assert.equal(workspaceForLink([demoShop], "demo-shop", null), demoShop);
assert.equal(workspaceForLink([demoShop], null, "web/demo-shop-web"), demoShop, "a page's pair finds its workspace");
assert.equal(workspaceForLink([demoShop], null, "x/y"), undefined);

assert.ok(isSetupItem("web-rum"));
assert.ok(!isSetupItem("instrument"));
assert.equal(setupLink("web-rum", { cluster: "web", project: "demo-shop-web" }), "/configuration/observability?tab=setup&item=web-rum&ws=web%2Fdemo-shop-web");
assert.equal(setupLink("apm-sdk", undefined, { service: "api" }), "/configuration/observability?tab=setup&item=apm-sdk&service=api");

// Auto-instrumentation, counted like the APM tab's pills: instrumented, to restart, the rest not.
{
  const w = (name: string, action: string, pods: number, current: number) => ({ namespace: "a", kind: "Deployment", name, pods, tracer: "", action, current });
  const report = (namespaces: string[], workloads: ReturnType<typeof w>[]) => ({
    cluster: "c", policy: { revision: 1, namespaces, overrides: {} }, applied_revision: 1, webhook: null, workloads, restart: null, restart_done: null,
    detected: [], detected_read: true, namespaces: [], version: "0.18.8", last_seen_at: null, languages: [], planned: [],
  });
  const cov = apmCoverage([report(["a", "b"], [w("java", "inject-java", 2, 2), w("go", "skip", 3, 3), w("old", "inject-nodejs", 2, 1)]), report([], [w("x", "inject-java", 1, 1)])]);
  assert.deepEqual(cov, { clusters: 1, namespaces: 2, instrumented: 1, restart: 1 }, "a Go service with pods is not instrumented; namespaces off do not count");
  assert.deepEqual(apmStatus(cov), { tone: "warn", text: "2 namespaces · 1 workload to restart" });
  assert.deepEqual(apmStatus(apmCoverage([report(["a"], [w("java", "inject-java", 1, 1)])])), { tone: "ok", text: "1 namespace · 1 instrumented" });
  assert.deepEqual(apmStatus(apmCoverage([report(["a"], [w("go", "skip", 1, 1)])])), { tone: "warn", text: "1 namespace · nothing instrumented yet" });
  assert.deepEqual(apmStatus(apmCoverage([report([], [])])), { tone: "none", text: "Not turned on" });
  assert.equal(apmStatus(null).tone, "info", "unknown where the APM reports are not read (dev)");
}

// Databases and uptime: counted for the workspace's clusters only.
{
  assert.deepEqual(addedStatus("databases", 2), { tone: "ok", text: "2 databases" });
  assert.deepEqual(addedStatus("uptime", 0, 1), { tone: "ok", text: "1 Gatus connected" });
  assert.deepEqual(addedStatus("uptime", 3, 1), { tone: "ok", text: "3 checks · 1 Gatus connected" });
  assert.deepEqual(addedStatus("databases", 0), { tone: "none", text: "Not set up" });
  assert.equal(addedStatus("databases", null).tone, "info", "a list that could not be read says what it is");
  const agentPairs = demoShop.projects.filter((p) => p.kind === "agent").map((p) => ({ cluster: p.cluster, project: p.project, id: p.id }));
  const rows = [...agentPairs, { cluster: "other", project: "other", id: -1 }];
  assert.deepEqual(inWorkspace(rows, demoShop).map((r) => r.id), agentPairs.map((p) => p.id));
}

// The hosts card counts the workspace's groups and their hosts that checked in lately.
{
  const now = Date.parse("2026-11-24T10:00:00Z");
  const host = (name: string, seen: string | null) => ({ name, last_seen_at: seen }) as never;
  const hostWs = ws([project(9, "agent", "iis", "iis"), project(10, "agent", "demo-shop-dev", "demo-shop-dev")]);
  hostWs.projects[0]!.platform = "windows";
  assert.deepEqual(hostsStatus(null), { tone: "info", text: "Linux · Windows Server" });
  assert.deepEqual(hostsStatus([], demoShop, now), { tone: "none", text: "Not set up" });
  assert.deepEqual(hostsStatus([], hostWs, now), { tone: "warn", text: "1 group · no host yet" });
  const groups = [{ platform: "hosts", cluster: "iis", hosts: [host("web01", "2026-11-24T09:58:00Z"), host("web02", "2026-11-24T08:00:00Z")] },
    { platform: "hosts", cluster: "other", hosts: [host("x", "2026-11-24T09:59:00Z")] }] as never;
  assert.deepEqual(hostsStatus(groups, hostWs, now), { tone: "ok", text: "1 of 2 hosts reporting" });
  const stale = [{ platform: "hosts", cluster: "iis", hosts: [host("vm1", null)] }] as never;
  assert.deepEqual(hostsStatus(stale, hostWs, now), { tone: "warn", text: "1 host · none reporting" });
  // a Windows group is not a Kubernetes cluster
  assert.equal(setupStatus(item("kubernetes"), ws([hostWs.projects[0]!]), new Set(["iis/iis"])).text, "Not set up");
}
