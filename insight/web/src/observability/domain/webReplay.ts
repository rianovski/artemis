// A browser session's rrweb recording, as the RUM session panel plays it.

export interface WebReplayEvent { type: number; timestamp: number; data?: unknown }
export interface WebReplaySegmentData { seq: number; start: number; end: number; events: WebReplayEvent[] }

/** rrweb's event types the player needs to start: Meta (4) then FullSnapshot (2). */
const META = 4, FULL_SNAPSHOT = 2;

/** The seqs between the first and last listed that never arrived. */
export function missingSeqs(seqs: number[]): Set<number> {
  const have = new Set(seqs);
  const out = new Set<number>();
  if (!have.size) return out;
  const lo = Math.min(...have), hi = Math.max(...have);
  for (let s = lo; s < hi; s++) if (!have.has(s)) out.add(s);
  return out;
}

/** Whether events[i] is a Meta event its page's full snapshot follows. */
function pageLoadAt(events: WebReplayEvent[], i: number): boolean {
  return events[i]?.type === META && events.slice(i + 1, i + 4).some((n) => n.type === FULL_SNAPSHOT);
}

/**
 * Every segment's events in time order, from the first page load the
 * recording holds (a Meta event with its full snapshot): what came before it
 * cannot be drawn. A segment read twice adds nothing.
 *
 * After a segment that never arrived (missing), the page's DOM is no longer
 * known: rrweb would apply later changes to the wrong nodes and break the
 * frame. Those events are left out until the next page load or full
 * snapshot, where the replay picks up again.
 */
export function replayEvents(segments: WebReplaySegmentData[], missing: Set<number> = new Set()): WebReplayEvent[] {
  const seen = new Set<number>();
  const out: WebReplayEvent[] = [];
  let lost = false;
  for (const segment of [...segments].sort((a, b) => a.seq - b.seq)) {
    if (seen.has(segment.seq)) continue;
    seen.add(segment.seq);
    if (missing.has(segment.seq - 1)) lost = true;
    const events = (segment.events ?? []).filter((event) => event && Number.isFinite(event.timestamp) && Number.isInteger(event.type));
    events.forEach((event, i) => {
      if (lost && (pageLoadAt(events, i) || event.type === FULL_SNAPSHOT)) lost = false;
      if (!lost) out.push(event);
    });
  }
  // Stable: events of one millisecond keep the order they were recorded in.
  out.sort((a, b) => a.timestamp - b.timestamp);
  const first = out.findIndex((_, i) => pageLoadAt(out, i));
  return first < 0 ? [] : out.slice(first);
}

/** Inclusive seq ranges of at most size segments each, in order. */
export function batches(seqs: number[], size: number): Array<[number, number]> {
  const sorted = [...new Set(seqs)].sort((a, b) => a - b);
  const out: Array<[number, number]> = [];
  for (let i = 0; i < sorted.length; i += size) out.push([sorted[i], sorted[Math.min(i + size, sorted.length) - 1]]);
  return out;
}

/** Where the player should be for an event at time t (ms since the epoch): offset from the recording's start, ten seconds early, never outside it. */
export function seekOffset(events: WebReplayEvent[], t: number): number | null {
  if (!events.length || !Number.isFinite(t)) return null;
  const start = events[0].timestamp, end = events[events.length - 1].timestamp;
  if (t < start - 60_000 || t > end + 60_000) return null;
  return Math.min(Math.max(0, t - 10_000 - start), end - start);
}

/** The page size the visitor saw: the first Meta event's width and height. */
export function viewportOf(events: WebReplayEvent[]): { width: number; height: number } {
  for (const event of events) {
    const data = event.data as { width?: unknown; height?: unknown } | undefined;
    if (event.type === META && typeof data?.width === "number" && typeof data.height === "number" && data.width > 0 && data.height > 0) return { width: data.width, height: data.height };
  }
  return { width: 1280, height: 800 };
}

/**
 * The player's frame for a stage width: as wide as the stage, as tall as the
 * visitor's page at that width, never taller than maxHeight (a phone page is
 * then letterboxed, not cut).
 */
export function fitFrame(stageWidth: number, maxHeight: number, viewport: { width: number; height: number }): { width: number; height: number } {
  const width = Math.max(240, Math.round(stageWidth));
  const height = Math.round(Math.min(Math.max(200, maxHeight), Math.max(200, (width * viewport.height) / viewport.width)));
  return { width, height };
}

export type ReplayMarkKind = "click" | "page" | "error";
export interface ReplayMark { offset: number; kind: ReplayMarkKind }

/** rrweb: IncrementalSnapshot (3) from MouseInteraction (2) of type Click (2) or Touch end (9). */
const INCREMENTAL = 3, MOUSE_INTERACTION = 2, CLICKS = new Set([2, 9]);

/**
 * Where clicks, page loads and the given error times sit in the recording, as
 * offsets from its start. Marks closer than minGap ms to one of the same kind
 * are dropped so the scrubber stays readable.
 */
export function replayMarks(events: WebReplayEvent[], errorTimes: number[] = [], minGap = 0): ReplayMark[] {
  if (!events.length) return [];
  const start = events[0].timestamp, end = events[events.length - 1].timestamp;
  const raw: ReplayMark[] = [];
  events.forEach((event, i) => {
    const data = event.data as { source?: unknown; type?: unknown } | undefined;
    if (event.type === META && i > 0) raw.push({ offset: event.timestamp - start, kind: "page" });
    else if (event.type === INCREMENTAL && data?.source === MOUSE_INTERACTION && CLICKS.has(data.type as number)) raw.push({ offset: event.timestamp - start, kind: "click" });
  });
  for (const t of errorTimes) if (Number.isFinite(t) && t >= start && t <= end) raw.push({ offset: t - start, kind: "error" });
  raw.sort((a, b) => a.offset - b.offset);
  const last = new Map<ReplayMarkKind, number>();
  return raw.filter((mark) => {
    const prev = last.get(mark.kind);
    if (prev !== undefined && mark.offset - prev < minGap) return false;
    last.set(mark.kind, mark.offset);
    return true;
  });
}

/** m:ss, or h:mm:ss past an hour. */
export function playClock(offsetMs: number): string {
  const total = Math.max(0, Math.floor(offsetMs / 1000));
  const h = Math.floor(total / 3600), m = Math.floor((total % 3600) / 60), s = total % 60;
  const ss = String(s).padStart(2, "0");
  return h ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

export interface ReplayLoad { from: number; to: number; since: number; until: number }

/**
 * The data requests for a session's segments, in seq order: the first ends at
 * the first full snapshot (the player can draw once it is in), the rest hold
 * at most size segments. Each carries its segments' start times so the API
 * reads only those seconds.
 */
export function loadPlan(segments: Array<{ seq: number; start: number; full: boolean }>, size: number): ReplayLoad[] {
  const sorted = [...new Map(segments.map((s) => [s.seq, s])).values()].sort((a, b) => a.seq - b.seq);
  if (!sorted.length) return [];
  const firstFull = sorted.findIndex((s) => s.full);
  const head = Math.min(size, firstFull < 0 ? size : firstFull + 1);
  const out: ReplayLoad[] = [];
  for (let i = 0; i < sorted.length; ) {
    const n = i === 0 ? head : size;
    const part = sorted.slice(i, i + n);
    const starts = part.map((s) => s.start).filter(Number.isFinite);
    out.push({ from: part[0].seq, to: part[part.length - 1].seq, since: Math.min(...starts), until: Math.max(...starts) });
    i += n;
  }
  return out;
}
