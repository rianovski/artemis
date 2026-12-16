// A RUM session's activity as a person reads it: no event twice, and a burst
// of the same few errors as one line each with a count.
import type { ObsRumEvent } from "../api/observability.ts";

export interface TimelineItem { event: ObsRumEvent; times: number; minMs?: number; maxMs?: number }

const REQUEST = /^faro\.tracing\./;
const RESOURCE = "faro.performance.resource";
/** How far apart (ms) a request and its resource-timing entry can be logged. */
const PAIR_MS = 3_000;

/**
 * Drops resource-timing entries of a fetch/XHR that Faro also traced as a
 * request ("Request GET /webchat/info 60.01 s" next to "Resource loaded
 * xmlhttprequest /webchat/info 59.99 s"): the request keeps the status and trace.
 */
export function dropRequestEchoes(events: ObsRumEvent[]): ObsRumEvent[] {
  const pathOf = (detail = "") => detail.replace(/^\S+\s+/, "").split("?")[0];
  const requests = events.filter((e) => REQUEST.test(e.message)).map((e) => ({ path: pathOf(e.detail), at: Date.parse(e.time) }));
  if (!requests.length) return events;
  return events.filter((e) => {
    if (e.message !== RESOURCE || !/^(xmlhttprequest|fetch)\s/.test(e.detail ?? "")) return true;
    const path = pathOf(e.detail), at = Date.parse(e.time);
    return !requests.some((r) => r.path === path && Math.abs(r.at - at) <= PAIR_MS);
  });
}

const sameEvent = (a: ObsRumEvent, b: ObsRumEvent) =>
  a.kind === b.kind && a.message === b.message && a.detail === b.detail && a.page === b.page && a.status === b.status && !a.trace_id && !b.trace_id;

/**
 * Folds repeats. Identical events in a row are one line; a run of errors only
 * (a loop throwing 6 messages in turn, 134 times) is one line per message, in
 * the order first seen, each with its count. The time shown is the first.
 */
export function foldTimeline(events: ObsRumEvent[]): TimelineItem[] {
  const out: TimelineItem[] = [];
  const add = (item: TimelineItem, e: ObsRumEvent) => {
    item.times += 1;
    if (e.duration_ms !== undefined) {
      item.minMs = Math.min(item.minMs ?? e.duration_ms, e.duration_ms);
      item.maxMs = Math.max(item.maxMs ?? e.duration_ms, e.duration_ms);
    }
  };
  const fresh = (e: ObsRumEvent): TimelineItem => ({ event: e, times: 1, minMs: e.duration_ms, maxMs: e.duration_ms });
  let run: TimelineItem[] = []; // the error lines of the current run of errors
  for (const e of events) {
    if (e.kind === "exception") {
      const hit = run.find((item) => sameEvent(item.event, e));
      if (hit) { add(hit, e); continue; }
      const item = fresh(e);
      run.push(item);
      out.push(item);
      continue;
    }
    run = [];
    const last = out[out.length - 1];
    if (last && sameEvent(last.event, e)) add(last, e);
    else out.push(fresh(e));
  }
  return out;
}

/** The RUM intake's own requests (Faro batches, replay segments): the monitoring talking, not the visitor. */
const INTAKE = /\/artemis\/rum\/v1\/collect(\?|$)/;
export const isIntakeRequest = (e: ObsRumEvent) => INTAKE.test((e.detail ?? "").replace(/^\S+\s+/, ""));

export const sessionTimeline = (newestFirst: ObsRumEvent[]): TimelineItem[] => foldTimeline(dropRequestEchoes([...newestFirst].reverse().filter((e) => !isIntakeRequest(e))));

export type ActivityKind = "error" | "request" | "resource" | "page" | "other";

/** Which filter and colour a session activity belongs to; a failed request counts as an error. */
export function activityKind(e: ObsRumEvent): ActivityKind {
  if (e.kind === "exception" || (e.status ?? 0) >= 400) return "error";
  if (REQUEST.test(e.message)) return "request";
  if (e.message === RESOURCE) return "resource";
  if (e.message === "faro.performance.navigation" || e.message === "view_changed" || e.message.startsWith("session_")) return "page";
  return "other";
}

export type TimelineRow = { type: "item"; item: TimelineItem } | { type: "resources"; items: TimelineItem[] };

/** Runs of at least min resource loads in a row become one foldable row: they bury the requests and errors around them. */
export function foldResourceRuns(items: TimelineItem[], min = 3): TimelineRow[] {
  const out: TimelineRow[] = [];
  let run: TimelineItem[] = [];
  const flush = () => {
    if (run.length >= min) out.push({ type: "resources", items: run });
    else for (const item of run) out.push({ type: "item", item });
    run = [];
  };
  for (const item of items) {
    if (activityKind(item.event) === "resource") { run.push(item); continue; }
    flush();
    out.push({ type: "item", item });
  }
  flush();
  return out;
}
