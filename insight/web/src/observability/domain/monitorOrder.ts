import type { ObsMonitor, ObsMonitorGroup, ObsMonitorStatus } from "../api/observability.ts";

const RANK: Record<ObsMonitorStatus, number> = { critical: 3, warn: 2, no_data: 1, ok: 0 };

/** Worst first, and within one status the highest value: a monitor's value rises as things get worse. */
export function sortGroups(groups: ReadonlyArray<ObsMonitorGroup>): ObsMonitorGroup[] {
  return [...groups].sort((a, b) => RANK[b.status] - RANK[a.status] || (b.value ?? -Infinity) - (a.value ?? -Infinity) || a.group.localeCompare(b.group));
}

/** The group to name for a monitor in trouble; null when every group is fine. */
export function worstGroup(groups: ReadonlyArray<ObsMonitorGroup>): ObsMonitorGroup | null {
  const worst = sortGroups(groups)[0];
  return worst && worst.status !== "ok" ? worst : null;
}

// Between trouble and fine: a monitor that could not be read may hide a problem.
const monitorRank = (m: ObsMonitor) => !m.enabled ? -1 : m.status === "ok" && m.evaluation_failed ? 0.5 : RANK[m.status];

/** Critical, warning, no data, could not check, OK, then the ones turned off; by name within each. */
export function sortMonitors(monitors: ReadonlyArray<ObsMonitor>): ObsMonitor[] {
  return [...monitors].sort((a, b) => monitorRank(b) - monitorRank(a) || a.name.localeCompare(b.name));
}
