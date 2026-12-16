// The Service Directory's performance list: which health each row is in, the
// health pills' counts, the environment choices, and the column sort.
import type { ObsServiceRow } from "../api/observability.ts";

export type ServiceHealth = "failing" | "degraded" | "healthy" | "outbound" | "quiet";
export type ServiceSort = "name" | "rps" | "error" | "p95" | "slo";

export const SERVICE_HEALTH: ReadonlyArray<readonly [ServiceHealth, string]> = [
  ["failing", "Failing"], ["degraded", "Degraded"], ["healthy", "Healthy"], ["outbound", "Calls out only"], ["quiet", "No traffic"],
];

/**
 * Failing at 5% errors or more, degraded from 1%. A row that served no traced
 * request but sent calls of its own (a worker, a scheduler) is "outbound";
 * one that did neither is quiet.
 */
export function healthOf(row: ObsServiceRow): ServiceHealth {
  if (row.traced === false || (!row.rps && row.error_pct === null)) return (row.outbound_rps ?? 0) > 0 ? "outbound" : "quiet";
  const err = row.error_pct ?? 0;
  return err >= 5 ? "failing" : err >= 1 ? "degraded" : "healthy";
}

export function healthCounts(rows: ObsServiceRow[]): Record<ServiceHealth, number> {
  const out: Record<ServiceHealth, number> = { failing: 0, degraded: 0, healthy: 0, outbound: 0, quiet: 0 };
  for (const row of rows) out[healthOf(row)]++;
  return out;
}

/** Environments the rows report, most used first; blank ones are left out. */
export function environmentsOf(rows: ObsServiceRow[]): string[] {
  const n = new Map<string, number>();
  for (const row of rows) if (row.environment) n.set(row.environment, (n.get(row.environment) ?? 0) + 1);
  return [...n].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0])).map(([env]) => env);
}

export interface ServiceListFilter { q?: string; health?: ServiceHealth | ""; env?: string; sort?: ServiceSort; dir?: 1 | -1 }

const value = (row: ObsServiceRow, key: ServiceSort): number | null =>
  key === "rps" ? row.rps : key === "error" ? row.error_pct : key === "p95" ? row.p95_ms : key === "slo" ? row.slo_error_ratio_1h : null;

/**
 * Narrows and orders the rows. With no sort chosen the worst error rate comes
 * first. A missing number always sinks to the bottom, whichever way the column runs.
 */
export function shapeServices(rows: ObsServiceRow[], f: ServiceListFilter): ObsServiceRow[] {
  const needle = (f.q ?? "").trim().toLowerCase();
  const kept = rows.filter((row) => (!needle || [row.name, row.namespace, row.environment].some((v) => v?.toLowerCase().includes(needle)))
    && (!f.health || healthOf(row) === f.health) && (!f.env || row.environment === f.env));
  const key = f.sort ?? "error", dir = f.dir ?? (key === "name" ? 1 : -1);
  return kept.sort((a, b) => {
    if (key === "name") return dir * a.name.localeCompare(b.name);
    const x = value(a, key), y = value(b, key);
    if (x === null && y === null) return a.name.localeCompare(b.name);
    if (x === null) return 1;
    if (y === null) return -1;
    return dir * (x - y) || a.name.localeCompare(b.name);
  });
}

/** A click on the sorted column flips it; a new column starts high-to-low (names A–Z). */
export function nextSort(f: ServiceListFilter, key: ServiceSort): Pick<ServiceListFilter, "sort" | "dir"> {
  const current = f.sort ?? "error", dir = f.dir ?? (current === "name" ? 1 : -1);
  if (current === key) return { sort: key, dir: dir > 0 ? -1 : 1 };
  return { sort: key, dir: key === "name" ? 1 : -1 };
}
