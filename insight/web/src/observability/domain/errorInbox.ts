// Error Inbox list helpers: relative times ("5m ago", "3d old"), the service
// choices with counts, and the column sort.
import type { ObsIssue } from "../api/observability.ts";

export type IssueSort = "count" | "last" | "first";

/** A short distance in time: "now", "42s", "5m", "3h", "2d", "6w". */
export function shortSpan(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 10) return "now";
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 48) return `${h}h`;
  const d = Math.floor(h / 24);
  return d < 14 ? `${d}d` : `${Math.floor(d / 7)}w`;
}

export function ago(iso: string, now: number): string {
  const t = Date.parse(iso);
  if (!Number.isFinite(t)) return "-";
  const span = shortSpan(now - t);
  return span === "now" ? "just now" : `${span} ago`;
}

/** Services that have issues, most issues first. */
export function issueServices(issues: ObsIssue[]): Array<[string, number]> {
  const n = new Map<string, number>();
  for (const i of issues) if (i.service) n.set(i.service, (n.get(i.service) ?? 0) + 1);
  return [...n].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
}

/** Most errors, latest seen or newest first; ties fall back to the count, then the id. */
export function sortIssues<T extends ObsIssue>(issues: T[], key: IssueSort = "count"): T[] {
  const at = (iso: string) => Date.parse(iso) || 0;
  return [...issues].sort((a, b) =>
    (key === "last" ? at(b.last_seen) - at(a.last_seen) : key === "first" ? at(b.first_seen) - at(a.first_seen) : 0)
    || b.count - a.count || a.id.localeCompare(b.id));
}
