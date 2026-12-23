// Manage Observability › Hub › Settings: what an administrator may set for the
// hub's disk guards, disk alerts, retention and volume sizes (the same limits core-api
// enforces, artemis.ValidateHubSettings) and how far the hub's controller got
// with the saved revision.
import type { ObsHubAutoGrow, ObsHubClaim, ObsHubGuardSettings, ObsHubSettingsState, ObsHubTraceThin, ObsHubVolume, ObsHubVolumeAlert } from "../api/observability.ts";

export const HUB_GUARD_STORES: ReadonlyArray<readonly [string, string]> = [["tempo", "Trace store"], ["pyroscope", "Profile store"]];

/**
 * The guards the form offers: those whose guard reports on a hub volume. A store
 * that no longer has a disk of its own (the trace store on object storage,
 * hub chart 1.6.17) has no guard to set. When no volume reports any guard the
 * page cannot tell, so every guard stays offered.
 */
export function hubGuardStoresShown(volumes: ObsHubVolume[] | undefined): ReadonlyArray<readonly [string, string]> {
  const reporting = new Set((volumes ?? []).map((v) => v.guard?.store).filter((s): s is string => !!s));
  if (!reporting.size) return HUB_GUARD_STORES;
  return HUB_GUARD_STORES.filter(([store]) => reporting.has(store));
}

/** Who deletes each kind of data past its retention, in words, for the guards shown. */
export function hubRetentionNote(guards: ReadonlyArray<readonly [string, string]>): string {
  const guarded = new Set(guards.map(([store]) => store));
  const by = HUB_RETENTION_STORES.map(([, label, guard]) => guard && guarded.has(guard) ? `${label.toLowerCase()} by their store's disk guard` : `${label.toLowerCase()} by their store itself`);
  return `${by.slice(0, -1).join(", ")} and ${by[by.length - 1]}`;
}

export const HUB_GUARD_LIMITS = { highMin: 50, highMax: 95, lowMin: 10, gap: 5, ageMinHours: 1, ageMaxHours: 168 } as const;

/** Why a store's guard cannot be saved as it is, or "" when it can. */
export function hubGuardProblem(g: ObsHubGuardSettings): string {
  const L = HUB_GUARD_LIMITS;
  if (!Number.isInteger(g.high_percent) || g.high_percent < L.highMin || g.high_percent > L.highMax) return `Start between ${L.highMin}% and ${L.highMax}%.`;
  if (!Number.isInteger(g.low_percent) || g.low_percent < L.lowMin || g.low_percent > g.high_percent - L.gap) return `Delete down to at least ${L.gap} points below the start, and no lower than ${L.lowMin}%.`;
  if (!Number.isInteger(g.min_age_minutes) || g.min_age_minutes < L.ageMinHours * 60 || g.min_age_minutes > L.ageMaxHours * 60) return `Keep between ${L.ageMinHours} and ${L.ageMaxHours} hours of newest data.`;
  return "";
}

export type HubSettingsStatus = { tone: "ok" | "warn" | "muted"; text: string };

/** One line on whether the hub runs the saved settings. */
export function hubSettingsStatus(state: ObsHubSettingsState, now: number): HubSettingsStatus {
  const seen = state.last_seen_at ? (now - new Date(state.last_seen_at).getTime()) / 1000 : null;
  const late = seen !== null && seen > state.poll_seconds * 3;
  if (seen === null) {
    return state.revision ? { tone: "warn", text: "Saved. The hub's controller has not reported yet, so the hub still runs its previous settings." }
      : { tone: "muted", text: "The hub's controller has not reported yet. The hub runs its chart defaults." };
  }
  const when = seen < 90 ? `${Math.round(seen)}s ago` : seen < 5400 ? `${Math.round(seen / 60)}m ago` : `${Math.round(seen / 3600)}h ago`;
  if (late) return { tone: "warn", text: `The hub's controller last reported ${when}; changes wait until it is back.` };
  if (!state.revision) return { tone: "muted", text: `The hub runs its chart defaults. Controller checked ${when}.` };
  if (state.applied_revision >= state.revision) return { tone: "ok", text: `Applied on the hub. Controller checked ${when}.` };
  return { tone: "warn", text: `Saved. The hub applies it within about a minute (controller checked ${when}).` };
}

