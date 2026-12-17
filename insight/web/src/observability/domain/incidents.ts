import type { ObsIncident, ObsIncidentSeverity, ObsIncidentStatus } from "../api/observability.ts";

// Incidents (2026-12-17): the figures and order the Incidents page shows. The
// page only draws; what counts as "taken" or "fixed" and how long each step
// took is decided here.

type IncidentLike = Pick<ObsIncident, "status" | "severity" | "created_at" | "acknowledged_at" | "resolved_at">;

export const SEVERITY_ORDER: readonly ObsIncidentSeverity[] = ["critical", "high", "medium", "low"];
export const SEVERITY_LABEL: Record<ObsIncidentSeverity, string> = { critical: "Critical", high: "High", medium: "Medium", low: "Low" };
export const STATUS_LABEL: Record<ObsIncidentStatus, string> = { open: "Open", acknowledged: "Acknowledged", resolved: "Resolved" };

const at = (iso: string | undefined) => (iso ? Date.parse(iso) : NaN);

function median(values: number[]): number | null {
  const sorted = values.filter((v) => Number.isFinite(v) && v >= 0).sort((a, b) => a - b);
  if (!sorted.length) return null;
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

export interface IncidentStats {
  open: number;
  acknowledged: number;
  resolved: number;
  /** Unresolved ones by severity, for the bar on the summary. */
  active: Record<ObsIncidentSeverity, number>;
  /** Median time from opened to taken, and to fixed, in ms (null: none yet). */
  mtta: number | null;
  mttr: number | null;
  /** How long the oldest unresolved one has been going, in ms. */
  oldestActive: number | null;
}

export function incidentStats(list: readonly IncidentLike[], now: number): IncidentStats {
  const active: Record<ObsIncidentSeverity, number> = { critical: 0, high: 0, medium: 0, low: 0 };
  let oldest: number | null = null;
  for (const i of list) {
    if (i.status === "resolved") continue;
    active[i.severity] = (active[i.severity] ?? 0) + 1;
    const age = now - at(i.created_at);
    if (Number.isFinite(age) && (oldest === null || age > oldest)) oldest = age;
  }
  return {
    open: list.filter((i) => i.status === "open").length,
    acknowledged: list.filter((i) => i.status === "acknowledged").length,
    resolved: list.filter((i) => i.status === "resolved").length,
    active,
    mtta: median(list.filter((i) => i.acknowledged_at).map((i) => at(i.acknowledged_at) - at(i.created_at))),
    mttr: median(list.filter((i) => i.status === "resolved" && i.resolved_at).map((i) => at(i.resolved_at) - at(i.created_at))),
    oldestActive: oldest,
  };
}

/** Unresolved first, worst and then oldest first (it has waited longest); then the most recently resolved. */
export function sortIncidents<T extends IncidentLike & { id: number }>(list: readonly T[]): T[] {
  const rank = (s: ObsIncidentSeverity) => { const r = SEVERITY_ORDER.indexOf(s); return r < 0 ? SEVERITY_ORDER.length : r; };
  return [...list].sort((a, b) => {
    const ar = a.status === "resolved", br = b.status === "resolved";
    if (ar !== br) return ar ? 1 : -1;
    if (ar) return at(b.resolved_at) - at(a.resolved_at) || b.id - a.id;
    // An unacknowledged one needs a person before an acknowledged one does.
    if (a.status !== b.status) return a.status === "open" ? -1 : 1;
    return rank(a.severity) - rank(b.severity) || at(a.created_at) - at(b.created_at) || a.id - b.id;
  });
}

/** "45s", "12 min", "3 h 5 min", "2 d 4 h". */
export function duration(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || ms < 0) return "–";
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min`;
  const h = Math.floor(m / 60), rm = m % 60;
  if (h < 48) return rm ? `${h} h ${rm} min` : `${h} h`;
  const d = Math.floor(h / 24), rh = h % 24;
  return rh ? `${d} d ${rh} h` : `${d} d`;
}

/** How long an incident has lasted: until it was resolved, or until now. */
export function lasted(i: IncidentLike, now: number): number {
  const end = i.status === "resolved" && i.resolved_at ? at(i.resolved_at) : now;
  return end - at(i.created_at);
}

/** The unresolved incident already opened for a Home issue, if any. */
export function activeIncidentFor<T extends Pick<ObsIncident, "issue_id" | "status">>(list: readonly T[] | null | undefined, issueId: string): T | undefined {
  return list?.find((i) => i.issue_id === issueId && i.status !== "resolved");
}

/** A Home issue's severity as an incident's: critical stays critical, a warning is high, the rest low. */
export function severityFromIssue(severity: string): ObsIncidentSeverity {
  return severity === "critical" ? "critical" : severity === "warning" ? "high" : "low";
}

export interface IncidentFilter { status: "active" | ObsIncidentStatus | "all"; severity: ObsIncidentSeverity | ""; text: string }

export function filterIncidents<T extends IncidentLike & Pick<ObsIncident, "title" | "service" | "assignee">>(list: readonly T[], f: IncidentFilter): T[] {
  const text = f.text.trim().toLowerCase();
  return list.filter((i) =>
    (f.status === "all" || (f.status === "active" ? i.status !== "resolved" : i.status === f.status)) &&
    (!f.severity || i.severity === f.severity) &&
    (!text || `${i.title} ${i.service} ${i.assignee}`.toLowerCase().includes(text)));
}
