// The Kubernetes explorer's Pods list: each pod's share of its limits, the
// status pills (phase, restarted, near a limit) with their counts, and sorting.
import type { ObsJob, ObsPod, ObsPvc, ObsSeries } from "../api/observability.ts";

export const NEAR_LIMIT = 0.9;

export const cpuShare = (p: ObsPod): number | null => (p.cpu_cores === null || !p.cpu_limit_cores ? null : p.cpu_cores / p.cpu_limit_cores);
export const memoryShare = (p: ObsPod): number | null => (p.memory_bytes === null || !p.memory_limit_bytes ? null : p.memory_bytes / p.memory_limit_bytes);

export type PodStatus = "running" | "pending" | "failed" | "succeeded" | "other";
export type PodPill = PodStatus | "restarted" | "near-limit";
export type PodSort = "name" | "cpu" | "memory" | "restarts";

export function podStatus(p: ObsPod): PodStatus {
  const phase = p.phase.toLowerCase();
  return phase === "running" || phase === "pending" || phase === "failed" || phase === "succeeded" ? phase : "other";
}

export const isNearLimit = (p: ObsPod) => (cpuShare(p) ?? 0) >= NEAR_LIMIT || (memoryShare(p) ?? 0) >= NEAR_LIMIT;

export const POD_PILLS: ReadonlyArray<readonly [PodPill, string]> = [
  ["running", "Running"], ["pending", "Pending"], ["failed", "Failed"], ["succeeded", "Completed"], ["other", "Unknown"],
  ["restarted", "Restarted"], ["near-limit", "Near a limit"],
];

export function podHas(p: ObsPod, pill: PodPill): boolean {
  if (pill === "restarted") return p.restarts > 0;
  if (pill === "near-limit") return isNearLimit(p);
  return podStatus(p) === pill;
}

export function pillCounts(pods: ObsPod[]): Record<PodPill, number> {
  const out = Object.fromEntries(POD_PILLS.map(([id]) => [id, 0])) as Record<PodPill, number>;
  for (const p of pods) for (const [id] of POD_PILLS) if (podHas(p, id)) out[id]++;
  return out;
}

const measure = (p: ObsPod, key: PodSort): number | null =>
  key === "cpu" ? p.cpu_cores : key === "memory" ? p.memory_bytes : key === "restarts" ? p.restarts : null;

/** Name sorts by namespace then pod; a number column sorts high first by default, and a missing value sinks. */
export function sortPods(pods: ObsPod[], key: PodSort | undefined, dir: 1 | -1 | undefined): ObsPod[] {
  const k = key ?? "name", d = dir ?? (k === "name" ? 1 : -1);
  const byName = (a: ObsPod, b: ObsPod) => a.namespace.localeCompare(b.namespace) || a.pod.localeCompare(b.pod);
  return [...pods].sort((a, b) => {
    if (k === "name") return d * byName(a, b);
    const x = measure(a, k), y = measure(b, k);
    if (x === null && y === null) return byName(a, b);
    if (x === null) return 1;
    if (y === null) return -1;
    return d * (x - y) || byName(a, b);
  });
}

/**
 * The lines of these pods, each named by its pod. Every pod's own series
 * ("namespace/pod") when the answer has them; the workspace's top-10 lines
 * otherwise, which seldom hold a quiet workload's pods.
 */
export function podLines(pods: readonly Pick<ObsPod, "namespace" | "pod">[], perPod: readonly ObsSeries[] | undefined, top: readonly ObsSeries[]): ObsSeries[] {
  if (perPod) {
    const keys = new Set(pods.map((p) => `${p.namespace}/${p.pod}`));
    return perPod.filter((l) => keys.has(l.name)).map((l) => ({ ...l, name: l.name.slice(l.name.indexOf("/") + 1) }));
  }
  const names = new Set(pods.map((p) => p.pod));
  return top.filter((l) => names.has(l.name));
}

/** A failed run its CronJob has since run successfully: history, not a problem now. */
export const failureSuperseded = (job: ObsJob, jobs: readonly ObsJob[]): boolean =>
  job.failed > 0 && job.owner !== "" && jobs.some((o) => o !== job && o.namespace === job.namespace && o.owner === job.owner && o.succeeded > 0 && (o.started ?? "") > (job.started ?? ""));

/** Failed jobs still worth a look, and how many later runs already put right. */
export function jobFailures(jobs: readonly ObsJob[]): { open: number; superseded: number } {
  const failed = jobs.filter((j) => j.failed > 0);
  const superseded = failed.filter((j) => failureSuperseded(j, jobs)).length;
  return { open: failed.length - superseded, superseded };
}

// Used against the volume's own capacity, which on a local-path claim is the
// node's disk. Warn where the monitor's default does.
export const PVC_WARN = 0.8;
export function pvcShare(p: ObsPvc): number | null {
  return p.used_bytes != null && p.capacity_bytes ? p.used_bytes / p.capacity_bytes : null;
}

// Home warns under the same number of days.
export const PVC_FULL_SOON_DAYS = 3;
export const pvcAtRisk = (p: ObsPvc) => (pvcShare(p) ?? 0) >= PVC_WARN || (p.full_days != null && p.full_days < PVC_FULL_SOON_DAYS);
/** When a volume is full at its present growth, in words; null when it does not report its use. */
export function pvcFullIn(p: ObsPvc): string | null {
  if (pvcShare(p) === null) return null;
  if (p.full_days == null || p.full_days > 365) return "not filling";
  if (p.full_days < 2) return `full in ${Math.max(1, Math.round(p.full_days * 24))} h`;
  return `full in ${Math.round(p.full_days)} d`;
}
/** Volumes at risk first, soonest full first, then the fullest. */
export function sortPvcs(rows: ObsPvc[]): ObsPvc[] {
  return [...rows].sort((a, b) => Number(pvcAtRisk(b)) - Number(pvcAtRisk(a))
    || (pvcAtRisk(a) ? (a.full_days ?? Infinity) - (b.full_days ?? Infinity) || 0 : 0)
    || (pvcShare(b) ?? -1) - (pvcShare(a) ?? -1));
}
