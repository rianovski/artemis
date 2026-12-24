// What a queue's or database's numbers mean. Deterministic rules, each
// naming its evidence, worst first, like the host and workload findings.

import type { ObsDatabases, ObsQueues, ObsStatement } from "../api/observability.ts";
import { queueOutlook } from "./queueOutlook.ts";

export interface IntegrationFinding { severity: "bad" | "warn" | "info"; title: string; evidence: string; steps: string[] }

const rank = { bad: 0, warn: 1, info: 2 };
const sorted = (out: IntegrationFinding[]) => out.sort((a, b) => rank[a.severity] - rank[b.severity]);
const n = (v: number) => Math.round(v).toLocaleString("en-GB");
const age = (s: number) => (s < 120 ? `${Math.round(s)} s` : s < 7200 ? `${Math.round(s / 60)} min` : `${(s / 3600).toFixed(1)} h`);

/** " A message sent now waits about 2 min, and 960 more pile up every minute." */
function waitText(waiting: number | null, inRate: number | null, outRate: number | null): string {
  const o = queueOutlook(waiting, inRate, outRate);
  return o?.wait && o.trend === "growing" ? ` A message sent now waits about ${age(o.wait)}, and ${n(o.perMinute)} more pile up every minute.` : "";
}

/** Queues that hold messages without a reader by design, as the server names them (health_queues.go). */
const PARKED = /(^|[._:/-])(dlq|dlx|dead|dead[._-]?letters?|errors?|failed|poison|parking([._-]?lot)?|parked|retry|retries|delay|delayed|wait)([._:/-]|\d|$)/i;
export const isParked = (queue: string) => PARKED.test(queue);

/** Queues nobody reads, backlogs growing, redeliveries, Kafka groups falling behind. */
export function queueFindings(q: Pick<ObsQueues, "rabbitmq" | "kafka">): IntegrationFinding[] {
  const out: IntegrationFinding[] = [];
  for (const r of q.rabbitmq) {
    const name = `${r.queue}${r.vhost && r.vhost !== "/" ? ` (${r.vhost})` : ""}`;
    if (r.consumers === 0 && isParked(r.queue)) {
      if (r.ready) out.push({ severity: "info", title: `${name} holds ${n(r.ready)} parked message${r.ready === 1 ? "" : "s"}`,
        evidence: "A dead-letter, retry or delay queue has no reader by design. In a dead-letter queue each message is one that failed.",
        steps: ["Read one message to see why it failed.", "Fix the cause, then move the messages back to their queue or drop them."] });
      continue;
    }
    if (r.consumers === 0 && ((r.ready ?? 0) > 0 || (r.publish_per_sec ?? 0) > 0)) out.push({ severity: "bad", title: `${name} has no consumer`,
      evidence: `${n(r.ready ?? 0)} messages wait${r.oldest_age_seconds ? `, the oldest for ${age(r.oldest_age_seconds)}` : ""}, and nothing reads them${r.publish_per_sec ? ` while ${r.publish_per_sec.toFixed(1)}/s keep arriving` : ""}.`,
      steps: ["Check that the consuming service is running: its pods, restarts and logs.", "Look for connection or authentication errors to RabbitMQ in its logs.", "If the queue is obsolete, stop publishing to it or delete it."] });
    else if ((r.publish_per_sec ?? 0) > (r.deliver_per_sec ?? 0) * 1.2 && (r.ready ?? 0) > 1000) out.push({ severity: "warn", title: `${name} is falling behind`,
      evidence: `${(r.publish_per_sec ?? 0).toFixed(1)}/s arrive and ${(r.deliver_per_sec ?? 0).toFixed(1)}/s are delivered: ${n(r.ready ?? 0)} wait and the backlog grows.${waitText(r.ready, r.publish_per_sec, r.deliver_per_sec)}`,
      steps: ["Add consumers or raise their prefetch.", "Check whether each message got slower to process: the consumer's traces and its database."] });
    else if (r.oldest_age_seconds !== null && r.oldest_age_seconds > 600) out.push({ severity: "warn", title: `${name}: oldest message ${age(r.oldest_age_seconds)} old`,
      evidence: "Messages wait longer than ten minutes before anyone takes them.", steps: ["Check the consumer's throughput and errors."] });
    if ((r.redeliver_per_sec ?? 0) > 0.1) out.push({ severity: "warn", title: `${name} redelivers messages`,
      evidence: `${(r.redeliver_per_sec ?? 0).toFixed(2)} messages/s come back: consumers reject them or die before acknowledging.`,
      steps: ["Look in the consumer's logs for the error that makes it fail on these messages.", "Send repeatedly failing messages to a dead-letter queue instead of retrying forever."] });
  }
  for (const g of q.kafka) {
    const name = `${g.group} on ${g.topic}`;
    if (g.members === 0 && (g.lag ?? 0) > 0) out.push({ severity: "bad", title: `${name}: no member reads`,
      evidence: `The consumer group has no running member and ${n(g.lag ?? 0)} messages are unread.`,
      steps: ["Check that the consuming service runs and can reach Kafka.", "Look for rebalancing or authentication errors in its logs."] });
    else if ((g.lag ?? 0) > 1000 && (g.produce_per_sec ?? 0) > (g.consume_per_sec ?? 0) * 1.1) out.push({ severity: "warn", title: `${name} is falling behind`,
      evidence: `${n(g.lag ?? 0)} messages behind; ${(g.produce_per_sec ?? 0).toFixed(1)}/s produced against ${(g.consume_per_sec ?? 0).toFixed(1)}/s consumed, so the lag grows.${waitText(g.lag, g.produce_per_sec, g.consume_per_sec)}`,
      steps: ["Add members, up to the topic's partition count.", "Check how long each message takes in the consumer's traces."] });
  }
  return sorted(out);
}

