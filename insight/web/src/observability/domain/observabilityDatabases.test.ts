import assert from "node:assert/strict";
import { test } from "node:test";
import type { ObsManagedDatabase } from "../api/observability.ts";
import { blankDatabase, connectHint, databaseStatus, defaultPort, editDatabase, formIssue, formProblem, keepsPassword, managedService, suggestName, tlsForEngine, tlsForHost, tlsLabel, tlsSwitch } from "./observabilityDatabases.ts";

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
  const cert = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";
  assert.equal(formIssue({ ...d, tls_ca: cert }), null);
  assert.equal(formIssue({ ...d, tls_ca: "ca.pem" })?.field, "tls_ca");
  assert.match(formProblem({ ...d, tls_ca: `${cert}-----BEGIN PRIVATE KEY-----` }), /never a private key/);
  assert.equal(formIssue({ ...d, tls_verify: false, tls_ca: "ca.pem" }), null, "unused without verifying");
});

test("shows where a database stands", () => {
  const base: ObsManagedDatabase = { id: 1, cluster: "c", project: "", name: "db", engine: "postgres", host: "h", port: 5432, database: "postgres", tls: false, tls_verify: false,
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
    database: "app", tls: true, tls_verify: true, username: "Artemis_Monitor", admin_user: "", key_current: true, status: "ok", message: "", checked_at: null, created_by: "a", created_at: "" };
  const form = editDatabase(saved);
  assert.equal(form.password, "");
  assert.equal(form.mode, "existing");
  assert.equal(keepsPassword(form, saved), true);
  assert.equal(formIssue({ ...form, host: "y.postgres.database.azure.com" }, saved), null);
  assert.equal(formIssue({ ...form, username: "someone" }, saved)?.field, "password");
  assert.equal(formIssue(form, { ...saved, key_current: false })?.message, "Enter the password again: the agent was reinstalled since it was saved.");
  assert.equal(formIssue(form)?.field, "password");
});

test("TLS starts on and verified, and follows the engine and the host", () => {
  const d = blankDatabase("demo-shop-dev", "");
  const on = { tls: true, tls_verify: true }, encrypted = { tls: true, tls_verify: false }, off = { tls: false, tls_verify: false };
  const rds = "orders.abc.ap-southeast-1.rds.amazonaws.com";
  assert.deepEqual({ tls: d.tls, tls_verify: d.tls_verify }, on);
  assert.deepEqual(tlsForEngine("mysql", d), off, "the agent has no TLS for MySQL");
  assert.deepEqual(tlsForEngine("postgres", { ...d, engine: "mysql", ...off }), on, "leaving MySQL turns TLS back on");
  assert.deepEqual(tlsForEngine("mssql", { ...d, ...encrypted }), encrypted, "a choice between PostgreSQL and SQL Server stays");
  assert.deepEqual(tlsSwitch(false, d), off, "nothing to verify without TLS");
  assert.deepEqual(tlsSwitch(true, d), on);
  assert.deepEqual(tlsSwitch(true, { ...d, host: rds }), encrypted, "RDS signs with its own CA");
  assert.deepEqual(tlsForHost(rds, d), encrypted);
  assert.deepEqual(tlsForHost("db.internal", { ...d, host: rds, ...encrypted }), on, "not RDS after all");
  assert.deepEqual(tlsForHost("10.0.0.5", { ...d, host: "10.0.0.4", ...encrypted }), encrypted, "the person's choice stays");
  assert.deepEqual(tlsForHost("db.internal", { ...d, host: "db.interna", ...off }), off);
  assert.equal(tlsLabel({ tls: false, tls_verify: false }), "");
  assert.equal(tlsLabel({ tls: true, tls_verify: false }), "TLS");
  assert.equal(tlsLabel({ tls: true, tls_verify: true }), "TLS, verified");
  assert.equal(managedService("x.postgres.database.azure.com", "postgres")?.verify, true, "Azure: public CA");
  assert.equal(managedService("o.abc.ap-southeast-1.rds.amazonaws.com", "postgres")?.verify, false, "RDS: Amazon's own CA");
  const saved = { id: 3, cluster: "c", project: "", name: "x", engine: "postgres" as const, host: "h", port: 5432, database: "", tls: false, tls_verify: true,
    username: "artemis_monitor", admin_user: "", key_current: true, status: "ok", message: "", checked_at: null, created_by: "a", created_at: "" };
  assert.equal(editDatabase(saved).tls_verify, false, "an edit never verifies a plain connection");
});

test("says what to do about a refused connection", () => {
  const refused = 'cannot connect as artemis_monitor: db error: FATAL: no pg_hba.conf entry for host "10.0.3.50", user "artemis_monitor", database "postgres", no encryption';
  assert.match(connectHint({ engine: "postgres", tls: false, tls_verify: false, message: refused }), /turn on Connect over TLS/);
  assert.equal(connectHint({ engine: "postgres", tls: true, tls_verify: false, message: refused }), "", "TLS already on: the hint would mislead");
  const selfSigned = "cannot connect as artemis_monitor: error performing TLS handshake: invalid peer certificate: Other(OtherError(CaUsedAsEndEntity))";
  assert.match(connectHint({ engine: "postgres", tls: true, tls_verify: true, message: selfSigned }), /turn off Verify the server's certificate/);
  assert.match(connectHint({ engine: "mssql", tls: true, tls_verify: true, message: "invalid peer certificate: UnknownIssuer" }), /paste that CA's certificate/);
  assert.match(connectHint({ engine: "postgres", tls: true, tls_verify: false, message: selfSigned }), /agent must be updated/);
  assert.equal(connectHint({ engine: "postgres", tls: true, tls_verify: false, message: "password authentication failed" }), "");
  const base: ObsManagedDatabase = { id: 2, cluster: "demo-shop-dev", project: "", name: "orders", engine: "postgres", host: "10.0.0.5", port: 5432, database: "", tls: false, tls_verify: false,
    username: "artemis_monitor", admin_user: "", key_current: true, status: "error", message: refused, checked_at: null, created_by: "a", created_at: "" };
  const st = databaseStatus(base);
  assert.equal(st.label, "cannot connect");
  assert.ok(st.detail.startsWith(refused) && /Connect over TLS/.test(st.detail), st.detail);
});
