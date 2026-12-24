export interface ScatterTrace { trace_id: string; start: string; duration_ms: number; errors: number; root_service: string; root_name: string; services?: Array<{ service: string; self_ms: number }> }

/** A window in time (unix ms) and duration (ms). */
export interface ScatterBox { from: number; to: number; min: number; max: number }

const NICE = [1, 2, 5];

/** A log scale over the durations with its ends on 1, 2 or 5 times a power of ten, and the powers of ten between them. */
export function durationScale(durations: ReadonlyArray<number>): { min: number; max: number; ticks: number[]; at: (ms: number) => number; ms: (at: number) => number } {
  const seen = durations.filter((d) => d > 0);
  const low = seen.length ? Math.min(...seen) : 1, high = seen.length ? Math.max(...seen) : 1000;
  const step = (v: number, up: boolean) => { const power = 10 ** Math.floor(Math.log10(v)); const steps = NICE.map((n) => n * power); return up ? steps.find((s) => s >= v * 0.999) ?? 10 * power : [...steps].reverse().find((s) => s <= v * 1.001) ?? power; };
  let min = step(low, false), max = step(high, true);
  // Durations within a factor of ten still get room around them.
  if (max / min < 10) { min = step(Math.sqrt(min * max) / 4, false); max = step(min * 10, true); }
  const span = Math.log10(max / min);
  const at = (ms: number) => Math.min(1, Math.max(0, Math.log10(Math.max(ms, min) / min) / span));
  const ticks: number[] = [];
  for (let p = Math.ceil(Math.log10(min) - 1e-9); p <= Math.log10(max) + 1e-9; p++) ticks.push(10 ** p);
  return { min, max, ticks, at, ms: (share) => min * 10 ** (share * span) };
}

export const inBox = (t: ScatterTrace, box: ScatterBox): boolean => { const at = Date.parse(t.start); return at >= box.from && at <= box.to && t.duration_ms >= box.min && t.duration_ms <= box.max; };

export interface Standout { label: string; value: string; inside: number; of: number; outside: number; ofRest: number }

const TRAITS: Array<[string, (t: ScatterTrace) => string]> = [
  ["resource", (t) => t.root_name],
  ["most time in", (t) => t.services?.reduce((top, s) => (s.self_ms > top.self_ms ? s : top), t.services[0])?.service ?? ""],
  ["root service", (t) => t.root_service],
  ["status", (t) => (t.errors ? "error" : "")],
];

/** What the picked requests share that the others do not: per trait the value furthest more common among them, at least 30 points, most telling first. */
export function standouts(picked: ReadonlyArray<ScatterTrace>, rest: ReadonlyArray<ScatterTrace>, most = 3): Standout[] {
  if (picked.length < 3 || rest.length < 3) return [];
  const out: Array<Standout & { gap: number }> = [];
  for (const [label, of] of TRAITS) {
    const count = (list: ReadonlyArray<ScatterTrace>) => { const m = new Map<string, number>(); for (const t of list) { const v = of(t); if (v) m.set(v, (m.get(v) ?? 0) + 1); } return m; };
    // A trace whose breakdown was not read says nothing about it, for or against.
    const known = (list: ReadonlyArray<ScatterTrace>) => (label === "status" ? list.length : list.filter((t) => of(t)).length);
    const here = count(picked), there = count(rest), ofPicked = known(picked), ofRest = known(rest);
    if (ofPicked < 3 || ofRest < 3) continue;
    let best: (Standout & { gap: number }) | null = null;
    for (const [value, inside] of here) {
      const outside = there.get(value) ?? 0, gap = inside / ofPicked - outside / ofRest;
      if (gap >= 0.3 && (!best || gap > best.gap)) best = { label, value, inside, of: ofPicked, outside, ofRest, gap };
    }
    if (best) out.push(best);
  }
  return out.sort((a, b) => b.gap - a.gap).slice(0, most).map(({ gap: _, ...s }) => s);
}

/** The slowest tenth, at least five requests; empty when there are too few to speak of one. */
export function slowest<T extends ScatterTrace>(traces: ReadonlyArray<T>): T[] {
  if (traces.length < 20) return [];
  return [...traces].sort((a, b) => b.duration_ms - a.duration_ms).slice(0, Math.max(5, Math.round(traces.length / 10)));
}
