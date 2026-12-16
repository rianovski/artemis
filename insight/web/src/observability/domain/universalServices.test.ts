import assert from "node:assert/strict";
import type { ObsUniversalService } from "../api/observability.ts";
import { shapeUsm, usmCounts } from "./universalServices.ts";

const s = (workload: string, rps: number | null, error: number | null, traced = true, mean: number | null = 10): ObsUniversalService => ({ namespace: "ns", workload, kind: "Deployment", pods: 1, rps, error_pct: error, mean_ms: mean, traced });
const list = [s("quiet", 1, 0), s("busy", 50, 0), s("broken", 5, 12, false), s("idle", null, null, false)];
assert.deepEqual(shapeUsm(list, {}).map((x) => x.workload), ["broken", "busy", "quiet", "idle"], "failing first, then busiest");
assert.deepEqual(shapeUsm(list, { show: "untraced" }).map((x) => x.workload), ["broken", "idle"]);
assert.deepEqual(shapeUsm(list, { show: "errors" }).map((x) => x.workload), ["broken"]);
assert.deepEqual(shapeUsm(list, { sort: "rps", dir: 1 }).map((x) => x.workload), ["quiet", "broken", "busy", "idle"], "no data last either way");
assert.deepEqual(shapeUsm(list, { q: "bu" }).map((x) => x.workload), ["busy"]);
assert.deepEqual(usmCounts(list), { untraced: 2, errors: 1 });
