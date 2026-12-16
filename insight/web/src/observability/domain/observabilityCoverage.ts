// Where the trace store's metrics begin. Tempo answers TraceQL metrics only
// for data it received after the hub began keeping blocks for them; a longer
// range holds nothing for the earlier part. That is "not measured", never
// zero, so a page that draws or adds up such a range says where the data
// starts (`covered_from` in the API) and the charts begin there.

import { rangeBounds } from "./observabilityQuery.ts";

/** The longest range the trace store's metrics answer; a longer one covers its newest part. */
export const TRACE_METRICS_DAYS = 7;

/** "Data since 11 Nov, 13:38", or null when the whole range is measured. */
export function coverageLabel(coveredFrom: string | null | undefined, timeZone?: string): string | null {
  if (!coveredFrom) return null;
  const at = new Date(coveredFrom);
  if (Number.isNaN(at.getTime())) return null;
  const text = at.toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit", hour12: false, ...(timeZone ? { timeZone } : {}) });
  return `Data since ${text}`;
}

export const COVERAGE_HINT = "The trace store measures request metrics only from this moment on. Earlier time in this range is not measured, which is not the same as zero.";

/** The note for a figure cut to the newest part of a longer range, or null. */
export function cappedNote(capped: boolean | undefined, subject: string): string | null {
  return capped ? `${subject} covers the newest ${TRACE_METRICS_DAYS} days of this range.` : null;
}

interface IssueTimes { first_seen: string; since_coverage?: boolean }

/**
 * Whether an issue first appeared inside the range. One already there when the
 * range began (or when measuring began) only shows up as "first seen" at the
 * start of the data, so it is not new. A small allowance covers the first
 * step of the series.
 */
export function isNewIssue(issue: IssueTimes, range: string, generatedAt: string, coveredFrom?: string | null): boolean {
  if (issue.since_coverage) return false;
  const now = Date.parse(generatedAt);
  const first = Date.parse(issue.first_seen);
  if (!Number.isFinite(now) || !Number.isFinite(first)) return false;
  const bounds = rangeBounds(range, now / 1000);
  if (!bounds) return false;
  let start = bounds.from * 1000;
  const covered = coveredFrom ? Date.parse(coveredFrom) : NaN;
  if (Number.isFinite(covered) && covered > start) start = covered;
  const allowance = Math.max((bounds.to * 1000 - start) * 0.03, 120_000);
  return first > start + allowance;
}
