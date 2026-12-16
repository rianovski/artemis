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

/** Whether a span is a database call the hub can match to a query. */
export function isDatabaseSpan(attributes: Record<string, string>): boolean {
  return !!statementOf(attributes) || !!(attributes["db.system"] && (attributes["db.collection.name"] || attributes["db.sql.table"]));
}
