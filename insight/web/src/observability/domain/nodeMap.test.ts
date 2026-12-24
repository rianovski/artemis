import assert from "node:assert/strict";
import type { ObsNode, ObsPod } from "../api/observability.ts";
import { nodeMap, podTone } from "./nodeMap.ts";

const pod = (name: string, node: string | undefined, over: Partial<ObsPod> = {}): ObsPod =>
  ({ namespace: "shop", pod: name, phase: "Running", cpu_cores: 0.1, cpu_limit_cores: 1, memory_bytes: 10, memory_limit_bytes: 100, restarts: 0, node, ...over });
const node = (name: string, over: Partial<ObsNode> = {}): ObsNode =>
  ({ node: name, ready: true, pressure: [], unschedulable: false, roles: [], kubelet: "", os: "", cpu_allocatable: 4, memory_allocatable_bytes: 1, cpu_requested: 1, memory_requested_bytes: 1, pods: 1, ...over });

assert.deepEqual([
  podTone(pod("a", "n")), podTone(pod("b", "n", { restarts: 1 })), podTone(pod("c", "n", { memory_bytes: 95 })), podTone(pod("d", "n", { phase: "Pending" })),
  podTone(pod("e", "n", { phase: "Pending", reason: "ImagePullBackOff" })), podTone(pod("f", "n", { phase: "Failed" })), podTone(pod("g", "n", { phase: "Succeeded", reason: "Completed" })),
].map((p) => [p.tone, p.why]), [
  ["ok", "running"], ["ok", "running, 1 restart"], ["warn", "near its CPU or memory limit"], ["warn", "pending"], ["bad", "ImagePullBackOff"], ["bad", "Failed"], ["idle", "finished"],
]);

const map = nodeMap([node("n-10"), node("n-2"), node("n-3", { pressure: ["DiskPressure"] }), node("n-4", { ready: false }), node("n-5")],
  [pod("ok", "n-5"), pod("crash", "n-5", { reason: "CrashLoopBackOff" }), pod("wait", undefined, { phase: "Pending" }), pod("gone", "n-9")]);
// Pods without a node first, then nodes in trouble, then nodes with failing pods, then by name as a person counts.
assert.deepEqual(map.map((n) => [n.name, n.tone, n.troubled]), [["", "warn", 1], ["n-4", "bad", 0], ["n-3", "warn", 0], ["n-5", "ok", 1], ["n-2", "ok", 0], ["n-10", "ok", 0], ["n-9", "idle", 0]]);
assert.deepEqual(map.find((n) => n.name === "n-5")!.pods.map((p) => p.pod.pod), ["crash", "ok"], "the failing pod leads");
assert.deepEqual(nodeMap([], []), []);
