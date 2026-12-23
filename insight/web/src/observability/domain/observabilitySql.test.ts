import assert from "node:assert/strict";
import test from "node:test";
import { databaseName, databaseSystem, formatSql, hasMonitoredQueries, isDatabaseSpan, statementOf } from "./observabilitySql.ts";

test("a statement is read from either convention", () => {
  assert.equal(statementOf({ "db.statement": "select 1" }), "select 1");
  assert.equal(statementOf({ "db.query.text": "select 2" }), "select 2");
  assert.equal(statementOf({}), "");
});

test("a span with only an operation and table is still a database call", () => {
  assert.equal(isDatabaseSpan({ "db.system": "postgresql", "db.collection.name": "orders" }), true);
  assert.equal(isDatabaseSpan({ "db.system.name": "postgresql", "db.collection.name": "orders" }), true);
  assert.equal(isDatabaseSpan({ "db.system": "postgresql" }), false);
  assert.equal(isDatabaseSpan({ "http.request.method": "GET" }), false);
});

test("the database is read from either convention", () => {
  assert.equal(databaseSystem({ "db.system.name": "postgresql" }), "postgresql");
  assert.equal(databaseName({ "db.namespace": "orders|public" }), "orders");
  assert.equal(databaseName({ "db.name": "orders", "db.namespace": "x" }), "orders");
  assert.equal(databaseName({}), "");
});

test("a cache's commands are not looked up in Database Monitoring", () => {
  assert.equal(hasMonitoredQueries({ "db.system": "redis", "db.statement": "GET" }), false);
  assert.equal(hasMonitoredQueries({ "db.system.name": "postgresql" }), true);
});

test("statements break per clause", () => {
  assert.deepEqual(formatSql("select id  from orders where id = $1").split("\n").map((l) => l.trim()), ["SELECT id", "FROM orders", "WHERE id = $1"]);
});
