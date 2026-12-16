import type { ObsPlanNode, ObsQueryDetail, ObsSeries } from "../api/observability.ts";

// The query page's "Why is it slow" card: plain reasons read from what the
// page already loaded (per-query charts, waits, plan history), strongest
// first. Nothing is fetched; a reason is only given when the data shows it.

export type WhySlowKind = "regression" | "plan" | "scan" | "wait" | "disk" | "rows" | "volume";
export interface WhySlowReason { kind: WhySlowKind; severity: "warn" | "info"; title: string; detail: string;
  /** A statement to try, shown as code (an index for a full scan). */
  suggestion?: string }

const series = (metrics: ObsSeries[] | undefined, name: string) => (metrics ?? []).find((m) => m.name === name)?.points ?? [];
const mean = (values: number[]) => (values.length ? values.reduce((a, b) => a + b, 0) / values.length : null);

/** First third against last third of a chart: null without enough points. */
export function trendRatio(points: Array<{ v: number }>): number | null {
  const values = points.map((p) => p.v).filter((v) => Number.isFinite(v));
  if (values.length < 6) return null;
  const third = Math.floor(values.length / 3);
  const before = mean(values.slice(0, third));
  const after = mean(values.slice(-third));
  if (before === null || after === null || before <= 0) return null;
  return after / before;
}

const SCAN_OPS = new Set(["Seq Scan", "Parallel Seq Scan", "Table Scan", "Clustered Index Scan"]);

/** Columns a scan's filter compares, equality first (they lead an index),
 * from the redacted condition every engine's plan carries:
 * PostgreSQL `(status = ?)`, MySQL `(`shop`.`o`.`status` = ?)`,
 * SQL Server `[shop].[dbo].[orders].[status]=?`. */
