import type { ObsDatabaseEngine, ObsManagedDatabase, ObsManagedDatabaseInput } from "../api/observability.ts";

// Phase 17.3d: databases added from a form. The server checks every field
// again; these helpers only shape the form and the list.

export const ENGINES: Array<{ id: ObsDatabaseEngine; label: string; port: number }> = [
  { id: "postgres", label: "PostgreSQL", port: 5432 },
  { id: "mysql", label: "MySQL", port: 3306 },
  { id: "mssql", label: "SQL Server", port: 1433 },
];

export const engineLabel = (engine: string) => ENGINES.find((e) => e.id === engine)?.label ?? engine;
export const defaultPort = (engine: ObsDatabaseEngine) => ENGINES.find((e) => e.id === engine)?.port ?? 5432;

// TLS starts on: managed servers (AlloyDB, Cloud SQL, Azure, RDS) refuse plain
// connections, and an AlloyDB on a private IP cannot be told from its host.
// Verifying starts on too: without it, whoever controls the network can pose as
// the database. It starts off only where the provider's certificate is known not
// to verify; connectHint says what to do about the ones no host name gives away.
export function blankDatabase(cluster: string, project: string): ObsManagedDatabaseInput {
  return { cluster, project, name: "", engine: "postgres", host: "", port: 5432, database: "", tls: true, tls_verify: true, tls_ca: "", mode: "existing", username: "", password: "" };
}

export type TlsChoice = Pick<ObsManagedDatabaseInput, "tls" | "tls_verify">;

/** TLS after the engine changes: off for MySQL (the agent has no TLS for it), back on when leaving MySQL, else as chosen. */
export function tlsForEngine(engine: ObsDatabaseEngine, d: ObsManagedDatabaseInput): TlsChoice {
  if (engine === "mysql") return { tls: false, tls_verify: false };
  return d.engine === "mysql" ? { tls: true, tls_verify: verifiable(d.host, engine) } : { tls: d.tls, tls_verify: d.tls_verify };
}

/** The TLS switch: turning it off leaves nothing to verify, turning it on verifies where that can work. */
export function tlsSwitch(on: boolean, d: Pick<ObsManagedDatabaseInput, "host" | "engine">): TlsChoice {
  return { tls: on, tls_verify: on && verifiable(d.host, d.engine) };
}

/** TLS after the host changes: a managed service sets what its provider needs, and leaving one verifies again. */
export function tlsForHost(host: string, d: ObsManagedDatabaseInput): TlsChoice {
  const next = managedService(host, d.engine);
  const last = managedService(d.host, d.engine);
  if (next?.provider === last?.provider) return { tls: d.tls, tls_verify: d.tls_verify };
  if (next?.tls) return { tls: true, tls_verify: next.verify };
  return { tls: d.tls, tls_verify: d.tls && verifiable(host, d.engine) };
}

/** False only for a provider whose certificates no public CA signs. */
function verifiable(host: string, engine: ObsDatabaseEngine): boolean {
  return managedService(host, engine)?.verify ?? true;
}

/** How the list names the connection: "", "TLS" or "TLS, verified". */
export function tlsLabel(d: TlsChoice): string {
  return !d.tls ? "" : d.tls_verify ? "TLS, verified" : "TLS";
}

/** A name from the host, for the Name field until one is typed: orders-db.internal → orders-db, 10.1.2.3 → db-10-1-2-3. */
export function suggestName(host: string): string {
  const h = host.trim().toLowerCase();
  const base = /^\d+(\.\d+){3}$/.test(h) ? `db-${h.replace(/\./g, "-")}` : (h.split(".")[0] ?? "");
  return base.replace(/[^a-z0-9-]/g, "-").replace(/-+/g, "-").replace(/^-|-$/g, "").slice(0, 63);
}

export type FormField = "name" | "host" | "port" | "database" | "tls" | "tls_ca" | "username" | "password";

/** The form for an entry being edited: the password stays empty to keep the saved one. */
export function editDatabase(d: ObsManagedDatabase): ObsManagedDatabaseInput {
  return { cluster: d.cluster, project: d.project, name: d.name, engine: d.engine as ObsDatabaseEngine, host: d.host, port: d.port, database: d.database,
    tls: d.tls, tls_verify: d.tls && !!d.tls_verify, tls_ca: d.tls_ca ?? "", mode: "existing", username: d.username, password: "" };
}

/** Whether an edit may leave the password empty: same monitoring user, sealed to the agent's current key. */
export function keepsPassword(d: ObsManagedDatabaseInput, saved: ObsManagedDatabase | undefined): boolean {
  return !!saved && saved.key_current && d.mode === "existing" && d.username.trim().toLowerCase() === saved.username.toLowerCase();
}

