// The Deployments page as one lane per service: its versions newest first,
// each compared with the one it replaced, and where in the range each was live.
import type { ObsVersion } from "../api/observability.ts";

export interface VersionStep extends ObsVersion {
  /** Error rate and p95 change against the version before it; null when either side is unknown or there is none. */
  errorDelta: number | null;
  p95Delta: number | null;
  /** Where in the range it ran, 0–100, for the lane. */
  from: number;
  to: number;
  /** Worse than the version before: errors up 1 point or more, or p95 up 25% or more. */
  regressed: boolean;
}

export interface ServiceLane { service: string; versions: VersionStep[]; regressed: boolean; latest: string }

const at = (iso: string) => Date.parse(iso) || 0;

/**
 * Oldest first. Versions already running when the range began all carry its start as first seen,
 * so among them the one with pods or traffic, then the higher version number (build ids grow), counts as newer.
 */
const olderFirst = (a: ObsVersion, b: ObsVersion) =>
  (a.deployed ? at(a.first_seen) : 0) - (b.deployed ? at(b.first_seen) : 0)
  || (a.pods ?? 0) - (b.pods ?? 0)
  || (a.requests ?? 0) - (b.requests ?? 0)
  || a.version.localeCompare(b.version, "en", { numeric: true });

const latestDeploy = (lane: { versions: ObsVersion[] }) => Math.max(0, ...lane.versions.filter((v) => v.deployed).map((v) => at(v.first_seen)));
const traffic = (lane: { versions: ObsVersion[] }) => lane.versions.reduce((sum, v) => sum + (v.requests ?? 0), 0);

export function deployLanes(versions: ObsVersion[], fromMs: number, toMs: number): ServiceLane[] {
  const span = Math.max(1, toMs - fromMs);
  const place = (t: number) => Math.min(100, Math.max(0, ((t - fromMs) / span) * 100));
  const by = new Map<string, ObsVersion[]>();
  for (const v of versions) by.set(v.service, [...(by.get(v.service) ?? []), v]);
  const lanes = [...by].map(([service, list]) => {
    const oldest = [...list].sort(olderFirst);
    const steps = oldest.map((v, i): VersionStep => {
      const prev = oldest[i - 1];
      const errorDelta = prev && v.error_pct !== null && prev.error_pct !== null ? v.error_pct - prev.error_pct : null;
      const p95Delta = prev && v.p95_ms !== null && prev.p95_ms !== null ? v.p95_ms - prev.p95_ms : null;
      // Worse only after a deploy in this range: two versions already running side by side
      // (sit and uat) are not one replacing the other (1h read "got worse after a deploy" with 0 deploys).
      const regressed = !!v.deployed && ((errorDelta !== null && errorDelta >= 1) || (p95Delta !== null && prev!.p95_ms! > 0 && p95Delta / prev!.p95_ms! >= 0.25));
      const from = v.deployed ? place(at(v.first_seen)) : 0;
      return { ...v, errorDelta, p95Delta, regressed, from, to: Math.max(from + 1, place(at(v.last_seen))) };
    }).reverse();
    return { service, versions: steps, regressed: steps.some((s) => s.regressed), latest: steps[0]?.first_seen ?? "" };
  });
  // Lanes that got worse first, then the most recently deployed, then the busiest.
  return lanes.sort((a, b) => Number(b.regressed) - Number(a.regressed) || latestDeploy(b) - latestDeploy(a) || traffic(b) - traffic(a) || a.service.localeCompare(b.service));
}

/** One version that ran before the range and nothing new: there is no change to compare. */
export const isSteady = (lane: ServiceLane): boolean => lane.versions.length === 1 && !lane.versions[0]!.deployed;

export interface DeployVerdict { version: string; before: string; worse: boolean; errors: [number, number] | null; p95: [number, number] | null }

/**
 * What the deploy of a lane did: the one that made it worse, else the latest,
 * against the version it replaced. Null without a deploy that replaced one.
 */
export function deployVerdict(lane: ServiceLane): DeployVerdict | null {
  const worse = lane.versions.findIndex((v) => v.regressed);
  const i = worse >= 0 ? worse : lane.versions.findIndex((v) => v.deployed);
  const v = lane.versions[i], prev = lane.versions[i + 1];
  if (!v || !prev) return null;
  const pair = (a: number | null, b: number | null): [number, number] | null => a === null || b === null ? null : [a, b];
  const errors = pair(prev.error_pct, v.error_pct), p95 = pair(prev.p95_ms, v.p95_ms);
  return errors || p95 ? { version: v.version, before: prev.version, worse: v.regressed, errors, p95 } : null;
}
