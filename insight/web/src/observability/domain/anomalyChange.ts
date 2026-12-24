// What changed just before a service went off its pattern: its own release, or
// another service that is off as well. Named above the general causes.
import type { ObsAnomaly, ObsVersion } from "../api/observability.ts";
import type { Explanation } from "./observabilityExplain.ts";
import { duration } from "./incidents.ts";

/** A release older than this has had its effect in the pattern already. */
export const RELEASE_WINDOW_MS = 6 * 3_600_000;

/** The service's newest version that started serving within the window. */
export function lastRelease(service: string, versions: readonly ObsVersion[], now: number): ObsVersion | null {
  return versions.filter((v) => v.service === service && v.deployed && now - Date.parse(v.first_seen) <= RELEASE_WINDOW_MS && Date.parse(v.first_seen) <= now)
    .sort((a, b) => Date.parse(b.first_seen) - Date.parse(a.first_seen))[0] ?? null;
}

/** Anomalies per service, the service furthest off first and its strongest signal first. */
export function byService(anomalies: readonly ObsAnomaly[]): ObsAnomaly[][] {
  const by = new Map<string, ObsAnomaly[]>();
  for (const a of anomalies) by.set(a.service, [...(by.get(a.service) ?? []), a]);
  const far = (a: ObsAnomaly) => Math.abs(a.z);
  return [...by.values()].map((list) => list.sort((a, b) => far(b) - far(a))).sort((a, b) => far(b[0]!) - far(a[0]!));
}

/** The explanation with what is known of this service put before the general causes. */
export function withChange(x: Explanation | null, service: string, versions: readonly ObsVersion[], all: readonly ObsAnomaly[], now: number): Explanation | null {
  if (!x) return null;
  const release = lastRelease(service, versions, now);
  const others = [...new Set(all.filter((a) => a.service !== service && a.signal !== "requests").map((a) => a.service))];
  const known = [
    ...(release ? [`${release.version} started serving ${duration(now - Date.parse(release.first_seen))} ago.`] : []),
    ...(others.length ? [`${others.join(", ")} ${others.length === 1 ? "is" : "are"} off ${others.length === 1 ? "its" : "their"} pattern too: one may be failing because of the other.`] : []),
  ];
  // The general "a new version" is said better by the one that is known.
  return known.length ? { ...x, causes: [...known, ...x.causes.filter((c) => !release || !/^A new version/.test(c))] } : x;
}
