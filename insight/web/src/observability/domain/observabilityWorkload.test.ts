import assert from "node:assert/strict";
import { workloadFindings } from "./observabilityWorkload.ts";

const pod = (name: string, node: string, extra = {}) => ({ pod: name, phase: "Running", node, restarts: 0, memory_bytes: 100e6, memory_limit_bytes: 512e6, ...extra });

assert.deepEqual(workloadFindings({ kind: "Deployment", pods: [pod("a", "n1"), pod("b", "n2")], replicas: { desired: 2, ready: 2 }, issues: [], sizing: [] }), [], "a healthy, spread workload has nothing to say");

const one = workloadFindings({ kind: "Deployment", pods: [pod("a", "n1"), pod("b", "n1")], replicas: { desired: 3, ready: 2 }, issues: [], sizing: [] });
assert.equal(one[0].title, "2 of 3 replicas ready");
assert.ok(one.some((f) => f.title === "Every replica on one node"), "replicas on one node are a risk");
assert.ok(!workloadFindings({ kind: "DaemonSet", pods: [pod("a", "n1"), pod("b", "n1")], issues: [], sizing: [] }).some((f) => f.title === "Every replica on one node"), "not for a DaemonSet");

const crash = workloadFindings({ kind: "Deployment", pods: [pod("a", "n1", { restarts: 5 }), pod("b", "n2", { restarts: 4 })], replicas: { desired: 2, ready: 0 },
  issues: [{ pod: "a", container: "app", state: "waiting", reason: "CrashLoopBackOff", exit_code: 1 }, { pod: "b", container: "app", state: "waiting", reason: "CrashLoopBackOff", exit_code: 1 }], sizing: [] });
assert.equal(crash.filter((f) => f.title === "app: CrashLoopBackOff").length, 1, "one finding per reason, not per pod");
assert.match(crash.find((f) => f.title === "app: CrashLoopBackOff")!.evidence, /^2 pods/);
assert.ok(!crash.some((f) => /restart/.test(f.title)), "restarts explained by an issue are not repeated");

const single = workloadFindings({ kind: "StatefulSet", pods: [pod("db-0", "n1", { memory_bytes: 500e6 })], replicas: { desired: 1, ready: 1 }, issues: [],
  sizing: [{ pod: "db-0", container: "pg", cpu_advice: "over", memory_advice: "under", cpu_request: 1, cpu_peak: 0.1, memory_request_bytes: 256e6, memory_limit_bytes: 512e6, memory_peak_bytes: 500e6 }],
  vulnerabilities: { critical: 2, high: 1 }, failedControls: 3 });
assert.equal(single[0].severity, "bad");
for (const t of ["A single replica", "Close to its memory limit", "Memory request below real use", "Requests far above use", "2 critical vulnerabilities", "3 failed configuration checks"]) {
  assert.ok(single.some((f) => f.title === t), `finds: ${t}`);
}
console.log("Observability workload test: PASS");
