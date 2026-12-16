// The Hosts list: each host's health from its fullest resource, and the column
// sort. With no column chosen the list runs worst first, then busiest.
import type { ObsHost } from "../api/observability.ts";

export type HostHealth = "bad" | "warn" | "ok" | "idle";
export type HostSort = "name" | "cpu" | "memory" | "disk" | "net" | "retrans" | "pods";

export function hostHealth(h: ObsHost): HostHealth {
  if (h.cpu_pct === null && h.memory_pct === null) return "idle";
  const worst = Math.max(h.cpu_pct ?? 0, h.memory_pct ?? 0, h.disk_pct ?? 0);
  return worst >= 90 ? "bad" : worst >= 75 ? "warn" : "ok";
}

const RANK: Record<HostHealth, number> = { bad: 0, warn: 1, ok: 2, idle: 3 };

const value = (h: ObsHost, key: Exclude<HostSort, "name">): number =>
  key === "net" ? (h.net_rx_bytes_per_sec ?? -1) + (h.net_tx_bytes_per_sec ?? 0) : key === "pods" ? h.pods : key === "retrans" ? h.tcp_retrans_pct ?? -1 : (key === "cpu" ? h.cpu_pct : key === "memory" ? h.memory_pct : h.disk_pct) ?? -1;

/** dir 1 is ascending; unknown values sort last either way. */
export function sortHosts(hosts: ObsHost[], key?: HostSort, dir: 1 | -1 = -1): ObsHost[] {
  return [...hosts].sort((a, b) => {
    if (!key) return RANK[hostHealth(a)] - RANK[hostHealth(b)] || (b.cpu_pct ?? -1) - (a.cpu_pct ?? -1) || a.node.localeCompare(b.node);
    if (key === "name") return dir * a.node.localeCompare(b.node);
    const va = value(a, key), vb = value(b, key);
    if (va < 0 !== vb < 0) return va < 0 ? 1 : -1;
    return dir * (va - vb) || a.node.localeCompare(b.node);
  });
}

export interface HostGroup { key: string; hosts: ObsHost[]; health: HostHealth; cpuPct: number | null; memoryPct: number | null; pods: number }

const mean = (values: Array<number | null>): number | null => {
  const known = values.filter((v): v is number => v !== null);
  return known.length ? known.reduce((sum, v) => sum + v, 0) / known.length : null;
};

/** Hosts split by a key (the node pool), each group keeping the list's order. The worst group comes first, then by name. */
export function groupHosts(hosts: ObsHost[], keyOf: (h: ObsHost) => string): HostGroup[] {
  const groups = new Map<string, ObsHost[]>();
  for (const h of hosts) groups.set(keyOf(h), [...(groups.get(keyOf(h)) ?? []), h]);
  return [...groups].map(([key, members]) => ({
    key, hosts: members,
    health: members.map(hostHealth).sort((a, b) => RANK[a] - RANK[b])[0],
    cpuPct: mean(members.map((h) => h.cpu_pct)), memoryPct: mean(members.map((h) => h.memory_pct)),
    pods: members.reduce((sum, h) => sum + h.pods, 0),
  })).sort((a, b) => RANK[a.health] - RANK[b.health] || a.key.localeCompare(b.key));
}
