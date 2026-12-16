// Observability's time ranges, search syntax and series colours: the parts
// of the Datadog-style controls that are plain logic.

// --- Time ranges ---

/** Relative presets the server knows, with how a person says them. */
export const RANGE_PRESETS: ReadonlyArray<{ key: string; label: string; seconds: number }> = [
  { key: "15m", label: "Past 15 minutes", seconds: 15 * 60 },
  { key: "1h", label: "Past 1 hour", seconds: 3600 },
  { key: "6h", label: "Past 6 hours", seconds: 6 * 3600 },
  { key: "24h", label: "Past 24 hours", seconds: 24 * 3600 },
  { key: "7d", label: "Past 7 days", seconds: 7 * 24 * 3600 },
  { key: "15d", label: "Past 15 days", seconds: 15 * 24 * 3600 },
  { key: "30d", label: "Past 30 days", seconds: 30 * 24 * 3600 },
  { key: "90d", label: "Past 90 days", seconds: 90 * 24 * 3600 },
  { key: "180d", label: "Past 6 months", seconds: 180 * 24 * 3600 },
  { key: "1y", label: "Past 1 year", seconds: 365 * 24 * 3600 },
];

/** The server's limits for an absolute range. */
export const MIN_RANGE_SECONDS = 60;
export const MAX_RANGE_SECONDS = 365 * 24 * 3600;

export interface Bounds { from: number; to: number }

/** An absolute range key: "abs:<from>-<to>" in unix seconds. */
export function absoluteRange(from: number, to: number): string {
  return `abs:${Math.floor(from)}-${Math.floor(to)}`;
}

export function isAbsolute(range: string): boolean {
  return range.startsWith("abs:");
}

/** The window a range covers at `now` (unix seconds). */
export function rangeBounds(range: string, now = Date.now() / 1000): Bounds | null {
  const match = /^abs:(\d+)-(\d+)$/.exec(range);
  if (match) return { from: Number(match[1]), to: Number(match[2]) };
  const preset = RANGE_PRESETS.find((p) => p.key === range);
  return preset ? { from: Math.floor(now - preset.seconds), to: Math.floor(now) } : null;
}

/** Clamps a window to what the server accepts; null when nothing is left. */
export function clampBounds(bounds: Bounds, now = Date.now() / 1000): Bounds | null {
  const to = Math.min(Math.floor(bounds.to), Math.floor(now));
  let from = Math.max(Math.floor(bounds.from), Math.floor(now - MAX_RANGE_SECONDS));
  if (to - from > MAX_RANGE_SECONDS) from = to - MAX_RANGE_SECONDS;
  if (to - from < MIN_RANGE_SECONDS) return null;
  return { from, to };
}

/** Moves a range back or forward by its own length, as Datadog's arrows do. */
export function shiftRange(range: string, direction: -1 | 1, now = Date.now() / 1000): string | null {
  const bounds = rangeBounds(range, now);
  if (!bounds) return null;
  const length = bounds.to - bounds.from;
  const moved = clampBounds({ from: bounds.from + direction * length, to: bounds.to + direction * length }, now);
  return moved ? absoluteRange(moved.from, moved.to) : null;
}

const dateTime = (seconds: number, withDate: boolean) => new Date(seconds * 1000).toLocaleString("en-GB", {
  ...(withDate ? { day: "2-digit", month: "short" } : {}), hour: "2-digit", minute: "2-digit",
});

/** "1 jam terakhir", or "23 Okt 10.00 – 12.00" for an absolute range. */
export function rangeLabel(range: string): string {
  const preset = RANGE_PRESETS.find((p) => p.key === range);
  if (preset) return preset.label;
  const bounds = rangeBounds(range);
  if (!bounds) return range;
  const sameDay = new Date(bounds.from * 1000).toDateString() === new Date(bounds.to * 1000).toDateString();
  return `${dateTime(bounds.from, true)} – ${dateTime(bounds.to, !sameDay)}`;
}

/** A range inside a sentence: "1 hour", or "this range" for an absolute one. */
export function rangeText(range: string): string {
  const short: Record<string, string> = { "15m": "15 minutes", "1h": "1 hour", "6h": "6 hours", "24h": "24 hours", "7d": "7 days", "15d": "15 days", "30d": "30 days" };
  return short[range] ?? (isAbsolute(range) ? "this range" : range);
}

/** "in 7 days", or "since 16 Nov, 19:00" when the data starts well after the
 * range does: a figure read from 7 hours must not claim a week. */
export function coverageText(range: string, firstPoint: number | null | undefined, now = Date.now() / 1000): string {
  const bounds = rangeBounds(range, now);
  if (!bounds || firstPoint == null || !Number.isFinite(firstPoint)) return `in ${rangeText(range)}`;
  const length = bounds.to - bounds.from;
  if (firstPoint - bounds.from <= 0.1 * length) return `in ${rangeText(range)}`;
  return `since ${dateTime(firstPoint, bounds.to - firstPoint > 20 * 3600 || new Date(firstPoint * 1000).toDateString() !== new Date(bounds.to * 1000).toDateString())}`;
}

/** Whether a range is long enough that chart times need their date. */
export function spansDays(range: string): boolean {
  const bounds = rangeBounds(range);
  return bounds !== null && bounds.to - bounds.from > 36 * 3600;
}