/** Databases down, connection pools full, cache misses, deadlocks, long transactions, Redis near its memory. */
export function databaseFindings(d: Pick<ObsDatabases, "postgres" | "redis" | "pg_databases" | "mysql" | "mssql">): IntegrationFinding[] {
  const out: IntegrationFinding[] = [];
  for (const p of [...d.postgres, ...(d.mysql ?? []), ...(d.mssql ?? [])]) {
    const mysql = p.system === "mysql";
    const mssql = p.system === "mssql";
    const product = mysql ? "MySQL" : mssql ? "SQL Server" : "PostgreSQL";
    if (!p.up) { out.push({ severity: "bad", title: `${p.instance} is down`, evidence: `The agent cannot reach this ${product} server.`, steps: ["Check the server's pod or managed instance status.", "Check that the monitoring user's password and network access still work."] }); continue; }
    if (p.connections !== null && p.max_connections && p.connections / p.max_connections >= 0.8) out.push({ severity: p.connections / p.max_connections >= 0.95 ? "bad" : "warn", title: `${p.instance}: connections almost full`,
      evidence: `${p.connections} of ${p.max_connections} connections are in use: new ones are refused when they run out.`,
      steps: mysql ? ["Lower each service's pool size, or put ProxySQL in front.", "Look for sleeping connections that hold a transaction, a leak in one service."]
        : mssql ? ["Lower each service's pool size (Max Pool Size in the connection string).", "Look for sleeping sessions that hold a transaction, a leak in one service."]
        : ["Put a pooler (PgBouncer) in front, or lower each service's pool size.", "Look for connections idle in transaction, a leak in one service."] });
    if (p.cache_hit_pct !== null && p.cache_hit_pct < 90) out.push({ severity: "warn", title: `${p.instance}: cache hit ${p.cache_hit_pct.toFixed(1)}%`,
      evidence: "Below 90% many reads go to disk, which makes queries slower.", steps: ["Find the heaviest queries for missing indexes.", mysql ? "Raise innodb_buffer_pool_size or the server's memory." : mssql ? "Raise max server memory or the server's memory." : "Raise shared_buffers or the server's memory."] });
    if (p.deadlocks) out.push({ severity: "bad", title: `${p.instance}: ${p.deadlocks} deadlock${p.deadlocks > 1 ? "s" : ""}`,
      evidence: `Two transactions waited on each other and ${product} cancelled one; the application saw an error.`,
      steps: [mssql ? "Find the deadlock graph in the system_health Extended Events session." : "Find the statements in the server log (deadlock detected).", "Take locks in the same order in every code path."] });
    if (p.longest_tx_seconds !== null && p.longest_tx_seconds > 300) out.push({ severity: "warn", title: `${p.instance}: a transaction open for ${age(p.longest_tx_seconds)}`,
      evidence: mssql ? "A long transaction holds locks and keeps the transaction log from truncating, so other writes wait and the log grows."
        : mysql ? "A long transaction holds row locks and keeps old row versions (undo), so other writes wait and the history list grows."
        : "A long transaction holds locks and stops VACUUM from cleaning up, so tables bloat.",
      steps: mssql ? ["Find it in sys.dm_tran_active_transactions (DBCC OPENTRAN) and the service that opened it.", "Commit sooner; check for sessions left sleeping with an open transaction."]
        : mysql ? ["Find it in information_schema.INNODB_TRX and the service that opened it.", "Commit sooner; lower wait_timeout for idle sessions."]
        : ["Find it in pg_stat_activity and the service that opened it.", "Set idle_in_transaction_session_timeout."] });
  }
  for (const db of d.pg_databases) if (db.rollback_pct !== null && db.rollback_pct > 5) out.push({ severity: "warn", title: `${db.name}: ${db.rollback_pct.toFixed(1)}% of transactions roll back`,
    evidence: "Many transactions end in an error; the application retries or fails.", steps: ["Look for database errors in the services' logs and traces."] });
  for (const r of d.redis) {
    if (!r.up) { out.push({ severity: "bad", title: `${r.instance} is down`, evidence: "The exporter cannot reach this Redis.", steps: ["Check the Redis pod or managed instance."] }); continue; }
    if (!((r.evicted_per_sec ?? 0) > 0) && r.memory_bytes !== null && r.max_memory_bytes && r.memory_bytes / r.max_memory_bytes >= 0.9) out.push({ severity: "warn", title: `${r.instance}: memory ${Math.round((100 * r.memory_bytes) / r.max_memory_bytes)}% of its limit`,
      evidence: "At the limit Redis evicts keys or refuses writes, depending on its policy.", steps: ["Set expiries on keys that do not need to live forever.", "Raise maxmemory."] });
    if ((r.evicted_per_sec ?? 0) > 0) out.push({ severity: r.hit_pct !== null && r.hit_pct >= 80 ? "info" : "warn", title: `${r.instance} evicts keys`,
      evidence: `${(r.evicted_per_sec ?? 0).toFixed(2)} keys/s are removed for memory${r.hit_pct !== null && r.hit_pct >= 80 ? `, and ${r.hit_pct.toFixed(0)}% of reads still hit: normal for a cache at its limit.` : ": cached data is lost before it expires."}`, steps: ["Raise maxmemory or keep less in Redis."] });
    if (r.hit_pct !== null && r.hit_pct < 80) out.push({ severity: "info", title: `${r.instance}: hit ratio ${r.hit_pct.toFixed(1)}%`,
      evidence: "Most reads miss, so the cache saves little work.", steps: ["Check key names and expiries: a cache that misses often may cache the wrong thing."] });
  }
  return sorted(out);
}

