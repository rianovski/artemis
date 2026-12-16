// A trace that started in a browser leads back to that visitor's RUM session
// (and its replay, when recorded) at the moment of the request. Faro's fetch
// and XHR spans carry the session id; the browser's spans are told apart by
// their SDK language, webjs.

import type { ObsTraceDetail } from "../api/observability.ts";
import { absoluteRange, clampBounds, rangeBounds } from "./observabilityQuery.ts";

export interface BrowserSession {
  session: string;
  /** The frontend that sent the request: the RUM app the session belongs to. */
  app: string;
  /** When the browser sent the request, unix ms. */
  at: number;
}

/** The earliest browser span's session in the trace; null when no browser took part. */
export function browserSessionOf(trace: Pick<ObsTraceDetail, "start" | "spans">): BrowserSession | null {
  const start = Date.parse(trace.start);
  let best: BrowserSession | null = null;
  for (const span of trace.spans) {
    const session = span.attributes["session.id"];
    if (!session || span.resource?.["telemetry.sdk.language"] !== "webjs") continue;
    const at = (Number.isFinite(start) ? start : 0) + span.start_ms;
    if (!best || at < best.at) best = { session, app: span.service, at };
  }
  return best;
}

/** How much of the session before the request to read: its page load holds the replay's first snapshot. */
const BEFORE_S = 60 * 60;
const AFTER_S = 15 * 60;

/**
 * The range to open the session with: the current one when it holds the
 * request, else a window around the request (the page load before it, what
 * followed after).
 */
export function sessionRangeFor(range: string, at: number, now = Date.now() / 1000): string {
  const t = at / 1000;
  const current = rangeBounds(range, now);
  if (current && t >= current.from && t <= current.to) return range;
  const bounds = clampBounds({ from: t - BEFORE_S, to: t + AFTER_S }, now);
  return bounds ? absoluteRange(bounds.from, bounds.to) : range;
}
