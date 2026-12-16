import type { ObsProbe, ObsProbeFailure, ObsSeries, ObsSyntheticCheck } from "../api/observability.ts";

// Phase 17.1: Uptime Checks on Gatus, one Gatus per site.

const site = (location: string) => location.toUpperCase();

/** Where a check is down, as someone on call reads it: "down from PDC only", "down everywhere". Empty when it is up everywhere or has one site. */
export function siteSummary(probe: Pick<ObsProbe, "locations">): string {
  const sites = probe.locations;
  if (sites.length < 2) return "";
  const down = sites.filter((s) => !s.up).map((s) => site(s.location));
  if (!down.length) return "";
  if (down.length === sites.length) return "down everywhere";
  return down.length === 1 ? `down from ${down[0]} only` : `down from ${down.join(", ")}`;
}

/** One line per failing site: "PDC: [STATUS] (503) < 400; dial tcp …: connection refused". */
export function failureLines(failing: ObsProbeFailure[]): string[] {
  return failing.map((f) => {
    const why = [...f.conditions, ...f.errors].join("; ") || "failed";
    return f.location ? `${site(f.location)}: ${why}` : why;
  });
}

/** The Gatus conditions a managed check runs, as Gatus writes them. */
export function checkConditions(check: Pick<ObsSyntheticCheck, "url" | "status_below" | "max_response_ms" | "cert_min_days">): string[] {
  const out: string[] = [];
  if (check.status_below > 0) out.push(`[STATUS] < ${check.status_below}`);
  out.push(`[RESPONSE_TIME] < ${check.max_response_ms}`);
  if (check.cert_min_days > 0 && check.url.trim().toLowerCase().startsWith("https://")) out.push(`[CERTIFICATE_EXPIRATION] > ${check.cert_min_days * 24}h`);
  return out;
}

/** A new check's starting values. */
export function blankCheck(cluster: string, project: string): ObsSyntheticCheck {
  return { cluster, project, name: "", url: "https://", interval_seconds: 60, max_response_ms: 5000, status_below: 400, cert_min_days: 7 };
}

/** What a source badge says. */
export function sourceLabel(probe: Pick<ObsProbe, "source" | "source_name">): string {
  if (probe.source === "external") return probe.source_name ? `External Gatus · ${probe.source_name}` : "External Gatus";
  if (probe.source === "gatus") return "Managed";
  return "Agent";
}

/** A row's key: the same check name may come from the managed Gatus and a team's. */
export const probeRowKey = (probe: Pick<ObsProbe, "source" | "source_name" | "name">) => `${probe.source}:${probe.source_name ?? ""}:${probe.name}`;

/** A stretch of a check's success chart below 100%: when it started, when it
 * recovered (null while still failing) and the lowest success inside it. */
export interface CheckOutage { start: number; end: number | null; lowest: number; points: number }

/** The failed stretches in a success series (0–100 per point), newest first.
 * A point at 50% means one of two sites failed: it still counts. */
export function checkOutages(points: Array<{ t: number; v: number }>, upNow?: boolean | null): CheckOutage[] {
  const out: CheckOutage[] = [];
  let open: CheckOutage | null = null;
  const sorted = [...points].sort((a, b) => a.t - b.t);
  for (const p of sorted) {
    if (p.v < 99.9) {
      if (!open) open = { start: p.t, end: null, lowest: p.v, points: 0 };
      open.lowest = Math.min(open.lowest, p.v);
      open.points += 1;
    } else if (open) {
      open.end = p.t;
      out.push(open);
      open = null;
    }
  }
  // A chart point covers a whole bucket: on a long range the last one can
  // still hold a failure the check has since recovered from. When the check
  // reads up now, that stretch ended with the bucket, not "still failing".
  if (open && upNow === true) {
    const last = sorted[sorted.length - 1], prev = sorted[sorted.length - 2];
    open.end = last.t + (prev ? last.t - prev.t : 0);
  }
  if (open) out.push(open);
  return out.reverse();
}

/** Failed stretches across every check, for the page's outage log: still
 * failing first, then newest start. Each carries the check's row key. */
export function recentOutages(probes: Array<Pick<ObsProbe, "name" | "source" | "source_name" | "history"> & { up?: boolean | null }>, success: ObsSeries[], duration: ObsSeries[], limit = 10): Array<{ key: string; name: string; outage: CheckOutage }> {
  const all = probes.flatMap((probe) => checkOutages(probePoints(probe, success, duration).success, probe.up)
    .map((outage) => ({ key: probeRowKey(probe), name: probe.name, outage })));
  return all.sort((a, b) => Number(b.outage.end === null) - Number(a.outage.end === null) || b.outage.start - a.outage.start).slice(0, limit);
}

/** Duration percentiles of a check's points (ms), for the panel's stats. */
export function durationStats(points: Array<{ v: number }>): { p50: number | null; p95: number | null; max: number | null } {
  const v = points.map((p) => p.v).filter((x) => Number.isFinite(x)).sort((a, b) => a - b);
  if (!v.length) return { p50: null, p95: null, max: null };
  const at = (q: number) => v[Math.min(v.length - 1, Math.floor(q * v.length))];
  return { p50: at(0.5), p95: at(0.95), max: v[v.length - 1] };
}

type Point = { t: number; v: number };
/** A check's success (0–100) and duration (ms) points: from the range's series,
 * or, for a connected Gatus's check, from its last runs. `runs` is how many
 * runs those points are, or null when they span the range. */
export function probePoints(probe: Pick<ObsProbe, "name" | "source" | "history">, success: ObsSeries[], duration: ObsSeries[]): { success: Point[]; duration: Point[]; runs: number | null } {
  const of = (list: ObsSeries[]) => list.find((s) => s.name === probe.name)?.points ?? [];
  if (probe.source !== "external" || !probe.history?.length) return { success: of(success), duration: of(duration), runs: null };
  const runs = probe.history.map((r) => ({ t: Date.parse(r.at) / 1000, ok: r.ok, ms: r.duration_ms })).filter((r) => Number.isFinite(r.t));
  return { success: runs.map((r) => ({ t: r.t, v: r.ok ? 100 : 0 })), duration: runs.map((r) => ({ t: r.t, v: r.ms })), runs: runs.length };
}

/** The uptime bar's segments: the range cut into at most `slices` parts, each
 * with its span and its worst success (one failing point marks the part). */
export interface UptimeSegment { from: number; to: number; worst: number; state: "ok" | "warn" | "bad" }
export function uptimeSegments(points: Array<{ t: number; v: number }>, slices = 24): UptimeSegment[] {
  if (!points.length) return [];
  const sorted = [...points].sort((a, b) => a.t - b.t);
  const size = Math.ceil(sorted.length / slices);
  const out: UptimeSegment[] = [];
  for (let i = 0; i < sorted.length; i += size) {
    const part = sorted.slice(i, i + size);
    const worst = Math.min(...part.map((p) => p.v));
    out.push({ from: part[0].t, to: part[part.length - 1].t, worst, state: worst >= 99.9 ? "ok" : worst >= 50 ? "warn" : "bad" });
  }
  return out;
}

/** What the bar says to a screen reader: "3 of 24 periods failed". */
export function uptimeSummary(segments: UptimeSegment[]): string {
  if (!segments.length) return "No results";
  const failed = segments.filter((s) => s.state !== "ok").length;
  return failed ? `${failed} of ${segments.length} periods had failures` : `Passed in all ${segments.length} periods`;
}
