import assert from "node:assert/strict";
import { changesCode } from "./observabilityInstrument.ts";
import type { ObsAgentApm } from "../api/observability.ts";
import { actionText, otherRuntime, apmApplyState, apmChartOff, apmEnableCommand, apmNamespaces, apmRows, plannedLanguage, restartCandidates, restartGains, crashingRows, restartStep, restartsInFlight, sameDraft, apmStatus, traceState, tracingGuide, waiting, type ApmRow } from "./observabilityApm.ts";

const data: ObsAgentApm = {
  cluster: "shop-prod", policy: { revision: 3, namespaces: ["shop"], overrides: { "shop/Deployment/web": "nodejs" } },
  applied_revision: 2, webhook: "", restart: null, restart_done: null, detected_read: true, version: "v0.17.0", last_seen_at: null,
  languages: ["java", "nodejs", "python", "dotnet"], planned: [],
  namespaces: [{ name: "shop", pods: 9 }, { name: "kube-system", pods: 20, system: true }, { name: "api", pods: 3 }],
  detected: [
    { namespace: "shop", kind: "Deployment", name: "orders", container: "app", runtime: "java" },
    { namespace: "shop", kind: "Deployment", name: "orders", container: "helper", runtime: "python" },
    { namespace: "shop", kind: "Job", name: "nightly", container: "app", runtime: "java" },
    { namespace: "api", kind: "Deployment", name: "gw", container: "app", runtime: "nodejs" },
  ],
  workloads: [
    { namespace: "shop", kind: "Deployment", name: "orders", pods: 3, tracer: "none", action: "inject-java", current: 1 },
    { namespace: "shop", kind: "Deployment", name: "cms", pods: 1, tracer: "datadog", action: "datadog", current: 1 },
    { namespace: "shop", kind: "StatefulSet", name: "solr", pods: 3, tracer: "none", action: "skip-public", current: 3 },
  ],
};

// Rows join detection, the report and overrides; Jobs and namespaces that are off are left out.
const rows = apmRows(data, data.policy.namespaces, data.policy.overrides);
assert.deepEqual(rows.map((r) => r.key), ["shop/Deployment/cms", "shop/Deployment/orders", "shop/StatefulSet/solr", "shop/Deployment/web"]);
const orders = rows.find((r) => r.name === "orders")!;
assert.deepEqual(orders.detected, ["java", "python"]);
assert.equal(orders.planned, "java");
assert.equal(waiting(orders), 2);
assert.equal(actionText(orders), "OpenTelemetry Java");
assert.equal(actionText(rows.find((r) => r.name === "cms")!), "Datadog tracer — now sent to Artemis");
const web = rows.find((r) => r.name === "web")!;
assert.equal(web.choice, "nodejs");
assert.equal(actionText(web), "Will get OpenTelemetry Node.js once the controller applies it");

// The draft drives the rows: turning a namespace on shows its workloads.
assert.equal(apmRows(data, ["shop", "api"], {}).filter((r) => r.namespace === "api").length, 1);

assert.equal(plannedLanguage("auto", ["python", "dotnet"]), "dotnet");
assert.equal(plannedLanguage("off", ["java"]), "");
assert.equal(plannedLanguage("python", []), "python");

assert.equal(apmApplyState(data.policy, 2), "waiting");
assert.equal(apmApplyState(data.policy, 3), "applied");
assert.equal(apmApplyState(data.policy, null), "unsupported");
assert.equal(apmApplyState({ revision: 0, namespaces: [], overrides: {} }, null), "default");

assert.deepEqual(apmNamespaces(data, ["legacy"]), ["api", "legacy", "shop"]);
assert.ok(sameDraft(data.policy, ["shop"], { "shop/Deployment/web": "nodejs", "shop/Deployment/x": "auto" }));
assert.ok(!sameDraft(data.policy, ["shop", "api"], data.policy.overrides));

