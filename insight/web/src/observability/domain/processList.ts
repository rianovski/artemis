// The live process list's column sort. The agent sends processes busiest first,
// so CPU descending is the default and every other order is a re-sort.
import type { ObsProcess } from "../api/observability.ts";

export type ProcessSort = "cpu" | "memory" | "threads" | "age" | "name";

const value = (p: ObsProcess, key: Exclude<ProcessSort, "name">): number | null =>
  key === "cpu" ? p.cpu_pct : key === "memory" ? p.rss_bytes : key === "threads" ? p.threads : p.started_at === null ? null : -p.started_at;

/** dir -1 is largest first (for age: running longest first); unknown values sort last either way. */
export function sortProcesses(list: ObsProcess[], key: ProcessSort = "cpu", dir: 1 | -1 = key === "name" ? 1 : -1): ObsProcess[] {
  return [...list].sort((a, b) => {
    if (key === "name") return dir * a.name.localeCompare(b.name) || a.pid - b.pid;
    const va = value(a, key), vb = value(b, key);
    if ((va === null) !== (vb === null)) return va === null ? 1 : -1;
    return dir * ((va ?? 0) - (vb ?? 0)) || a.name.localeCompare(b.name) || a.pid - b.pid;
  });
}

/** The tracer a process loaded, read from its command line: what sends its spans, and so whether its requests carry a trace id. */
export interface ProcessTracer { key: "otel" | "datadog" | "elastic" | "newrelic"; label: string }

const TRACERS: Array<[RegExp, ProcessTracer]> = [
  [/opentelemetry-javaagent|@opentelemetry\/auto-instrumentations-node|opentelemetry-instrument\b|OpenTelemetry\.AutoInstrumentation/i, { key: "otel", label: "OpenTelemetry" }],
  [/dd-java-agent|dd-trace|ddtrace-run|Datadog\.Trace/i, { key: "datadog", label: "Datadog tracer" }],
  [/elastic-apm-agent|elasticapm/i, { key: "elastic", label: "Elastic APM" }],
  [/newrelic\.jar|newrelic-admin/i, { key: "newrelic", label: "New Relic" }],
];

export function processTracer(command: string): ProcessTracer | null {
  return TRACERS.find(([pattern]) => pattern.test(command))?.[1] ?? null;
}

/** The tracer each service's pods load, matched by namespace and pod name (`<service>-<replicaset>-<id>`); services with none are left out. */
export function serviceTracers(processes: ObsProcess[], services: Array<{ name: string; namespace?: string | null }>): Map<string, ProcessTracer> {
  const out = new Map<string, ProcessTracer>();
  const traced = processes.filter((p) => p.pod).map((p) => ({ p, tracer: processTracer(p.command) })).filter((x) => x.tracer);
  // Longest names first: "orders-api" must not take the pods of "orders-api-worker".
  for (const svc of [...services].sort((a, b) => b.name.length - a.name.length)) {
    const hit = traced.find(({ p }) => p.pod.startsWith(`${svc.name}-`) && (!svc.namespace || !p.namespace || p.namespace === svc.namespace)
      && ![...out.keys()].some((taken) => taken.length > svc.name.length && p.pod.startsWith(`${taken}-`)));
    if (hit?.tracer) out.set(svc.name, hit.tracer);
  }
  return out;
}
