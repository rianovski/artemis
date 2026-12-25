// How often a monitor would have changed status over a chart's time, from the
// values it reads: what a threshold means before it is saved.

import type { ObsSeries } from "../api/observability.ts";

export interface MonitorPreview {
  /** Times a group got there and stayed as long as the monitor asks. */
  critical: number; warn: number;
  /** Seconds some group spent critical or warning, overlaps counted once. */
  trouble: number;
  /** The highest value read, and whose it was. */
  peak: { group: string; value: number; t: number } | null;
}

interface Run { from: number; to: number; critical: boolean }

/**
 * Reads each group's line the way the monitor does: at or above a threshold
 * for `holdMinutes` counts. A point stands for its whole step, and a hole of
 * more than two steps ends a run. A group that goes from warning to critical
 * is one critical, not a warning as well.
 */
export function previewMonitor(series: ObsSeries[], step: number, warn: number | null, critical: number, holdMinutes: number): MonitorPreview {
  const hold = holdMinutes * 60;
  const out: MonitorPreview = { critical: 0, warn: 0, trouble: 0, peak: null };
  const runs: Run[] = [];
  const stretches = (points: ObsSeries["points"], limit: number) => {
    const found: Array<{ from: number; to: number }> = [];
    let open: { from: number; to: number } | null = null;
    for (const p of points) {
      if (open && p.t - open.to > step) { found.push(open); open = null; }
      if (p.v >= limit) { if (open) open.to = p.t + step; else open = { from: p.t, to: p.t + step }; }
      else if (open) { found.push(open); open = null; }
    }
    if (open) found.push(open);
    return found.filter((s) => s.to - s.from >= hold);
  };
  for (const line of series) {
    const points = line.points.filter((p) => Number.isFinite(p.v));
    for (const p of points) if (!out.peak || p.v > out.peak.value) out.peak = { group: line.name, value: p.v, t: p.t };
    const high = critical > 0 ? stretches(points, critical) : [];
    out.critical += high.length;
    runs.push(...high.map((s) => ({ ...s, critical: true })));
    if (warn === null || !(warn > 0) || warn >= critical) continue;
    const low = stretches(points, warn);
    out.warn += low.filter((s) => !high.some((h) => h.from < s.to && h.to > s.from)).length;
    runs.push(...low.map((s) => ({ ...s, critical: false })));
  }
  let end = -Infinity;
  for (const r of runs.sort((a, b) => a.from - b.from)) {
    out.trouble += Math.max(0, r.to - Math.max(r.from, end));
    end = Math.max(end, r.to);
  }
  return out;
}

const times = (n: number) => (n === 1 ? "once" : n === 2 ? "twice" : `${n} times`);

/** One sentence on what these thresholds would have done. */
export function previewSentence(p: MonitorPreview, span: string): string {
  if (!p.critical && !p.warn) return `With these thresholds it would have stayed quiet for the last ${span}.`;
  const minutes = Math.round(p.trouble / 60);
  const length = minutes < 120 ? `${minutes} min` : `${(minutes / 60).toFixed(minutes < 600 ? 1 : 0)} h`;
  const what = [p.critical ? `gone critical ${times(p.critical)}` : "", p.warn ? `warned ${times(p.warn)}` : ""].filter(Boolean).join(" and ");
  return `With these thresholds it would have ${what} in the last ${span}, for about ${length} in all.`;
}