// Restart progress (17.0b): sent, queued in order, then rolling out and done for what this page asked.
{
  const row = (name: string, pods: number, current: number): ApmRow => ({ key: `shop/Deployment/${name}`, namespace: "shop", kind: "Deployment", name, detected: ["java"], choice: "auto", planned: "java", pods, current, tracer: "java", action: "inject-java" });
  const a = row("a", 2, 0), b = row("b", 1, 0), c = row("c", 3, 0), d = row("d", 2, 2);
  const busy: ObsAgentApm = { ...data, restart: { id: 7, namespace: "shop", kind: "Deployment", name: "a" }, restart_done: 6,
    restart_queue: [{ namespace: "shop", kind: "Deployment", name: "b" }] };
  const none = new Set<string>();
  assert.deepEqual(restartStep(busy, a, none), { step: "sent" });
  assert.deepEqual(restartStep(busy, b, none), { step: "queued", position: 2 });
  assert.equal(restartStep(busy, c, none), null);
  assert.deepEqual(restartCandidates(busy, [a, b, c, d], none).map((r) => r.name), ["c"]);
  assert.ok(restartsInFlight(busy, [a, b, c], none));

  const later: ObsAgentApm = { ...data, restart: { id: 8, namespace: "shop", kind: "Deployment", name: "b" }, restart_done: 8, restart_queue: [] };
  const asked = new Set([a.key, b.key]);
  assert.deepEqual(restartStep(later, row("a", 3, 1), asked), { step: "rolling" });
  assert.deepEqual(restartStep(later, row("b", 1, 1), asked), { step: "done" });
  assert.ok(restartsInFlight(later, [row("a", 3, 1)], asked));
  assert.ok(!restartsInFlight(later, [row("a", 2, 2), row("b", 1, 1)], asked));
  // A refused restart shows on its row while it waits, is not in "restart all", and is not in flight.
  const refused: ObsAgentApm = { ...later, restart_failures: [{ id: 8, namespace: "shop", kind: "Deployment", name: "c", message: "forbidden" }] };
  assert.deepEqual(restartStep(refused, c, none), { step: "failed", message: "forbidden" });
  assert.equal(restartStep(refused, row("c", 3, 3), none), null);
  assert.deepEqual(restartCandidates(refused, [c], none), []);
  assert.ok(!restartsInFlight(refused, [c], none));
  // A hub without the queue (before 17.0b) still answers.
  assert.equal(restartStep({ ...later, restart_queue: undefined }, c, none), null);
}

{
  const svc = [{ name: "orders", namespace: "shop", rps: 2, language: "java" }, { name: "idle", namespace: "shop", rps: 0, traced: false }];
  const row = (name: string, action: string, current: number | null) => ({ namespace: "shop", name, action, current });
  assert.equal(traceState(row("orders", "inject-java", 2), null), null, "services not loaded");
  assert.deepEqual(traceState(row("orders", "inject-java", 2), svc), { state: "receiving", rps: 2, language: "java" });
  assert.deepEqual(traceState(row("idle", "inject-nodejs", 1), svc), { state: "silent" });
  assert.deepEqual(traceState(row("new", "inject-python", 0), svc), { state: "waiting" }, "no pod has it yet");
  assert.equal(traceState(row("nginx", "skip-public", 1), svc), null, "not instrumented, nothing to expect");
}

{
  const base = { key: "k", namespace: "shop", kind: "Deployment", name: "orders", detected: [], choice: "auto" as const, planned: "java", pods: 2, current: 2, tracer: "", action: "inject-java" };
  assert.equal(apmStatus({ ...base, current: 1 }, null), "restart", "a pod still runs without it");
  assert.equal(apmStatus(base, { state: "silent" }), "silent");
  assert.equal(apmStatus(base, { state: "receiving", rps: 1 }), "receiving");
  assert.equal(apmStatus({ ...base, planned: "", action: "skip-public" }, null), "off");
}

// The chart-off webhook reason gets the helm upgrade that keeps the release's values.
{
  assert.equal(apmChartOff("APM is not turned on in this cluster's agent chart (apm.enabled)"), true);
  assert.equal(apmChartOff("the serving certificate expired"), false);
  const cmd = apmEnableCommand("oci://example/artemis-sensor");
  assert.match(cmd, /^helm get values artemis-sensor -n artemis -o yaml > artemis-values.yaml$/m);
  assert.match(cmd, /helm upgrade artemis-sensor oci:\/\/example\/artemis-sensor -n artemis -f artemis-values.yaml --set apm.enabled=true --force-conflicts/);
  assert.match(cmd, /^rm artemis-values.yaml$/m);
}

