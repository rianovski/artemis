// The service page's Resources table and neighbour map: Datadog ranks a
// service's operations by total time (hits times duration), and draws who
// calls it on the left and what it calls on the right, grouped by kind.

import type { ObsDependency, ObsDependencyKind, ObsEndpoint } from "../api/observability.ts";
import { peerKind } from "./observabilityPeers.ts";

/** Time spent, Datadog style: "1h 6m", "48m 54s", "3.2 s", "420 ms". */
export function spentText(seconds: number | null | undefined): string {
  if (seconds === null || seconds === undefined || !Number.isFinite(seconds)) return "-";
  if (seconds < 1) return `${Math.round(seconds * 1000)} ms`;
  if (seconds < 60) return `${seconds.toFixed(1)} s`;
  const total = Math.round(seconds);
  const h = Math.floor(total / 3600), m = Math.floor((total % 3600) / 60), s = total % 60;
  return h ? `${h}h ${m}m` : `${m}m ${s}s`;
}

/** A count over the range: "3.14k", "353". */
export function countText(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "-";
  if (value >= 1e6) return `${(value / 1e6).toFixed(2)}M`;
  if (value >= 1e4) return `${(value / 1e3).toFixed(1)}k`;
  if (value >= 1e3) return `${(value / 1e3).toFixed(2)}k`;
  return Math.round(value).toLocaleString("en-GB");
}

/** Errors as a share of the range's requests; the five-minute rate when the range has no totals. */
export function endpointErrorRate(row: ObsEndpoint): number | null {
  if (row.requests !== null && row.requests !== undefined && row.requests > 0) return (100 * (row.errors ?? 0)) / row.requests;
  return row.error_pct;
}

export type EndpointSort = "total_s" | "requests" | "p95" | "errors" | "error_rate" | "rps";

const sortValue = (row: ObsEndpoint, key: EndpointSort): number => {
  const value = key === "total_s" ? row.total_s : key === "requests" ? row.requests : key === "p95" ? row.range_p95_ms ?? row.p95_ms
    : key === "errors" ? row.errors : key === "error_rate" ? endpointErrorRate(row) : row.rps;
  return value ?? -1;
};

/** The rows by one column, largest first, ties by name. */
export function sortEndpoints(rows: ObsEndpoint[], key: EndpointSort): ObsEndpoint[] {
  return [...rows].sort((a, b) => sortValue(b, key) - sortValue(a, key) || a.name.localeCompare(b.name));
}

/** One box of the service's neighbour map: a peer, or a group of peers of one kind. */
export interface MapNode { key: string; label: string; kind: ObsDependencyKind; rps: number | null; error_pct: number | null; members: ObsDependency[] }

const GROUP_NAMES = (kind: ObsDependencyKind): string => peerKind(kind).plural;

/** A side of the map. Grouped, every kind with two or more peers becomes one box ("3 databases"). */
export function mapSide(rows: ObsDependency[], grouped: boolean): MapNode[] {
  const single = (row: ObsDependency): MapNode => ({ key: row.id ?? row.service, label: row.service, kind: row.kind, rps: row.rps, error_pct: row.error_pct, members: [row] });
  const byTraffic = (a: MapNode, b: MapNode) => (b.rps ?? -1) - (a.rps ?? -1) || a.label.localeCompare(b.label);
  if (!grouped) return rows.map(single).sort(byTraffic);
  const kinds = new Map<ObsDependencyKind, ObsDependency[]>();
  for (const row of rows) kinds.set(row.kind, [...(kinds.get(row.kind) ?? []), row]);
  const out: MapNode[] = [];
  for (const [kind, members] of kinds) {
    if (members.length < 2) { out.push(single(members[0])); continue; }
    const known = members.filter((m) => m.rps !== null);
    const rps = known.length ? known.reduce((sum, m) => sum + (m.rps ?? 0), 0) : null;
    const failed = members.reduce((sum, m) => sum + ((m.rps ?? 0) * (m.error_pct ?? 0)) / 100, 0);
    out.push({ key: `group:${kind}`, label: `${members.length} ${GROUP_NAMES(kind)}`, kind, rps, error_pct: rps ? (100 * failed) / rps : null, members });
  }
  return out.sort(byTraffic);
}
