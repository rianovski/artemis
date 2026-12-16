// Containers with problems: the API lists one row per reason, so a container
// stuck in CrashLoopBackOff that last exited with an error shows up twice.
// Here each container is one row: the reason that matters most now, the other
// waiting reasons beside it, and its last exit (reason, code, when).
import type { ObsContainerIssue } from "../api/observability.ts";

export interface ContainerProblem {
  namespace: string; pod: string; container: string; init: boolean;
  /** The reason worth reading first. */
  reason: string;
  /** Other reasons reported for the same container, most telling first. */
  also: string[];
  waiting: boolean;
  lastExit: { reason: string; at: string | null; code: number | null } | null;
}

const WEIGHT: Record<string, number> = { OOMKilled: 0, CrashLoopBackOff: 1, CreateContainerConfigError: 2, ErrImagePull: 3, ImagePullBackOff: 4, InvalidImageName: 4, ContainerCreating: 6, PodInitializing: 6 };
const weight = (i: ObsContainerIssue) => WEIGHT[i.reason] ?? (i.state === "waiting" ? 5 : 7);

export function containerProblems(issues: ObsContainerIssue[]): ContainerProblem[] {
  const byContainer = new Map<string, ObsContainerIssue[]>();
  for (const i of issues) {
    const key = `${i.namespace}/${i.pod}/${i.container}`;
    byContainer.set(key, [...(byContainer.get(key) ?? []), i]);
  }
  return [...byContainer.values()].map((rows) => {
    const ranked = [...rows].sort((a, b) => weight(a) - weight(b));
    const exits = rows.filter((r) => r.state !== "waiting").sort((a, b) => (b.at ?? "").localeCompare(a.at ?? ""));
    const head = ranked[0];
    const last = exits[0];
    return {
      namespace: head.namespace, pod: head.pod, container: head.container, init: rows.some((r) => r.init),
      reason: head.reason,
      also: [...new Set(ranked.slice(1).filter((r) => r.state === "waiting").map((r) => r.reason))].filter((r) => r !== head.reason),
      waiting: rows.some((r) => r.state === "waiting"),
      lastExit: last ? { reason: last.reason, at: last.at, code: last.exit_code } : null,
    };
  }).sort((a, b) => (WEIGHT[a.reason] ?? 7) - (WEIGHT[b.reason] ?? 7) || a.namespace.localeCompare(b.namespace) || a.pod.localeCompare(b.pod));
}
