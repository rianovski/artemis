import assert from "node:assert/strict";
import { diagnoseError } from "./observabilityDiagnose.ts";
import { explainAnomaly, explainEvent, explainMonitor, sqlstateOf } from "./observabilityExplain.ts";

const k8s = (reason: string, detail: string) => explainEvent({ kind: "k8s", severity: "warn", title: `Pod shop-1 ${reason}`, detail, namespace: "shop", pod: "shop-1", reason, object_kind: "Pod" });

const pull = k8s("Failed", "Failed to pull image \"harbor/x:1.2\": rpc error: manifest unknown");
assert.equal(pull?.title, "Image cannot be pulled");
assert.match(pull!.causes[0], /does not exist/, "a missing manifest is named first");
assert.ok(pull!.steps.some((s) => s.go && "entity" in s.go && s.go.entity.kind === "pod"), "a step opens the pod");

const denied = k8s("Failed", "Failed to pull image: unauthorized: authentication required");
assert.match(denied!.causes[0], /refused the node/, "a refused pull blames the pull secret");

assert.equal(k8s("BackOff", "Back-off restarting failed container app in pod shop-1")?.title, "Container keeps crashing (CrashLoopBackOff)", "crash back-off is not read as a pull back-off");
assert.equal(k8s("BackOff", "Back-off pulling image \"x\"")?.title, "Image cannot be pulled", "pull back-off is");

const probe = k8s("Unhealthy", "Readiness probe failed: Get \"http://10.0.0.1:8080/health\": context deadline exceeded (Client.Timeout exceeded)");
assert.equal(probe?.title, "Readiness probe failing");
assert.equal(probe?.severity, "warn", "readiness takes the pod out of traffic, it does not kill it");
assert.match(probe!.causes[0], /slower than the probe's timeout/);
assert.match(k8s("Unhealthy", "Liveness probe failed: HTTP probe failed with statuscode: 503")!.causes[0], /HTTP 503/);

const sched = k8s("FailedScheduling", "0/3 nodes are available: 3 Insufficient memory.");
assert.match(sched!.causes[0], /free memory/);
assert.ok(sched!.steps.some((s) => s.go && "view" in s.go && s.go.view === "kubernetes"));
assert.match(k8s("FailedMount", "MountVolume.SetUp failed for volume \"cfg\" : configmap \"app\" not found")!.causes[0], /ConfigMap/);
assert.equal(k8s("Pulled", "Successfully pulled image"), null, "routine events get no explanation");

const oom = explainEvent({ kind: "terminated", severity: "bad", title: "shop-1 OOMKilled", detail: "container app · shop", namespace: "shop", pod: "shop-1", reason: "OOMKilled" });
assert.equal(oom?.severity, "bad");
assert.ok(oom!.steps.some((s) => s.go && "view" in s.go && s.go.view === "profiling"), "an OOM suggests a heap profile");
assert.equal(explainEvent({ kind: "terminated", severity: "warn", title: "shop-1 OOMKilled", detail: "" })?.title, "Killed for memory (OOMKilled)", "older events without reason are read from the title");

assert.equal(explainAnomaly({ service: "a", signal: "requests", change_pct: -60 })?.title, "Traffic dropped");
assert.equal(explainAnomaly({ service: "a", signal: "requests", change_pct: 80 })?.title, "Traffic surge");
assert.equal(explainEvent({ kind: "anomaly", severity: "warn", title: "a: unusual latency", detail: "+120% against the 24-hour average", service: "a", reason: "latency" })?.title, "Latency up");

const mon = explainMonitor("pvc_full", [{ group: "data-pg-0", status: "critical" }, { group: "logs", status: "ok" }]);
assert.equal(mon?.severity, "bad");
assert.match(mon!.evidence, /1 affected: data-pg-0/);
assert.equal(explainMonitor("unknown_template", []), null);
for (const [key, title] of [["container_oom_kills", "Processes killed for memory"], ["dns_timeouts", "DNS queries with no answer"], ["host_memory_pressure", "Host waiting for memory"], ["host_io_pressure", "Host waiting for disk I/O"], ["host_conntrack", "Host connection table filling"], ["init_container_waiting", "Init container cannot start"], ["hpa_at_max", "Autoscaler at its maximum"], ["pg_long_transaction", "Long PostgreSQL transaction"], ["host_disk_forecast", "Host disk full within a day"], ["pvc_forecast", "Volume full within a day"], ["connect_failures", "Connections fail to open"], ["host_retrans", "Host resends many packets"], ["queue_wait", "Messages wait too long"], ["web_error_sessions", "Web app failing in the browser"], ["web_failed_sessions", "People see failed requests"], ["web_lcp", "Pages load slowly"], ["web_inp", "Pages respond slowly to input"], ["database_down", "Database or cache not answering"], ["redis_memory_used", "Redis almost out of memory"], ["queue_unread", "Nobody reads the queue"], ["mobile_crash_free", "Mobile app crashing"], ["mobile_anr", "Mobile app not responding"], ["mobile_new_issue", "New mobile issue in the newest version"], ["mobile_issue_users", "Mobile issue hitting many people"]]) {
  const x = explainMonitor(key, [{ group: "n1", status: "warn" }]);
  assert.equal(x?.title, title, key);
  assert.ok(x!.steps.some((st) => st.go), `${key} links to the evidence`);
}

for (const key of ["endpoint_error_rate", "http_5xx_new", "service_apdex", "dependency_failing", "faulty_deployment"]) {
  const x = explainMonitor(key, [{ group: "orders/GET /a", status: "critical" }]);
  assert.ok(x, key);
  const open = x!.steps.find((st) => st.label === "Open the service");
  assert.deepEqual(open?.go, { entity: { kind: "service", name: "orders" } }, `${key} opens the service`);
}
assert.ok(explainMonitor("faulty_deployment", [])!.steps.every((st) => st.label !== "Open the service" || !st.go), "no link without an affected group");

assert.deepEqual(sqlstateOf("ERROR: canceling statement due to statement timeout (SQLSTATE 57014)")?.title, "Stopped by the operator");
assert.equal(sqlstateOf("pq: value too long for type character varying(20) (22001)")?.code, "22001");
assert.equal(sqlstateOf("timeout after 30s"), null);
const d = diagnoseError("PgError", "ERROR: canceling statement due to statement timeout (SQLSTATE 57014)");
assert.ok(d, "a SQLSTATE the named rules miss still gets a class");
const d2 = diagnoseError("PgError", "insufficient privilege (SQLSTATE 42501)");
assert.equal(d2?.title, "Database: query refused");
console.log("Observability explain test: PASS");