/** The kinds of data whose retention is set here, and the guard that enforces it. */
export const HUB_RETENTION_STORES: ReadonlyArray<readonly [string, string, string]> = [
  ["traces", "Traces", "tempo"], ["profiles", "Profiles", "pyroscope"], ["logs", "Logs", ""],
];

export const HUB_RETENTION_LIMITS = { minDays: 1, maxDays: 30 } as const;

/** Why a retention cannot be saved, or "". Hours, as stored. */
export function hubRetentionProblem(hours: number, guard?: ObsHubGuardSettings): string {
  const L = HUB_RETENTION_LIMITS;
  if (!Number.isInteger(hours) || hours < L.minDays * 24 || hours > L.maxDays * 24) return `Keep between ${L.minDays} and ${L.maxDays} days, in whole hours.`;
  if (guard && hours * 60 < guard.min_age_minutes) return `Keep at least the ${guard.min_age_minutes / 60} hours its disk guard never deletes.`;
  return "";
}

/** What the form offers before anyone set rules. Off: the store keeps every trace until told otherwise. */
export function hubTraceThinDefault(): ObsHubTraceThin {
  return { enabled: false, full_days: 15, slow_ms: 1000, sample_percent: 1 };
}

/** Why the rules for older traces cannot be saved, or "". */
export function hubTraceThinProblem(t: ObsHubTraceThin, retentionHours: number): string {
  if (!t.enabled) return "";
  if (!Number.isInteger(t.full_days) || t.full_days < 1) return "Keep every trace for at least 1 day.";
  if (t.full_days * 24 >= retentionHours) return `Keep every trace for fewer than the ${Math.round(retentionHours / 24)} days traces are kept, or keep them all.`;
  if (!Number.isInteger(t.slow_ms) || t.slow_ms < 1 || t.slow_ms > 3_600_000) return "A slow trace takes between 1 ms and an hour.";
  if (!(t.sample_percent >= 0 && t.sample_percent <= 100)) return "Sample between 0% and 100%.";
  return "";
}

export const HUB_VOLUME_MAX_GIB = 2048;

/** Why a volume cannot be set to gib, or "". */
export function hubVolumeProblem(claim: ObsHubClaim, gib: number): string {
  if (!Number.isInteger(gib)) return "Whole GiB only.";
  if (gib < claim.requested_gib) return `Volumes never shrink: at least ${claim.requested_gib} GiB.`;
  if (gib === claim.requested_gib) return "";
  if (!claim.expandable) return "Its storage class does not allow growing.";
  if (gib > HUB_VOLUME_MAX_GIB) return `At most ${HUB_VOLUME_MAX_GIB} GiB.`;
  if (claim.max_growth_gib >= 0 && gib - claim.requested_gib > claim.max_growth_gib) return `The disks it sits on have room for ${claim.max_growth_gib} GiB more.`;
  return "";
}

/** The sizes that ask for more than a volume has: all a save needs to send. */
export function hubVolumeGrowth(claims: ObsHubClaim[], sizes: Record<string, number>): Record<string, number> {
  return Object.fromEntries(claims.filter((c) => (sizes[c.name] ?? c.requested_gib) > c.requested_gib).map((c) => [c.name, sizes[c.name]]));
}

/** Where a volume stands: growing, waiting for the controller, or as it is. */
export function hubVolumeState(claim: ObsHubClaim, saved: number | undefined): string {
  if (claim.resizing || claim.capacity_gib < claim.requested_gib) return `Growing to ${claim.requested_gib} GiB`;
  if (saved !== undefined && saved > claim.requested_gib) return `Saved: grows to ${saved} GiB within about a minute`;
  return "";
}

