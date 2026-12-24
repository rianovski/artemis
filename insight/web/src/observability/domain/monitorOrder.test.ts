import assert from "node:assert/strict";
import type { ObsMonitor, ObsMonitorGroup, ObsMonitorStatus } from "../api/observability.ts";
import { sortGroups, sortMonitors, worstGroup } from "./monitorOrder.ts";

const group = (name: string, status: ObsMonitorStatus, value: number | null): ObsMonitorGroup => ({ group: name, status, value, since: "2026-12-24T10:00:00Z" });
const groups = [group("fine", "ok", 99), group("low", "critical", 6), group("gone", "no_data", null), group("high", "critical", 9), group("near", "warn", 50)];
assert.deepEqual(sortGroups(groups).map((g) => g.group), ["high", "low", "near", "gone", "fine"]);
assert.equal(worstGroup(groups)?.group, "high");
assert.equal(worstGroup([groups[0]]), null);
assert.equal(worstGroup([]), null);

const monitor = (name: string, status: ObsMonitorStatus, extra: Partial<ObsMonitor> = {}) => ({ name, status, enabled: true, evaluation_failed: false, groups: [], ...extra }) as unknown as ObsMonitor;
assert.deepEqual(sortMonitors([monitor("b ok", "ok"), monitor("off", "critical", { enabled: false }), monitor("a ok", "ok"), monitor("unread", "ok", { evaluation_failed: true }),
  monitor("silent", "no_data"), monitor("warn", "warn"), monitor("critical", "critical")]).map((m) => m.name), ["critical", "warn", "silent", "unread", "a ok", "b ok", "off"]);
