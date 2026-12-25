import type { ObsPod } from "../api/observability.ts";
import { workloadOfPod } from "./observabilityEntity.ts";

export type PodTone = "bad" | "warn" | "ok" | "idle";
const BROKEN = /^(OOMKilled|CrashLoopBackOff|Error|CreateContainerConfigError|InvalidImageName|ErrImagePull|ImagePullBackOff)$/;

const share = (value: number | null, limit: number | null) => (value !== null && limit ? value / limit : 0);
export const limitShare = (p: ObsPod) => Math.max(share(p.cpu_cores, p.cpu_limit_cores), share(p.memory_bytes, p.memory_limit_bytes));

/** How a pod is doing, from everything the list knows: a pod that is killed again and again is "Running" most of the time. */
export function podTone(p: ObsPod): PodTone {
  if (p.phase === "Succeeded" || p.reason === "Evicted" || p.reason === "Completed") return "idle";
  if ((p.reason && BROKEN.test(p.reason)) || p.phase === "Failed" || p.phase === "Unknown") return "bad";
  if (p.reason || p.phase !== "Running" || p.restarts > 0 || limitShare(p) >= 0.9) return "warn";
  return "ok";
}

const RANK: Record<PodTone, number> = { bad: 0, warn: 1, ok: 2, idle: 3 };
/** The pods that need a look first: broken, then restarting or near a limit; the server's order within healthy ones. */
export function worstFirst(pods: ReadonlyArray<ObsPod>): ObsPod[] {
  return pods.map((p, i) => ({ p, i, rank: RANK[podTone(p)] })).sort((a, b) => a.rank - b.rank || (a.rank < 2 ? b.p.restarts - a.p.restarts || limitShare(b.p) - limitShare(a.p) : 0) || a.i - b.i).map((x) => x.p);
}

export interface PodPeers { pods: ObsPod[]; self: ObsPod; /** What sets this pod apart, or what they share. */ says: string; next: string; tone: "bad" | "warn" | "ok" }

const median = (values: number[]) => { const s = [...values].sort((a, b) => a - b); const m = s.length >> 1; return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2; };
const times = (v: number) => (v >= 10 ? Math.round(v) : Math.round(v * 10) / 10);

/** A pod beside the other pods of its workload: trouble of one pod and trouble of all of them have different causes. */
export function podPeers(pods: ReadonlyArray<ObsPod>, namespace: string, pod: string): PodPeers | null {
  const self = pods.find((p) => p.namespace === namespace && p.pod === pod);
  if (!self) return null;
  const workload = workloadOfPod(self.pod, self.owner, self.owner_kind);
  const all = pods.filter((p) => p.namespace === namespace && podTone(p) !== "idle" && workloadOfPod(p.pod, p.owner, p.owner_kind) === workload);
  const others = all.filter((p) => p !== self);
  if (!others.length || self.owner_kind === "Job") return null;
  const listed = worstFirst(all);
  const troubled = (p: ObsPod) => podTone(p) === "bad" || p.restarts > 0;
  const same = others.filter(troubled).length;
  const n = others.length, siblings = n === 1 ? "the other pod" : `the ${n} other pods`;
  if (troubled(self)) {
    if (!same) return { pods: listed, self, tone: "bad", says: `Only this pod has trouble; ${siblings} ${n === 1 ? "runs" : "run"} well.`,
      next: "They run the same code, so look at what differs: its node, its share of the traffic, or the one request or partition it was given." };
    if (same === n) return { pods: listed, self, tone: "bad", says: `Every pod of ${workload} has the same trouble.`, next: "Look at what they share: the code, its configuration, the memory limit, or something they all call." };
    return { pods: listed, self, tone: "bad", says: `${same + 1} of ${n + 1} pods have trouble.`, next: "See whether those share a node or a version." };
  }
  const apart = ([["CPU", self.cpu_cores, others.map((p) => p.cpu_cores), 0.05], ["memory", self.memory_bytes, others.map((p) => p.memory_bytes), 32 * 1048576]] as const).flatMap(([what, value, list, floor]) => {
    const known = list.filter((v): v is number => v !== null);
    if (value === null || !known.length) return [];
    const usual = median(known);
    // A small absolute difference is noise, however many times larger it is.
    return usual > 0 && value / usual >= 2 && value - usual > floor ? [`${times(value / usual)} times the ${what}`] : [];
  });
  if (apart.length) return { pods: listed, self, tone: "warn", says: `This pod uses ${apart.join(" and ")} of its siblings.`, next: "See whether it gets more of the traffic, or holds on to something the others have let go." };
  return { pods: listed, self, tone: "ok", says: same ? `This pod runs well; ${same} of ${siblings} ${same === 1 ? "does" : "do"} not.` : `It behaves like ${siblings} of ${workload}.`, next: "" };
}
