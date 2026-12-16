import type { ObsMobileIssue, ObsMobileVersionCount, ObsMobileVersionPerf, ObsMobileVital, ObsPoint, ObsSeries, ObsVitalRating, ObsVitalUnit } from "../api/observability.ts";

// Mobile phases M2 and M5: the Summary's and the vital panel's rules, kept
// pure so they are tested. The bands themselves are core-api's
// (artemis/mobile_vitals.go), so the page and the monitors never disagree.

const seconds = (ms: number) => ms >= 1000 ? `${(ms / 1000).toFixed(2)} s` : `${Math.round(ms)} ms`;

/** A vital's value in its own unit: "2.40 s", "0.21%", "1.5 s/h", "34 MB". */
export function formatVital(value: number | null | undefined, unit: ObsVitalUnit): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "-";
  switch (unit) {
    case "ms": return seconds(value);
    case "percent": return `${value === 0 ? "0" : value < 1 ? value.toFixed(2) : value.toFixed(1)}%`;
    case "s_per_hour": return `${value < 10 ? value.toFixed(1) : Math.round(value)} s/h`;
    case "mb": return `${Math.round(value)} MB`;
  }
}

/** The card state for a rating: poor is bad, needs work warns, good is plain. */
export function vitalState(rating: ObsVitalRating): "bad" | "warn" | undefined {
  return rating === "poor" ? "bad" : rating === "needs_work" ? "warn" : undefined;
}

export const VITAL_RATINGS: Record<Exclude<ObsVitalRating, "">, string> = { good: "Good", needs_work: "Needs work", poor: "Poor" };

/** "good ≤ 2.00 s · poor ≥ 5.00 s", or nothing for a vital without bands. */
export function vitalBandText(v: Pick<ObsMobileVital, "good" | "poor" | "unit" | "custom">): string {
  if (v.poor === undefined) return "";
  return [v.good !== undefined && `good ≤ ${formatVital(v.good, v.unit)}`, `poor ≥ ${formatVital(v.poor, v.unit)}`, v.custom && "set for this app"].filter(Boolean).join(" · ");
}

/**
 * Crash-free sessions per version over time, in percent, for the versions
 * with the most sessions (the rest would only be noise). A step without
 * sessions has no point rather than 100 %.
 */
export function crashFreeSeries(sessions: Record<string, ObsPoint[]>, crashed: Record<string, ObsPoint[]>, top = 5): ObsSeries[] {
  const total = (points: ObsPoint[]) => points.reduce((sum, p) => sum + p.v, 0);
  return Object.entries(sessions)
    .filter(([, points]) => total(points) > 0)
    .sort((a, b) => total(b[1]) - total(a[1]) || a[0].localeCompare(b[0]))
    .slice(0, top)
    .map(([version, points]) => {
      const hits = new Map((crashed[version] ?? []).map((p) => [p.t, p.v]));
      return { name: version || "unknown", points: points.filter((p) => p.v > 0).map((p) => ({ t: p.t, v: Math.max(0, 100 * (1 - (hits.get(p.t) ?? 0) / p.v)) })) };
    });
}

/** Rows for a stacked bar chart: one row per time, the busiest keys kept and the rest summed as Other. */
export function stackRows(series: Record<string, ObsPoint[]>, top = 6): { keys: string[]; rows: Array<Record<string, number>> } {
  const totals = Object.entries(series).map(([name, points]) => ({ name, total: points.reduce((sum, p) => sum + p.v, 0) }))
    .filter((x) => x.total > 0).sort((a, b) => b.total - a.total || a.name.localeCompare(b.name));
  const kept = new Set(totals.slice(0, top).map((x) => x.name));
  const other = totals.length > top;
  const keys = [...kept, ...(other ? ["Other"] : [])];
  const byTime = new Map<number, Record<string, number>>();
  for (const [name, points] of Object.entries(series)) for (const p of points) {
    if (!kept.has(name) && !other) continue;
    const row = byTime.get(p.t) ?? { t: p.t };
    const key = kept.has(name) ? name : "Other";
    row[key] = (row[key] ?? 0) + p.v;
    byTime.set(p.t, row);
  }
  return { keys, rows: [...byTime.values()].sort((a, b) => a.t - b.t) };
}

export interface DeploymentRow {
  version: string; screenViews: number; sessions: number | null; crashFree: number | null;
  coldStart: number | null; ttfd: number | null; newIssues: number; peopleHit: number | null;
}

/**
 * A version per row, newest first as core-api sorted them: its traffic and
 * speed (mobile-summary), sessions and crash-free (mobile-counts), and the
 * issues it brought (first seen in it, and seen since history began rather
 * than only since the store started keeping lines).
 */
export function deploymentRows(perf: ObsMobileVersionPerf[], counts: ObsMobileVersionCount[], issues: Pick<ObsMobileIssue, "first_version" | "since_history" | "users">[]): DeploymentRow[] {
  const byVersion = new Map(counts.map((c) => [c.version, c]));
  const order = [...perf.map((p) => p.version), ...counts.map((c) => c.version).filter((v) => !perf.some((p) => p.version === v))];
  return order.map((version) => {
    const p = perf.find((x) => x.version === version);
    const c = byVersion.get(version);
    const brought = issues.filter((i) => i.first_version === version && !i.since_history);
    const named = brought.filter((i) => i.users !== null);
    return {
      version, screenViews: p?.screen_views ?? 0, sessions: c?.sessions ?? null, crashFree: c?.crash_free ?? null,
      coldStart: p?.ttid_cold ?? null, ttfd: p?.ttfd ?? null, newIssues: brought.length,
      peopleHit: named.length ? named.reduce((sum, i) => sum + (i.users ?? 0), 0) : null,
    };
  });
}

/** The newest crashes and ANRs that are not closed, for the Summary's last section. */
export function recentCrashes<T extends Pick<ObsMobileIssue, "kind" | "status" | "last_seen" | "id">>(issues: T[], n = 5): T[] {
  return issues.filter((i) => (i.kind === "crash" || i.kind === "anr") && i.status !== "resolved" && i.status !== "ignored")
    .sort((a, b) => b.last_seen.localeCompare(a.last_seen) || a.id.localeCompare(b.id)).slice(0, n);
}

/** A rate's change in points (an error rate 0.04 → 0.10 is "+6 pts"); null without a period before. */
export function ratePoints(now: number | null, before: number | null): number | null {
  if (now === null || before === null) return null;
  return Math.round((now - before) * 1000) / 10;
}
