// A failed re-read keeps the page: when only the refresh beat moved since the
// last answer, the reader keeps that answer and the live badge says the update
// failed. When the reader changed what is asked (workspace, range, search), the
// old answer belongs to another question, so the failure is shown instead.

/**
 * True when next differs from previous only in numbers, which in a page's
 * inputs are the refresh beat and reload counters; strings, objects and
 * functions (workspace, range, search, the api) must be the same.
 */
export function onlyRefreshChanged(previous: readonly unknown[] | null, next: readonly unknown[]): boolean {
  if (!previous || previous.length !== next.length) return false;
  return next.every((value, i) => Object.is(value, previous[i]) || (typeof value === "number" && typeof previous[i] === "number"));
}

/** How long a page waits before its one quiet retry of a failed read. */
export const RETRY_AFTER_MS = 1_500;

/**
 * A live beat skips while the page's last read is out, for up to this long:
 * a read slower than the beat would otherwise have the next one queued behind
 * it, and the browser's few connections fill with questions already asked.
 */
export const STACK_AFTER_MS = 45_000;

/**
 * How long a live beat waits after a read that took tookMs before asking the
 * same question again. A 22 s read under a 5 s beat was asked again the moment
 * it landed: the page read "Updating…" without end and each viewer kept the
 * server busy. Quick reads (under 2 s) follow the beat.
 */
export function restAfter(tookMs: number): number {
  return tookMs < 2_000 ? 0 : Math.min(5 * 60_000, 3 * tookMs);
}

// When someone last pressed "Refresh now": a press is asked at once, rest or not.
let pressedAt = 0;
export const markRefreshPressed = (): void => { pressedAt = Date.now(); };
export const refreshPressedSince = (at: number): boolean => pressedAt > at;
