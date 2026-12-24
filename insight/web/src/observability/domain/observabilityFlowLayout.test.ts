import { test } from "node:test";
import assert from "node:assert/strict";
import { crossings, layoutFlows } from "./observabilityFlowLayout.ts";
import type { GroupedFlow } from "./observabilityFlows.ts";

const flow = (source: string, destination: string, bytes: number, kind = "workload"): GroupedFlow => ({
  source: { name: source, kind: "workload", namespace: source.split("/")[0] }, destination: { name: destination, kind, namespace: kind === "workload" ? destination.split("/")[0] : "" },
  sent: bytes, recv: 0, connections: 1, pairs: 1, requests: 0, latency: null, retransmits: null, connectFailed: null,
});

test("names lose their namespace prefix, which becomes the subtitle", () => {
  const layout = layoutFlows([flow("shop/api", "shop/db", 10), flow("shop/api", "external", 5, "external")]);
  const api = layout.nodes.find((n) => n.side === "source")!;
  assert.equal(api.label, "api");
  assert.equal(api.sub, "shop");
  const out = layout.nodes.find((n) => n.kind === "external")!;
  assert.equal(out.label, "Outside the cluster");
});

test("the order leaves no crossing when one exists", () => {
  // Two independent pairs listed so the naive order crosses them.
  const flows = [flow("a/one", "a/two-dst", 100), flow("a/two", "a/one-dst", 90), flow("a/one", "a/one-dst", 1)];
  const layout = layoutFlows(flows);
  assert.equal(crossings(layout), 0);
});

test("only the largest flows are drawn and the rest are counted", () => {
  const flows = Array.from({ length: 20 }, (_, i) => flow(`n/s${i}`, `n/d${i}`, 100 - i));
  const layout = layoutFlows(flows, 15);
  assert.equal(layout.links.length, 15);
  assert.equal(layout.hidden, 5);
  // Every box sits inside the drawing.
  for (const n of layout.nodes) assert.ok(n.y >= 0 && n.y + 46 <= layout.height, `${n.id} at ${n.y}`);
});

test("a destination many sources reach is one box, its traffic summed", () => {
  const layout = layoutFlows([flow("n/a", "n/db", 10), flow("n/b", "n/db", 20)]);
  const db = layout.nodes.filter((n) => n.side === "destination");
  assert.equal(db.length, 1);
  assert.equal(db[0].bytes, 30);
});

test("on a narrow screen the boxes shrink and the map fits", () => {
  const layout = layoutFlows([flow("shop/api", "shop/db", 10), flow("shop/web", "shop/api", 5)], 15, 330);
  assert.equal(layout.width <= 330, true);
  assert.equal(layout.boxWidth, 141);
  assert.equal(layoutFlows([flow("shop/api", "shop/db", 10)], 15, 1200).boxWidth, 256);
});
