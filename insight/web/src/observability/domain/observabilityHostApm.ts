// APM on hosts from Manage Observability (agent 0.19.11+): each host of a
// group reports the applications it could trace; the group's choice per
// application goes to every host that has it.
import type { ObsAgentCluster, ObsHostApmChoice } from "../api/observability.ts";

export interface HostApmRow {
  name: string;
  kind: "pool" | "unit";
  lang: string;
  /** The group's choice; undefined while nobody chose. */
  choice?: ObsHostApmChoice;
  /** Hosts that have it, and of those the ones tracing it. */
  hosts: string[];
  traced: string[];
  errors: { host: string; error: string }[];
}

export interface HostApmGroup {
  rows: HostApmRow[];
  /** Hosts whose agent does not report applications yet (before 0.19.11). */
  older: string[];
}

export function hostApmGroup(group: ObsAgentCluster): HostApmGroup {
  const rows = new Map<string, HostApmRow>();
  const older: string[] = [];
  for (const host of group.hosts ?? []) {
    if (!host.apm) { older.push(host.name); continue; }
    for (const t of host.apm) {
      const row = rows.get(t.name) ?? { name: t.name, kind: t.kind, lang: t.lang ?? "", hosts: [], traced: [], errors: [] };
      row.hosts.push(host.name);
      if (t.on) row.traced.push(host.name);
      if (!row.lang && t.lang) row.lang = t.lang;
      if (t.error) row.errors.push({ host: host.name, error: t.error });
      rows.set(t.name, row);
    }
  }
  for (const [name, choice] of Object.entries(group.host_apm ?? {})) {
    const row = rows.get(name);
    if (row) row.choice = choice;
  }
  return { rows: [...rows.values()].sort((a, b) => a.name.localeCompare(b.name)), older };
}

/** What the row's state reads as: on, off, or on its way. */
export function hostApmState(row: HostApmRow): { tone: "ok" | "off" | "waiting" | "bad"; text: string } {
  const wantOn = row.choice?.on ?? false;
  const n = row.hosts.length;
  if (row.errors.length) return { tone: "bad", text: `Failed on ${row.errors.map((e) => e.host).join(", ")}` };
  if (row.choice && wantOn && row.traced.length < n) return { tone: "waiting", text: `Turning on: ${row.traced.length} of ${n}` };
  if (row.choice && !wantOn && row.traced.length > 0) return { tone: "waiting", text: `Turning off: ${row.traced.length} of ${n} still traced` };
  if (row.traced.length === 0) return { tone: "off", text: "Off" };
  return { tone: "ok", text: row.traced.length === n ? (n === 1 ? "Traced" : `Traced on all ${n}`) : `Traced on ${row.traced.length} of ${n}` };
}

export type HostApmSort = "status" | "name" | "name-desc" | "servers";
export const HOST_APM_SORTS: { id: HostApmSort; label: string }[] = [
  { id: "status", label: "Status (failed and traced first)" },
  { id: "name", label: "Name A–Z" },
  { id: "name-desc", label: "Name Z–A" },
  { id: "servers", label: "Most servers" },
];

const STATUS_ORDER = { bad: 0, waiting: 1, ok: 2, off: 3 } as const;

/** Rows matching the search, in the chosen order (name breaks ties). */
export function hostApmView(rows: readonly HostApmRow[], query: string, sort: HostApmSort): HostApmRow[] {
  const q = query.trim().toLowerCase();
  const byName = (a: HostApmRow, b: HostApmRow) => a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true });
  const out = rows.filter((r) => !q || r.name.toLowerCase().includes(q) || r.hosts.some((h) => h.toLowerCase().includes(q)));
  const cmp: Record<HostApmSort, (a: HostApmRow, b: HostApmRow) => number> = {
    status: (a, b) => STATUS_ORDER[hostApmState(a).tone] - STATUS_ORDER[hostApmState(b).tone] || byName(a, b),
    name: byName,
    "name-desc": (a, b) => byName(b, a),
    servers: (a, b) => b.hosts.length - a.hosts.length || byName(a, b),
  };
  return out.sort(cmp[sort]);
}

/** The page buttons: all of them up to 7, else the first, the last and the current page's neighbours with gaps. */
export function pageNumbers(page: number, pages: number): (number | "gap")[] {
  if (pages <= 7) return Array.from({ length: pages }, (_, i) => i + 1);
  if (page <= 4) return [1, 2, 3, 4, 5, "gap", pages];
  if (page >= pages - 3) return [1, "gap", pages - 4, pages - 3, pages - 2, pages - 1, pages];
  return [1, "gap", page - 1, page, page + 1, "gap", pages];
}
