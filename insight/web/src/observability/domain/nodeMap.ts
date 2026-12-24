// The cluster as a map: each node with the pods on it, what is wrong first.
import type { ObsNode, ObsPod } from "../api/observability.ts";
import { isNearLimit, podStatus } from "./k8sPods.ts";

export type PodTone = "bad" | "warn" | "ok" | "idle";
export interface MapPod { pod: ObsPod; tone: PodTone; why: string }
/** `node` is null for the pods no node has taken yet. */
export interface MapNode { name: string; node: ObsNode | null; tone: PodTone; pods: MapPod[]; troubled: number }

const RANK: Record<PodTone, number> = { bad: 0, warn: 1, ok: 2, idle: 3 };

/** One pod's colour, and in a few words why. */
export function podTone(p: ObsPod): MapPod {
  const status = podStatus(p);
  if (status === "succeeded") return { pod: p, tone: "idle", why: "finished" };
  if (status !== "running" && status !== "pending") return { pod: p, tone: "bad", why: p.reason || p.phase };
  if (p.reason) return { pod: p, tone: "bad", why: p.reason };
  if (status === "pending") return { pod: p, tone: "warn", why: "pending" };
  if (isNearLimit(p)) return { pod: p, tone: "warn", why: "near its CPU or memory limit" };
  return { pod: p, tone: "ok", why: p.restarts ? `running, ${p.restarts} ${p.restarts === 1 ? "restart" : "restarts"}` : "running" };
}

export function nodeMap(nodes: readonly ObsNode[], pods: readonly ObsPod[]): MapNode[] {
  const by = new Map<string, MapPod[]>();
  for (const p of pods) by.set(p.node ?? "", [...(by.get(p.node ?? "") ?? []), podTone(p)]);
  const known = new Map(nodes.map((n) => [n.node, n]));
  const names = new Set([...known.keys(), ...by.keys()]);
  return [...names].map((name): MapNode => {
    const node = known.get(name) ?? null;
    const list = (by.get(name) ?? []).sort((a, b) => RANK[a.tone] - RANK[b.tone] || a.pod.namespace.localeCompare(b.pod.namespace) || a.pod.pod.localeCompare(b.pod.pod));
    const troubled = list.filter((p) => p.tone === "bad" || p.tone === "warn").length;
    const own: PodTone = name === "" ? "warn" : !node ? "idle" : !node.ready ? "bad" : node.pressure.length || node.unschedulable ? "warn" : "ok";
    return { name, node, tone: own, pods: list, troubled };
  }).sort((a, b) => Number(a.name !== "") - Number(b.name !== "") || RANK[a.tone] - RANK[b.tone]
    || b.pods.filter((p) => p.tone === "bad").length - a.pods.filter((p) => p.tone === "bad").length || b.troubled - a.troubled || a.name.localeCompare(b.name, "en", { numeric: true }));
}
