import assert from "node:assert/strict";
import { busiestStatements, databaseFindings, kafkaState, queueFindings, rabbitState, sortKafka, sortRabbit } from "./observabilityIntegrations.ts";

const queue = { instance: "r", vhost: "/", queue: "orders", ready: 10, unacked: 0, consumers: 2, publish_per_sec: 1, deliver_per_sec: 1, redeliver_per_sec: 0, oldest_age_seconds: 3 };
assert.deepEqual(queueFindings({ rabbitmq: [queue], kafka: [] }), [], "a healthy queue says nothing");

const q = queueFindings({ rabbitmq: [{ ...queue, consumers: 0, ready: 1200, publish_per_sec: 12, oldest_age_seconds: 900 }, { ...queue, queue: "mail", redeliver_per_sec: 2 }],
  kafka: [{ instance: "k", group: "billing", topic: "payments", lag: 5400, members: 2, produce_per_sec: 30, consume_per_sec: 22 }, { instance: "k", group: "audit", topic: "log", lag: 10, members: 0, produce_per_sec: 1, consume_per_sec: 0 }] });
assert.equal(q[0].severity, "bad");
assert.ok(q.some((f) => f.title === "orders has no consumer" && /15 min/.test(f.evidence)));
assert.ok(q.some((f) => f.title === "mail redelivers messages"));
assert.ok(q.some((f) => f.title === "billing on payments is falling behind"));
assert.ok(q.some((f) => f.title === "audit on log: no member reads"));

const pg = { instance: "pg", namespace: "", up: true, connections: 10, max_connections: 100, tps: 1, cache_hit_pct: 99, locks: 0, deadlocks: 0, longest_tx_seconds: 1 };
const redis = { instance: "rd", namespace: "", up: true, ops_per_sec: 1, hit_pct: 95, memory_bytes: 1, max_memory_bytes: 10, clients: 1, evicted_per_sec: 0 };
assert.deepEqual(databaseFindings({ postgres: [pg], redis: [redis], pg_databases: [] }), []);
const d = databaseFindings({ postgres: [{ ...pg, connections: 96, cache_hit_pct: 80, deadlocks: 2, longest_tx_seconds: 1800 }, { ...pg, instance: "pg2", up: false }],
  redis: [{ ...redis, memory_bytes: 9.5, evicted_per_sec: 3, hit_pct: 50 }, { ...redis, instance: "store", memory_bytes: 9.5 }], pg_databases: [{ instance: "pg", name: "shop", size_bytes: 1, tps: 1, rollback_pct: 9 }] });
for (const t of ["pg2 is down", "pg: connections almost full", "pg: cache hit 80.0%", "pg: 2 deadlocks", "pg: a transaction open for 30 min", "shop: 9.0% of transactions roll back", "store: memory 95% of its limit", "rd evicts keys", "rd: hit ratio 50.0%"]) {
  assert.ok(d.some((f) => f.title === t), `finds: ${t}`);
}
assert.equal(d[d.length - 1].severity, "info", "worst first");
{
  const my = databaseFindings({ postgres: [], redis: [], pg_databases: [], mysql: [{ ...pg, instance: "shop-db", system: "mysql", tps: null, cache_hit_pct: 70, longest_tx_seconds: 900 }, { ...pg, instance: "my2", system: "mysql", up: false }] });
  assert.ok(my.some((f) => f.title === "my2 is down" && /MySQL/.test(f.evidence)), "a MySQL server down names MySQL");
  assert.ok(my.some((f) => f.title === "shop-db: cache hit 70.0%" && f.steps.some((x) => /innodb_buffer_pool_size/.test(x))), "MySQL's fix is the buffer pool");
  assert.ok(my.some((f) => f.title === "shop-db: a transaction open for 15 min" && f.steps.some((x) => /INNODB_TRX/.test(x))), "MySQL's long transaction points at INNODB_TRX");
}
{
  const ms = databaseFindings({ postgres: [], redis: [], pg_databases: [], mssql: [{ ...pg, instance: "erp", system: "mssql", deadlocks: 1, longest_tx_seconds: 900 }] });
  assert.ok(ms.some((f) => f.title === "erp: 1 deadlock" && /SQL Server cancelled/.test(f.evidence) && f.steps.some((x) => /system_health/.test(x))), "a SQL Server deadlock points at system_health");
  assert.ok(ms.some((f) => f.title === "erp: a transaction open for 15 min" && /transaction log/.test(f.evidence)), "SQL Server's long transaction is about the log");
}
console.log("Observability integrations test: PASS");

{
  const r = (queue: string, ready: number, consumers: number) => ({ instance: "r", vhost: "/", queue, ready, unacked: 0, consumers, publish_per_sec: 0, deliver_per_sec: 0, redeliver_per_sec: 0, oldest_age_seconds: 0 });
  assert.deepEqual(sortRabbit([r("calm", 5, 1), r("big", 5000, 2), r("orphan", 3, 0), r("busy", 200, 1)]).map((q) => q.queue), ["orphan", "big", "busy", "calm"], "no consumer first, then backlog");
  assert.equal(rabbitState(r("x", 0, 0)), "bad");
  const g = (group: string, lag: number, members: number) => ({ instance: "k", group, topic: "t", lag, members, produce_per_sec: 0, consume_per_sec: 0 });
  assert.deepEqual(sortKafka([g("a", 10, 1), g("b", 5000, 1), g("c", 1, 0)]).map((x) => x.group), ["c", "b", "a"]);
  assert.equal(kafkaState(g("x", 2000, 1)), "warn");
}

// Busy time is calls x mean, not the slowest or the most called; a statement without both numbers is left out.
const statement = (query_id: string, calls_per_sec: number | null, mean_ms: number | null) => ({ instance: "db", database: "app", query_id, text: query_id, calls_per_sec, mean_ms, time_share_pct: null, rows_per_call: null });
assert.deepEqual(busiestStatements([statement("slow", 0.1, 900), statement("often", 400, 1), statement("both", 60, 20), statement("unknown", 5, null)], 2).map((s) => [s.statement.query_id, s.work]), [["both", 1200], ["often", 400]]);

{ // a dead-letter queue has no reader by design
  const parked = queueFindings({ rabbitmq: [{ ...queue, queue: "orders.dlq", consumers: 0, ready: 12, publish_per_sec: 1 }], kafka: [] });
  assert.deepEqual(parked.map((f) => [f.severity, f.title]), [["info", "orders.dlq holds 12 parked messages"]]);
  assert.equal(queueFindings({ rabbitmq: [{ ...queue, queue: "deadline-mails", consumers: 0, ready: 12 }], kafka: [] })[0].severity, "bad");
}

{ // a cache that evicts at its limit and still answers most reads is doing its job
  const [f, ...rest] = databaseFindings({ postgres: [], redis: [{ ...redis, memory_bytes: 10, evicted_per_sec: 3, hit_pct: 94 }], pg_databases: [] });
  assert.deepEqual([f.severity, f.title, rest.length], ["info", "rd evicts keys", 0]);
  assert.equal(rabbitState({ ...queue, queue: "orders.dlq", consumers: 0 }), "ok");
}