// Languages without zero-code injection (agent 0.18.6) are named, not "No language found".
{
  const go: ObsAgentApm = { ...data, detected: [
    { namespace: "shop", kind: "Deployment", name: "mfa", container: "app", runtime: "go" },
    { namespace: "shop", kind: "Deployment", name: "webstore", container: "web", runtime: "nginx" },
    { namespace: "shop", kind: "Deployment", name: "shop-fpm", container: "web", runtime: "nginx" },
    { namespace: "shop", kind: "Deployment", name: "shop-fpm", container: "php", runtime: "php" },
    { namespace: "shop", kind: "Deployment", name: "mixed", container: "app", runtime: "python" },
    { namespace: "shop", kind: "Deployment", name: "mixed", container: "proxy", runtime: "native" },
  ], workloads: [
    { namespace: "shop", kind: "Deployment", name: "mfa", pods: 3, tracer: "none", action: "skip", current: 3 },
    { namespace: "shop", kind: "Deployment", name: "webstore", pods: 3, tracer: "none", action: "skip", current: 3 },
  ] };
  const r = apmRows(go, ["shop"], {});
  const row = (name: string) => r.find((x) => x.name === name)!;
  assert.equal(row("mfa").planned, "");
  assert.equal(actionText(row("mfa")), "Go, not injected here: add tracing in its image build, no code change");
  assert.equal(tracingGuide(row("mfa")), "go");
  assert.equal(tracingGuide(row("mfa"), true), "go", "spans inside the app are still worth adding");
  assert.equal(tracingGuide(row("webstore")), null, "a web server has no guide");
  assert.equal(tracingGuide(row("shop-fpm")), "php");
  assert.equal(tracingGuide(row("mixed")), null, "it is injected");
  assert.equal(tracingGuide({ ...row("mfa"), choice: "off" }), null);
  assert.equal(tracingGuide({ ...row("mfa"), action: "skip-otel" }), null, "it has its own SDK");
  assert.equal(tracingGuide({ ...row("mfa"), detected: ["native"] }), "cpp");
  assert.equal(tracingGuide({ ...row("mfa"), detected: ["native"] }, true), null);
  // The row and the guide agree on whether the code changes.
  for (const runtime of ["ruby", "php", "erlang", "go", "rust", "deno", "native"]) {
    const r = { ...row("mfa"), detected: [runtime] };
    assert.equal(/no code change/.test(actionText(r)), !changesCode(tracingGuide(r)!), runtime);
  }
  assert.equal(actionText(row("mfa"), true), "Go, traced by the Artemis Sensor from outside the app (no SDK needed)");
  assert.match(actionText(row("webstore")), /^nginx, a web server/);
  // PHP behind nginx is described as PHP; a language that takes injection still wins.
  assert.equal(otherRuntime(row("shop-fpm").detected), "php");
  assert.equal(row("mixed").planned, "python");
  assert.equal(actionText(row("mixed")), "Will get OpenTelemetry Python once the controller applies it");
  // Off, or a language chosen by hand, is never overridden by the description.
  assert.equal(actionText({ ...row("mfa"), choice: "off" }), "Turned off");
  assert.equal(otherRuntime([]), null);
}

// A restart is offered only where the next pod differs: a skip-* pod without
// dd-trace (solr, nginx) or with its own SDK gains nothing from one.
{
  const base = { key: "shop/StatefulSet/solr", namespace: "shop", kind: "StatefulSet", name: "solr", detected: [], choice: "auto" as const, planned: "", pods: 3, current: 0, tracer: "none", action: "skip-public" };
  assert.equal(waiting(base), 0, "solr gains nothing");
  assert.equal(apmStatus(base, null), "off");
  assert.equal(waiting({ ...base, action: "skip-otel", tracer: "otel" }), 0, "its own SDK stays as it is");
  assert.equal(waiting({ ...base, action: "skip", tracer: "datadog" }), 3, "dd-trace is switched off");
  assert.equal(waiting({ ...base, action: "inject-java", tracer: "none" }), 3);
  assert.equal(restartGains({ action: "datadog", tracer: "datadog" }), true);
}

// Crashing pods are matched to their workload; the longest name wins.
{
  const r = (name: string, kind = "Deployment") => ({ key: `ns/${kind}/${name}`, namespace: "ns", kind, name, detected: [], choice: "auto" as const, planned: "", pods: 1, current: 0, tracer: "none", action: "inject-java" });
  const rows = [r("be"), r("be-proxy"), r("solr", "StatefulSet")];
  const issue = (pod: string, reason = "CrashLoopBackOff", namespace = "ns") => ({ namespace, pod, container: "app", state: "waiting", reason, at: null, exit_code: 1 });
  assert.deepEqual(crashingRows(rows, [issue("be-proxy-58db7bb679-8mhw7"), issue("be-proxy-58db7bb679-x2"), issue("solr-0", "OOMKilled"), issue("be-1-a", "CrashLoopBackOff", "other")]).map((c) => c.row.name), ["be-proxy"]);
}
