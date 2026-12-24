import type { ObsLogPattern, ObsLogPatterns } from "../api/observability.ts";
import { cpuShift } from "./cpuShift.ts";
import { rangeBounds } from "./observabilityQuery.ts";

export interface PatternChange { kind: "new" | "more" | "stopped"; at: number; times: number }

/** What happened to a pattern within the range: it began, grew at least threefold or stopped, and stayed that way. Null when it is steady or too rare to tell. `from` and `to` are the timeline's ends, unix seconds. */
export function patternChange(timeline: ReadonlyArray<number> | undefined, from: number, to: number): PatternChange | null {
  if (!timeline?.length || !(to > from)) return null;
  const slice = (to - from) / timeline.length;
  const total = timeline.reduce((sum, v) => sum + v, 0);
  if (total < 10) return null;
  const shift = cpuShift(timeline.map((v, i) => ({ t: from + i * slice, v })), 0.4, 3);
  if (!shift) return null;
  // Now and then one line before it began or after it stopped does not count.
  if (shift.before <= shift.after * 0.02) return { kind: "new", at: shift.at, times: 0 };
  if (shift.after <= shift.before * 0.02) return { kind: "stopped", at: shift.at, times: 0 };
  return shift.after > shift.before ? { kind: "more", at: shift.at, times: shift.after / shift.before } : null;
}

const LEVELS: Record<string, number> = { error: 3, critical: 4, fatal: 4, warn: 2, warning: 2 };
const KINDS = { new: 2, more: 1, stopped: 0 };
const bounds = (data: ObsLogPatterns) => {
  const range = rangeBounds(data.range);
  return { from: data.covered_from ? Date.parse(data.covered_from) / 1000 : range?.from ?? 0, to: data.generated_at ? Date.parse(data.generated_at) / 1000 : range?.to ?? 0 };
};

/** Each pattern's change, keyed by pattern. */
export function patternChanges(data: ObsLogPatterns): Map<string, PatternChange> {
  const { from, to } = bounds(data);
  const out = new Map<string, PatternChange>();
  for (const p of data.patterns) { const change = patternChange(p.timeline, from, to); if (change) out.set(p.pattern, change); }
  return out;
}

/** The changed patterns worth reading first: errors before warnings before the rest, then what began, grew and stopped, then the most lines. */
export function changedPatterns(patterns: ReadonlyArray<ObsLogPattern>, changes: ReadonlyMap<string, PatternChange>): Array<{ pattern: ObsLogPattern; change: PatternChange }> {
  const level = (p: ObsLogPattern) => LEVELS[p.level.toLowerCase()] ?? 0;
  return patterns.flatMap((pattern) => { const change = changes.get(pattern.pattern); return change ? [{ pattern, change }] : []; })
    .sort((a, b) => level(b.pattern) - level(a.pattern) || KINDS[b.change.kind] - KINDS[a.change.kind] || b.pattern.count - a.pattern.count);
}
