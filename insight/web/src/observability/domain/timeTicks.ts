// Evenly spaced time-axis labels over the whole range, on round local times.
// Recharts' own ticks for a time domain bunched at the data: a 24h RUM chart
// labelled only its right third (21:15, 00:45, 04:11).

const STEPS = [60, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400, 172800, 604800];

/** Ticks (unix seconds) from..to, about `want` of them, each a whole multiple of the step in local time. */
export function timeTicks(from: number, to: number, want = 6): number[] {
  if (!(to > from)) return [];
  const step = STEPS.find((s) => (to - from) / s <= want) ?? STEPS[STEPS.length - 1];
  const offset = -new Date(from * 1000).getTimezoneOffset() * 60; // local time, in seconds east of UTC
  let t = Math.ceil((from + offset) / step) * step - offset;
  const out: number[] = [];
  for (; t <= to; t += step) out.push(t);
  return out;
}
