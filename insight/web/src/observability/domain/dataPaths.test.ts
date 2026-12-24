import test from "node:test";
import assert from "node:assert/strict";
import type { ObsMapEdge, ObsMapNode, ObsNetworkFlow } from "../api/observability.ts";
import { dataPaths, drawPaths, risksOf, storeSystem, weakText } from "./dataPaths.ts";

const kindOf = (name: string) => (name === "external" || name === "unresolved" ? name : "service");
const flow = (source: string, destination: string, pod = false): ObsNetworkFlow => ({
  source, source_kind: pod ? "pod" : kindOf(source), source_namespace: source.split("/")[0], destination, destination_kind: kindOf(destination), destination_namespace: destination.split("/")[0],
  sent_bytes_per_sec: 1, recv_bytes_per_sec: 1, connections: 1, observed_at: "source",
});
const node = (id: string, kind: ObsMapNode["kind"], namespace?: string, system = ""): ObsMapNode => ({ id, name: id, kind, namespace, system, health: "ok", rps: 1, error_pct: 0, p95_ms: 1 });
const edge = (source: string, target: string): ObsMapEdge => ({ source, target, kind: "service", rps: 1, error_pct: 0, p95_ms: 1 });
const sev = (critical = 0, high = 0) => ({ critical, high, medium: 0, low: 0 });
const ids = (list: Array<{ id: string }>) => list.map((n) => n.id);

test("a database is told from what stands beside one", () => {
  for (const name of ["postgres", "orders-postgresql", "redis-master", "mongo-0", "pg-cluster-rw", "hana"]) assert.ok(storeSystem(name), name);
  for (const name of ["postgres-exporter", "redis-operator", "pgbouncer", "mysql-backup", "orders", "upgrade"]) assert.equal(storeSystem(name), "", name);
});

test("paths run from outside, through the ingress and pods, to each database", () => {
  const found = dataPaths([
    flow("external", "ingress-nginx/controller"), flow("ingress-nginx/controller", "shop/web"),
    flow("shop/web-7d9f8c6b5d-x2k4q", "shop/api", true), flow("shop/api", "shop/orders"), flow("shop/api", "shop/users"),
    flow("shop/orders", "data/postgres"), flow("shop/users", "data/redis"), flow("shop/orders", "unresolved"),
    flow("ops/backup", "data/mysql"), flow("ops/backup", "unresolved"), flow("shop/orders", "external"),
  ], null, new Map());
  assert.deepEqual(found.stores.map((s) => ids(s.path)), [["outside:ingress", "shop/web", "shop/api", "shop/orders", "data/postgres"], ["outside:ingress", "shop/web", "shop/api", "shop/users", "data/redis"]]);
  assert.deepEqual([found.gate?.node.id, found.gate?.stores, found.entries], ["shop/api", 2, 1]);
  assert.deepEqual(ids(found.unnamed), ["shop/orders"], "only those reachable from outside");
});

test("traces add databases outside the cluster and join the workload of the same name", () => {
  const found = dataPaths([flow("external", "shop/web"), flow("shop/web", "data/postgres")],
    { nodes: [node("web", "service", "shop"), node("postgres", "database"), node("SAP HANA 1", "database", undefined, "hana"), node("api.example.com", "external")], edges: [edge("web", "postgres"), edge("web", "SAP HANA 1"), edge("web", "api.example.com")] }, new Map());
  assert.deepEqual(ids(found.stores.map((s) => s.store)).sort(), ["/SAP HANA 1", "data/postgres"]);
  assert.equal(found.gate, null, "the first line is not named as the gate");
});

test("a database open to the internet comes first, then the weakest way in", () => {
  const risks = risksOf({ workloads: [{ namespace: "shop", workload: "old", vulnerabilities: sev(2, 1), misconfigurations: sev(0, 1) }], signals: [{ namespace: "shop", workload: "old" }, { namespace: "shop", workload: "old", state: { status: "accepted" } }] });
  const found = dataPaths([flow("external", "shop/new"), flow("external", "shop/old"), flow("shop/new", "data/mysql"), flow("shop/new", "data/redis"), flow("shop/old", "data/redis"), flow("external", "data/mongo"), flow("data/mysql", "data/mongo")], null, risks);
  assert.deepEqual(found.stores.map((s) => s.store.name), ["mongo", "redis", "mysql"]);
  assert.deepEqual(ids(found.stores[1].weak), ["shop/old"], "of two equally short ways the weaker one");
  assert.equal(weakText(risks.get("shop/old")!), "1 open signal, 2 critical CVEs, 1 failed check");
});

test("the drawing goes left to right and survives a loop of calls", () => {
  const found = dataPaths([flow("external", "a/web"), flow("a/web", "a/api"), flow("a/api", "a/web"), flow("a/api", "a/mysql")], null, new Map());
  const drawn = drawPaths(found, 800);
  assert.deepEqual([...drawn.nodes].sort((a, b) => a.x - b.x).map((n) => n.name), ["Internet", "web", "api", "mysql"]);
  assert.equal(drawn.links.length, 3);
  assert.equal(drawn.hidden, 0);
  assert.deepEqual(dataPaths([], null, new Map()).stores, []);
  const uneven = drawPaths(dataPaths([flow("external", "a/web"), flow("a/web", "a/users"), flow("a/users", "a/mysql"), flow("a/web", "a/cart"), flow("a/cart", "a/pay"), flow("a/pay", "a/mysql")], null, new Map()), 1000);
  const x = (name: string) => uneven.nodes.find((n) => n.name === name)!.x;
  assert.equal(x("users"), x("pay"), "beside the database it calls, not a column earlier");
});
