import assert from "node:assert/strict";
import test from "node:test";
import { dnsShare, shareTone, spreadByWorkload, spreadOf } from "./podSpread.ts";

const pods = (name: string, ...shares: Array<number | null>) => shares.map((share, i) => ({ namespace: "a", pod: `${name}-6c8d97b5f4-x2k${"bcdfg"[i]}p`, share }));
const group = (...lists: Array<ReturnType<typeof pods>>) => spreadByWorkload(lists.flat(), (p) => p.share);

test("a trace of errors is no trouble", () => {
  assert.deepEqual([shareTone(null), shareTone(0.4), shareTone(1), shareTone(5)], ["idle", "ok", "warn", "bad"]);
});

test("queries nobody answered count as lost", () => {
  assert.equal(dnsShare({ requests_per_sec: 10, error_pct: 2, timeouts_per_sec: 0.5 }), 7);
  assert.equal(dnsShare({ requests_per_sec: 0, error_pct: null, timeouts_per_sec: 1 }), 100);
  assert.equal(dnsShare({ requests_per_sec: 5, error_pct: null, timeouts_per_sec: null }), null);
});

test("pods are put under their workload, the worst first", () => {
  const g = group(pods("quiet", 0, 0), pods("sick", 0, 9));
  assert.deepEqual(g.map((x) => [x.workload, x.troubled, x.tone, x.share]), [["sick", 1, "bad", 9], ["quiet", 0, "ok", 0]]);
  assert.equal(g[0].pods[0].tone, "bad");
});

test("where the trouble sits", () => {
  assert.equal(spreadOf(group(pods("a", 0, 0), pods("b", 0))), "none");
  assert.equal(spreadOf(group(pods("a", 9, 0, 0), pods("b", 0), pods("c", 0))), "pods");
  assert.equal(spreadOf(group(pods("a", 9, 9), pods("b", 0), pods("c", 0))), "workloads");
  assert.equal(spreadOf(group(pods("a", 9), pods("b", 9), pods("c", 0))), "everywhere");
  assert.equal(spreadOf(group(pods("a", 9), pods("b", null), pods("c", null))), "workloads", "pods without a reading say nothing");
});
