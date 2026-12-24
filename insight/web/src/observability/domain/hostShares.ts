import type { ObsProcess } from "../api/observability.ts";
import { workloadOf } from "./observabilityFlows.ts";

export type ShareOf = "cpu" | "memory";
export interface HostPart { name: string; value: number; processes: number; /** What finds these processes in the list's filter; empty for the rest. */ query: string }
export interface HostShare { node: string; total: number; parts: HostPart[] }

/** What a process counts under: its pod's workload, or its own name outside pods. */
export const programOf = (p: ObsProcess): string => (p.pod ? workloadOf(p.pod.split("/").pop()!) : p.name);

/** Every host's listed processes added up per program, busiest host first and largest program first; past `most` programs the rest is one part. */
export function hostShares(processes: ReadonlyArray<ObsProcess>, of: ShareOf, most = 7): HostShare[] {
  const hosts = new Map<string, Map<string, HostPart>>();
  for (const p of processes) {
    const value = of === "cpu" ? p.cpu_pct : p.rss_bytes;
    if (!value || value <= 0) continue;
    const parts = hosts.get(p.node) ?? new Map<string, HostPart>();
    hosts.set(p.node, parts);
    const name = programOf(p);
    const part = parts.get(name) ?? { name, value: 0, processes: 0, query: name };
    part.value += value;
    part.processes += 1;
    parts.set(name, part);
  }
  return [...hosts].map(([node, parts]) => {
    const list = [...parts.values()].sort((a, b) => b.value - a.value || a.name.localeCompare(b.name));
    const left = list.length > most ? list.splice(most - 1) : [];
    if (left.length) list.push({ name: `${left.length} more`, value: left.reduce((s, p) => s + p.value, 0), processes: left.reduce((s, p) => s + p.processes, 0), query: "" });
    return { node, total: list.reduce((s, p) => s + p.value, 0), parts: list };
  }).sort((a, b) => b.total - a.total || a.node.localeCompare(b.node));
}

/** The program that takes most over all hosts, with its share; null when nothing was measured. */
export function largestProgram(processes: ReadonlyArray<ObsProcess>, of: ShareOf): { name: string; share: number; hosts: number } | null {
  const all = hostShares(processes, of, Infinity);
  const total = all.reduce((s, h) => s + h.total, 0);
  const by = new Map<string, { value: number; hosts: number }>();
  for (const h of all) for (const p of h.parts) { const e = by.get(p.name) ?? { value: 0, hosts: 0 }; e.value += p.value; e.hosts += 1; by.set(p.name, e); }
  const top = [...by].sort((a, b) => b[1].value - a[1].value || a[0].localeCompare(b[0]))[0];
  return top ? { name: top[0], share: top[1].value / total, hosts: top[1].hosts } : null;
}
