// A live chart eases from the answer on screen to the new one instead of
// jumping (views/observabilityShared.tsx TimeChart). The rows are recharts'
// rows: a time t and, per line, a value, or [lo, hi] for a band.

export type TweenValue = number | null | undefined | readonly [number, number];
export type TweenRow = { t: number } & Record<string, TweenValue>;

/** How long a chart takes to reach the new answer. Shorter than any beat. */
export const CHART_TWEEN_MS = 600;

/** Ease-out: quick at first, settling into place. */
export const easeOut = (k: number) => 1 - (1 - k) ** 3;

const finite = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);
const pair = (v: unknown): v is readonly [number, number] => Array.isArray(v) && v.length === 2 && finite(v[0]) && finite(v[1]);
const lerp = (a: number, b: number, k: number) => a + (b - a) * k;

/**
 * Whether the new rows are the same chart moved on (a live refresh: most of
 * its times were on screen already) and worth easing into. A new range, a
 * new filter or a first answer is drawn as it is.
 */
export function canTween(from: readonly TweenRow[], to: readonly TweenRow[]) {
  if (from.length < 2 || to.length < 2 || from === to) return false;
  const times = new Set(from.map((row) => row.t));
  let shared = 0;
  for (const row of to) if (times.has(row.t)) shared++;
  return shared >= Math.max(2, to.length / 2);
}

/**
 * The rows k of the way (0..1) from from to to. A time on screen in both
 * moves its values; a new time at the right grows out of the line's old end,
 * sliding in from the old last time; a time that left on the left is gone.
 * At k = 1 the answer is to itself.
 */
export function blendRows(from: readonly TweenRow[], to: readonly TweenRow[], k: number): TweenRow[] {
  if (k >= 1) return to as TweenRow[];
  const before = new Map(from.map((row) => [row.t, row]));
  const lastT = from.length ? from[from.length - 1].t : -Infinity;
  // A line's last value on screen, where a new point starts from.
  const lastOf = new Map<string, TweenValue>();
  for (const row of from) for (const key in row) if (key !== "t" && (finite(row[key]) || pair(row[key]))) lastOf.set(key, row[key]);
  return to.map((row) => {
    const old = before.get(row.t);
    const grows = !old && row.t > lastT && Number.isFinite(lastT);
    const out: TweenRow = { ...row, t: grows ? lerp(lastT, row.t, k) : row.t };
    for (const key in row) {
      if (key === "t") continue;
      const next = row[key];
      const prev = old ? old[key] : grows ? lastOf.get(key) : undefined;
      if (finite(next) && finite(prev)) out[key] = lerp(prev, next, k);
      else if (pair(next) && pair(prev)) out[key] = [lerp(prev[0], next[0], k), lerp(prev[1], next[1], k)];
    }
    return out;
  });
}