/** What still blocks the form and the field to fix, or null when it can be sent. */
export function formIssue(d: ObsManagedDatabaseInput, saved?: ObsManagedDatabase): { field: FormField; message: string } | null {
  if (!/^[A-Za-z0-9]([A-Za-z0-9.-]{0,251}[A-Za-z0-9])?$/.test(d.host.trim())) return { field: "host", message: "The host is a DNS name or an IPv4 address, without a scheme or port." };
  if (!Number.isInteger(d.port) || d.port < 1 || d.port > 65535) return { field: "port", message: "The port is 1 to 65535." };
  if (d.engine === "mysql" && !d.database.trim()) return { field: "database", message: "MySQL needs the schema to monitor." };
  if (!/^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(d.name)) return { field: "name", message: "The name is lowercase letters, digits and -." };
  if (d.engine === "mysql" && d.tls) return { field: "tls", message: "The agent cannot reach MySQL over TLS yet." };
  if (d.tls && d.tls_verify && /PRIVATE KEY-----/.test(d.tls_ca)) return { field: "tls_ca", message: "Paste only the CA certificate, never a private key." };
  if (d.tls && d.tls_verify && d.tls_ca.trim() && !/-----BEGIN CERTIFICATE-----[\s\S]+-----END CERTIFICATE-----/.test(d.tls_ca)) return { field: "tls_ca", message: "The CA certificate is PEM text, from -----BEGIN CERTIFICATE----- to -----END CERTIFICATE-----." };
  if (!d.username.trim()) return { field: "username", message: d.mode === "admin" ? "Enter the administrator." : "Enter the monitoring user." };
  if (d.mode === "admin" && d.username.trim().toLowerCase() === "artemis_monitor") return { field: "username", message: "The administrator cannot be artemis_monitor itself." };
  if (!d.password && !keepsPassword(d, saved)) return { field: "password", message: saved && !saved.key_current ? "Enter the password again: the agent was reinstalled since it was saved."
    : d.mode === "admin" ? "Enter the administrator's password." : "Enter the monitoring user's password." };
  return null;
}

/** What still blocks the form, or "" when it can be sent. */
export function formProblem(d: ObsManagedDatabaseInput): string {
  return formIssue(d)?.message ?? "";
}

export type DbStatus = { tone: "ok" | "bad" | "wait"; label: string; detail: string };

/** The list's status chip and the line under the name. */
export function databaseStatus(d: ObsManagedDatabase): DbStatus {
  if (!d.key_current) return { tone: "bad", label: "re-enter password", detail: "The agent in this cluster was installed again with a new key, so it cannot open the saved password. Edit the database and enter its password again." };
  if (d.status === "ok") return { tone: "ok", label: "monitoring", detail: d.message };
  if (d.status === "error") {
    const hint = connectHint(d);
    return { tone: "bad", label: d.admin_user ? "setup failed" : "cannot connect", detail: hint ? `${d.message} ${hint}` : d.message };
  }
  return {
    tone: "wait",
    label: d.admin_user ? "setting up" : "waiting",
    detail: d.admin_user
      ? `The agent connects once as ${d.admin_user} to create artemis_monitor, then deletes that password. Within a minute or two (agent 0.18.1 or newer).`
      : "The agent picks it up within a minute or two (agent 0.18.1 or newer).",
  };
}

/** What to do about a connection error the agent reported, or "" when it says enough itself. */
export function connectHint(d: Pick<ObsManagedDatabase, "engine" | "tls" | "tls_verify" | "message">): string {
  const m = d.message;
  if (!d.tls && /no encryption|SSL (connection is )?required|SSL off/i.test(m))
    return "The server refuses connections without TLS: edit the database and turn on Connect over TLS.";
  const certificate = /invalid peer certificate|CaUsedAsEndEntity|UnknownIssuer|NotValidForName|certificate verify failed/i.test(m);
  if (d.tls && d.tls_verify && certificate)
    return "The server's certificate cannot be verified. If a private CA signed it (RDS, a company CA), edit the database and paste that CA's certificate (the agent must be new enough to read it). If it is self-signed (AlloyDB, Cloud SQL), turn off Verify the server's certificate. For any other server, first check that the host is right: something else may be answering for it.";
  if (d.engine === "postgres" && d.tls && !d.tls_verify && /CaUsedAsEndEntity/.test(m))
    return "Verify is off, but this cluster's agent still verifies the certificate: the agent must be updated to one that reads the setting.";
  return "";
}

/** A managed cloud database, read from its host name: what its provider needs before monitoring works. */
export interface ManagedService { provider: string; tls: boolean; verify: boolean; note: string }

export function managedService(host: string, engine: ObsDatabaseEngine): ManagedService | null {
  const h = host.trim().toLowerCase();
  if (engine === "postgres" && h.endsWith(".postgres.database.azure.com")) return { provider: "Azure Database for PostgreSQL", tls: true, verify: true,
    note: "In the server's Server parameters: allow PG_STAT_STATEMENTS in azure.extensions, add pg_stat_statements to shared_preload_libraries (the server restarts), and turn compute_query_id and track_io_timing on. Its admin login (azure_pg_admin) can be the administrator below." };
  if (engine === "mysql" && h.endsWith(".mysql.database.azure.com")) return { provider: "Azure Database for MySQL", tls: false, verify: false,
    note: "In Server parameters turn performance_schema on (the server restarts). The agent cannot use TLS for MySQL yet, so require_secure_transport must be off for it to connect." };
  if (engine === "mssql" && h.endsWith(".database.windows.net")) return { provider: "Azure SQL Database", tls: true, verify: true,
    note: "Azure SQL requires TLS. Query Store is on by default; the login needs VIEW DATABASE STATE in each database." };
  if (h.endsWith(".rds.amazonaws.com")) return { provider: "Amazon RDS", tls: engine !== "mysql", verify: false,
    note: engine === "postgres" ? "In the instance's parameter group: add pg_stat_statements to shared_preload_libraries (reboot), and turn compute_query_id and track_io_timing on. The master user can be the administrator below."
      : engine === "mysql" ? "In the instance's parameter group turn performance_schema on (reboot)." : "The master login can be the administrator below." };
  return null;
}
