import assert from "node:assert/strict";
import test from "node:test";
import type { ObsQueryMetric } from "../api/observability.ts";
import { grewMost, loadReason, logScale, queryKey, queryName, queryNames } from "./queryLoad.ts";

const q = (id: string, text: string, calls: number, mean: number, trend: number[] = []): ObsQueryMetric => ({
  instance: "pg", database: "shop", query_id: id, text, calls_per_sec: calls, mean_ms: mean, time_share_pct: null, rows_per_call: 1,
  time_ms_per_sec: calls * mean, trend: trend.map((v, i) => ({ t: i * 60, v })),
});

test("a query is named by its verb and table", () => {
  assert.equal(queryName('UPDATE "public"."orders" SET a = $1', "1"), "UPDATE orders");
  assert.equal(queryName("select  *\nfrom `shop`.`items` where id = ?", "1"), "SELECT items");
  assert.equal(queryName("INSERT INTO payments (a) VALUES ($1)", "1"), "INSERT payments");
  assert.equal(queryName("BEGIN", "1"), "BEGIN");
  assert.equal(queryName("", "42"), "query #42");
});

test("queries that would share a name stay apart", () => {
  const a = q("111", "SELECT * FROM t WHERE a = $1", 1, 1), b = q("222", "SELECT * FROM t WHERE b = $1", 1, 1), c = { ...b, database: "other" };
  assert.equal(new Set(queryNames([a, b, c]).values()).size, 3);
  assert.equal(queryNames([a]).get(queryKey(a)), "SELECT t");
});

test("the scale keeps every value inside and has ticks", () => {
  for (const values of [[0.5, 400], [10, 12], [5]]) {
    const s = logScale(values);
    assert.ok(s.ticks.length >= 1, String(values));
    for (const v of values) assert.ok(s.at(v) > 0 && s.at(v) < 1);
  }
});

test("why a query is expensive", () => {
  const often = q("a", "x", 500, 1), slow = q("b", "x", 5, 80), plain = q("c", "x", 10, 2), more = q("d", "x", 8, 2);
  const all = [often, slow, plain, more];
  assert.equal(loadReason(often, all)?.kind, "often");
  assert.equal(loadReason(slow, all)?.kind, "slow");
  assert.equal(loadReason(q("e", "x", 100, 50), [...all])?.kind, "both");
  assert.equal(loadReason(more, all), null);
});

test("the query that grew is the one that added the most time", () => {
  const small = q("a", "x", 1, 1, [1, 1, 1, 9, 9, 9]), big = q("b", "x", 100, 5, [1, 1, 1, 2, 2, 2]), flat = q("c", "x", 100, 9, [1, 1, 1, 1, 1, 1]);
  assert.equal(grewMost([small, big, flat])?.query.query_id, "b");
  assert.equal(grewMost([flat]), null);
});
