import type { ObsMetricQuery, ObsWidget } from "../api/observability.ts";

// Phase 11.6: Datadog's out-of-the-box integration dashboards. A preset is
// offered only when the workspace sends its metrics; it opens read-only and
// is edited by duplicating it into the workspace's own dashboards.

export interface DashboardPreset { key: string; name: string; requires: string; widgets: ObsWidget[] }

const q = (metric: string, fn: ObsMetricQuery["function"], groupBy: string[] = [], aggregation: ObsMetricQuery["aggregation"] = "sum"): ObsMetricQuery =>
  ({ metric, aggregation, function: fn, group_by: groupBy, filters: [] });
const line = (title: string, query: ObsMetricQuery, x: number, y: number, w = 6, h = 3): ObsWidget => ({ title, type: "line", query, x, y, w, h });
const stat = (title: string, query: ObsMetricQuery, x: number): ObsWidget => ({ title, type: "stat", query, x, y: 0, w: 3, h: 2 });

export const DASHBOARD_PRESETS: DashboardPreset[] = [
  { key: "kubernetes", name: "Kubernetes overview", requires: "container_cpu_usage_seconds_total", widgets: [
    stat("Container restarts", q("kube_pod_container_status_restarts_total", "none"), 0),
    stat("Total CPU (cores)", q("container_cpu_usage_seconds_total", "rate"), 3),
    line("CPU per namespace (core)", q("container_cpu_usage_seconds_total", "rate", ["namespace"]), 0, 2),
    line("Memory per namespace", q("container_memory_working_set_bytes", "none", ["namespace"]), 6, 2),
    line("Restart per namespace", q("kube_pod_container_status_restarts_total", "none", ["namespace"]), 0, 5, 12)] },
  { key: "postgresql", name: "PostgreSQL overview", requires: "pg_stat_database_xact_commit", widgets: [
    stat("Connections", q("pg_stat_database_numbackends", "none"), 0),
    stat("Deadlock", q("pg_stat_database_deadlocks", "none"), 3),
    line("Commits per second per database", q("pg_stat_database_xact_commit", "rate", ["datname"]), 0, 2),
    line("Database size", q("pg_database_size_bytes", "none", ["datname"]), 6, 2),
    line("Lock per mode", q("pg_locks_count", "none", ["mode"]), 0, 5, 12)] },
  { key: "redis", name: "Redis overview", requires: "redis_commands_processed_total", widgets: [
    stat("Connected clients", q("redis_connected_clients", "none"), 0),
    stat("Memory used", q("redis_memory_used_bytes", "none"), 3),
    line("Commands per second", q("redis_commands_processed_total", "rate"), 0, 2),
    line("Keyspace hits per second", q("redis_keyspace_hits_total", "rate"), 6, 2),
    line("Keyspace misses per second", q("redis_keyspace_misses_total", "rate"), 0, 5, 12)] },
  { key: "rabbitmq", name: "RabbitMQ overview", requires: "rabbitmq_queue_messages_ready", widgets: [
    stat("Ready messages", q("rabbitmq_queue_messages_ready", "none"), 0),
    stat("Consumer", q("rabbitmq_queue_consumers", "none"), 3),
    line("Ready messages per queue", q("rabbitmq_queue_messages_ready", "none", ["queue"]), 0, 2),
    line("Unacked messages per queue", q("rabbitmq_queue_messages_unacked", "none", ["queue"]), 6, 2)] },
  { key: "kafka", name: "Kafka overview", requires: "kafka_consumergroup_lag", widgets: [
    stat("Total lag", q("kafka_consumergroup_lag", "none"), 0),
    stat("Consumer group members", q("kafka_consumergroup_members", "none"), 3),
    line("Lag per consumer group", q("kafka_consumergroup_lag", "none", ["consumergroup"]), 0, 2),
    line("Offset per topic (messages/s)", q("kafka_topic_partition_current_offset", "rate", ["topic"]), 6, 2)] },
];

/** The presets whose metrics the workspace sends. */
export const availablePresets = (metrics: ReadonlySet<string>) => DASHBOARD_PRESETS.filter((p) => metrics.has(p.requires));