/** Value for an <input type="datetime-local"> in the viewer's time zone. */
export function toLocalInput(seconds: number): string {
  const d = new Date(seconds * 1000);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function fromLocalInput(value: string): number | null {
  const ms = new Date(value).getTime();
  return Number.isFinite(ms) ? Math.floor(ms / 1000) : null;
}

// --- Search syntax ---

/** One `key:value` term; `-key:value` negates it. */
export interface QueryTerm { key: string; value: string; negate: boolean }
export interface ParsedQuery { terms: QueryTerm[]; text: string }

/**
 * Parses Datadog-style search: `service:orders -status:error @http.status_code:500
 * "connection reset" timeout`. Quoted values keep spaces. Anything that is not
 * a term is free text.
 */
export function parseQuery(input: string): ParsedQuery {
  const terms: QueryTerm[] = [];
  const text: string[] = [];
  const tokens = input.match(/-?[@\w.-]+:(?:"[^"]*"|\S+)|"[^"]*"|\S+/g) ?? [];
  for (const token of tokens) {
    const term = /^(-?)(@?[\w.-]+):("?)(.*)\3$/.exec(token);
    if (term && term[4] !== "") {
      terms.push({ negate: term[1] === "-", key: term[2].replace(/^@/, ""), value: term[4] });
    } else {
      text.push(token.replace(/^"(.*)"$/, "$1"));
    }
  }
  return { terms, text: text.join(" ").trim() };
}

const quoteValue = (value: string) => (/[\s"]/.test(value) ? `"${value.replace(/"/g, "")}"` : value);

export function formatQuery(query: ParsedQuery): string {
  const terms = query.terms.map((t) => `${t.negate ? "-" : ""}${t.key}:${quoteValue(t.value)}`);
  return [...terms, query.text].filter(Boolean).join(" ");
}

/** Adds, or with a second click removes, one facet value. */
export function toggleTerm(query: ParsedQuery, key: string, value: string, negate = false): ParsedQuery {
  const exists = query.terms.some((t) => t.key === key && t.value === value && t.negate === negate);
  return {
    ...query,
    terms: exists ? query.terms.filter((t) => !(t.key === key && t.value === value && t.negate === negate)) : [...query.terms, { key, value, negate }],
  };
}

/** The values selected (not negated) for one key. */
export function selected(query: ParsedQuery, key: string): string[] {
  return query.terms.filter((t) => t.key === key && !t.negate).map((t) => t.value);
}

/** What to suggest for the word being typed: keys, or values of a key. */
export function suggestions(input: string, facets: Record<string, string[]>, limit = 8): Array<{ insert: string; label: string; kind: "key" | "value" }> {
  const word = /(-?@?[\w.-]*(?::[^\s]*)?)$/.exec(input)?.[1] ?? "";
  const bare = word.replace(/^-/, "").replace(/^@/, "");
  const colon = bare.indexOf(":");
  if (colon < 0) {
    return Object.keys(facets).filter((key) => key.toLowerCase().startsWith(bare.toLowerCase())).slice(0, limit)
      .map((key) => ({ insert: `${key}:`, label: key, kind: "key" as const }));
  }
  const key = bare.slice(0, colon);
  const partial = bare.slice(colon + 1).replace(/^"/, "").toLowerCase();
  return (facets[key] ?? []).filter((value) => value.toLowerCase().includes(partial)).slice(0, limit)
    .map((value) => ({ insert: `${key}:${quoteValue(value)} `, label: value, kind: "value" as const }));
}

/** Replaces the word being typed with a suggestion. */
export function applySuggestion(input: string, insert: string): string {
  const word = /(-?)(@?[\w.-]*(?::[^\s]*)?)$/.exec(input);
  if (!word) return input + insert;
  return input.slice(0, input.length - word[0].length) + word[1] + insert;
}

// --- Colours ---

function hash(text: string): number {
  let h = 2166136261;
  for (let i = 0; i < text.length; i++) h = Math.imul(h ^ text.charCodeAt(i), 16777619);
  return h >>> 0;
}

/**
 * A colour per name that stays the same on every chart and page, as Datadog
 * keeps a service's colour. Names in one chart that would share a colour take
 * the next free one.
 */
export function assignColors(names: string[], palette: readonly string[]): Map<string, string> {
  const out = new Map<string, string>();
  const used = new Set<number>();
  for (const name of names) {
    let index = hash(name) % palette.length;
    for (let tries = 0; tries < palette.length && used.has(index); tries++) index = (index + 1) % palette.length;
    used.add(index);
    out.set(name, palette[index]);
  }
  return out;
}

/**
 * Whether a record matches a search on the page itself (phase 11.5, for lists
 * the server sends whole, like the event stream): values of one key are
 * alternatives, keys must all match, negated terms exclude, and free text is
 * a case-insensitive substring of any field. A key the record lacks never
 * matches a positive term.
 */
export function matchesQuery(fields: Record<string, string | undefined>, query: ParsedQuery): boolean {
  const byKey = new Map<string, string[]>();
  for (const t of query.terms) {
    const value = (fields[t.key] ?? "").toLowerCase();
    if (t.negate) {
      if (value === t.value.toLowerCase()) return false;
      continue;
    }
    byKey.set(t.key, [...(byKey.get(t.key) ?? []), t.value.toLowerCase()]);
  }
  for (const [key, values] of byKey) if (!values.includes((fields[key] ?? "").toLowerCase())) return false;
  const text = query.text.trim().toLowerCase();
  return !text || Object.values(fields).some((v) => v?.toLowerCase().includes(text));
}
