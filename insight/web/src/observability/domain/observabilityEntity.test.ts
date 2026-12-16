import assert from "node:assert/strict";
import { entityKey, panelsFromParam, panelsToParam, parseEntity, pushPanel, workloadOfPod, type PanelEntity } from "./observabilityEntity.ts";

// Every panel survives the address, odd characters included.
const panels: PanelEntity[] = [
  { kind: "pod", namespace: "shop", name: "api-7c9d8f6b5-x2k4q" },
  { kind: "workload", namespace: "shop", name: "api" },
  { kind: "namespace", name: "kube-public" },
  { kind: "node", name: "node-ddvsntr01" },
  { kind: "image", name: "registry.example.com/shop/api:1.2.3@sha256:abc" },
  { kind: "cve", id: "CVE-2024-3094" },
];
assert.deepEqual(panelsFromParam(panelsToParam(panels)), panels);
assert.equal(panelsToParam([]), null);
// A service preview is a panel too.
const preview: PanelEntity[] = [{ kind: "service-preview", name: "demo-orders" }];
assert.deepEqual(panelsFromParam(panelsToParam(preview)), preview);
for (const bad of ["", "pod:", "pod:ns", "pod:a|b|c", "x:y", "cve:%", "cve:../../etc", "node:%7C"]) assert.equal(parseEntity(bad), null, bad);
assert.deepEqual(panelsFromParam("bogus,node:n1,,pod:a|b"), [{ kind: "node", name: "n1" }, { kind: "pod", namespace: "a", name: "b" }]);

// Opening a panel already in the stack brings it to the top; the stack is bounded.
const a: PanelEntity = { kind: "node", name: "a" }, b: PanelEntity = { kind: "node", name: "b" };
assert.deepEqual(pushPanel([a, b], a).map(entityKey), [entityKey(b), entityKey(a)]);
assert.equal(pushPanel([a], a).length, 1);
let stack: PanelEntity[] = [];
for (let i = 0; i < 9; i++) stack = pushPanel(stack, { kind: "node", name: `n${i}` });
assert.equal(stack.length, 6);
assert.equal(stack[5].kind === "node" && stack[5].name, "n8");

// A pod's workload from its name when the owner is not reported.
assert.equal(workloadOfPod("api-7c9d8f6b5-x2k4q"), "api");
assert.equal(workloadOfPod("loki-write-0"), "loki-write");
assert.equal(workloadOfPod("node-exporter-x2k4q"), "node-exporter");
assert.equal(workloadOfPod("standalone"), "standalone");
assert.equal(workloadOfPod("api-abc", "api-deployment"), "api-deployment");
// A CronJob's runs are the CronJob, so its panel holds every run's pods.
assert.equal(workloadOfPod("sync-cache-29949000-6f77b", "sync-cache-29949000", "Job"), "sync-cache");
assert.equal(workloadOfPod("sync-cache-29949000-6f77b"), "sync-cache");
assert.equal(workloadOfPod("migrate-x2k4q", "migrate", "Job"), "migrate");
assert.equal(workloadOfPod("report-29949000-6f77b", "report-29949000", "ReplicaSet"), "report-29949000");
console.log("Observability entities: PASS");