export function filterColumns(condition: string): string[] {
  const ident = String.raw`(?:[\[\`"]?[A-Za-z_][\w$]*[\]\`"]?\.)*[\[\`"]?([A-Za-z_][\w$]*)[\]\`"]?`;
  const eq: string[] = [], range: string[] = [];
  const re = new RegExp(`${ident}\\s*(=|<>|!=|<=|>=|<|>|\\bIN\\b|\\bLIKE\\b|\\bIS\\b|~~)`, "gi");
  // PostgreSQL wraps cast columns: "(status)::text" reads as "status".
  const plain = condition.replace(/::(?:character varying|double precision|timestamp with(?:out)? time zone|"?\w+"?)(?:\[\])?/gi, "").replace(/\(\s*([\w$."`\[\]]+)\s*\)/g, "$1");
  for (const m of plain.matchAll(re)) {
    const col = m[1], op = m[2].toUpperCase();
    if (/^\d/.test(col) || ["AND", "OR", "NOT", "NULL", "TEXT", "INTEGER", "NUMERIC", "BPCHAR", "VARCHAR", "TIMESTAMP", "DATE"].includes(col.toUpperCase())) continue;
    if (op === "<>" || op === "!=") continue;
    const list = op === "=" || op === "IN" || op === "IS" ? eq : range;
    if (!eq.includes(col) && !range.includes(col)) list.push(col);
  }
  return [...eq, ...range].slice(0, 3);
}

/**
 * The table a plan alias stands for, read from the statement: `FROM orders o`,
 * `JOIN public.users AS u`. The agent's plans name the alias (PostgreSQL's
 * "Alias", e.g. Hibernate's hc1_0), which is not a table an index can be put on.
 * The alias itself when the statement names it as a table; "" when unknown.
 */
export function tableOfAlias(text: string, alias: string): string {
  if (!alias) return "";
  const name = String.raw`((?:"[^"]+"|[A-Za-z_][\w$]*)(?:\.(?:"[^"]+"|[A-Za-z_][\w$]*))?)`;
  const esc = alias.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const withAlias = new RegExp(String.raw`\b(?:FROM|JOIN|UPDATE|INTO)\s+${name}\s+(?:AS\s+)?"?${esc}"?(?=[\s,;)]|$)`, "i").exec(text);
  if (withAlias) return withAlias[1];
  const bare = new RegExp(String.raw`\b(?:FROM|JOIN|UPDATE|INTO)\s+((?:[A-Za-z_][\w$]*\.)?"?${esc}"?)(?=[\s,;)]|$)`, "i").exec(text);
  return bare ? bare[1] : "";
}

/** Full scans in a plan, largest row estimate first. */
/** relation: the table the plan names (agents from 0.18.10), "" from older agents that sent only the alias. */
export function planScans(root: ObsPlanNode | null): Array<{ operation: string; table: string; relation: string; rows: number | null; condition: string }> {
  const found: Array<{ operation: string; table: string; relation: string; rows: number | null; condition: string }> = [];
  const walk = (node: ObsPlanNode) => {
    const op = node.operation ?? "";
    if (SCAN_OPS.has(op) || op.endsWith(" Seq Scan")) {
      const d = node.details ?? {};
      const rows = typeof d.estimatedRows === "number" ? d.estimatedRows : null;
      const relation = typeof d.relation === "string" ? (typeof d.schema === "string" && d.schema ? `${d.schema}.${d.relation}` : d.relation) : "";
      found.push({ operation: op, table: typeof d.alias === "string" ? d.alias : relation, relation, rows, condition: typeof d.condition === "string" ? d.condition : "" });
    }
    for (const c of node.children ?? node.plans ?? []) walk(c);
  };
  if (root) walk(root);
  return found.sort((a, b) => (b.rows ?? -1) - (a.rows ?? -1));
}

/** Wait names that mean the time went to reading from disk. */
const DISK_WAIT = /DataFileRead|DataFileWrite|io\/file|PAGEIOLATCH|WRITELOG|IO:|BufFileRead/i;
/** Wait names that mean another session held a lock. */
const LOCK_WAIT = /Lock|LCK_M_|lock\/|transactionid|tuple/i;
const CPU_WAIT = /^(CPU|cpu|SOS_SCHEDULER_YIELD)$/;

// The server waiting on the application (idle in transaction, slow reads): not a database cause.
const CLIENT_WAIT = /Client|NETWORK|ASYNC_NETWORK_IO/i;

function describeWait(name: string): string {
  if (LOCK_WAIT.test(name)) return "waiting for a lock another session held: look at Blocking on the instance page";
  if (DISK_WAIT.test(name)) return "reading pages from disk instead of memory";
  if (CPU_WAIT.test(name)) return "running on CPU, so the work itself is heavy (rows read, sorts, joins)";
  if (CLIENT_WAIT.test(name)) return "waiting for the application, not the database: an open transaction left idle or results read slowly";
  return "waiting on this event";
}

const fmt = (v: number, digits = 1) => v.toLocaleString("en-GB", { maximumFractionDigits: digits });

/** Fewer waiting samples than this do not name a wait as the reason. */
const MIN_WAIT_SAMPLES = 3;

export function whySlow(data: ObsQueryDetail): WhySlowReason[] {
  const out: WhySlowReason[] = [];

  const latency = trendRatio(series(data.metrics, "mean_ms"));
  const calls = trendRatio(series(data.metrics, "calls_per_sec"));
  if (latency !== null && latency >= 1.5) {
    out.push({ kind: "regression", severity: "warn", title: `Average latency rose ${fmt(latency)}×`,
      detail: `The end of this range averages ${fmt(latency)}× the start.${calls !== null && calls >= 1.5 ? ` Calls also rose ${fmt(calls)}×, so load may be the cause.` : " Calls did not rise with it, so the query itself got slower."}` });
  }

  const plans = data.plans ?? [];
  if (plans.length > 1) {
    const [current, previous] = plans;
    const ratio = current.cost && previous.cost ? current.cost / previous.cost : null;
    if (ratio !== null && ratio >= 1.5) {
      out.push({ kind: "plan", severity: "warn", title: `Plan changed and costs ${fmt(ratio)}× more`,
        detail: `Plan ${current.signature} replaced ${previous.signature} (first seen ${new Date(current.first_seen).toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" })}). Compare them under Explain plan; a statistics refresh (ANALYZE) or a dropped index often explains it.` });
    }
  }

  const scans = planScans(data.plan).filter((s) => s.rows === null || s.rows >= 1000);
  if (scans.length) {
    const s = scans[0];
    const columns = filterColumns(s.condition);
    // An index goes on the table: the plan names it (newer agents), else the statement says which the alias stands for.
    const table = s.relation || (data.text ? tableOfAlias(data.text, s.table) : s.table);
    out.push({ kind: "scan", suggestion: table && columns.length ? `CREATE INDEX ON ${table} (${columns.join(", ")});` : undefined, severity: s.rows !== null && s.rows >= 100_000 ? "warn" : "info",
      title: `Full scan${table || s.table ? ` of ${table || s.table}` : ""}`,
      detail: `${s.operation}${s.rows !== null ? ` over about ${fmt(s.rows, 0)} rows` : ""}. ${s.condition ? ` It filters on ${s.condition.length > 120 ? `${s.condition.slice(0, 120)}…` : s.condition}.` : ""} An index on the filtered columns would let the database read only the matching rows${columns.length ? "; check first that the filter keeps few rows" : ""}.${scans.length > 1 ? ` ${scans.length - 1} more full scan${scans.length > 2 ? "s" : ""} in the plan.` : ""}` });
  }

  // Shares are of every sample, running ones included: 1 waiting sample of 12 read as
  // "100% of the time on Client:ClientRead". A few waiting samples say nothing.
  const totalWait = data.waits.reduce((sum, w) => sum + w.count, 0);
  // Waits in ms (the engine timed them) are shares of the time waited; waits as
  // samples (PostgreSQL only names the event) are shares of every sample.
  const timed = data.wait_unit === "ms";
  const sampled = timed ? totalWait : Math.max(totalWait, data.samples?.length ?? 0);
  const top = [...data.waits].sort((a, b) => b.count - a.count)[0];
  if (top && (timed || top.count >= MIN_WAIT_SAMPLES) && sampled > 0 && top.count / sampled >= 0.4) {
    const share = Math.round((100 * top.count) / sampled);
    out.push({ kind: "wait", severity: LOCK_WAIT.test(top.name) ? "warn" : "info", title: `${share}% of ${timed ? "wait time" : "samples"} waiting on ${CLIENT_WAIT.test(top.name) ? `the client (${top.name})` : top.name}`,
      detail: timed ? `Most of this query's recorded wait time was ${describeWait(top.name)}.` : `${top.count} of ${sampled} samples of this query were ${describeWait(top.name)}.` });
  }

  const busy = mean(series(data.metrics, "time_ms_per_sec").map((p) => p.v));
  const disk = mean(series(data.metrics, "block_read_ms_per_sec").map((p) => p.v));
  if (busy && disk !== null && disk / busy >= 0.3 && !out.some((r) => r.kind === "wait" && DISK_WAIT.test(top?.name ?? ""))) {
    out.push({ kind: "disk", severity: "info", title: `${Math.round((100 * disk) / busy)}% of its time reading disk`,
      detail: "The pages it needs are not in the buffer cache. A narrower index, or more memory for the cache, cuts this." });
  }

  const rows = mean(series(data.metrics, "rows_per_call").map((p) => p.v));
  if (rows !== null && rows >= 1000) {
    out.push({ kind: "rows", severity: "info", title: `Returns about ${fmt(rows, 0)} rows per call`,
      detail: "Large results cost time to build and send. Check whether the caller needs them all (pagination, LIMIT, fewer columns)." });
  }

  if (!out.some((r) => r.kind === "regression") && calls !== null && calls >= 2) {
    out.push({ kind: "volume", severity: "info", title: `Called ${fmt(calls)}× as often`,
      detail: "Its latency held but calls rose, so it takes more database time in total. Look at the callers under Run by (a loop issuing one query per item, or a lost cache)." });
  }

  const rank = { warn: 0, info: 1 } as const;
  return out.sort((a, b) => rank[a.severity] - rank[b.severity]);
}

/**
 * A statement without its sqlcommenter comment (`/*ddps='svc',…*\/ SELECT …` or
 * at the end), and the service the comment names. Every query of one service
 * started with the same comment, so the truncated rows read the same.
 */
export function splitSqlComment(text: string): { sql: string; service: string } {
  const comment = /^\s*\/\*([^*]*(?:\*(?!\/)[^*]*)*)\*\/\s*|\s*\/\*([^*]*(?:\*(?!\/)[^*]*)*)\*\/\s*;?\s*$/;
  const m = text.match(comment);
  if (!m) return { sql: text, service: "" };
  const body = m[1] ?? m[2] ?? "";
  const tag = (key: string) => body.match(new RegExp(`(?:^|,)\\s*${key}='([^']*)'`))?.[1] ?? "";
  if (!/='/.test(body)) return { sql: text, service: "" };
  const service = decodeURIComponent(tag("ddps") || tag("service") || tag("application") || "");
  return { sql: text.replace(comment, " ").trim(), service };
}
