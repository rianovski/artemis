// Sorting and filtering any table by what its cells show: a column sorts by
// the number a cell reads as (with its unit), otherwise by its text; a filter
// is words, `column:value` pairs and `-word` exclusions, all of which must hold.

const UNITS: Record<string, number> = {
  ns: 1e-6, "µs": 1e-3, us: 1e-3, ms: 1, s: 1e3, sec: 1e3, secs: 1e3, min: 6e4, mins: 6e4, h: 3.6e6, hr: 3.6e6, hrs: 3.6e6, hour: 3.6e6, hours: 3.6e6, d: 8.64e7, day: 8.64e7, days: 8.64e7, w: 6.048e8, wk: 6.048e8, week: 6.048e8, weeks: 6.048e8,
  k: 1e3, m: 1e-3, b: 1, kb: 1024, kib: 1024, mb: 1024 ** 2, mib: 1024 ** 2, gb: 1024 ** 3, gib: 1024 ** 3, tb: 1024 ** 4, tib: 1024 ** 4,
  "%": 1, "/s": 1, "req/s": 1, x: 1, pt: 1,
};
const NUMBER = /^([-+−]?\d[\d,]*(?:\.\d+)?)\s*(ns|µs|us|ms|mins|min|secs|sec|s|hours|hour|hrs|hr|h|days|day|d|weeks|week|wk|w|kib|kb|mib|mb|gib|gb|tib|tb|b|k|m|%|\/s|req\/s|x|pt)?(?=$|\s)/i;
const EMPTY = new Set(["", "-", "—", "–", "n/a", "none", "unknown"]);

/** The number a cell reads as, scaled by its unit; null when it is not one number; undefined when empty. */
export function cellNumber(text: string): number | null | undefined {
  const t = text.trim();
  if (EMPTY.has(t.toLowerCase())) return undefined;
  // "< 0.01" is a value too small to print: it sorts as itself, just above zero.
  const m = NUMBER.exec(t.replace(/^[<>≈~]\s*/, ""));
  if (!m) return null;
  const value = Number(m[1].replace(/,/g, "").replace("−", "-"));
  if (!Number.isFinite(value)) return null;
  // "M" is millions; "m" is milli (millicores, metres of a rate).
  const unit = m[2] === "M" ? 1e6 : m[2] ? UNITS[m[2].toLowerCase()] ?? 1 : 1;
  return value * unit;
}

/** Ascending order of two cells; empty cells always go last, whichever way. */
export function compareCells(a: string, b: string, dir: 1 | -1): number {
  const x = cellNumber(a), y = cellNumber(b);
  if (x === undefined || y === undefined) return x === y ? 0 : x === undefined ? 1 : -1;
  if (x !== null && y !== null) return (x - y) * dir;
  if (x !== null) return -1;
  if (y !== null) return 1;
  return a.trim().localeCompare(b.trim(), undefined, { numeric: true, sensitivity: "base" }) * dir;
}

export interface FilterTerm { column?: string; text: string; exclude: boolean }

export function parseFilter(query: string): FilterTerm[] {
  const out: FilterTerm[] = [];
  for (const m of query.matchAll(/(-?)(?:([\w.-]+):)?("([^"]*)"|\S+)/g)) {
    const text = (m[4] ?? m[3]).toLowerCase();
    if (!text || text === "-") continue;
    out.push({ column: m[2]?.toLowerCase(), text, exclude: m[1] === "-" });
  }
  return out;
}

/** True when a row's cells hold every term; a column term looks in the columns whose heading starts with it. */
export function rowMatches(cells: readonly string[], headings: readonly string[], terms: readonly FilterTerm[]): boolean {
  const lower = cells.map((c) => c.toLowerCase());
  const heads = headings.map((h) => h.toLowerCase().trim());
  return terms.every((term) => {
    const where = term.column ? lower.filter((_, i) => heads[i]?.startsWith(term.column!)) : lower;
    // A word before ":" that names no column is part of the text (a URL, a time).
    const found = term.column && !where.length
      ? lower.some((c) => c.includes(`${term.column}:${term.text}`))
      : where.some((c) => c.includes(term.text));
    return term.exclude ? !found : found;
  });
}