/** When a volume nobody set alerts, as the hub's chart and core-api have it. */
export const HUB_ALERT_DEFAULT: ObsHubVolumeAlert = { warning_percent: 80, critical_percent: 90 };
export const HUB_ALERT_LIMITS = { warningMin: 50, warningMax: 98, criticalMax: 99 } as const;

/** Why a volume's alert thresholds cannot be saved, or "". */
export function hubAlertProblem(a: ObsHubVolumeAlert): string {
  const L = HUB_ALERT_LIMITS;
  if (!Number.isInteger(a.warning_percent) || a.warning_percent < L.warningMin || a.warning_percent > L.warningMax) return `Warn between ${L.warningMin}% and ${L.warningMax}%.`;
  if (!Number.isInteger(a.critical_percent) || a.critical_percent <= a.warning_percent || a.critical_percent > L.criticalMax) return `Critical above the warning, at most ${L.criticalMax}%.`;
  return "";
}

/** The thresholds that differ from the default: all a save needs to send. */
export function hubAlertOverrides(alerts: Record<string, ObsHubVolumeAlert>): Record<string, ObsHubVolumeAlert> {
  return Object.fromEntries(Object.entries(alerts).filter(([, a]) => a.warning_percent !== HUB_ALERT_DEFAULT.warning_percent || a.critical_percent !== HUB_ALERT_DEFAULT.critical_percent));
}

export const HUB_METRIC_RETENTION_LIMITS = { minDays: 7, maxDays: 400 } as const;

/** Days in a VictoriaMetrics retention ("30d", "4w", "1y", "6" = months), or null. */
export function hubMetricRetentionDays(text: string | undefined): number | null {
  const m = /^(\d+)([hdwy]?)$/.exec((text ?? "").trim());
  if (!m) return null;
  const n = Number(m[1]);
  switch (m[2]) {
    case "h": return n / 24;
    case "d": return n;
    case "w": return n * 7;
    case "y": return n * 365;
    default: return n * 31;
  }
}

/** Why a metric retention cannot be saved, or "". */
export function hubMetricRetentionProblem(days: number): string {
  const L = HUB_METRIC_RETENTION_LIMITS;
  if (!Number.isInteger(days) || days < L.minDays || days > L.maxDays) return `Keep metrics between ${L.minDays} and ${L.maxDays} days.`;
  return "";
}

export const HUB_GROW_LIMITS = { atMin: 50, atMax: 95, stepMax: 500 } as const;

/** What a volume starts with when an administrator turns auto-grow on: a fifth of its size per step, up to double. */
export function hubGrowDefault(claim: ObsHubClaim): ObsHubAutoGrow {
  const room = claim.max_growth_gib >= 0 ? claim.requested_gib + claim.max_growth_gib : HUB_VOLUME_MAX_GIB;
  return { at_percent: 85, step_gib: Math.max(5, Math.round(claim.requested_gib / 5)), max_gib: Math.max(claim.requested_gib, Math.min(claim.requested_gib * 2, room, HUB_VOLUME_MAX_GIB)) };
}

/** Why a volume's auto-grow cannot be saved, or "". */
export function hubGrowProblem(g: ObsHubAutoGrow, claim: ObsHubClaim): string {
  const L = HUB_GROW_LIMITS;
  if (!Number.isInteger(g.at_percent) || g.at_percent < L.atMin || g.at_percent > L.atMax) return `Grow from ${L.atMin}% to ${L.atMax}% full.`;
  if (!Number.isInteger(g.step_gib) || g.step_gib < 1 || g.step_gib > L.stepMax) return `Grow by 1 to ${L.stepMax} GiB at a time.`;
  if (!Number.isInteger(g.max_gib) || g.max_gib < claim.requested_gib || g.max_gib > HUB_VOLUME_MAX_GIB) return `Grow up to between ${claim.requested_gib} and ${HUB_VOLUME_MAX_GIB} GiB.`;
  return "";
}
