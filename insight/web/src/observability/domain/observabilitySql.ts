// Shared by the trace view and Database Monitoring.

const SQL_BREAKS = /\b(SELECT|FROM|WHERE|AND|OR|GROUP BY|ORDER BY|LIMIT|INNER JOIN|LEFT JOIN|RIGHT JOIN|JOIN|ON|VALUES|SET|RETURNING|INSERT INTO|UPDATE|DELETE FROM|HAVING|UNION)\b/gi;

/** Statement with a line per clause, as Datadog shows a query. */
export function formatSql(sql: string): string {
  return sql.replace(/\s+/g, " ").replace(SQL_BREAKS, (m) => `\n${m.toUpperCase()}`).replace(/^\n/, "").trim();
}

/** The statement a database span carries (older and newer conventions). */
export function statementOf(attributes: Record<string, string>): string {
  return attributes["db.statement"] || attributes["db.query.text"] || "";
}

/** The kind of database a span calls (older and newer conventions). */
export function databaseSystem(attributes: Record<string, string>): string {
  return attributes["db.system"] || attributes["db.system.name"] || "";
}

/** The database a span names; newer conventions write PostgreSQL's as database|schema. */
export function databaseName(attributes: Record<string, string>): string {
  return attributes["db.name"] || (attributes["db.namespace"] ?? "").split("|")[0];
}

const WITHOUT_QUERIES = ["redis", "valkey", "memcached"];

/** Whether Database Monitoring keeps queries for this kind of database: a cache's commands are not kept. */
export function hasMonitoredQueries(attributes: Record<string, string>): boolean {
  return !WITHOUT_QUERIES.includes(databaseSystem(attributes).toLowerCase());
}

/** Whether a span is a database call. */
export function isDatabaseSpan(attributes: Record<string, string>): boolean {
  return !!statementOf(attributes) || !!(databaseSystem(attributes) && (attributes["db.collection.name"] || attributes["db.sql.table"]));
}
