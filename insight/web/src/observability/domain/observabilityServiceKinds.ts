import type { ObsServiceKind, ObsServiceRow } from "../api/observability.ts";

/** The kind filter above the service list (phase 15.0). */
export type KindFilter = ObsServiceKind | "all";

export const KIND_FILTERS: { id: KindFilter; label: string }[] = [
  { id: "application", label: "Applications" },
  { id: "platform", label: "Platform" },
  { id: "job", label: "Jobs" },
  { id: "all", label: "All" },
];

/** A row from an older server has no kind and counts as an application. */
export const kindOf = (row: { kind?: ObsServiceKind }): ObsServiceKind => row.kind ?? "application";

export function parseKindFilter(value: unknown): KindFilter {
  return value === "platform" || value === "job" || value === "all" ? value : "application";
}

export function countByKind(rows: { kind?: ObsServiceKind }[]): Record<KindFilter, number> {
  const out: Record<KindFilter, number> = { application: 0, platform: 0, job: 0, all: rows.length };
  for (const row of rows) out[kindOf(row)] += 1;
  return out;
}

export function filterByKind<T extends { kind?: ObsServiceKind }>(rows: T[], filter: KindFilter): T[] {
  return filter === "all" ? rows : rows.filter((row) => kindOf(row) === filter);
}

/** The tiles for the rows the filter shows: requests/s, error rate weighted by requests, worst p95. */
export function headline(rows: ObsServiceRow[]): { rps: number | null; errorPct: number | null; worstP95: number | null } {
  let total = 0;
  let errors = 0;
  let counted = false;
  let worst: number | null = null;
  for (const row of rows) {
    if (row.rps !== null && row.rps !== undefined) {
      counted = true;
      total += row.rps;
      errors += (row.error_pct ?? 0) * row.rps;
    }
    if (row.p95_ms !== null && row.p95_ms !== undefined && (worst === null || row.p95_ms > worst)) worst = row.p95_ms;
  }
  return { rps: counted ? total : null, errorPct: counted ? (total > 0 ? errors / total : 0) : null, worstP95: worst };
}
