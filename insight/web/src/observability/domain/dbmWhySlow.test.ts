import assert from "node:assert/strict";
import type { ObsQueryDetail } from "../api/observability.ts";
import { filterColumns, planScans, trendRatio, whySlow } from "./dbmWhySlow.ts";

const pts = (values: number[]) => values.map((v, i) => ({ t: i, v }));

assert.equal(trendRatio(pts([1, 1, 1])), null, "too few points");
assert.equal(trendRatio(pts([1, 1, 2, 2, 3, 3])), 3);
assert.equal(trendRatio(pts([0, 0, 1, 1, 1, 1])), null, "no baseline");

const plan = { operation: "Hash Join", children: [
  { operation: "Seq Scan", details: { alias: "orders", estimatedRows: 250_000 } },
  { operation: "Index Scan", details: { alias: "users", estimatedRows: 1 } },
  { operation: "Seq Scan", details: { alias: "tiny", estimatedRows: 10 } },
] };
assert.deepEqual(planScans(plan).map((s) => s.table), ["orders", "tiny"]);

const base: ObsQueryDetail = { range: "1h", generated_at: "", query_id: "1", text: "", samples: [], waits: [], plan: null, plan_time: null };
assert.deepEqual(whySlow(base), [], "no data, no reasons");

const slow = whySlow({ ...base, plan,
  waits: [{ name: "Lock:transactionid", count: 800 }, { name: "CPU", count: 200 }],
  metrics: [
    { name: "mean_ms", points: pts([10, 10, 10, 10, 30, 30]) },
    { name: "calls_per_sec", points: pts([5, 5, 5, 5, 5, 5]) },
    { name: "rows_per_call", points: pts([2000, 2000]) },
  ],
  plans: [
    { signature: "b", first_seen: "2026-11-17T01:00:00Z", last_seen: "", count: 3, cost: 900, plan },
    { signature: "a", first_seen: "2026-11-10T01:00:00Z", last_seen: "", count: 9, cost: 100, plan },
  ] });
assert.deepEqual(slow.map((r) => r.kind), ["regression", "plan", "scan", "wait", "rows"]);
assert.match(slow[0].detail, /query itself got slower/);
assert.match(slow[3].detail, /lock/);

const busy = whySlow({ ...base, metrics: [
  { name: "mean_ms", points: pts([5, 5, 5, 5, 5, 5]) },
  { name: "calls_per_sec", points: pts([1, 1, 1, 1, 4, 4]) },
  { name: "time_ms_per_sec", points: pts([10, 10]) },
  { name: "block_read_ms_per_sec", points: pts([5, 5]) },
] });
assert.deepEqual(busy.map((r) => r.kind), ["disk", "volume"]);

assert.deepEqual(filterColumns("((status)::text = ?::text) AND (created_at > ?)"), ["status", "created_at"], "postgres casts");
assert.deepEqual(filterColumns("((`shop`.`o`.`customer_id` = ?) and (`shop`.`o`.`total` >= ?))"), ["customer_id", "total"], "mysql quoting");
assert.deepEqual(filterColumns("[shop].[dbo].[orders].[created]>=? AND [shop].[dbo].[orders].[region]=?"), ["region", "created"], "equality leads");
assert.deepEqual(filterColumns("(deleted <> ?)"), [], "not-equal cannot use an index well");
assert.deepEqual(filterColumns(""), []);
assert.deepEqual(filterColumns("((email)::character varying = ?::character varying)"), ["email"], "multi-word casts");
{
  const scan = whySlow({ ...base, plan: { operation: "Seq Scan", details: { alias: "orders", estimatedRows: 50_000, condition: "(status = ?)" } } });
  assert.equal(scan[0].suggestion, "CREATE INDEX ON orders (status);");
}

{
  // Newer agents name the table; the alias in the statement is not needed.
  const named = whySlow({ ...base, text: "select hc1_0.id from other_table x, health_check hc1_0 where hc1_0.status=?",
    plan: { operation: "Seq Scan", details: { alias: "hc1_0", relation: "health_check", schema: "public", estimatedRows: 50_000, condition: "((status)::text = ?::text)" } } });
  assert.equal(named[0].suggestion, "CREATE INDEX ON public.health_check (status);");
  assert.equal(named[0].title, "Full scan of public.health_check");
  // Older agents: resolved from the statement, as before.
  const aliased = whySlow({ ...base, text: "select hc1_0.id from health_check hc1_0 where hc1_0.status=?",
    plan: { operation: "Seq Scan", details: { alias: "hc1_0", estimatedRows: 50_000, condition: "((status)::text = ?::text)" } } });
  assert.equal(aliased[0].suggestion, "CREATE INDEX ON health_check (status);");
}

{
  const { tableOfAlias } = await import("./dbmWhySlow.ts");
  assert.equal(tableOfAlias("select hc1_0.id from health_check hc1_0 where hc1_0.status=?", "hc1_0"), "health_check");
  assert.equal(tableOfAlias("SELECT * FROM public.orders AS o JOIN users u ON u.id = o.user_id", "o"), "public.orders");
  assert.equal(tableOfAlias("SELECT * FROM public.orders AS o JOIN users u ON u.id = o.user_id", "u"), "users");
  assert.equal(tableOfAlias("SELECT * FROM orders WHERE status = ?", "orders"), "orders");
  assert.equal(tableOfAlias("SELECT 1", "x"), "");
}

{
  // One waiting sample of twelve names no reason (it read "100% of the time on Client:ClientRead").
  const samples = Array.from({ length: 12 }, () => ({}) as ObsQueryDetail["samples"][number]);
  const few = whySlow({ ...base, samples, waits: [{ name: "Client:ClientRead", count: 1 }] });
  assert.equal(few.some((r) => r.kind === "wait"), false);
  const many = whySlow({ ...base, samples, waits: [{ name: "Lock:transactionid", count: 6 }] });
  assert.equal(many.find((r) => r.kind === "wait")?.title, "50% of samples waiting on Lock:transactionid");
}

{
  const { splitSqlComment } = await import("./dbmWhySlow.ts");
  assert.deepEqual(splitSqlComment("/*ddps='demo-shop-be-parameter-management-system',dde='dev'*/ SELECT id FROM t"), { sql: "SELECT id FROM t", service: "demo-shop-be-parameter-management-system" });
  assert.deepEqual(splitSqlComment("SELECT 1 /*service='api'*/"), { sql: "SELECT 1", service: "api" });
  assert.deepEqual(splitSqlComment("SELECT /* hint */ 1"), { sql: "SELECT /* hint */ 1", service: "" });
}
