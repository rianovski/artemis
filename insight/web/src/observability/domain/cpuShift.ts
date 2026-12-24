import type { ObsPoint } from "../api/observability.ts";

export interface CpuShift {
  /** The first instant of the new level, unix seconds. */
  at: number;
  before: number; after: number;
  start: number; end: number;
}

const mean = (sum: number, n: number) => sum / n;

/** When a line moved to another level and stayed there: the split that parts it best, if both sides are long enough and the step stands out of the line's own noise. Null otherwise. */
export function cpuShift(points: ReadonlyArray<ObsPoint>, least = 0.05, ratio = 1.4): CpuShift | null {
  const n = points.length, side = Math.max(4, Math.ceil(n * 0.1));
  if (n < side * 2) return null;
  // Sums from the left give each side's mean and squared distance from it at every split.
  let total = 0, square = 0;
  for (const p of points) { total += p.v; square += p.v * p.v; }
  let left = 0, leftSquare = 0, best = Infinity, split = -1;
  for (let i = 1; i <= n - side; i++) {
    const v = points[i - 1].v;
    left += v; leftSquare += v * v;
    if (i < side) continue;
    const cost = leftSquare - (left * left) / i + (square - leftSquare) - ((total - left) * (total - left)) / (n - i);
    if (cost < best) { best = cost; split = i; }
  }
  const sum = points.slice(0, split).reduce((s, p) => s + p.v, 0);
  const before = mean(sum, split), after = mean(total - sum, n - split);
  const gap = Math.abs(after - before), low = Math.min(before, after), high = Math.max(before, after);
  const noise = Math.sqrt(Math.max(0, best) / n);
  if (gap < least || (low > 0 && high / low < ratio) || gap < 3 * noise) return null;
  return { at: points[split].t, before, after, start: points[0].t, end: points[n - 1].t };
}

/** "2.0×", or "from nothing" when it used none before. */
export function shiftTimes(shift: CpuShift): string {
  if (shift.before < 0.001) return "from nothing";
  const times = shift.after / shift.before;
  return times >= 1 ? `${times.toFixed(times < 10 ? 1 : 0)}×` : `−${Math.round((1 - times) * 100)}%`;
}
