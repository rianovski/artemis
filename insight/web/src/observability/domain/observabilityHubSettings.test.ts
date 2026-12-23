import assert from "node:assert/strict";
import { hubGrowDefault, hubGrowProblem, hubAlertOverrides, hubAlertProblem, hubMetricRetentionDays, hubMetricRetentionProblem, hubGuardProblem, hubGuardStoresShown, hubRetentionNote, hubRetentionProblem, hubTraceThinDefault, hubTraceThinProblem, hubSettingsStatus, hubVolumeGrowth, hubVolumeProblem, hubVolumeState } from "./observabilityHubSettings.ts";
import type { ObsHubClaim, ObsHubSettingsState, ObsHubVolume } from "../api/observability.ts";

const good = { enabled: true, high_percent: 85, low_percent: 75, min_age_minutes: 360 };
const state = (patch: Partial<ObsHubSettingsState>): ObsHubSettingsState => ({
  settings: { guards: {} }, revision: 0, changed_by: "", changed_at: null, applied_revision: 0, message: "", last_seen_at: null, poll_seconds: 60, ...patch,
});
const now = Date.parse("2026-11-09T05:00:00Z");

// The page refuses what core-api refuses.
assert.equal(hubGuardProblem(good), "");
for (const bad of [{ high_percent: 99 }, { low_percent: 82 }, { low_percent: 5 }, { min_age_minutes: 30 }, { high_percent: 85.5 }]) {
  assert.notEqual(hubGuardProblem({ ...good, ...bad }), "", JSON.stringify(bad));
}

// Whether the hub runs the saved revision.
assert.equal(hubSettingsStatus(state({}), now).tone, "muted");
assert.equal(hubSettingsStatus(state({ revision: 2 }), now).tone, "warn");
const recent = "2026-11-09T04:59:30Z";
assert.deepEqual(hubSettingsStatus(state({ revision: 2, applied_revision: 2, last_seen_at: recent }), now), { tone: "ok", text: "Applied on the hub. Controller checked 30s ago." });
assert.match(hubSettingsStatus(state({ revision: 3, applied_revision: 2, last_seen_at: recent }), now).text, /within about a minute/);
assert.equal(hubSettingsStatus(state({ revision: 3, applied_revision: 3, last_seen_at: "2026-11-09T04:40:00Z" }), now).tone, "warn");

// Retention: 1 to 30 days, never below what the guard keeps anyway.
assert.equal(hubRetentionProblem(7 * 24, good), "");
assert.notEqual(hubRetentionProblem(12), "");
assert.notEqual(hubRetentionProblem(31 * 24), "");
assert.match(hubRetentionProblem(24, { ...good, min_age_minutes: 48 * 60 }), /48 hours/);

// Volumes grow only, within what their disks have room for.
const claim: ObsHubClaim = { name: "unified-tempo-data", store: "tempo", capacity_gib: 100, requested_gib: 100, max_growth_gib: 50, replicas: 2, resizing: false, expandable: true };
assert.equal(hubVolumeProblem(claim, 100), "");
assert.equal(hubVolumeProblem(claim, 150), "");
assert.match(hubVolumeProblem(claim, 90), /never shrink/);
assert.match(hubVolumeProblem(claim, 151), /50 GiB more/);
assert.match(hubVolumeProblem({ ...claim, expandable: false }, 120), /does not allow/);
assert.equal(hubVolumeProblem({ ...claim, max_growth_gib: -1 }, 1000), "");
assert.deepEqual(hubVolumeGrowth([claim, { ...claim, name: "other" }], { "unified-tempo-data": 120, other: 100 }), { "unified-tempo-data": 120 });
assert.match(hubVolumeState({ ...claim, resizing: true, requested_gib: 120 }, 120), /Growing to 120/);
assert.match(hubVolumeState(claim, 120), /grows to 120/);
assert.equal(hubVolumeState(claim, 100), "");

