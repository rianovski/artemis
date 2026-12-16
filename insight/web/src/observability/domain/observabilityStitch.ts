import type { ObsSpan, ObsTraceDetail } from "../api/observability.ts";

// Observability phase 15.8: a request that crossed services is several traces
// to the agent. core-api joins them on read when asked (`connected=1`); this
// decides when to ask and how to describe what came back.

export type StitchConfidence = "thread" | "connection" | "connection-nat" | "wakeup" | "inferred";

export const STITCH_PREFIX = "stitched:";

/** Keys the agent's spans carry once it can tell which spans belong together. */
const STITCH_KEYS = ["artemis.conn.key", "artemis.conn.key_alt", "thread.id"];

/** True when any span carries a key the join uses; without one the plain trace is all there is. */
export function needsConnected(spans: Array<Pick<ObsSpan, "attributes">>): boolean {
  return spans.some((s) => STITCH_KEYS.some((k) => !!s.attributes?.[k]));
}

/** The trace id the API knows, without the "stitched:" a joined trace is named with. */
export function plainTraceId(id: string): string {
  return id.startsWith(STITCH_PREFIX) ? id.slice(STITCH_PREFIX.length) : id;
}

/**
 * A pasted or linked trace id in the 32-hex form the API answers with (same
 * rules as core-api's NormalizeTraceID): trimmed, lower case, no "0x", the
 * trace id out of a W3C traceparent, a UUID without dashes, and a short id
 * (Tempo drops leading zeros; 64-bit ids) padded back to 32. Null when it is
 * not a trace id at all.
 */
export function normalizeTraceId(raw: string): string | null {
  let id = plainTraceId(raw.trim()).toLowerCase().replace(/^0x/, "");
  // Grouped for reading ("195a5bcf 7a414dce …"): the spaces go when what is left is hex.
  if (/\s/.test(id) && /^[0-9a-f]{16,32}$/.test(id.replace(/\s+/g, ""))) id = id.replace(/\s+/g, "");
  const parent = /^[0-9a-f]{2}-([0-9a-f]{32})-[0-9a-f]{16}-[0-9a-f]{2}$/.exec(id);
  if (parent) return parent[1];
  if (/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(id)) id = id.replace(/-/g, "");
  if (!/^[0-9a-f]{16,32}$/.test(id)) return null;
  return id.padStart(32, "0");
}

/** The trace a span was recorded in: its own origin for a joined span, else the opened trace. */
export function originTraceId(span: Pick<ObsSpan, "attributes">, trace: { trace_id: string }): string {
  return plainTraceId(span.attributes?.["artemis.origin_trace_id"] || trace.trace_id);
}

/** Confidence of each joined span, keyed by the span the join attached. */
export function confidenceById(trace: Pick<ObsTraceDetail, "stitched">): Map<string, StitchConfidence> {
  const map = new Map<string, StitchConfidence>();
  for (const link of trace.stitched?.links ?? []) map.set(link.child_span, link.confidence);
  return map;
}

/** True when the join added spans, so the connected tree differs from the plain one. */
export function isJoined(trace: Pick<ObsTraceDetail, "stitched">): boolean {
  return (trace.stitched?.spans_added ?? 0) > 0;
}

/** Distinct services in a trace. */
export function serviceCount(spans: Array<Pick<ObsSpan, "service">>): number {
  return new Set(spans.map((s) => s.service)).size;
}

export const CONFIDENCE_LABEL: Record<StitchConfidence, string> = {
  thread: "same thread",
  connection: "same connection",
  "connection-nat": "same connection (through NAT)",
  wakeup: "woke the request's thread",
  inferred: "only request in the pod",
};

export const CONFIDENCE_HINT: Record<StitchConfidence, string> = {
  thread: "Joined because it ran on the same thread, inside the calling span. Inferred from timing, not propagated trace context.",
  connection: "Joined because both ends used the same connection, inside the caller's time. Inferred from timing, not propagated trace context.",
  "connection-nat": "Joined through the same connection after address translation, because the caller's peer matches this service. Inferred, not propagated trace context.",
  wakeup: "Sent from an I/O thread (Redis, gRPC or reactive clients); joined because, once the answer arrived, that thread woke this request's thread and no other. Inferred, not propagated trace context.",
  inferred: "Joined because the pod was serving this request and no other while the call ran (Go, Node.js and nginx move requests between threads, so the thread cannot tell). Inferred from timing: a background task running at that moment would be joined too.",
};

/** "Joined 3 spans from 2 services": the header line of a connected request. */
export function joinedSummary(trace: Pick<ObsTraceDetail, "stitched"> & { spans: Array<Pick<ObsSpan, "service">> }): string {
  const added = trace.stitched?.spans_added ?? 0;
  const services = serviceCount(trace.spans);
  return `Joined ${added} span${added === 1 ? "" : "s"} from ${services} service${services === 1 ? "" : "s"}`;
}
