import assert from "node:assert/strict";
import { test } from "node:test";
import type { ObsManagedDatabase } from "../api/observability.ts";
import { blankDatabase, databaseStatus, defaultPort, editDatabase, formIssue, formProblem, keepsPassword, managedService, suggestName } from "./observabilityDatabases.ts";

test("suggests a name from the host", () => {
  assert.equal(suggestName("Orders-DB.internal.example.com"), "orders-db");
  assert.equal(suggestName("10.0.3.11"), "db-10-0-3-11");
  assert.equal(suggestName("sql_prod01"), "sql-prod01");
});

test("says what blocks the form", () => {
  const d = { ...blankDatabase("demo-shop-dev", ""), name: "orders-db", host: "10.0.3.11", username: "artemis_monitor", password: "x" };
  assert.equal(formProblem(d), "");
  assert.match(formProblem({ ...d, host: "postgresql://db:5432" }), /host/);
  assert.match(formProblem({ ...d, engine: "mysql", port: defaultPort("mysql") }), /schema/);
  assert.match(formProblem({ ...d, engine: "mysql", database: "shop", tls: true }), /TLS/);
  assert.match(formProblem({ ...d, mode: "admin", username: "artemis_monitor" }), /administrator/);
  assert.match(formProblem({ ...d, password: "" }), /monitoring user/);
  assert.equal(formIssue({ ...d, host: "db:5432" })?.field, "host");
  assert.equal(formIssue({ ...d, password: "" })?.field, "password");
  assert.equal(formIssue({ ...d, engine: "mysql" })?.field, "database");
  assert.equal(formIssue(d), null);
});

test("shows where a database stands", () => {
  const base: ObsManagedDatabase = { id: 1, cluster: "c", project: "", name: "db", engine: "postgres", host: "h", port: 5432, database: "postgres", tls: false,
    username: "artemis_monitor", admin_user: "postgres", key_current: true, status: "waiting", message: "", checked_at: null, created_by: "a", created_at: "" };
  assert.equal(databaseStatus(base).label, "setting up");
  assert.equal(databaseStatus({ ...base, admin_user: "" }).label, "waiting");
  assert.equal(databaseStatus({ ...base, status: "error", message: "setup as postgres failed" }).label, "setup failed");
  assert.deepEqual(databaseStatus({ ...base, admin_user: "", status: "ok", message: "connected to PostgreSQL 16" }), { tone: "ok", label: "monitoring", detail: "connected to PostgreSQL 16" });
  assert.equal(databaseStatus({ ...base, status: "ok", key_current: false }).label, "re-enter password");
});

test("reads managed cloud databases from the host", () => {
  const azure = managedService("tso-demo-shopv2-psql-dev.postgres.database.azure.com", "postgres");
  assert.equal(azure?.provider, "Azure Database for PostgreSQL");
  assert.equal(azure?.tls, true);
  assert.match(azure?.note ?? "", /azure\.extensions/);
  assert.equal(managedService("db.internal", "postgres"), null);
  assert.equal(managedService("x.postgres.database.azure.com", "mysql"), null, "engine and host must agree");
  assert.equal(managedService("shop.mysql.database.azure.com", "mysql")?.tls, false);
  assert.equal(managedService("orders.abc.ap-southeast-1.rds.amazonaws.com", "postgres")?.provider, "Amazon RDS");
});

test("an edit keeps the sealed password only for the same user under the current agent key", () => {
  const saved: ObsManagedDatabase = { id: 7, cluster: "c", project: "", name: "shop", engine: "postgres", host: "x.postgres.database.azure.com", port: 5432,
    database: "app", tls: true, username: "Artemis_Monitor", admin_user: "", key_current: true, status: "ok", message: "", checked_at: null, created_by: "a", created_at: "" };
  const form = editDatabase(saved);
  assert.equal(form.password, "");
  assert.equal(form.mode, "existing");
  assert.equal(keepsPassword(form, saved), true);
  assert.equal(formIssue({ ...form, host: "y.postgres.database.azure.com" }, saved), null);
  assert.equal(formIssue({ ...form, username: "someone" }, saved)?.field, "password");
  assert.equal(formIssue(form, { ...saved, key_current: false })?.message, "Enter the password again: the agent was reinstalled since it was saved.");
  assert.equal(formIssue(form)?.field, "password");
});
