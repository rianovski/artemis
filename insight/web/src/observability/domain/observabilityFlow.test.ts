import assert from "node:assert/strict";
import { layoutFlow } from "./observabilityFlow.ts";
import { smoothPath } from "./observabilityGraph.ts";
import type { ObsFlowEdge, ObsFlowNode } from "../api/observability.ts";

const node = (id: string, inferred = false, spans = 1): ObsFlowNode => ({ id, name: id.split(":").pop()!, kind: inferred ? "db" : "service", inferred, spans, errors: 0, avg_ms: 10 });
const edge = (from: string, to: string, traces = 1): ObsFlowEdge => ({ from, to, calls: traces, traces, errors: 0, avg_ms: 1 });
const nodes = [node("web"), node("api"), node("db:a", true), node("db:b", true)];
const edges = [edge("web", "api", 3), edge("api", "db:a", 2), edge("api", "db:b", 1)];

const plain = layoutFlow(nodes, edges, false);
assert.equal(plain.boxes.length, 4);
const at = (id: string) => plain.boxes.find((b) => b.id === id)!;
assert.ok(at("web").x < at("api").x && at("api").x < at("db:a").x, "callers sit left of callees");
for (const a of plain.boxes) for (const b of plain.boxes) if (a !== b) assert.ok(a.x !== b.x || Math.abs(a.y - b.y) >= 62, "boxes never overlap");
assert.ok(plain.links.every((l) => l.route.length >= 2));

const grouped = layoutFlow(nodes, edges, true);
const group = grouped.boxes.find((b) => b.members.length === 2)!;
assert.equal(group.label, "2 inferred services");
assert.deepEqual({ ...grouped.links.find((l) => l.to === group.id)!, route: [] }, { from: "api", to: group.id, traces: 2, calls: 3, errors: 0, route: [] });

const apart = layoutFlow([node("a"), node("b"), node("db:x", true), node("db:y", true)], [edge("a", "db:x"), edge("b", "db:y")], true);
assert.equal(apart.boxes.length, 4, "inferred nodes with different callers stay apart");

const cycle = layoutFlow([node("a"), node("b")], [edge("a", "b"), edge("b", "a")], true);
assert.equal(cycle.boxes.length, 2, "a cycle still lays out");
assert.ok(layoutFlow([], [], true).width > 0);
assert.equal(smoothPath([{ x: 0, y: 0 }, { x: 1, y: 1 }]), "M0 0 L1 1");
