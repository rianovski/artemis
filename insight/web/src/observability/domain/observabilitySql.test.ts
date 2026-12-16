import assert from "node:assert/strict";
import test from "node:test";
import { formatSql, isDatabaseSpan, statementOf } from "./observabilitySql.ts";

test("a statement is read from either convention", () => {
  assert.equal(statementOf({ "db.statement": "select 1" }), "select 1");
  assert.equal(statementOf({ "db.query.text": "select 2" }), "select 2");
  assert.equal(statementOf({}), "");
});

test("a span with only an operation and table is still a database call", () => {
  assert.equal(isDatabaseSpan({ "db.system": "postgresql", "db.collection.name": "orders" }), true);
  assert.equal(isDatabaseSpan({ "db.system": "postgresql" }), false);
  assert.equal(isDatabaseSpan({ "http.request.method": "GET" }), false);
});

test("statements break per clause", () => {
  assert.deepEqual(formatSql("select id  from orders where id = $1").split("\n").map((l) => l.trim()), ["SELECT id", "FROM orders", "WHERE id = $1"]);
});