// The trace store on object storage (hub chart 1.6.17) has no disk and no guard: only the profile store's is offered.
{
  const guard = (store: string) => ({ store, high_percent: 85, deleted_blocks: 0, deleted_bytes: 0, last_deleted_at: null, stuck: false });
  const vol = (role: string, g: ReturnType<typeof guard> | null): ObsHubVolume => ({ role, used_bytes: 1, capacity_bytes: 2, used_percent: 50, guard: g });
  const shown = hubGuardStoresShown([vol("Profile store", guard("pyroscope")), vol("Trace store, write 1", null)]);
  assert.deepEqual(shown.map(([store]) => store), ["pyroscope"]);
  assert.equal(hubRetentionNote(shown), "traces by their store itself, profiles by their store's disk guard and logs by their store itself");
  // Nothing reports a guard (older core-api, or the figures are unreadable): every guard stays offered.
  assert.deepEqual(hubGuardStoresShown(undefined).map(([store]) => store), ["tempo", "pyroscope"]);
  assert.deepEqual(hubGuardStoresShown([vol("Metric store 1", null)]).map(([store]) => store), ["tempo", "pyroscope"]);
  assert.equal(hubRetentionNote(hubGuardStoresShown(undefined)), "traces by their store's disk guard, profiles by their store's disk guard and logs by their store itself");
}

// Disk alerts: warning 50-98, critical above it and at most 99.
assert.equal(hubAlertProblem({ warning_percent: 70, critical_percent: 85 }), "");
assert.match(hubAlertProblem({ warning_percent: 40, critical_percent: 85 }), /Warn between/);
assert.match(hubAlertProblem({ warning_percent: 80, critical_percent: 80 }), /Critical above/);
assert.match(hubAlertProblem({ warning_percent: 80, critical_percent: 100 }), /Critical above/);
assert.deepEqual(hubAlertOverrides({ a: { warning_percent: 80, critical_percent: 90 }, b: { warning_percent: 70, critical_percent: 90 } }), { b: { warning_percent: 70, critical_percent: 90 } });

// Metric retention as vmstorage reports it, and its limits.
assert.equal(hubMetricRetentionDays("30d"), 30);
assert.equal(hubMetricRetentionDays("2w"), 14);
assert.equal(hubMetricRetentionDays("1y"), 365);
assert.equal(hubMetricRetentionDays(""), null);
assert.equal(hubMetricRetentionProblem(30), "");
assert.match(hubMetricRetentionProblem(3), /between 7 and 400/);

// Auto-grow: defaults from the volume, and its limits.
const claim10: ObsHubClaim = { name: "v", store: "", capacity_gib: 50, requested_gib: 50, max_growth_gib: 30, replicas: 1, resizing: false, expandable: true };
assert.deepEqual(hubGrowDefault(claim10), { at_percent: 85, step_gib: 10, max_gib: 80 });
assert.equal(hubGrowProblem({ at_percent: 85, step_gib: 10, max_gib: 80 }, claim10), "");
assert.match(hubGrowProblem({ at_percent: 40, step_gib: 10, max_gib: 80 }, claim10), /Grow from/);
assert.match(hubGrowProblem({ at_percent: 85, step_gib: 10, max_gib: 40 }, claim10), /Grow up to/);

// Older traces: kept whole for fewer days than traces are kept at all.
const thinOn = { ...hubTraceThinDefault(), enabled: true };
assert.equal(hubTraceThinDefault().enabled, false);
assert.equal(hubTraceThinProblem(thinOn, 720), "");
assert.equal(hubTraceThinProblem({ ...thinOn, enabled: false, full_days: 40 }, 360), "");
assert.match(hubTraceThinProblem({ ...thinOn, full_days: 30 }, 720), /fewer than the 30 days/);
assert.match(hubTraceThinProblem({ ...thinOn, slow_ms: 0 }, 720), /slow trace/);
assert.match(hubTraceThinProblem({ ...thinOn, sample_percent: 101 }, 720), /Sample between/);
