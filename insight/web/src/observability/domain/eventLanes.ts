import type { ObsEvent } from "../api/observability.ts";
import { workloadOf } from "./observabilityFlows.ts";

/** Events of one subject so close together that they share a mark; `lead` is the worst of them. */
export interface LaneMark { at: number; events: ObsEvent[]; lead: ObsEvent }
export interface EventLane { name: string; marks: LaneMark[]; first: number; events: number }

const RANK: Record<string, number> = { bad: 2, warn: 1 };
const rank = (e: ObsEvent) => RANK[e.severity] ?? 0;
export const eventTime = (e: ObsEvent) => Date.parse(e.time) / 1000;

/** What an event is about: its service, the pod's workload, the object Kubernetes names, or the check that failed. */
export function subjectOf(e: ObsEvent): string {
  if (e.service) return e.service;
  if (e.pod) return workloadOf(e.pod);
  // Kubernetes events read "Kind name Reason"; a ReplicaSet's name ends in its hash.
  if (e.kind === "k8s") { const name = e.title.split(" ")[1]; if (name) return workloadOf(name.replace(/-[b-df-hj-np-tv-xz2456789]{8,10}$/, "")); }
  if (e.kind.startsWith("synthetic_")) return e.title.replace(/ (failed|recovered)$/, "");
  return e.namespace || "Other";
}

/** One lane per subject, the one that moved first on top. Past `most` lanes the quietest go: those with the least severe, then the fewest events. */
export function eventLanes(events: ReadonlyArray<ObsEvent>, from: number, to: number, most = 8): { lanes: EventLane[]; left: number } {
  const near = (to - from) * 0.018;
  const by = new Map<string, ObsEvent[]>();
  for (const e of events) {
    const at = eventTime(e);
    if (!(at >= from && at <= to)) continue;
    const name = subjectOf(e);
    by.set(name, [...(by.get(name) ?? []), e]);
  }
  const all = [...by].map(([name, list]) => {
    list.sort((a, b) => eventTime(a) - eventTime(b));
    const marks: LaneMark[] = [];
    for (const e of list) {
      const last = marks[marks.length - 1];
      if (last && eventTime(e) - last.at <= near) { last.events.push(e); if (rank(e) > rank(last.lead)) last.lead = e; }
      else marks.push({ at: eventTime(e), events: [e], lead: e });
    }
    return { name, marks, first: marks[0].at, events: list.length, worst: Math.max(...list.map(rank)) };
  });
  const kept = all.sort((a, b) => b.worst - a.worst || b.events - a.events || a.first - b.first).slice(0, most);
  return { lanes: kept.sort((a, b) => a.first - b.first).map(({ worst: _, ...lane }) => lane), left: all.length - kept.length };
}

/** The first trouble in the range, and the release that came shortly before it, if one did. Anomalies carry the time they were checked, not when they began, so they don't count. */
export function firstTrouble(events: ReadonlyArray<ObsEvent>, within = 1800): { trouble: ObsEvent; release?: ObsEvent; seconds: number } | null {
  const sorted = [...events].sort((a, b) => eventTime(a) - eventTime(b));
  const trouble = sorted.find((e) => rank(e) > 0 && e.kind !== "anomaly");
  if (!trouble) return null;
  const release = sorted.filter((e) => e.kind === "deploy" && eventTime(e) <= eventTime(trouble) && eventTime(trouble) - eventTime(e) <= within).pop();
  return { trouble, release, seconds: release ? eventTime(trouble) - eventTime(release) : 0 };
}
