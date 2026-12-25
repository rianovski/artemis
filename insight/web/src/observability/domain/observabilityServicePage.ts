import { RANGE_PRESETS } from "./observabilityQuery.ts";
import type { ObsDependency, ObsEndpoint, ObsFinding, ObsServiceKind, ObsSpan } from "../api/observability.ts";

// Phase 15.7 helpers for the service page header, the Software Catalog
// preview and the single-span trace note. Pure, so the rules are tested.

export type HealthLevel = "healthy" | "warning" | "critical" | "idle" | "unknown";
export interface ServiceHealth { level: HealthLevel; label: string; tone: "ok" | "warn" | "bad" | "idle" }

const HEALTH: Record<HealthLevel, ServiceHealth> = {
  healthy: { level: "healthy", label: "Healthy", tone: "ok" },
  warning: { level: "warning", label: "Warning", tone: "warn" },
  critical: { level: "critical", label: "Critical", tone: "bad" },
  idle: { level: "idle", label: "No traffic", tone: "idle" },
  unknown: { level: "unknown", label: "Checking", tone: "idle" },
};

/**
 * The header pill. The findings decide: a critical finding is Critical, a
 * warning is Warning, notes alone leave the service Healthy. A service with
 * no requests in the range and nothing to flag has No traffic. While the
 * findings cannot be read the error rate stands in (the same 1 % and 5 %
 * lines as the rest of the page), so the pill never claims more than is known.
 */
export function serviceHealth(findings: ReadonlyArray<ObsFinding> | null | undefined, rps: number | null | undefined, errorPct: number | null | undefined, loading = false, checking = false): ServiceHealth {
  if (findings) {
    if (findings.some((f) => f.severity === "critical")) return HEALTH.critical;
    if (findings.some((f) => f.severity === "warning")) return HEALTH.warning;
    // Nothing found yet is not healthy while sources are still being read.
    if (checking) return HEALTH.unknown;
    // The findings look for changes: a service that always fails this often has none, and is not healthy.
    if ((errorPct ?? 0) >= 5) return HEALTH.critical;
    if ((errorPct ?? 0) >= 1) return HEALTH.warning;
    return rps ? HEALTH.healthy : HEALTH.idle;
  }
  if (loading) return HEALTH.unknown;
  if (errorPct !== null && errorPct !== undefined) {
    if (errorPct >= 5) return HEALTH.critical;
    if (errorPct >= 1) return HEALTH.warning;
  }
  return rps ? HEALTH.healthy : HEALTH.idle;
}

const SEVERITY_RANK: Record<ObsFinding["severity"], number> = { critical: 0, warning: 1, info: 2 };

/** The most urgent findings first, the server's order kept within a severity. */
export function topFindings(findings: ReadonlyArray<ObsFinding> | null | undefined, limit: number): ObsFinding[] {
  return (findings ?? []).map((f, i) => ({ f, i })).sort((a, b) => SEVERITY_RANK[a.f.severity] - SEVERITY_RANK[b.f.severity] || a.i - b.i).slice(0, limit).map((x) => x.f);
}

/** Where the service spends its time: the endpoints with the most total time, then the busiest. */
export function topEndpointsByTime(endpoints: ReadonlyArray<ObsEndpoint>, limit: number): ObsEndpoint[] {
  const time = (e: ObsEndpoint) => e.total_s ?? -1;
  return [...endpoints].sort((a, b) => time(b) - time(a) || (b.rps ?? 0) - (a.rps ?? 0) || a.name.localeCompare(b.name)).slice(0, limit);
}

/**
 * The header numbers over the whole range, added up from the endpoints, for a
 * service whose current window is empty (a quiet service answered a few
 * requests earlier in the hour): "-" next to "1 req" reads as a contradiction.
 * Null when the endpoints counted nothing either.
 */
export function rangeNumbers(endpoints: ReadonlyArray<ObsEndpoint>, rangeKey: string): { rps: number; error_pct: number; p95_ms: number | null } | null {
  const seconds = RANGE_PRESETS.find((r) => r.key === rangeKey)?.seconds;
  const requests = endpoints.reduce((sum, e) => sum + (e.requests ?? 0), 0);
  if (!seconds || requests <= 0) return null;
  const errors = endpoints.reduce((sum, e) => sum + (e.errors ?? 0), 0);
  const p95s = endpoints.map((e) => e.range_p95_ms).filter((v): v is number => typeof v === "number");
  return { rps: requests / seconds, error_pct: (100 * errors) / requests, p95_ms: p95s.length ? Math.max(...p95s) : null };
}

/** The peers carrying the most traffic. */
export function topPeers(rows: ReadonlyArray<ObsDependency>, limit: number): ObsDependency[] {
  return [...rows].sort((a, b) => (b.rps ?? -1) - (a.rps ?? -1) || a.service.localeCompare(b.service)).slice(0, limit);
}

/** A click that should skip the preview and open the full page: Ctrl, Cmd or Shift, or the middle button. */
export function opensFullPage(event: { ctrlKey: boolean; metaKey: boolean; shiftKey: boolean; button?: number }): boolean {
  return event.ctrlKey || event.metaKey || event.shiftKey || event.button === 1;
}

export const ALONE_NOTE = "This request was captured on its own. No call could be tied to it with certainty (for example, the pod was serving other requests at the same time, or the request ran longer than 5 seconds). Calls it made are listed under the service's dependencies.";

/**
 * A trace of one span from the eBPF agent. When the span names its SDK it
 * must be the agent's own (an application's SDK sends real, connected spans);
 * when it does not, one span is all there is to go on.
 */
export function capturedAlone(spans: ReadonlyArray<Pick<ObsSpan, "resource">>): boolean {
  if (spans.length !== 1) return false;
  const sdk = spans[0].resource?.["telemetry.sdk.name"];
  return !sdk || sdk === "artemis-sensor";
}

/** Every listed trace is a single span (counts the whole trace); an unknown count says nothing. */
export function allCapturedAlone(spanCounts: ReadonlyArray<number | null | undefined>): boolean {
  return spanCounts.length > 0 && spanCounts.every((n) => n === 1);
}

/** The kind tag in the header and the preview; an older server sends no kind and the row is an application. */
export function serviceKindLabel(kind: ObsServiceKind | undefined): string {
  return kind === "job" ? "CronJob" : kind === "platform" ? "Platform" : "Application";
}

/** The owning team's name when the team list knows it, else the id the catalog holds. */
export function ownerName(teamId: string | undefined, names: ReadonlyMap<string, string>): string {
  return teamId ? names.get(teamId) ?? teamId : "";
}
