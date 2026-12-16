// A mobile session replay is wireframes, never pixels (Artemis Mobile SDK,
// replay/Wireframe.kt): each segment opens with the viewport and a full list
// of boxes, then sends only what was added, changed, removed or reordered,
// and touches. This module rebuilds what the screen showed at any moment;
// the player only draws it.

export interface Wireframe {
  id: number;
  t: "shape" | "text" | "input" | "image" | "placeholder" | string;
  x: number; y: number; w: number; h: number;
  bg?: string; bc?: string; bw?: number; r?: number;
  tx?: string; tc?: string; ts?: number; ta?: string;
  img?: string; lbl?: string; ck?: boolean;
  clip?: [number, number, number, number];
}

export type ReplayRecord =
  | { t: number; k: "viewport"; w: number; h: number; d: number }
  | { t: number; k: "full"; wf: Wireframe[] }
  | { t: number; k: "inc"; add?: Wireframe[]; upd?: Wireframe[]; rem?: number[]; ord?: number[] }
  | { t: number; k: "touch"; a: "down" | "up" | "move"; x: number; y: number };

export interface ReplaySegmentData { records: ReplayRecord[]; resources?: Record<string, string> }

export interface ReplayFrame { at: number; width: number; height: number; density: number; wireframes: Wireframe[] }

export interface Touch { t: number; x: number; y: number; a: "down" | "up" | "move" }

/** All records of the segments, in time order (segments may overlap a little). */
export function timeline(segments: ReplaySegmentData[]): ReplayRecord[] {
  const out: ReplayRecord[] = [];
  for (const s of segments) for (const r of s.records ?? []) if (r && typeof r.t === "number") out.push(r);
  return out.map((r, i) => [r, i] as const).sort((a, b) => a[0].t - b[0].t || a[1] - b[1]).map(([r]) => r);
}

/** The image type of base64 bytes: Android sends WebP, iOS PNG. */
export function imageTypeOf(b64: string): string {
  if (b64.startsWith("iVBORw0KGgo")) return "image/png";
  if (b64.startsWith("/9j/")) return "image/jpeg";
  return "image/webp";
}

/** Image resources of every segment, as data URLs (keyed by hash). */
export function resourcesOf(segments: ReplaySegmentData[]): Record<string, string> {
  const out: Record<string, string> = {};
  for (const s of segments) for (const [hash, b64] of Object.entries(s.resources ?? {})) {
    if (/^[0-9a-f]{32}$/.test(hash) && /^[A-Za-z0-9+/=]+$/.test(b64)) out[hash] = `data:${imageTypeOf(b64)};base64,${b64}`;
  }
  return out;
}

/** What the screen showed at time `at`: the latest full snapshot, then every change up to `at`. */
export function frameAt(records: ReplayRecord[], at: number): ReplayFrame | null {
  let width = 0, height = 0, density = 1, start = -1;
  for (let i = 0; i < records.length && records[i].t <= at; i++) {
    const r = records[i];
    if (r.k === "viewport") { width = r.w; height = r.h; density = r.d || 1; }
    if (r.k === "full") start = i;
  }
  if (start < 0 || !width || !height) return null;
  let order: number[] = [];
  const byId = new Map<number, Wireframe>();
  const full = records[start] as Extract<ReplayRecord, { k: "full" }>;
  for (const w of full.wf ?? []) { byId.set(w.id, w); order.push(w.id); }
  for (let i = start + 1; i < records.length && records[i].t <= at; i++) {
    const r = records[i];
    if (r.k === "full") break;
    if (r.k !== "inc") continue;
    for (const id of r.rem ?? []) byId.delete(id);
    for (const w of r.upd ?? []) if (byId.has(w.id)) byId.set(w.id, w);
    for (const w of r.add ?? []) { if (!byId.has(w.id)) order.push(w.id); byId.set(w.id, w); }
    if (r.ord) {
      const seen = new Set(r.ord);
      order = [...r.ord, ...order.filter((id) => !seen.has(id))];
    }
    order = order.filter((id) => byId.has(id));
  }
  return { at, width, height, density, wireframes: order.map((id) => byId.get(id)!).filter(Boolean) };
}

/** Touches shown at `at`: each down, move and up within the last 600 ms. */
export function touchesAt(records: ReplayRecord[], at: number, trail = 600): Touch[] {
  return records.filter((r): r is Extract<ReplayRecord, { k: "touch" }> => r.k === "touch" && r.t <= at && r.t > at - trail)
    .map((r) => ({ t: r.t, x: r.x, y: r.y, a: r.a }));
}

/** Stretches of nothing happening longer than `gap` ms, which the player skips. */
export function idleRanges(records: ReplayRecord[], gap = 3000): Array<[number, number]> {
  const out: Array<[number, number]> = [];
  for (let i = 1; i < records.length; i++) {
    if (records[i].t - records[i - 1].t > gap) out.push([records[i - 1].t + 500, records[i].t - 500]);
  }
  return out;
}

/** Where playback continues from `at`: past an idle stretch when skipping. */
export function skipIdle(at: number, idle: Array<[number, number]>): number {
  for (const [from, to] of idle) if (at >= from && at < to) return to;
  return at;
}

/** `#rrggbbaa` (what the SDK sends) or nothing, so a bad value never reaches a canvas. */
export function safeColor(value: string | undefined): string | undefined {
  return value && /^#[0-9a-f]{8}$/i.test(value) ? value : undefined;
}
