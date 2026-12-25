import assert from "node:assert/strict";
import test from "node:test";
import type { ObsAzureColumn, ObsAzureKind, ObsAzureResource } from "../api/observability.ts";
import { azureReasons, azureTone, azureTroubles, failedShare, resourceTone, worstResources } from "./azureTrouble.ts";

const col = (key: string, unit: ObsAzureColumn["unit"]): ObsAzureColumn => ({ key, label: key, unit });
const app: ObsAzureKind = { key: "appservice", label: "App Services", count: 1, columns: [col("requests", "per_second"), col("http5xx", "per_second"), col("response", "seconds")] };
const sql: ObsAzureKind = { key: "sql", label: "SQL", count: 1, columns: [col("cpu", "percent"), col("failed", "per_second")] };
const res = (kind: string, name: string, values: ObsAzureResource["values"], days?: number): ObsAzureResource => ({ id: name, kind, name, resource_group: "g", subscription: "s", values, storage_days_left: days });

test("failed requests are judged by their share", () => {
  const c = app.columns[1];
  assert.equal(failedShare("http5xx", { requests: 4, http5xx: 0.4 }), 10);
  assert.equal(azureTone(c, { requests: 4, http5xx: 0.4 }), "bad");
  assert.equal(azureTone(c, { requests: 400, http5xx: 0.4 }), "ok");
  assert.equal(azureTone(c, { requests: 0, http5xx: 0 }), "ok");
});

test("a database's failed connections have no share, so any is a warning", () => {
  assert.equal(azureTone(sql.columns[1], { cpu: 1, failed: 0.1 }), "warn");
  assert.equal(azureTone(sql.columns[1], { cpu: 1, failed: 0 }), "ok");
});

test("a gateway with no healthy host left is bad", () => {
  const c = col("unhealthy", "count");
  assert.equal(azureTone(c, { healthy: 0, unhealthy: 2 }), "bad");
  assert.equal(azureTone(c, { healthy: 3, unhealthy: 1 }), "warn");
});

test("reasons come worst first, storage included", () => {
  const r = res("sql", "db", { cpu: 95, failed: 0.1 }, 60);
  assert.deepEqual(azureReasons(sql, r).map((x) => [x.column?.key ?? "storage full", x.tone]), [["cpu", "bad"], ["storage full", "warn"], ["failed", "warn"]]);
});

test("resources are ranked over all types; silent ones are idle, not fine", () => {
  const bad = res("appservice", "b", { requests: 1, http5xx: 1, response: 4 }), warn = res("sql", "a", { cpu: 80, failed: 0 }), fine = res("sql", "c", { cpu: 1, failed: 0 }), silent = res("sql", "d", { cpu: null, failed: null });
  assert.deepEqual(azureTroubles([app, sql], [fine, warn, bad, silent]).map((t) => t.resource.name), ["b", "a"]);
  assert.equal(resourceTone(sql, silent), "idle");
  assert.deepEqual(worstResources(sql, [silent, fine, warn]).map((r) => r.name), ["a", "c", "d"]);
});
