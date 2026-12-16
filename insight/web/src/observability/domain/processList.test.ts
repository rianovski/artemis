import assert from "node:assert/strict";
import type { ObsProcess } from "../api/observability.ts";
import { processTracer, serviceTracers, sortProcesses } from "./processList.ts";

const p = (name: string, pid: number, cpu: number | null, rss: number | null, threads: number | null, started: number | null): ObsProcess =>
  ({ node: "n", pid, name, command: name, user: "root", namespace: "", pod: "", cpu_pct: cpu, rss_bytes: rss, threads, started_at: started });
const list = [p("java", 1, 80, 2e9, 120, 1000), p("nginx", 2, 5, 5e7, 4, 5000), p("ghost", 3, null, null, null, null), p("node", 4, 30, 6e8, 11, 3000)];
assert.deepEqual(sortProcesses(list).map((x) => x.name), ["java", "node", "nginx", "ghost"], "busiest first by default");
assert.deepEqual(sortProcesses(list, "cpu", 1).map((x) => x.name), ["nginx", "node", "java", "ghost"], "unknown stays last ascending");
assert.deepEqual(sortProcesses(list, "memory").map((x) => x.name), ["java", "node", "nginx", "ghost"]);
assert.deepEqual(sortProcesses(list, "age").map((x) => x.name), ["java", "node", "nginx", "ghost"], "running longest first");
assert.deepEqual(sortProcesses(list, "name").map((x) => x.name), ["ghost", "java", "nginx", "node"]);

assert.equal(processTracer("java -Xmx2g -javaagent:opentelemetry-javaagent.jar -jar app.jar")?.key, "otel");
assert.equal(processTracer("java -javaagent:/opt/dd-java-agent.jar -jar app.jar")?.key, "datadog");
assert.equal(processTracer("node --require @opentelemetry/auto-instrumentations-node/register server.js")?.key, "otel");
assert.equal(processTracer("java -jar app.jar"), null, "no agent, no tracer");

const proc = (pod: string, namespace: string, command: string): ObsProcess => ({ node: "n", pid: 1, name: "java", command, user: "root", namespace, pod, cpu_pct: 1, rss_bytes: 1, threads: 1, started_at: 1 });
const tracers = serviceTracers([
  proc("orders-api-5d8f-abcde", "shop", "java -javaagent:dd-java-agent.jar -jar a.jar"),
  proc("orders-api-worker-7c9-xyz12", "shop", "java -javaagent:opentelemetry-javaagent.jar -jar w.jar"),
  proc("billing-6f7-qwert", "shop", "java -jar b.jar"),
], [{ name: "orders-api", namespace: "shop" }, { name: "orders-api-worker", namespace: "shop" }, { name: "billing", namespace: "shop" }, { name: "orders-api", namespace: "other" }]);
assert.equal(tracers.get("orders-api")?.key, "datadog", "a service's pods name its tracer");
assert.equal(tracers.get("orders-api-worker")?.key, "otel", "a longer service name keeps its own pods");
assert.equal(tracers.has("billing"), false, "no agent on the command line, no tracer");
