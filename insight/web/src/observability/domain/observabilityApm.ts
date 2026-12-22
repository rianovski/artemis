// Manage Observability › APM (phase 17.0a/17.0b): one row per workload of a
// namespace with APM on, joining what the administrator chose, what the
// agents detected and what the cluster's controller reports.
import type { InstrumentLanguage } from "./observabilityInstrument.ts";
import type { ObsAgentApm, ObsApmLanguage, ObsApmPolicy, ObsContainerIssue } from "../api/observability.ts";

export const LANGUAGE_LABELS: Record<string, string> = {
  java: "Java", nodejs: "Node.js", python: "Python", dotnet: ".NET", go: "Go", rust: "Rust", ruby: "Ruby", php: "PHP",
  erlang: "Erlang/Elixir", deno: "Deno", perl: "Perl", nginx: "nginx", httpd: "Apache httpd", native: "C/C++",
};

/** Runtimes the agent names (0.18.6) that take no zero-code injection, in the
 *  order a workload with several is described by: what each needs, and its
 *  tab in the Add Tracing guide when there is one. */
const NOT_INJECTED: ReadonlyArray<readonly [string, string, InstrumentLanguage?]> = [
  ["ruby", "not injected here: add tracing in its image, no code change", "ruby"],
  ["php", "not injected here: add tracing in its image, no code change", "php"],
  ["erlang", "not injected here: add tracing with a small code change", "elixir"],
  ["go", "not injected here: add tracing in its image build, no code change", "go"],
  ["rust", "not injected here: add tracing with a small code change", "rust"],
  ["deno", "not injected here: turn on tracing in its image, no code change", "deno"],
  ["perl", "no OpenTelemetry auto-instrumentation exists for Perl"],
  ["nginx", "a web server: traced through the app behind it, or the OpenTelemetry nginx module"],
  ["httpd", "a web server: traced through the app behind it, or the OpenTelemetry httpd module"],
  ["native", "not injected here: your own services add tracing in their code; databases and caches stay as they are", "cpp"],
];

/** The runtime a workload with no injectable language is described by. */
export function otherRuntime(detected: string[]): string | null {
  return NOT_INJECTED.find(([id]) => detected.includes(id))?.[0] ?? null;
}

function otherText(runtime: string, sendsTraces: boolean): string {
  const label = LANGUAGE_LABELS[runtime] ?? runtime;
  // An app with its own SDK sets OTEL_* and is reported as skip-otel, so the
  // traces of a row described here are the agent's eBPF capture.
  if (sendsTraces) return `${label}, traced by the Artemis Sensor from outside the app (no SDK needed)`;
  return `${label}, ${NOT_INJECTED.find(([id]) => id === runtime)?.[1] ?? "no zero-code instrumentation"}`;
}

export type ApmChoice = "auto" | "off" | ObsApmLanguage;

export interface ApmRow {
  key: string;
  namespace: string;
  kind: string;
  name: string;
  /** Runtimes the agents saw in the workload's containers. */
  detected: string[];
  choice: ApmChoice;
  /** The language the controller is told, or "" when it is told none. */
  planned: string;
  pods: number | null;
  current: number | null;
  tracer: string;
  action: string;
}

export const apmKey = (namespace: string, kind: string, name: string) => `${namespace}/${kind}/${name}`;

const RESTARTABLE = new Set(["Deployment", "StatefulSet", "DaemonSet"]);
export const restartable = (kind: string) => RESTARTABLE.has(kind);

/** Rows of the namespaces that are on (in the draft), sorted by namespace then name. */
export function apmRows(data: ObsAgentApm, namespaces: string[], overrides: Record<string, string>): ApmRow[] {
  const on = new Set(namespaces);
  const rows = new Map<string, ApmRow>();
  const row = (namespace: string, kind: string, name: string): ApmRow | null => {
    if (!on.has(namespace) || !RESTARTABLE.has(kind)) return null;
    const key = apmKey(namespace, kind, name);
    let r = rows.get(key);
    if (!r) {
      r = { key, namespace, kind, name, detected: [], choice: (overrides[key] as ApmChoice | undefined) ?? "auto", planned: "", pods: null, current: null, tracer: "", action: "" };
      rows.set(key, r);
    }
    return r;
  };
  for (const d of data.detected) {
    const r = row(d.namespace, d.kind, d.name);
    if (r && !r.detected.includes(d.runtime)) r.detected.push(d.runtime);
  }
  for (const w of data.workloads) {
    const r = row(w.namespace, w.kind, w.name);
    if (r) Object.assign(r, { pods: w.pods, current: w.current, tracer: w.tracer, action: w.action });
  }
  for (const key of Object.keys(overrides)) {
    const [namespace, kind, name] = key.split("/");
    if (namespace && kind && name) row(namespace, kind, name);
  }
  for (const r of rows.values()) r.planned = plannedLanguage(r.choice, r.detected);
  return [...rows.values()].sort((a, b) => a.namespace.localeCompare(b.namespace) || a.name.localeCompare(b.name) || a.kind.localeCompare(b.kind));
}

