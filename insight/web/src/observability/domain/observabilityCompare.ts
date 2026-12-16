import type { ObsCompare, ObsCompareMode, ObsHeatmap } from "../api/observability.ts";

// Phase 15.3 helpers: the comparison control and its deltas, and the heatmap's
// geometry. Pure, so the rules are tested.

export type CompareChoice = ObsCompareMode | "none";

export const COMPARE_CHOICES: ReadonlyArray<readonly [CompareChoice, string]> = [["none", "None"], ["day", "Previous day"], ["week", "Previous week"]];

/** The legend and tooltip name of the earlier lines. */
export function compareLabel(mode: ObsCompareMode): string {
  return mode === "week" ? "previous week" : "previous day";
}

/** What the address holds for a choice: only a known value counts, anything else is the page's default. */
export function readCompare(value: unknown, fallback: CompareChoice): CompareChoice {
  return value === "none" || value === "day" || value === "week" ? value : fallback;
}

/** The mode to ask the server for; null for none. */
export function compareMode(choice: CompareChoice): ObsCompareMode | undefined {
  return choice === "none" ? undefined : choice;
}

/** The chart prop for a comparison's series, or undefined without one. */
export function chartCompare(compare: ObsCompare | null | undefined, pick: "requests" | "error_pct" | "latency") {
  if (!compare || !compare[pick].some((line) => line.points.length)) return undefined;
  return { label: compareLabel(compare.mode), series: compare[pick] };
}

export type DeltaTone = "worse" | "flat" | "better";
export interface Delta { arrow: "▲" | "▼" | "–"; text: string; tone: DeltaTone }

/**
 * The change against the comparison window. Worse means the higher value is the bad one
 * (errors, latency) or the lower is (Apdex); requests have no good side, so they never turn red.
 * A change under 1 % reads as flat; a figure that was zero reads "from 0".
 */
export function delta(now: number | null | undefined, before: number | null | undefined, worseWhen: "higher" | "lower" | "neither"): Delta | null {
  if (now === null || now === undefined || before === null || before === undefined || !Number.isFinite(now) || !Number.isFinite(before)) return null;
  if (before === 0) {
    if (now === 0) return { arrow: "–", text: "0%", tone: "flat" };
    // Nothing to divide by, but a figure that was zero and is not is worth saying.
    return { arrow: now > 0 ? "▲" : "▼", text: "from 0", tone: worseWhen === "neither" ? "flat" : (worseWhen === "higher") === now > 0 ? "worse" : "better" };
  }
  const change = ((now - before) / Math.abs(before)) * 100;
  if (Math.abs(change) < 1) return { arrow: "–", text: "0%", tone: "flat" };
  const size = Math.abs(change);
  const rounded = size >= 10 ? Math.round(size) : Math.round(size * 10) / 10;
  const up = change > 0;
  const tone: DeltaTone = worseWhen === "neither" ? "flat" : (worseWhen === "higher") === up ? "worse" : "better";
  return { arrow: up ? "▲" : "▼", text: `${rounded}%`, tone };
}

// --- Heatmap ---

export interface HeatmapLayout {
  /** Column count (time) and row count (buckets). */
  columns: number;
  rows: number;
  max: number;
}

export function heatmapLayout(h: ObsHeatmap): HeatmapLayout {
  let max = 0;
  for (const p of h.points) for (const c of p.counts) if (c > max) max = c;
  return { columns: h.points.length, rows: h.buckets_ms.length, max };
}

/** Cell opacity: a log scale so one quiet bucket is still visible beside a busy one; 0 is empty. */
export function cellOpacity(count: number, max: number): number {
  if (!(count > 0) || !(max > 0)) return 0;
  return 0.12 + 0.88 * (Math.log1p(count) / Math.log1p(max));
}

/** "≤ 250 ms", "> 5 s" for the open top bucket; buckets are listed shortest first. */
export function bucketRange(buckets: ReadonlyArray<number | null>, index: number, format: (ms: number) => string): string {
  const upper = buckets[index];
  const lower = index > 0 ? buckets[index - 1] : 0;
  if (upper === null || upper === undefined) return `> ${format(lower ?? 0)}`;
  return lower ? `${format(lower)} – ${format(upper)}` : `≤ ${format(upper)}`;
}
