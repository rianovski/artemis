import assert from "node:assert/strict";
import type { ObsServiceMap } from "../api/observability.ts";
import { boxWidth, peerKind } from "./observabilityPeers.ts";
import { foldCronRuns, DEPENDENCY_GROUP, EXTERNAL_IN, EXTERNAL_OUT, PLATFORM, PRIVATE_GROUP, UNTRACED, buildMapView, namespacesOf, pairLinks } from "./observabilityMap.ts";

const node = (id: string, namespace: string, rps = 1, error_pct = 0) => ({ id, name: id, system: "", health: "ok" as const, namespace, kind: "service" as const, rps, error_pct, p95_ms: 10 });
const edge = (source: string, target: string, rps = 1, error_pct = 0) => ({ source, target, kind: "service" as const, rps, error_pct, p95_ms: 10 });
const data: ObsServiceMap = {
  workspace: { cluster: "c", project: "p" }, range: "1h", generated_at: "",
  nodes: [node("a", "shop"), node("b", "shop", 2, 50), node("c", "pay"), node("d", "ops"), { ...node("ext-1", ""), kind: "external" }, { ...node("ext-2", ""), kind: "external" }],
  edges: [edge("a", "b", 4), edge("b", "c", 2, 50), edge("c", "ext-1"), edge("c", "ext-2"), edge("d", "a", 1)],
};
const options = { namespaces: [], search: "", errorsOnly: false, grouped: false };

{ // named external peers are boxes of their own, and fold into one box when grouped by namespace
    assert.deepEqual(buildMapView(data, options).boxes.map((b) => b.id), ["a", "b", "c", "d", "ext-1", "ext-2"]);
    const grouped = buildMapView(data, { ...options, grouped: true });
    assert.equal(grouped.boxes.find((b) => b.id === EXTERNAL_OUT)?.members, 2);
}
{ // a group is as unhealthy as its worst member
    const sick = { ...data, nodes: data.nodes.map((n) => (n.id === "b" ? { ...n, health: "critical" as const } : n)) };
    assert.equal(buildMapView(sick, { ...options, grouped: true }).boxes.find((b) => b.id === "shop")?.health, "critical");
}
{ // keeps a namespace's neighbours, marked as context
    const view = buildMapView(data, { ...options, namespaces: ["pay"] });
    assert.deepEqual(view.boxes.map((b) => [b.id, b.context]), [["b", true], ["c", false], ["ext-1", true], ["ext-2", true]]);
    assert.equal(view.links.some((l) => l.source === "a"), false);
}
{ // sums calls between namespaces and weighs their errors by traffic
    const view = buildMapView({ ...data, edges: [...data.edges, edge("a", "c", 2)] }, { ...options, grouped: true });
    const link = view.links.find((l) => l.source === "shop" && l.target === "pay");
    assert.equal(link?.rps, 4);
    assert.equal(link?.error_pct, 25);
    assert.equal(link?.calls, 2);
    assert.equal(view.boxes.find((b) => b.id === "shop")?.members, 2);
    assert.equal(view.links.some((l) => l.source === l.target), false);
}
{ // finds by name and by errors
    assert.deepEqual(buildMapView(data, { ...options, search: "d" }).boxes.map((b) => b.id), ["a", "d"]);
    assert.ok(buildMapView(data, { ...options, errorsOnly: true }).boxes.map((b) => b.id).includes("b"));
    assert.ok(!buildMapView(data, { ...options, errorsOnly: true }).boxes.map((b) => b.id).includes("d"));
}
{ // an external peer that calls in and is called sits on both sides when grouped, so no line runs back
    const view = buildMapView({ ...data, edges: [...data.edges, edge("ext-1", "a", 3)] }, { ...options, grouped: true });
    assert.deepEqual(view.boxes.map((b) => b.id), [EXTERNAL_IN, EXTERNAL_OUT, "ops", "pay", "shop"]);
    assert.ok(view.links.some((l) => l.source === EXTERNAL_IN && l.target === "shop"));
    assert.ok(!view.links.some((l) => l.target === EXTERNAL_IN || l.source === EXTERNAL_OUT));
}
{ // draws calls both ways as one pair, busier direction first
    const view = buildMapView({ ...data, edges: [...data.edges, edge("b", "a", 9)] }, options);
    const pairs = pairLinks(view.links);
    const ab = pairs.find((p) => [p.link.source, p.link.target].sort().join() === "a,b");
    assert.equal(ab?.link.source, "b");
    assert.equal(ab?.back?.source, "a");
    assert.equal(pairs.length, view.links.length - 1);
}
{ // lists namespaces with their service counts
    assert.deepEqual(namespacesOf(data), [{ name: "ops", services: 1 }, { name: "pay", services: 1 }, { name: "shop", services: 2 }]);
}
{ // box width grows with traffic on a square-root scale and stays clamped
    assert.equal(boxWidth(null, 10), 176);
    assert.equal(boxWidth(10, 10), 232);
    assert.ok(boxWidth(2.5, 10) > 176 && boxWidth(2.5, 10) < 232);
    assert.equal(peerKind("nonsense").label, "External");
}
{ // untraced callers fold into a rate on the boxes they call, and a service they alone call stays
    const noisy: ObsServiceMap = { ...data,
        nodes: [...data.nodes, node("lonely", "ops", 0), { ...node(UNTRACED, ""), kind: "external" as const }, { ...node("p1", ""), kind: "private" as const }, { ...node("p2", ""), kind: "private" as const }],
        edges: [...data.edges, edge(UNTRACED, "a", 0.5), edge(UNTRACED, "lonely", 0.25), edge("a", "p1", 0), edge("c", "p2", 0)] };
    const quiet = buildMapView(noisy, options);
    assert.ok(!quiet.boxes.some((b) => b.id === UNTRACED));
    assert.ok(!quiet.links.some((l) => l.source === UNTRACED));
    assert.equal(quiet.boxes.find((b) => b.id === "a")?.untraced, 0.5);
    assert.equal(quiet.boxes.find((b) => b.id === "lonely")?.untraced, 0.25);
    assert.equal(quiet.boxes.find((b) => b.id === "b")?.untraced, null);
    assert.equal(quiet.boxes.find((b) => b.id === PRIVATE_GROUP)?.members, 2);
    assert.ok(!quiet.boxes.some((b) => b.id === "p1"));
    assert.deepEqual(quiet.folded, { untraced: 2, endpoints: 2, platform: 0 });
    const loud = buildMapView(noisy, { ...options, untraced: true, endpoints: true });
    assert.ok(loud.boxes.some((b) => b.id === UNTRACED) && loud.boxes.some((b) => b.id === "p1"));
    assert.ok(loud.links.some((l) => l.source === UNTRACED && l.target === "lonely"));
    assert.deepEqual(loud.folded, { untraced: 0, endpoints: 0, platform: 0 });
}

