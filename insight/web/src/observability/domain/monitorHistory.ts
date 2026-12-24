// A monitor's status over time, put together from its status changes: the
// lanes above the history table.

import type { ObsMonitor, ObsMonitorEvent, ObsMonitorStatus } from "../api/observability.ts";

export interface StatusSpan { from: number; to: number; status: ObsMonitorStatus }
export interface MonitorLane { id: number; name: string; spans: StatusSpan[]; changes: number }

const WORST: ObsMonitorStatus[] = ["ok", "no_data", "warn", "critical"];
const seconds = (iso: string) => Date.parse(iso) / 1000;

/**
 * One lane per monitor that is on, over [from, to] in epoch seconds. A monitor
 * is as bad as its worst group at that moment. Before a group's first known
 * change its status is that change's `from`; a group that never changed has
 * its present status since `since`, and one that is gone counts until its last
 * change. Time nothing is known about is left out.
 */
export function monitorLanes(monitors: ObsMonitor[], events: ObsMonitorEvent[], from: number, to: number): MonitorLane[] {
  return monitors.filter((m) => m.enabled).map((m) => {
    const groups = new Map<string, StatusSpan[]>();
    const own = events.filter((e) => e.monitor_id === m.id && Number.isFinite(seconds(e.at))).sort((a, b) => seconds(a.at) - seconds(b.at));
    for (const e of own) {
      const spans = groups.get(e.group) ?? [];
      const at = seconds(e.at);
      if (!spans.length) spans.push({ from: -Infinity, to: at, status: e.from });
      else spans[spans.length - 1].to = at;
      spans.push({ from: at, to: Infinity, status: e.to });
      groups.set(e.group, spans);
    }
    // A group that is gone (a deleted pod) left no word of when: its last status is not drawn on.
    for (const [name, spans] of groups) if (!m.groups.some((g) => g.group === name)) spans.pop();
    for (const g of m.groups) if (!groups.has(g.group)) groups.set(g.group, [{ from: seconds(g.since) || -Infinity, to: Infinity, status: g.status }]);
    const all = [...groups.values()].flat();
    const cuts = [...new Set([from, to, ...all.flatMap((s) => [s.from, s.to]).filter((t) => t > from && t < to)])].sort((a, b) => a - b);
    const spans: StatusSpan[] = [];
    for (let i = 0; i + 1 < cuts.length; i++) {
      const known = all.filter((s) => s.from <= cuts[i] && s.to >= cuts[i + 1]).map((s) => WORST.indexOf(s.status));
      if (!known.length) continue;
      const status = WORST[Math.max(...known)];
      const last = spans[spans.length - 1];
      if (last && last.to === cuts[i] && last.status === status) last.to = cuts[i + 1];
      else spans.push({ from: cuts[i], to: cuts[i + 1], status });
    }
    return { id: m.id, name: m.name, spans, changes: own.filter((e) => seconds(e.at) >= from && seconds(e.at) <= to).length };
  });
}

/** The share of the known time a lane spent warning or critical, 0 to 1; null when nothing is known. */
export function troubleShare(lane: MonitorLane): number | null {
  const length = (spans: StatusSpan[]) => spans.reduce((sum, s) => sum + s.to - s.from, 0);
  const known = length(lane.spans);
  return known > 0 ? length(lane.spans.filter((s) => s.status === "warn" || s.status === "critical")) / known : null;
}
