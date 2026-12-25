// What a host's CPU and memory go to: its workloads, whatever else runs on it,
// and what is free, all as shares of the machine.

export interface UsePart { name: string; value: number; pods: number }
export interface HostUse { total: number; /** The largest workloads first; past `most` the rest is one part without pods to open. */ parts: UsePart[]; more: number; other: number; free: number }

/** Workloads added up from their pods; null when the machine's size or use is not known. */
export function hostUse(pods: ReadonlyArray<{ workload: string; value: number | null }>, used: number | null, total: number | null, most = 5): HostUse | null {
  if (!total || total <= 0 || used === null) return null;
  const by = new Map<string, UsePart>();
  for (const p of pods) {
    if (!p.value || p.value <= 0) continue;
    const part = by.get(p.workload) ?? { name: p.workload, value: 0, pods: 0 };
    part.value += p.value; part.pods += 1;
    by.set(p.workload, part);
  }
  const parts = [...by.values()].sort((a, b) => b.value - a.value || a.name.localeCompare(b.name));
  const listed = parts.reduce((sum, p) => sum + p.value, 0);
  const rest = parts.length > most ? parts.splice(most) : [];
  // The pods and the machine are measured a moment apart, so the pods can add up to a little more.
  const all = Math.min(total, Math.max(used, listed));
  return { total, parts, more: rest.reduce((sum, p) => sum + p.value, 0), other: Math.max(0, all - listed), free: Math.max(0, total - all) };
}
