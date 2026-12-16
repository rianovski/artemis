import type { ObsFinding, ObsTraces } from "../api/observability.ts";

// Phase 15.1 helpers for the service page: Apdex wording, the order of traces
// and the one thing a finding opens. Pure, so the rules are tested.

export function apdexLabel(score: number | null): string {
  if (score === null) return "No data";
  if (score >= 0.94) return "Excellent";
  if (score >= 0.85) return "Good";
  if (score >= 0.7) return "Fair";
  if (score >= 0.5) return "Poor";
  return "Unacceptable";
}

/** A change smaller than this is noise, not a trend. */
const APDEX_STEP = 0.01;

/** "up 0.04 on the range before", or "" when it did not move or there is nothing to compare. */
export function apdexTrend(score: number | null, previous: number | null): { direction: "up" | "down" | "flat" | "none"; text: string } {
  if (score === null || previous === null) return { direction: "none", text: "" };
  const delta = score - previous;
  if (Math.abs(delta) < APDEX_STEP) return { direction: "flat", text: "same as the range before" };
  return delta > 0 ? { direction: "up", text: `up ${delta.toFixed(2)} on the range before` } : { direction: "down", text: `down ${(-delta).toFixed(2)} on the range before` };
}

export type TraceSort = "relevant" | "newest" | "slowest";

export const TRACE_SORTS: ReadonlyArray<readonly [TraceSort, string]> = [["relevant", "Most relevant"], ["newest", "Newest"], ["slowest", "Slowest"]];

/** Most relevant puts failing requests first, then the slowest of each group. Never mutates its input. */
export function sortTraces(traces: ObsTraces["traces"], errorIds: ReadonlySet<string>, sort: TraceSort): ObsTraces["traces"] {
  const copy = [...traces];
  const time = (t: ObsTraces["traces"][number]) => new Date(t.start).getTime();
  switch (sort) {
    case "newest": return copy.sort((a, b) => time(b) - time(a));
    case "slowest": return copy.sort((a, b) => b.duration_ms - a.duration_ms || time(b) - time(a));
    default: return copy.sort((a, b) => Number(errorIds.has(b.trace_id)) - Number(errorIds.has(a.trace_id)) || b.duration_ms - a.duration_ms || time(b) - time(a));
  }
}

export type FindingAction =
  | { kind: "endpoint"; name: string; label: string }
  | { kind: "trace"; id: string; label: string }
  | { kind: "dependency"; name: string; label: string }
  | { kind: "tab"; tab: "dependencies" | "deployments" | "errors" | "summary"; label: string }
  | { kind: "pod"; namespace: string; name: string; label: string }
  | { kind: "issue"; id: string; label: string };

const TRACE_LABEL: Record<string, string> = {
  endpoint_slower: "Open a slow request",
  n_plus_one: "Open the worst request",
  repeated_call: "Open the worst request",
};

/** The buttons of a finding: its sample request first, then what it is about. */
export function findingActions(f: ObsFinding): FindingAction[] {
  const out: FindingAction[] = [];
  if (f.trace?.id) out.push({ kind: "trace", id: f.trace.id, label: TRACE_LABEL[f.kind] ?? "Open a failing request" });
  const t = f.target;
  switch (t.type) {
    case "endpoint": if (t.name) out.push({ kind: "endpoint", name: t.name, label: "Open resource" }); break;
    case "error": if (t.id) out.push({ kind: "issue", id: t.id, label: "Open issue" }); break;
    case "dependency":
      // A service peer's id is its name; any other peer has no page of its own.
      if (t.name && t.id === t.name) out.push({ kind: "dependency", name: t.name, label: "Open service" });
      else out.push({ kind: "tab", tab: "dependencies", label: "Open dependencies" });
      break;
    case "pod": if (t.name && t.namespace) out.push({ kind: "pod", namespace: t.namespace, name: t.name, label: "Open pod" }); break;
    case "version": out.push({ kind: "tab", tab: "deployments", label: "Open deployments" }); break;
    default: break;
  }
  return out;
}
