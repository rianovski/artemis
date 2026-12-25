// What the Query Metrics page draws above its table: a short name for each
// statement, a scale for calls against time per call, and one line on why the
// busiest query is expensive.

import type { ObsQueryMetric } from "../api/observability.ts";
import { splitSqlComment, trendRatio } from "./dbmWhySlow.ts";

const bare = (name: string) => (name.split(".").pop() ?? name).replace(/["`[\]]/g, "");

/** "UPDATE orders": the verb and the main table, or the first words of anything else. */
export function queryName(text: string, id: string): string {
  const sql = splitSqlComment(text || "").sql.replace(/\s+/g, " ").trim();
  if (!sql) return `query #${id}`;
  const verb = /^(select|insert|update|delete|merge|with)\b/i.exec(sql)?.[1].toUpperCase();
  const table = verb && (verb === "UPDATE" ? /^update\s+(?:only\s+)?([\w."`[\]]+)/i : verb === "INSERT" || verb === "MERGE" ? /\binto\s+([\w."`[\]]+)/i : /\bfrom\s+(?:only\s+)?([\w."`[\]]+)/i).exec(sql)?.[1];
  if (verb && table) return `${verb === "WITH" ? "SELECT" : verb} ${bare(table)}`;
  return sql.length > 32 ? `${sql.slice(0, 31)}…` : sql;
}

export const queryKey = (q: ObsQueryMetric) => `${q.instance}/${q.database}/${q.query_id}`;

/** Names by queryKey; two statements that would share one also carry their id. */
export function queryNames(queries: ObsQueryMetric[]): Map<string, string> {
  const seen = new Map<string, number>();
  for (const q of queries) { const n = queryName(q.text, q.query_id); seen.set(n, (seen.get(n) ?? 0) + 1); }
  const out = new Map<string, string>(), used = new Set<string>();
  for (const q of queries) {
    const name = queryName(q.text, q.query_id);
    let own = seen.get(name) === 1 ? name : `${name} #${q.query_id.slice(-5)}`;
    // One statement in two databases has one id: it takes the database's name too.
    if (used.has(own)) own = `${own} (${q.database}, ${q.instance})`;
    used.add(own);
    out.set(queryKey(q), own);
  }
  return out;
}

export interface LogScale { at: (value: number) => number; ticks: number[]; low: number; high: number }

/** A log scale around the values with some room, and 1-2-5 ticks when they are close together. */
export function logScale(values: number[]): LogScale {
  const some = values.filter((v) => v > 0 && Number.isFinite(v));
  const low = Math.min(...some, some.length ? Infinity : 1) / 1.8, high = Math.max(...some, some.length ? 0 : 1) * 1.8;
  const a = Math.log10(low), b = Math.log10(high);
  const ticks: number[] = [];
  for (let e = Math.floor(a); e <= Math.ceil(b); e++) for (const k of b - a < 2 ? [1, 2, 5] : [1]) {
    const t = Number((k * 10 ** e).toPrecision(3));
    if (t >= low && t <= high) ticks.push(t);
  }
  return { at: (v) => Math.min(1, Math.max(0, (Math.log10(Math.max(v, low)) - a) / (b - a))), ticks, low, high };
}

export interface LoadReason { query: ObsQueryMetric; kind: "often" | "slow" | "both" }

/**
 * Why a query is expensive: called far more than the others, slower than the
 * others, or both. It is compared with the middle query of the list.
 */
export function loadReason(q: ObsQueryMetric, all: ObsQueryMetric[]): LoadReason | null {
  const middle = (pick: (x: ObsQueryMetric) => number | null) => {
    const v = all.map(pick).filter((x): x is number => x !== null && x > 0).sort((a, b) => a - b);
    return v.length ? v[Math.floor((v.length - 1) / 2)] : null;
  };
  const calls = middle((x) => x.calls_per_sec), mean = middle((x) => x.mean_ms);
  if (all.length < 3 || !calls || !mean || !q.calls_per_sec || !q.mean_ms) return null;
  const often = q.calls_per_sec / calls, slow = q.mean_ms / mean;
  if (often >= 2 && slow >= 2) return { query: q, kind: "both" };
  if (often < 1.2 && slow < 1.2) return null;
  return { query: q, kind: often > slow ? "often" : "slow" };
}

/** The query whose growth added the most time over the range: at least 1.5×, and a real share of the load. */
export function grewMost(queries: ObsQueryMetric[]): { query: ObsQueryMetric; ratio: number } | null {
  const total = queries.reduce((sum, q) => sum + (q.time_ms_per_sec ?? 0), 0);
  let best: { query: ObsQueryMetric; ratio: number; added: number } | null = null;
  for (const q of queries) {
    const ratio = trendRatio(q.trend), time = q.time_ms_per_sec ?? 0;
    if (ratio === null || ratio < 1.5 || time < total * 0.05) continue;
    const added = time * (1 - 1 / ratio);
    if (!best || added > best.added) best = { query: q, ratio, added };
  }
  return best && { query: best.query, ratio: best.ratio };
}
