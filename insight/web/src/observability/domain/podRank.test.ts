import assert from "node:assert/strict";
import test from "node:test";
import type { ObsPod } from "../api/observability.ts";
import { podPeers, podTone, worstFirst } from "./podRank.ts";

const pod = (name: string, o: Partial<ObsPod> = {}): ObsPod => ({ namespace: "shop", pod: name, phase: "Running", cpu_cores: 0.1, cpu_limit_cores: 1, memory_bytes: 100 * 2 ** 20, memory_limit_bytes: 512 * 2 ** 20, restarts: 0, owner: "api", ...o });

test("a running pod that keeps being killed is not healthy, and a finished one is not a problem", () => {
  assert.equal(podTone(pod("a", { reason: "OOMKilled", restarts: 14 })), "bad");
  assert.equal(podTone(pod("a", { restarts: 1 })), "warn");
  assert.equal(podTone(pod("a", { memory_bytes: 480 * 2 ** 20 })), "warn");
  assert.equal(podTone(pod("a", { phase: "Failed", reason: "Evicted" })), "idle");
  assert.equal(podTone(pod("a")), "ok");
});

test("the worst come first and healthy pods keep their order", () => {
  const list = [pod("a"), pod("done", { phase: "Succeeded" }), pod("b", { restarts: 2 }), pod("c"), pod("d", { reason: "CrashLoopBackOff" }), pod("e", { restarts: 9 })];
  assert.deepEqual(worstFirst(list).map((p) => p.pod), ["d", "e", "b", "a", "c", "done"]);
});

test("trouble of one pod reads differently from trouble of all", () => {
  const sick = { reason: "OOMKilled", restarts: 3 };
  assert.match(podPeers([pod("a", sick), pod("b"), pod("c")], "shop", "a")!.says, /^Only this pod has trouble; the 2 other pods run well/);
  assert.match(podPeers([pod("a", sick), pod("b", sick)], "shop", "a")!.says, /^Every pod of api/);
  assert.equal(podPeers([pod("a", sick), pod("b", sick), pod("c")], "shop", "a")!.says, "2 of 3 pods have trouble.");
  assert.match(podPeers([pod("a"), pod("b", sick), pod("c")], "shop", "a")!.says, /1 of the 2 other pods does not/);
});

test("a pod far above its siblings is said to be; small amounts, other workloads and lone pods are not compared", () => {
  assert.equal(podPeers([pod("a", { memory_bytes: 400 * 2 ** 20 }), pod("b"), pod("c")], "shop", "a")!.says, "This pod uses 4 times the memory of its siblings.");
  assert.equal(podPeers([pod("a", { cpu_cores: 0.03 }), pod("b", { cpu_cores: 0.01 })], "shop", "a")!.tone, "ok");
  assert.equal(podPeers([pod("a"), pod("b", { owner: "web" })], "shop", "a"), null);
  assert.equal(podPeers([pod("a")], "shop", "x"), null);
});
