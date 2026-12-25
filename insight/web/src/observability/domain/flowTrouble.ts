// Which network flows are failing, not just busy: connections that do not
// open, and segments that have to be sent again.

import type { GroupedFlow } from "./observabilityFlows.ts";

export interface FlowTrouble { severity: "bad" | "warn"; failing: boolean; lossy: boolean; lossPct: number | null }

/** The same limits as the "Connections fail to open" monitor. */
const FAIL_WARN = 0.1, FAIL_BAD = 1;
/** As on a host: below 2% resent is ordinary. A handful of segments says nothing either way. */
const LOSS_WARN = 2, RESENT_MIN = 0.5;
const SEGMENT = 1448;

/**
 * Resent segments against an estimate of all of them: nobody counts those per
 * flow, so full-size segments for the bytes both ways, and never fewer than
 * one each way for a request.
 */
export function lossPct(f: GroupedFlow): number | null {
  if (f.retransmits === null) return null;
  const segments = Math.max((f.sent + f.recv) / SEGMENT, f.requests * 2);
  return segments > 0 ? Math.min(100, (f.retransmits / segments) * 100) : null;
}

export function flowTrouble(f: GroupedFlow): FlowTrouble | null {
  const loss = lossPct(f), failed = f.connectFailed ?? 0;
  const failing = failed >= FAIL_WARN, lossy = loss !== null && loss >= LOSS_WARN && (f.retransmits ?? 0) >= RESENT_MIN;
  if (!failing && !lossy) return null;
  return { severity: failed >= FAIL_BAD ? "bad" : "warn", failing, lossy, lossPct: loss };
}

/** Troubled flows first, the worst of them on top; the rest stay in their order (by traffic). */
export function troubleFirst(flows: GroupedFlow[]): GroupedFlow[] {
  const rank = (f: GroupedFlow) => { const t = flowTrouble(f); return t ? (t.severity === "bad" ? 2 : 1) : 0; };
  return flows.map((f, i) => ({ f, i, r: rank(f) }))
    .sort((a, b) => b.r - a.r || (a.r ? (b.f.connectFailed ?? 0) - (a.f.connectFailed ?? 0) || (b.f.retransmits ?? 0) - (a.f.retransmits ?? 0) : 0) || a.i - b.i).map((x) => x.f);
}

/** The end most of the trouble has in common: "3 of 3 go to payments" points at payments, not at its callers. */
export function sharedEnd(flows: GroupedFlow[]): { side: "source" | "destination"; name: string; kind: string; count: number; of: number } | null {
  const bad = flows.filter((f) => flowTrouble(f));
  if (bad.length < 2) return null;
  for (const side of ["destination", "source"] as const) {
    const count = new Map<string, { kind: string; n: number }>();
    for (const f of bad) { const e = f[side], c = count.get(e.name) ?? { kind: e.kind, n: 0 }; c.n++; count.set(e.name, c); }
    const [name, top] = [...count].sort((a, b) => b[1].n - a[1].n)[0];
    // "Not resolved" is many addresses, not one place.
    if (top.n >= 2 && top.n / bad.length > 0.5 && top.kind !== "unresolved") return { side, name, kind: top.kind, count: top.n, of: bad.length };
  }
  return null;
}
