import assert from "node:assert/strict";
import test from "node:test";
import { flowTrouble, lossPct, sharedEnd, troubleFirst } from "./flowTrouble.ts";
import type { GroupedFlow } from "./observabilityFlows.ts";

const flow = (from: string, to: string, over: Partial<GroupedFlow> = {}): GroupedFlow => ({
  source: { name: from, kind: "workload", namespace: "a" }, destination: { name: to, kind: "workload", namespace: "a" },
  sent: 1448 * 100, recv: 0, connections: 1, pairs: 1, requests: 0, latency: null, retransmits: 0, connectFailed: 0, ...over,
});

test("a few resent segments are ordinary, a share of them is not", () => {
  assert.equal(flowTrouble(flow("x", "y", { retransmits: 1 })), null);
  assert.equal(flowTrouble(flow("x", "y", { retransmits: 5 }))?.lossy, true);
  assert.equal(flowTrouble(flow("x", "y", { sent: 1448, retransmits: 0.1 })), null, "too few to say");
  assert.equal(lossPct(flow("x", "y", { sent: 100, requests: 50, retransmits: 1 })), 1, "small requests still take a segment each way");
  assert.equal(lossPct(flow("x", "y", { retransmits: null })), null);
});

test("connections that fail follow the monitor's limits", () => {
  assert.equal(flowTrouble(flow("x", "y", { connectFailed: 0.05 })), null);
  assert.equal(flowTrouble(flow("x", "y", { connectFailed: 0.2 }))?.severity, "warn");
  assert.equal(flowTrouble(flow("x", "y", { connectFailed: 2 }))?.severity, "bad");
});

test("trouble comes first, the rest keeps its order", () => {
  const list = troubleFirst([flow("a", "z"), flow("b", "z"), flow("c", "z", { retransmits: 9 }), flow("d", "z", { connectFailed: 3 })]);
  assert.deepEqual(list.map((f) => f.source.name), ["d", "c", "a", "b"]);
});

test("what the trouble has in common", () => {
  const bad = { connectFailed: 1 };
  assert.deepEqual(sharedEnd([flow("a", "db", bad), flow("b", "db", bad), flow("c", "x")]), { side: "destination", name: "db", kind: "workload", count: 2, of: 2 });
  assert.equal(sharedEnd([flow("a", "x", bad), flow("a", "y", bad)])?.side, "source");
  assert.equal(sharedEnd([flow("a", "x", bad), flow("b", "y", bad)]), null);
});