{ // the Kubernetes API is platform traffic: hidden and counted by default, its own box when asked for
    const k8s: ObsServiceMap = {
      ...data,
      nodes: [...data.nodes, { ...node("gw-controller", "gw"), rps: 0 }, { ...node("kubernetes", ""), kind: "kubernetes" as const }],
      edges: [...data.edges, edge("gw-controller", "kubernetes", 5)],
    };
    const quiet = buildMapView(k8s, { ...options, grouped: true });
    assert.ok(!quiet.boxes.some((b) => b.id === PLATFORM || b.id === "gw"), "no platform box or controller-only namespace");
    assert.equal(quiet.folded.platform, 1);
    assert.ok(!quiet.boxes.find((b) => b.id === EXTERNAL_OUT)?.members || quiet.boxes.find((b) => b.id === EXTERNAL_OUT)!.members === 2, "external keeps only the internet");
    const shown = buildMapView(k8s, { ...options, grouped: true, platform: true });
    assert.equal(shown.boxes.find((b) => b.id === PLATFORM)?.kind, "kubernetes");
    assert.equal(shown.folded.platform, 0);
}
{ // unnamed private endpoints are not databases; real databases still group
    const deps: ObsServiceMap = {
      ...data,
      nodes: [...data.nodes, { ...node("p1", ""), kind: "private" as const }, { ...node("pg", ""), kind: "database" as const }],
      edges: [...data.edges, edge("a", "p1"), edge("a", "pg")],
    };
    const view = buildMapView(deps, { ...options, grouped: true });
    assert.equal(view.boxes.find((b) => b.id === PRIVATE_GROUP)?.members, 1);
    assert.equal(view.boxes.find((b) => b.id === DEPENDENCY_GROUP)?.members, 1);
}
{ // a call through a public address back in keeps its mark and its share
    const hair: ObsServiceMap = { ...data, edges: [...data.edges, { ...edge("d", "c", 3), via: "public-address" as const }, edge("d", "c", 1)] };
    const link = buildMapView(hair, options).links.find((l) => l.source === "d" && l.target === "c");
    assert.equal(link?.via, "public-address");
    assert.equal(link?.via_rps, 3);
    assert.equal(link?.rps, 4);
}

{ // a CronJob's runs read as one job: traffic added, calls merged, namespace kept from any run
  const runs: ObsServiceMap = { ...data,
    nodes: [node("job-10m-29910920", "", 1, 0), node("job-10m-29910930", "batch", 3, 10), node("x", "batch")],
    edges: [edge("job-10m-29910920", "x", 1, 0), edge("job-10m-29910930", "x", 3, 20)] };
  const folded = foldCronRuns(runs);
  assert.deepEqual(folded.nodes.map((n) => n.id), ["job-10m", "x"]);
  assert.equal(folded.nodes[0].rps, 4);
  assert.equal(folded.nodes[0].error_pct, 7.5, "weighted by each run's rate");
  assert.equal(folded.nodes[0].namespace, "batch");
  assert.deepEqual(folded.edges.map((e) => [e.source, e.target, e.rps, e.error_pct]), [["job-10m", "x", 4, 15]]);
  assert.equal(foldCronRuns(data), data, "nothing to fold leaves the map as it is");
  assert.deepEqual(buildMapView(runs, options).boxes.map((b) => b.id), ["job-10m", "x"]);
}

{ // a group's error rate is its members' weighted by traffic, not the worst one's
  const view = buildMapView({ ...data, nodes: [node("a", "shop", 99, 0), node("b", "shop", 1, 50), node("c", "pay")], edges: [edge("a", "c"), edge("b", "c")] }, { ...options, grouped: true });
  assert.equal(view.boxes.find((b) => b.id === "shop")?.error_pct, 0.5);
}
