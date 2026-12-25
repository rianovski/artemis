// What sets an issue's failed requests apart from the rest: the share of the
// errors a version, pod or route has, beside its share of all requests to the
// same operation. "97% of the errors" on a version that serves 97% of the
// traffic says nothing; on one that serves half of it, it names the suspect.

export interface SpreadBreakdown { key: string; values: Array<{ name: string; count: number }> }
export interface SpreadRow { name: string; count: number; share: number; /** Share of all requests; null when not known. */ traffic: number | null }
export interface SpreadGroup { key: string; rows: SpreadRow[] }
export type SpreadFinding =
  | { kind: "stands-out"; key: string; name: string; share: number; traffic: number }
  | { kind: "even"; keys: string[] };

/** Fewer errors than this do not make a pattern. */
const ENOUGH = 10;
/** How far a value's share of errors must lie above its share of requests. */
const GAP = 0.25;
/** Within this, errors follow the traffic. */
const EVEN = 0.12;
/** The most telling first: a pod that stands out usually only runs the version that does. */
const ORDER = ["version", "env", "route", "pod"];

const totalOf = (b: SpreadBreakdown) => b.values.reduce((sum, v) => sum + v.count, 0);

export function spreadGroups(errors: SpreadBreakdown[], counted?: number, traffic?: { counted: number; breakdowns: SpreadBreakdown[] } | null): SpreadGroup[] {
  return errors.map((b) => {
    const total = Math.max(counted ?? 0, totalOf(b), 1);
    const all = traffic?.breakdowns.find((t) => t.key === b.key);
    const requests = traffic && all ? Math.max(traffic.counted, totalOf(all)) : 0;
    return { key: b.key, rows: b.values.map((v) => {
      const seen = all?.values.find((t) => t.name === v.name);
      return { name: v.name, count: v.count, share: v.count / total, traffic: seen && requests > 0 ? Math.min(1, seen.count / requests) : null };
    }) };
  });
}

/** The one value whose errors outweigh its traffic, or that none does; null when it cannot be told. */
export function spreadFinding(errors: SpreadBreakdown[], counted?: number, traffic?: { counted: number; breakdowns: SpreadBreakdown[] } | null): SpreadFinding | null {
  if (!traffic || traffic.counted <= 0) return null;
  if (Math.max(counted ?? 0, ...errors.map(totalOf), 0) < ENOUGH) return null;
  const groups = spreadGroups(errors, counted, traffic);
  const compared: string[] = [];
  let even = true;
  let best: Extract<SpreadFinding, { kind: "stands-out" }> | null = null;
  for (const key of ORDER) {
    const group = groups.find((g) => g.key === key);
    // One value took all the traffic: there is nothing to compare it with.
    if (!group || (traffic.breakdowns.find((t) => t.key === key)?.values.length ?? 0) < 2) continue;
    compared.push(key);
    for (const row of group.rows) {
      if (row.traffic === null) { even = false; continue; }
      const gap = row.share - row.traffic;
      if (Math.abs(gap) > EVEN) even = false;
      // A later key has to be clearly sharper to take over from an earlier one.
      if (gap >= GAP && row.name !== "(empty)" && gap > (best ? best.share - best.traffic + 0.1 : 0)) best = { kind: "stands-out", key, name: row.name, share: row.share, traffic: row.traffic };
    }
  }
  if (best) return best;
  return compared.length && even ? { kind: "even", keys: compared } : null;
}

/** The release an issue first showed up after, when that was within half an hour of it. */
export function releaseBefore<T extends { service: string; first_seen: string; deployed: boolean }>(service: string, firstSeen: string, sinceCoverage: boolean | undefined, versions: T[]): { version: T; minutes: number } | null {
  const first = Date.parse(firstSeen);
  if (sinceCoverage || !Number.isFinite(first)) return null;
  let found: { version: T; minutes: number } | null = null;
  for (const v of versions) {
    if (v.service !== service || !v.deployed) continue;
    const minutes = (first - Date.parse(v.first_seen)) / 60000;
    // Counts are per step, so a first error can seem a moment older than its release.
    if (minutes >= -1 && minutes <= 30 && (!found || minutes < found.minutes)) found = { version: v, minutes: Math.max(0, minutes) };
  }
  return found;
}