const ORDER = ["java", "dotnet", "nodejs", "python"];

/** What the hub tells the controller for a choice (core-api's ApmWorkloads). */
export function plannedLanguage(choice: ApmChoice, detected: string[]): string {
  if (choice === "off") return "";
  if (choice !== "auto") return choice;
  return ORDER.find((l) => detected.includes(l)) ?? "";
}

/** The runtime a row is described by when nothing is injected into it, or null. */
function describedRuntime(r: ApmRow): string | null {
  if (r.choice !== "auto" || r.planned || !["", "skip", "skip-public"].includes(r.action)) return null;
  return otherRuntime(r.detected);
}

/** The Add Tracing tab that helps a row nothing is injected into, or null.
 *  A C/C++ row already traced from outside gets none: it is mostly databases. */
export function tracingGuide(r: ApmRow, sendsTraces = false): InstrumentLanguage | null {
  const runtime = describedRuntime(r);
  if (!runtime || (runtime === "native" && sendsTraces)) return null;
  return NOT_INJECTED.find(([id]) => id === runtime)?.[2] ?? null;
}

/** What the workload's next pod gets, in words. `sendsTraces`: its traces
 *  already reach Artemis (the agent's capture), from the Traces column. */
export function actionText(r: ApmRow, sendsTraces = false): string {
  const other = describedRuntime(r);
  if (other) return otherText(other, sendsTraces);
  switch (r.action) {
    case "skip-otel": return "Has its own OpenTelemetry SDK — left as it is";
    case "datadog": return "Datadog tracer — now sent to Artemis";
    case "skip-public": return "Public image (nginx, Redis…) — choose a language to instrument it";
    case "skip": return r.choice === "off" ? "Turned off" : "No language found — choose one to instrument it";
    case "": break;
    default:
      if (r.action.startsWith("inject-")) return `OpenTelemetry ${LANGUAGE_LABELS[r.action.slice(7)] ?? r.action.slice(7)}`;
      return r.action;
  }
  if (r.planned) return `Will get OpenTelemetry ${LANGUAGE_LABELS[r.planned] ?? r.planned} once the controller applies it`;
  return r.choice === "off" ? "Turned off" : "No language found yet";
}

/** Pods still running without what their workload now gets. */
/** Whether a restart changes what the workload's pods run: an injected
 *  language, or a Datadog tracer pointed at Artemis or switched off. The agent
 *  reports a skip-* pod without the Datadog-off mark as not current, but a pod
 *  with no dd-trace (solr, nginx) or with its own SDK gains nothing. */
export function restartGains(r: Pick<ApmRow, "action" | "tracer">): boolean {
  return r.action.startsWith("inject-") || r.action === "datadog" || r.tracer === "datadog";
}

/** Pods that run without what their next pod gets (0 when a restart adds nothing). */
export function waiting(r: ApmRow): number {
  if (r.pods === null || r.current === null || !restartGains(r)) return 0;
  return Math.max(0, r.pods - r.current);
}

export type ApmApply = "applied" | "waiting" | "unsupported" | "default";

/** Whether the controller runs the saved choice (null: it never reported APM). */
export function apmApplyState(policy: ObsApmPolicy, applied: number | null): ApmApply {
  if (policy.revision === 0) return "default";
  if (applied === null) return "unsupported";
  return applied >= policy.revision ? "applied" : "waiting";
}

/** Namespaces offered: what the agents saw (not system), plus the ones on. */
export function apmNamespaces(data: ObsAgentApm, on: string[]): string[] {
  const names = new Set(on);
  for (const ns of data.namespaces) if (!ns.system) names.add(ns.name);
  return [...names].sort();
}

/** Overrides without "auto" and without workloads of namespaces that are off stays as saved. */
export function cleanOverrides(overrides: Record<string, string>): Record<string, string> {
  return Object.fromEntries(Object.entries(overrides).filter(([, v]) => v && v !== "auto"));
}

export function sameDraft(policy: ObsApmPolicy, namespaces: string[], overrides: Record<string, string>): boolean {
  const a = [...policy.namespaces].sort().join(",");
  const b = [...namespaces].sort().join(",");
  const o1 = JSON.stringify(Object.entries(cleanOverrides(policy.overrides)).sort());
  const o2 = JSON.stringify(Object.entries(cleanOverrides(overrides)).sort());
  return a === b && o1 === o2;
}

/**
 * Where a workload's restart stands: sent to the agent, waiting its turn,
 * its pods rolling out, or done. "requested" holds the workloads restarted
 * from this page, so rolling out and done are only shown for those.
 */
export type RestartStep = { step: "sent" } | { step: "queued"; position: number } | { step: "failed"; message: string } | { step: "rolling" } | { step: "done" } | null;

