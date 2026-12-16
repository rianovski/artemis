import type { ObsMobileFacet } from "../api/observability.ts";
import type { Delta } from "./observabilityCompare.ts";
import { delta } from "./observabilityCompare.ts";
import { formatQuery, parseQuery } from "./observabilityQuery.ts";

// Mobile phase M1: the page's one filter. The search text is the address's
// state; core-api parses it (artemis.ParseMobileSearch). These helpers keep
// the page's own rules pure so they are tested.

/** Keys the search understands beyond the facets, offered while typing. */
export const MOBILE_SEARCH_KEYS: Readonly<Record<string, string[]>> = {
  user: [],
  kind: ["session", "app_start", "screen", "action", "request", "crash", "error", "anr", "freeze", "vitals", "network", "custom", "journey"],
  session: [], event: [], outcome: ["success", "failure", "cancelled"], region: [], locale: [], timezone: [], build: [], "sdk.version": [],
};

/** What the search box suggests: every facet's values, then the other keys. */
export function mobileSuggestions(facets: ObsMobileFacet[]): Record<string, string[]> {
  const out: Record<string, string[]> = {};
  for (const facet of facets) out[facet.key] = facet.values.map((v) => v.value).filter(Boolean);
  for (const [key, values] of Object.entries(MOBILE_SEARCH_KEYS)) out[key] ??= [...values];
  return out;
}

/** Sets one key to one value (a click on a version, a device, a user): the
 * key's other values go, so a click narrows instead of adding alternatives. */
export function narrowTo(search: string, key: string, value: string): string {
  const parsed = parseQuery(search);
  const already = parsed.terms.some((t) => t.key === key && t.value === value && !t.negate) && parsed.terms.filter((t) => t.key === key).length === 1;
  const terms = parsed.terms.filter((t) => t.key !== key);
  if (!already) terms.push({ key, value, negate: false });
  return formatQuery({ ...parsed, terms });
}

/** Whether search holds key:value already (the link then reads "remove"). */
export function hasTerm(search: string, key: string, value: string): boolean {
  return parseQuery(search).terms.some((t) => t.key === key && t.value === value && !t.negate);
}

/**
 * The change of a share (crash-free, ANR-free) in percentage points, as
 * Datadog shows it: 99.5% → 98.0% is "1.5 pts" down, worse. Under 0.1 points
 * reads as flat.
 */
export function shareDelta(now: number | null | undefined, before: number | null | undefined): Delta | null {
  if (now === null || now === undefined || before === null || before === undefined || !Number.isFinite(now) || !Number.isFinite(before)) return null;
  const points = (now - before) * 100;
  if (Math.abs(points) < .1) return { arrow: "–", text: "0 pts", tone: "flat" };
  const size = Math.abs(points);
  const text = `${size >= 10 ? Math.round(size) : Math.round(size * 10) / 10} pts`;
  return { arrow: points > 0 ? "▲" : "▼", text, tone: points > 0 ? "better" : "worse" };
}

/** A count's change against the period before; more is worse for failures. */
export function countDelta(now: number | null | undefined, before: number | null | undefined, worseWhen: "higher" | "lower" | "neither"): Delta | null {
  return delta(now, before, worseWhen);
}

/** "vs previous 24 hours" for a range key, plain words for the chip. */
export function previousLabel(range: string): string {
  const m = /^(\d+)([mhd])$/.exec(range);
  if (!m) return "previous period";
  const n = Number(m[1]);
  const unit = m[2] === "m" ? "minute" : m[2] === "h" ? "hour" : "day";
  return `previous ${n} ${unit}${n === 1 ? "" : "s"}`;
}
