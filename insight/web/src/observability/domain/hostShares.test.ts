import assert from "node:assert/strict";
import type { ObsProcess } from "../api/observability.ts";
import { hostShares, largestProgram, programOf } from "./hostShares.ts";

const proc = (node: string, name: string, cpu: number | null, pod = "", rss = 100): ObsProcess =>
  ({ node, pid: 1, name, command: "", user: "", namespace: "", pod, cpu_pct: cpu, rss_bytes: rss, threads: 1, started_at: null });
const list = [proc("n1", "java", 40, "api-7c9d8f6b5-x2k4q"), proc("n1", "java", 20, "api-7c9d8f6b5-bcdfg"), proc("n1", "containerd", 10), proc("n2", "java", 90, "api-7c9d8f6b5-zzzzz"), proc("n2", "idle", 0), proc("n3", "quiet", null)];

assert.equal(programOf(list[0]), "api");
assert.equal(programOf(proc("n", "x", 1, "shop/api-gateway-p4ggz")), "api-gateway", "a word in the name is not a hash");
assert.equal(programOf(proc("n", "x", 1, "kube-system/kube-proxy")), "kube-proxy");
assert.equal(programOf(list[2]), "containerd");
const cpu = hostShares(list, "cpu");
assert.deepEqual(cpu.map((h) => [h.node, h.total]), [["n2", 90], ["n1", 70]], "a host without a measured process has no bar");
assert.deepEqual(cpu[1].parts.map((p) => [p.name, p.value, p.processes]), [["api", 60, 2], ["containerd", 10, 1]]);
assert.deepEqual(largestProgram(list, "cpu"), { name: "api", share: 150 / 160, hosts: 2 });
assert.equal(largestProgram([], "cpu"), null);

const many = Array.from({ length: 10 }, (_, i) => proc("n", `p${i}`, 10 - i));
const cut = hostShares(many, "cpu", 4)[0];
assert.deepEqual(cut.parts.map((p) => p.name), ["p0", "p1", "p2", "7 more"]);
assert.equal(cut.total, 55, "the rest still counts");
assert.equal(cut.parts[3].query, "");