export function restartStep(data: ObsAgentApm, r: ApmRow, requested: ReadonlySet<string>): RestartStep {
  const pending = data.restart && (data.restart_done ?? 0) < data.restart.id ? data.restart : null;
  if (pending && apmKey(pending.namespace, pending.kind, pending.name) === r.key) return { step: "sent" };
  const at = (data.restart_queue ?? []).findIndex((q) => apmKey(q.namespace, q.kind, q.name) === r.key);
  if (at >= 0) return { step: "queued", position: at + 1 + (pending ? 1 : 0) };
  // A refused restart is shown while the workload still waits, whoever asked for it.
  const failed = (data.restart_failures ?? []).find((f) => apmKey(f.namespace, f.kind, f.name) === r.key);
  if (failed && waiting(r) > 0) return { step: "failed", message: failed.message };
  if (!requested.has(r.key)) return null;
  return waiting(r) > 0 ? { step: "rolling" } : { step: "done" };
}

/** Workloads with pods still waiting for a restart that nothing has asked for yet (a refused one is retried by itself). */
export function restartCandidates(data: ObsAgentApm, rows: ApmRow[], requested: ReadonlySet<string>): ApmRow[] {
  return rows.filter((r) => waiting(r) > 0 && restartable(r.kind) && restartStep(data, r, requested) === null);
}

/** True while something restarted from this page has not finished. */
export function restartsInFlight(data: ObsAgentApm, rows: ApmRow[], requested: ReadonlySet<string>): boolean {
  if (data.restart && (data.restart_done ?? 0) < data.restart.id) return true;
  if ((data.restart_queue ?? []).length) return true;
  return rows.some((r) => restartStep(data, r, requested)?.step === "rolling");
}

/** Whether an instrumented workload's traces arrive (Datadog's "is it reporting").
 * The agent names the service after the workload, so the match is by
 * namespace and name; a service the SDK named itself is matched by name only. */
export type TraceState = { state: "receiving"; rps: number | null; language?: string } | { state: "silent" } | { state: "waiting" } | null;

export interface TraceService { name: string; namespace: string; rps: number | null; traced?: boolean; language?: string }

export function traceState(r: Pick<ApmRow, "namespace" | "name" | "action" | "current">, services: TraceService[] | null): TraceState {
  if (!services) return null;
  const sending = r.action.startsWith("inject-") || r.action === "datadog" || r.action === "skip-otel";
  const s = services.find((x) => x.namespace === r.namespace && x.name === r.name) ?? services.find((x) => x.name === r.name);
  if (s && s.traced !== false && (s.rps ?? 0) > 0) return { state: "receiving", rps: s.rps, language: s.language };
  if (!sending) return null;
  if (!r.current) return { state: "waiting" };
  return { state: "silent" };
}

/** The status pills above the workloads: what an administrator acts on. */
export type ApmStatus = "restart" | "silent" | "receiving" | "pending" | "off";
export const APM_STATUSES: ReadonlyArray<readonly [ApmStatus, string, "warn" | "ok" | "idle"]> = [
  ["restart", "Needs a restart", "warn"], ["silent", "No traces", "warn"], ["receiving", "Sending traces", "ok"], ["pending", "Instrumented, not checked yet", "idle"], ["off", "Not instrumented", "idle"],
];

export function apmStatus(r: ApmRow, trace: TraceState): ApmStatus {
  if (waiting(r) > 0) return "restart";
  if (trace?.state === "silent") return "silent";
  if (trace?.state === "receiving") return "receiving";
  return r.planned || r.action.startsWith("inject-") || r.action === "datadog" || r.action === "skip-otel" ? "pending" : "off";
}

/** The controller reports this when the cluster's chart has apm.enabled off (or predates 0.17.0, where the webhook first ships). */
export function apmChartOff(webhook: string): boolean {
  return webhook.includes("apm.enabled");
}

/** Turns the webhook on: keeps the release's own values (enroll token included) and adds apm.enabled. Run where kubectl reaches the cluster. */
export function apmEnableCommand(chart: string): string {
  return [
    "helm get values artemis-sensor -n artemis -o yaml > artemis-values.yaml",
    `helm upgrade artemis-sensor ${chart} -n artemis -f artemis-values.yaml --set apm.enabled=true --force-conflicts`,
    "rm artemis-values.yaml",
  ].join("\n");
}

/** Workloads of these rows whose containers crash on start (CrashLoopBackOff),
 *  matched by pod name (`<deployment>-<hash>-<id>`, `<statefulset>-<n>`; the
 *  longest workload name wins). A restart starts every pod again, so a crash
 *  that comes from shared config (a secret, a vault) spreads to each one. */
export function crashingRows(rows: ApmRow[], issues: ObsContainerIssue[]): Array<{ row: ApmRow; pod: string; container: string }> {
  const out = new Map<string, { row: ApmRow; pod: string; container: string }>();
  for (const i of issues) {
    if (i.reason !== "CrashLoopBackOff") continue;
    const row = rows
      .filter((r) => r.namespace === i.namespace && i.pod.startsWith(`${r.name}-`))
      .sort((a, b) => b.name.length - a.name.length)[0];
    if (row && !out.has(row.key)) out.set(row.key, { row, pod: i.pod, container: i.container });
  }
  return [...out.values()].sort((a, b) => a.row.key.localeCompare(b.row.key));
}