/** A queue's or consumer group's state: nobody reading is worst, then a big or growing backlog. */
export function rabbitState(r: ObsQueues["rabbitmq"][number]): "bad" | "warn" | "ok" {
  if (isParked(r.queue)) return "ok";
  return r.consumers === 0 ? "bad" : (r.ready ?? 0) > 1000 || (r.redeliver_per_sec ?? 0) > 0.1 || (r.oldest_age_seconds ?? 0) > 600 ? "warn" : "ok";
}
export function kafkaState(g: ObsQueues["kafka"][number]): "bad" | "warn" | "ok" {
  return g.members === 0 ? "bad" : (g.lag ?? 0) > 1000 ? "warn" : "ok";
}
const STATE_RANK = { bad: 0, warn: 1, ok: 2 } as const;

/** Worst first, then the biggest backlog, so what needs a look is at the top. */
export function sortRabbit(list: ObsQueues["rabbitmq"]): ObsQueues["rabbitmq"] {
  return [...list].sort((a, b) => STATE_RANK[rabbitState(a)] - STATE_RANK[rabbitState(b)] || (b.ready ?? 0) - (a.ready ?? 0) || a.queue.localeCompare(b.queue));
}
export function sortKafka(list: ObsQueues["kafka"]): ObsQueues["kafka"] {
  return [...list].sort((a, b) => STATE_RANK[kafkaState(a)] - STATE_RANK[kafkaState(b)] || (b.lag ?? 0) - (a.lag ?? 0) || a.group.localeCompare(b.group) || a.topic.localeCompare(b.topic));
}

/** The statements that take the most database time: calls per second × average ms, most first; those without both numbers are left out. */
export function busiestStatements(statements: ObsStatement[], limit: number): Array<{ statement: ObsStatement; work: number }> {
  return statements
    .map((statement) => ({ statement, work: (statement.calls_per_sec ?? 0) * (statement.mean_ms ?? 0) }))
    .filter((s) => s.work > 0)
    .sort((a, b) => b.work - a.work)
    .slice(0, limit);
}
