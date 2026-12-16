import assert from "node:assert/strict";
import type { ObsServiceRow } from "../api/observability.ts";
import { countByKind, filterByKind, headline, kindOf, parseKindFilter } from "./observabilityServiceKinds.ts";

const row = (name: string, kind: ObsServiceRow["kind"], rps: number | null, err: number | null, p95: number | null): ObsServiceRow => ({
  name, namespace: "", environment: "", rps, error_pct: err, p95_ms: p95, slo_error_ratio_1h: null, slo_slow_ratio_1h: null, kind,
});

const rows = [row("web", "application", 2, 10, 300), row("api", "application", 6, 0, 800), row("loki", "platform", 50, 50, 9000), row("cron", "job", 1, 0, 100), row("old", undefined, null, null, null)];

assert.equal(kindOf(rows[4]), "application", "a row without a kind is an application");
assert.deepEqual(countByKind(rows), { application: 3, platform: 1, job: 1, all: 5 });
assert.deepEqual(filterByKind(rows, "platform").map((r) => r.name), ["loki"]);
assert.equal(filterByKind(rows, "all").length, 5);
assert.equal(parseKindFilter(undefined), "application");
assert.equal(parseKindFilter("junk"), "application");
assert.equal(parseKindFilter("job"), "job");
const h = headline(filterByKind(rows, "application"));
assert.equal(h.rps, 8);
assert.ok(Math.abs((h.errorPct ?? 0) - 2.5) < 1e-9);
assert.equal(h.worstP95, 800);
assert.equal(headline([]).rps, null);
