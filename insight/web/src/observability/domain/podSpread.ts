// Pods put together by workload, to tell one workload's fault from
// everybody's: the DNS and Pod traffic tabs of the Network page.

import { workloadOf } from "./observabilityFlows.ts";

export type SpreadTone = "bad" | "warn" | "ok" | "idle";
export interface SpreadPod { namespace: string; pod: string; tone: SpreadTone; share: number | null }
export interface SpreadGroup { namespace: string; workload: string; pods: SpreadPod[]; troubled: number; tone: SpreadTone; share: number | null }

/** From 1% something is wrong, from 5% it is felt; one failure in thousands is neither. */
export function shareTone(share: number | null): SpreadTone {
  return share === null ? "idle" : share >= 5 ? "bad" : share >= 1 ? "warn" : "ok";
}

/** The share of a pod's DNS queries that got no use: refused or failed, and never answered. */
export function dnsShare(p: { requests_per_sec: number | null; error_pct: number | null; timeouts_per_sec: number | null }): number | null {
  if (p.error_pct === null && p.timeouts_per_sec === null) return null;
  const lost = p.requests_per_sec ? (100 * (p.timeouts_per_sec ?? 0)) / p.requests_per_sec : p.timeouts_per_sec ? 100 : 0;
  return Math.min(100, (p.error_pct ?? 0) + lost);
}

const ORDER: SpreadTone[] = ["idle", "ok", "warn", "bad"];
const worse = (a: SpreadTone, b: SpreadTone) => (ORDER.indexOf(b) > ORDER.indexOf(a) ? b : a);

/** Worst workload first, then by name. */
export function spreadByWorkload<T extends { namespace: string; pod: string }>(pods: T[], shareOf: (p: T) => number | null): SpreadGroup[] {
  const groups = new Map<string, SpreadGroup>();
  for (const p of pods) {
    const workload = workloadOf(p.pod), key = `${p.namespace}/${workload}`, share = shareOf(p), tone = shareTone(share);
    const g = groups.get(key) ?? { namespace: p.namespace, workload, pods: [], troubled: 0, tone: "idle", share: null };
    g.pods.push({ namespace: p.namespace, pod: p.pod, tone, share });
    if (tone === "bad" || tone === "warn") g.troubled++;
    g.tone = worse(g.tone, tone);
    if (share !== null) g.share = Math.max(g.share ?? 0, share);
    groups.set(key, g);
  }
  for (const g of groups.values()) g.pods.sort((a, b) => ORDER.indexOf(b.tone) - ORDER.indexOf(a.tone) || a.pod.localeCompare(b.pod));
  return [...groups.values()].sort((a, b) => ORDER.indexOf(b.tone) - ORDER.indexOf(a.tone) || (a.troubled || b.troubled ? (b.share ?? 0) - (a.share ?? 0) : 0) || a.workload.localeCompare(b.workload));
}

/** Where the trouble sits: nowhere, in single pods, in whole workloads, or across most of them (which points at what they share). */
export function spreadOf(groups: SpreadGroup[]): "none" | "pods" | "workloads" | "everywhere" {
  const read = groups.filter((g) => g.tone !== "idle"), bad = read.filter((g) => g.troubled);
  if (!bad.length) return "none";
  if (read.length >= 3 && bad.length / read.length > 0.5) return "everywhere";
  return bad.every((g) => g.pods.length > 1 && g.troubled <= g.pods.length / 2) ? "pods" : "workloads";
}
