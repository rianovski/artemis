package artemis

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"math"
	"sort"
	"strings"
	"time"
)

// Monitors: fixed templates with a threshold, evaluated every minute by
// MonitorRunner. Callers choose a template, never PromQL, because the query
// route reads as admin and these queries are what keeps a workspace to itself.
// Status changes go to the notification outbox (notify.go), which sends
// nothing while its switch or the server-side lock is off.

// Monitor statuses, worst last.
const (
	MonitorOK       = "ok"
	MonitorNoData   = "no_data"
	MonitorWarn     = "warn"
	MonitorCritical = "critical"
)

const (
	monitorWindow     = 5 * time.Minute
	monitorMaxGroups  = 200
	noDataMinFor      = 5 * time.Minute
	stateForgetAfter  = 24 * time.Hour
	eventsKeptFor     = 90 * 24 * time.Hour
	monitorPatternMax = 200
)

// MonitorTemplate is one kind of monitor, with thresholds to start from.
type MonitorTemplate struct {
	Key             string   `json:"key"`
	Label           string   `json:"label"`
	Unit            string   `json:"unit"`
	GroupedBy       string   `json:"grouped_by"`
	Service         bool     `json:"service"`
	Pattern         bool     `json:"pattern"`
	DefaultWarn     *float64 `json:"default_warn,omitempty"`
	DefaultCritical float64  `json:"default_critical"`
	DefaultFor      int      `json:"default_for_minutes"`

	groupLabels []string
	// noData: a group that disappears is itself a problem (a host), not a
	// quiet moment (a service without traffic).
	noData bool
	logs   bool
	expr   func(w Workspace, m Monitor) string
	// eval reads a template that PromQL cannot express (it judges deployments in
	// Go). Exactly one of expr and eval is set.
	eval func(ctx context.Context, s *Service, w Workspace, m Monitor) ([]Sample, error)
}

func floatPtr(v float64) *float64 { return &v }

func monitorServiceFilter(m Monitor) []string {
	if m.Service == "" {
		return nil
	}
	return []string{serviceLabel(m.Service)}
}

// MonitorTemplates lists every template, in the order the page offers them.
var MonitorTemplates = []MonitorTemplate{
	{Key: "service_error_rate", Label: "Service error rate", Unit: "percent", GroupedBy: "service", Service: true,
		DefaultWarn: floatPtr(5), DefaultCritical: 10, DefaultFor: 5, groupLabels: []string{"service_name"},
		expr: func(w Workspace, m Monitor) string {
			return errorPercent(w, "service_name", monitorWindow, withMatchers(monitorServiceFilter(m), errorExclusions())...)
		}},
	{Key: "service_latency_p95", Label: "Service latency p95", Unit: "ms", GroupedBy: "service", Service: true,
		DefaultWarn: floatPtr(1000), DefaultCritical: 3000, DefaultFor: 5, groupLabels: []string{"service_name"},
		expr: func(w Workspace, m Monitor) string {
			return "1000 * " + latencyQuantile(w, 0.95, "service_name", monitorWindow, withMatchers(monitorServiceFilter(m), latencyExclusions())...)
		}},
	{Key: "endpoint_error_rate", Label: "Endpoint error rate", Unit: "percent", GroupedBy: "endpoint", Service: true,
		DefaultWarn: floatPtr(5), DefaultCritical: 20, DefaultFor: 5, groupLabels: []string{"service_name", "span_name"},
		expr: endpointErrorRate},
	{Key: "http_5xx_new", Label: "Endpoint failing for the first time in 24 hours", Unit: "errors", GroupedBy: "endpoint", Service: true,
		DefaultWarn: floatPtr(1), DefaultCritical: 50, DefaultFor: 0, groupLabels: []string{"service_name", "span_name"},
		expr: newFailingEndpoint},
	{Key: "service_apdex", Label: "Apdex shortfall (100 less 100 x Apdex)", Unit: "points", GroupedBy: "service", Service: true,
		DefaultWarn: floatPtr(15), DefaultCritical: 30, DefaultFor: 5, groupLabels: []string{"service_name"},
		expr: apdexShortfall},
	{Key: "dependency_failing", Label: "Dependency calls failing", Unit: "percent", GroupedBy: "service", Service: true,
		DefaultWarn: floatPtr(5), DefaultCritical: 20, DefaultFor: 5, groupLabels: []string{"client"},
		expr: dependencyFailing},
	{Key: "faulty_deployment", Label: "Deployment that got worse", Unit: "deployments", GroupedBy: "service", Service: true,
		DefaultCritical: 1, DefaultFor: 0, groupLabels: []string{"service_name"},
		eval: faultyDeployments},
	{Key: "slo_burn", Label: "Error budget burn rate", Unit: "times", GroupedBy: "service",
		DefaultWarn: floatPtr(6), DefaultCritical: 14.4, DefaultFor: 5, groupLabels: []string{"service_name"},
		expr: func(w Workspace, _ Monitor) string {
			return fmt.Sprintf("%s / %g", sloRatio(w, "unified_slo:errors:ratio_rate1h"), 1-availabilityTarget)
		}},
	{Key: "host_cpu", Label: "Host CPU", Unit: "percent", GroupedBy: "host",
		DefaultWarn: floatPtr(80), DefaultCritical: 95, DefaultFor: 10, groupLabels: []string{"node"}, noData: true,
		expr: func(w Workspace, _ Monitor) string {
			return onHosts(w, fmt.Sprintf("clamp(100 * (1 - avg by (cluster, node) (%s)), 0, 100) or clamp(100 * (1 - avg by (cluster, node) (%s)), 0, 100)",
				rateExpr("node_cpu_seconds_total", nodeSelector(w, `mode="idle"`), monitorWindow),
				rateExpr("windows_cpu_time_total", nodeSelector(w, `mode="idle"`), monitorWindow)))
		}},
	{Key: "host_memory", Label: "Host memory", Unit: "percent", GroupedBy: "host",
		DefaultWarn: floatPtr(85), DefaultCritical: 95, DefaultFor: 10, groupLabels: []string{"node"}, noData: true,
		expr: func(w Workspace, _ Monitor) string {
			by := "cluster, node"
			return onHosts(w, fmt.Sprintf("100 * (1 - sum by (%s) (node_memory_MemAvailable_bytes%s) / sum by (%s) (node_memory_MemTotal_bytes%s))"+
				" or 100 * (1 - sum by (%s) (windows_memory_available_bytes%s) / sum by (%s) (windows_cs_physical_memory_bytes%s))",
				by, nodeSelector(w), by, nodeSelector(w), by, nodeSelector(w), by, nodeSelector(w)))
		}},
	{Key: "host_disk", Label: "Host disk", Unit: "percent", GroupedBy: "host",
		DefaultWarn: floatPtr(80), DefaultCritical: 90, DefaultFor: 15, groupLabels: []string{"node"}, noData: true,
		expr: func(w Workspace, _ Monitor) string {
			fs := nodeSelector(w, hostFilesystems)
			win := nodeSelector(w, `volume!~"HarddiskVolume.*"`)
			return onHosts(w, fmt.Sprintf("max by (cluster, node) (100 * (1 - node_filesystem_avail_bytes%s / node_filesystem_size_bytes%s))"+
				" or max by (cluster, node) (100 * (1 - windows_logical_disk_free_bytes%s / windows_logical_disk_size_bytes%s))", fs, fs, win, win))
		}},
	{Key: "host_disk_forecast", Label: "Host disk, as full as it will be in 24 hours", Unit: "percent", GroupedBy: "host",
		DefaultWarn: floatPtr(95), DefaultCritical: 100, DefaultFor: 30, groupLabels: []string{"node"},
		expr: func(w Workspace, _ Monitor) string { return onHosts(w, hostDiskForecast(w)) }},
	{Key: "host_memory_pressure", Label: "Host waiting for memory", Unit: "percent", GroupedBy: "host",
		DefaultWarn: floatPtr(10), DefaultCritical: 25, DefaultFor: 10, groupLabels: []string{"node"},
		expr: func(w Workspace, _ Monitor) string {
			return onHosts(w, fmt.Sprintf("100 * max by (cluster, node) (%s)", rateExpr("node_pressure_memory_waiting_seconds_total", nodeSelector(w), monitorWindow)))
		}},
	{Key: "host_io_pressure", Label: "Host waiting for disk I/O", Unit: "percent", GroupedBy: "host",
		DefaultWarn: floatPtr(20), DefaultCritical: 50, DefaultFor: 10, groupLabels: []string{"node"},
		expr: func(w Workspace, _ Monitor) string {
			return onHosts(w, fmt.Sprintf("100 * max by (cluster, node) (%s)", rateExpr("node_pressure_io_waiting_seconds_total", nodeSelector(w), monitorWindow)))
		}},
	{Key: "host_conntrack", Label: "Host connection tracking table", Unit: "percent", GroupedBy: "host",
		DefaultWarn: floatPtr(75), DefaultCritical: 90, DefaultFor: 5, groupLabels: []string{"node"},
		expr: func(w Workspace, _ Monitor) string {
			by := "cluster, node"
			return onHosts(w, fmt.Sprintf("100 * max by (%s) (node_nf_conntrack_entries%s) / max by (%s) (node_nf_conntrack_entries_limit%s)", by, nodeSelector(w), by, nodeSelector(w)))
		}},
	{Key: "host_silent", Label: "Host stopped reporting", Unit: "minutes", GroupedBy: "host",
		DefaultWarn: floatPtr(5), DefaultCritical: 10, DefaultFor: 0, groupLabels: []string{"node"}, noData: true,
		expr: func(w Workspace, _ Monitor) string {
			return onHosts(w, fmt.Sprintf("(time() - max by (cluster, node) (max_over_time(timestamp(node_boot_time_seconds%s or windows_system_system_up_time%s)[1h:1m]))) / 60", nodeSelector(w), nodeSelector(w)))
		}},
	// Windows Servers and IIS (phase 18): windows_exporter's names, from the Artemis Sensor.
	{Key: "iis_app_pool_stopped", Label: "IIS application pool not running", Unit: "pools", GroupedBy: "app pool",
		DefaultCritical: 1, DefaultFor: 2, groupLabels: []string{"node", "app"},
		expr: func(w Workspace, _ Monitor) string {
			return onHosts(w, fmt.Sprintf("max by (cluster, node, app) (windows_iis_current_application_pool_state%s == bool 0)", nodeSelector(w, `state="Running"`)))
		}},
	{Key: "iis_worker_failures", Label: "IIS worker processes failing, per 15 minutes", Unit: "count", GroupedBy: "app pool",
		DefaultWarn: floatPtr(1), DefaultCritical: 3, DefaultFor: 0, groupLabels: []string{"node", "app"},
		expr: func(w Workspace, _ Monitor) string {
			sel := nodeSelector(w)
			return onHosts(w, fmt.Sprintf("sum by (cluster, node, app) (increase(windows_iis_total_worker_process_failures%s[15m]) + increase(windows_iis_total_worker_process_startup_failures%s[15m]) + increase(windows_iis_total_worker_process_ping_failures%s[15m]))", sel, sel, sel))
		}},
	{Key: "windows_service_stopped", Label: "Windows service not running", Unit: "services", GroupedBy: "windows service",
		DefaultCritical: 1, DefaultFor: 2, groupLabels: []string{"node", "name"},
		expr: func(w Workspace, _ Monitor) string {
			return onHosts(w, fmt.Sprintf("max by (cluster, node, name) (windows_service_state%s == bool 0)", nodeSelector(w, `state="running"`)))
		}},
	{Key: "agent_silent", Label: "Agent stopped reporting", Unit: "minutes", GroupedBy: "host",
		DefaultWarn: floatPtr(5), DefaultCritical: 10, DefaultFor: 0, groupLabels: []string{"node"}, noData: true,
		expr: func(w Workspace, _ Monitor) string {
			return onHosts(w, fmt.Sprintf("(time() - max by (cluster, node) (max_over_time(timestamp(artemis_sensor_memory_rss_bytes%s)[1h:1m]))) / 60", nodeSelector(w)))
		}},
	{Key: "agent_export_failing", Label: "Agent failing to send metrics, per 15 minutes", Unit: "count", GroupedBy: "host",
		DefaultCritical: 3, DefaultFor: 0, groupLabels: []string{"node"},
		expr: func(w Workspace, _ Monitor) string {
			return onHosts(w, fmt.Sprintf("sum by (cluster, node) (increase(artemis_sensor_export_batches_total%s[15m]))", nodeSelector(w, `result!="sent"`)))
		}},
	{Key: "agent_logs_dropped", Label: "Agent dropping log lines, per 15 minutes", Unit: "count", GroupedBy: "host",
		DefaultCritical: 1, DefaultFor: 0, groupLabels: []string{"node"},
		expr: func(w Workspace, _ Monitor) string {
			return onHosts(w, fmt.Sprintf("sum by (cluster, node) (increase(artemis_sensor_log_lines_total%s[15m]))", nodeSelector(w, `result="dropped"`)))
		}},
	{Key: "agent_memory_limit", Label: "Agent memory against its limit", Unit: "percent", GroupedBy: "host",
		DefaultWarn: floatPtr(80), DefaultCritical: 95, DefaultFor: 10, groupLabels: []string{"node"},
		expr: func(w Workspace, _ Monitor) string {
			return onHosts(w, fmt.Sprintf("100 * max by (cluster, node) (container_memory_working_set_bytes%s) / max by (cluster, node) (artemis_sensor_memory_limit_bytes%s)",
				nodeSelector(w, `namespace="artemis"`, `container="artemis-sensor"`), nodeSelector(w)))
		}},
	// The hub's series name no project, so these answer only for the
	// workspace the hub's own pods run in.
	{Key: "hub_data_dropped", Label: "Hub dropping traces or logs, per 15 minutes", Unit: "percent", GroupedBy: "signal",
		DefaultWarn: floatPtr(1), DefaultCritical: 5, DefaultFor: 15, groupLabels: []string{"signal"},
		expr: func(w Workspace, _ Monitor) string { return "(" + HubDroppedExpr("15m") + ") and on () " + hubGate(w) }},
	{Key: "hub_memory_limit", Label: "Hub component memory against its limit", Unit: "percent", GroupedBy: "pod",
		DefaultWarn: floatPtr(85), DefaultCritical: 95, DefaultFor: 10, groupLabels: []string{"pod"},
		expr: func(w Workspace, _ Monitor) string {
			sel := "cluster=" + quote(w.Cluster) + `,namespace="` + hubNamespace + `"`
			return fmt.Sprintf(`(100 * max by (pod) (container_memory_working_set_bytes{%s,container!=""}) / sum by (pod) (kube_pod_container_resource_limits{%s,resource="memory"})) and on () %s`, sel, sel, hubGate(w))
		}},
	{Key: "pvc_full", Label: "Persistent volume used", Unit: "percent", GroupedBy: "pvc",
		DefaultWarn: floatPtr(80), DefaultCritical: 90, DefaultFor: 15, groupLabels: []string{"namespace", "persistentvolumeclaim"},
		expr: func(w Workspace, _ Monitor) string {
			by, sel := "cluster, namespace, persistentvolumeclaim", "{cluster="+quote(w.Cluster)+"}"
			return inNamespaces(w, fmt.Sprintf("100 * max by (%s) (kubelet_volume_stats_used_bytes%s) / max by (%s) (kubelet_volume_stats_capacity_bytes%s)", by, sel, by, sel))
		}},
	{Key: "pvc_forecast", Label: "Persistent volume, as full as it will be in 24 hours", Unit: "percent", GroupedBy: "pvc",
		DefaultWarn: floatPtr(95), DefaultCritical: 100, DefaultFor: 30, groupLabels: []string{"namespace", "persistentvolumeclaim"},
		expr: func(w Workspace, _ Monitor) string { return inNamespaces(w, volumeForecast(w)) }},
	{Key: "pod_restarts", Label: "Pod restarts in 15 minutes", Unit: "count", GroupedBy: "pod",
		DefaultWarn: floatPtr(1), DefaultCritical: 3, DefaultFor: 0, groupLabels: []string{"namespace", "pod"},
		expr: func(w Workspace, _ Monitor) string {
			return podRestarts(w, Range{Duration: 15 * time.Minute})
		}},
	{Key: "container_oom_kills", Label: "Memory kills inside containers, per 5 minutes", Unit: "count", GroupedBy: "container",
		DefaultCritical: 1, DefaultFor: 0, groupLabels: []string{"namespace", "pod", "container"},
		expr: func(w Workspace, _ Monitor) string {
			return inPods(w, fmt.Sprintf(`sum by (cluster, namespace, pod, container) (increase(container_oom_events_total{cluster=%s,container!="",container!="POD"}[5m]))`, quote(w.Cluster)))
		}},
	{Key: "dns_timeouts", Label: "DNS queries with no answer", Unit: "per second", GroupedBy: "pod",
		DefaultWarn: floatPtr(0.2), DefaultCritical: 1, DefaultFor: 10, groupLabels: []string{"namespace", "pod"},
		expr: func(w Workspace, _ Monitor) string {
			return pixieInPods(w, fmt.Sprintf(`sum by (cluster, namespace, pod) (avg_over_time(unified_dns_timeouts_30s%s[5m])) / %g`, dnsSelector(w), pixieWindow))
		}},
	{Key: "connect_failures", Label: "Connections that are refused or time out", Unit: "per second", GroupedBy: "pod",
		DefaultWarn: floatPtr(0.1), DefaultCritical: 1, DefaultFor: 10, groupLabels: []string{"namespace", "pod"},
		expr: func(w Workspace, _ Monitor) string { return connectFailedExpr(w, "namespace, pod") }},
	{Key: "init_container_waiting", Label: "Init containers waiting", Unit: "count", GroupedBy: "pod",
		DefaultCritical: 1, DefaultFor: 5, groupLabels: []string{"namespace", "pod"},
		expr: func(w Workspace, _ Monitor) string {
			return inPods(w, fmt.Sprintf(`sum by (cluster, namespace, pod) (kube_pod_init_container_status_waiting_reason{cluster=%s,reason!="ContainerCreating"} == 1)`, quote(w.Cluster)))
		}},
	{Key: "hpa_at_max", Label: "Autoscalers at their maximum", Unit: "count", GroupedBy: "autoscaler",
		DefaultCritical: 1, DefaultFor: 15, groupLabels: []string{"namespace", "horizontalpodautoscaler"},
		expr: func(w Workspace, _ Monitor) string {
			by, sel := "cluster, namespace, horizontalpodautoscaler", "{cluster="+quote(w.Cluster)+"}"
			return inNamespaces(w, fmt.Sprintf("count by (%s) (max by (%s) (kube_horizontalpodautoscaler_status_current_replicas%s) >= on (%s) (max by (%s) (kube_horizontalpodautoscaler_spec_max_replicas%s) > on (%s) max by (%s) (kube_horizontalpodautoscaler_spec_min_replicas%s)))", by, by, sel, by, by, sel, by, by, sel))
		}},
	{Key: "queue_wait", Label: "Queue: how long a new message waits", Unit: "seconds", GroupedBy: "queue",
		DefaultWarn: floatPtr(300), DefaultCritical: 1800, DefaultFor: 5, groupLabels: []string{"mq_instance", "queue"},
		expr: func(w Workspace, _ Monitor) string { return queueWait(w) }},
	{Key: "queue_unread", Label: "Queue: messages arriving that nobody reads", Unit: "messages", GroupedBy: "queue",
		DefaultWarn: floatPtr(1), DefaultCritical: 1000, DefaultFor: 5, groupLabels: []string{"mq_instance", "queue"},
		expr: func(w Workspace, _ Monitor) string { return queueUnread(w) }},
	{Key: "database_down", Label: "Database or cache not answering", Unit: "count", GroupedBy: "instance",
		DefaultCritical: 1, DefaultFor: 2, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			by, sel := "db_instance, namespace", integrationSelector(w)
			ups := make([]string, 0, 4)
			for _, metric := range []string{"pg_up", "mysql_up", "mssql_up", "redis_up"} {
				ups = append(ups, fmt.Sprintf("(max by (%s) (%s%s) == bool 0)", by, metric, sel))
			}
			return strings.Join(ups, " or ")
		}},
	{Key: "redis_memory_used", Label: "Redis memory against maxmemory, while it evicts nothing", Unit: "percent", GroupedBy: "instance",
		DefaultWarn: floatPtr(90), DefaultCritical: 98, DefaultFor: 5, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			by, sel := "db_instance, namespace", integrationSelector(w)
			// A cache that evicts at its limit works as intended.
			return fmt.Sprintf("100 * max by (%s) (redis_memory_used_bytes%s) / (max by (%s) (redis_memory_max_bytes%s) > 0) unless on (%s) (%s > 0)",
				by, sel, by, sel, by, "sum by ("+by+") ("+rateExpr("redis_evicted_keys_total", sel, monitorWindow)+")")
		}},
	{Key: "pg_long_transaction", Label: "Longest open PostgreSQL transaction", Unit: "seconds", GroupedBy: "instance",
		DefaultWarn: floatPtr(300), DefaultCritical: 1800, DefaultFor: 5, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			return fmt.Sprintf("max by (db_instance, namespace) (pg_stat_activity_max_tx_duration%s)", integrationSelector(w))
		}},
	// Phase 17.2: Datadog DBM's recommended monitors.
	{Key: "pg_idle_in_transaction", Label: "PostgreSQL session idle in a transaction", Unit: "seconds", GroupedBy: "instance",
		DefaultWarn: floatPtr(120), DefaultCritical: 600, DefaultFor: 0, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			return fmt.Sprintf("max by (db_instance, namespace) (pg_stat_activity_max_tx_duration%s)", integrationSelector(w, `state=~"idle in transaction.*"`))
		}},
	{Key: "pg_blocked_sessions", Label: "PostgreSQL sessions waiting on a lock", Unit: "count", GroupedBy: "instance",
		DefaultWarn: floatPtr(1), DefaultCritical: 5, DefaultFor: 3, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			return fmt.Sprintf("sum by (db_instance, namespace) (pg_stat_activity_count%s)", integrationSelector(w, `wait_event_type="Lock"`))
		}},
	{Key: "pg_connections_used", Label: "PostgreSQL connections against max_connections", Unit: "percent", GroupedBy: "instance",
		DefaultWarn: floatPtr(80), DefaultCritical: 95, DefaultFor: 5, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			by, sel := "db_instance, namespace", integrationSelector(w)
			return fmt.Sprintf("100 * sum by (%s) (pg_stat_activity_count%s) / max by (%s) (pg_settings_max_connections%s)", by, integrationSelector(w, pgSessionTotals), by, sel)
		}},
	{Key: "pg_replication_lag", Label: "PostgreSQL replica lag", Unit: "seconds", GroupedBy: "instance",
		DefaultWarn: floatPtr(30), DefaultCritical: 300, DefaultFor: 5, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			by, sel := "db_instance, namespace", integrationSelector(w)
			return fmt.Sprintf("max by (%s) (pg_replication_lag_seconds%s) and on (%s) (max by (%s) (pg_replication_is_replica%s) == 1)", by, sel, by, by, sel)
		}},
	{Key: "pg_deadlocks", Label: "PostgreSQL deadlocks, per 15 minutes", Unit: "count", GroupedBy: "instance",
		DefaultCritical: 1, DefaultFor: 0, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			return fmt.Sprintf("sum by (db_instance, namespace) (increase(pg_stat_database_deadlocks%s[15m]))", integrationSelector(w))
		}},
	// Phase 17.3b: the same monitors for MySQL.
	{Key: "mysql_idle_in_transaction", Label: "MySQL session sleeping in a transaction", Unit: "seconds", GroupedBy: "instance",
		DefaultWarn: floatPtr(120), DefaultCritical: 600, DefaultFor: 0, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			return fmt.Sprintf("max by (db_instance, namespace) (mysql_innodb_trx_idle_max_seconds%s)", integrationSelector(w))
		}},
	{Key: "mysql_lock_waits", Label: "MySQL transactions waiting on a row lock", Unit: "count", GroupedBy: "instance",
		DefaultWarn: floatPtr(1), DefaultCritical: 5, DefaultFor: 3, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			return fmt.Sprintf("max by (db_instance, namespace) (mysql_innodb_trx_lock_wait%s)", integrationSelector(w))
		}},
	{Key: "mysql_connections_used", Label: "MySQL connections against max_connections", Unit: "percent", GroupedBy: "instance",
		DefaultWarn: floatPtr(80), DefaultCritical: 95, DefaultFor: 5, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			by, sel := "db_instance, namespace", integrationSelector(w)
			return fmt.Sprintf("100 * max by (%s) (mysql_global_status_threads_connected%s) / max by (%s) (mysql_global_variables_max_connections%s)", by, sel, by, sel)
		}},
	{Key: "mysql_replication_lag", Label: "MySQL replica lag", Unit: "seconds", GroupedBy: "instance",
		DefaultWarn: floatPtr(30), DefaultCritical: 300, DefaultFor: 5, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			return fmt.Sprintf("max by (db_instance, namespace) (mysql_slave_status_seconds_behind_master%s)", integrationSelector(w))
		}},
	// Phase 17.3c: the same monitors for SQL Server.
	{Key: "mssql_idle_in_transaction", Label: "SQL Server session sleeping in a transaction", Unit: "seconds", GroupedBy: "instance",
		DefaultWarn: floatPtr(120), DefaultCritical: 600, DefaultFor: 0, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			return fmt.Sprintf("max by (db_instance, namespace) (mssql_sessions_max_tx_seconds%s)", integrationSelector(w, `state="idle in transaction"`))
		}},
	{Key: "mssql_blocked_processes", Label: "SQL Server processes waiting on a lock", Unit: "count", GroupedBy: "instance",
		DefaultWarn: floatPtr(1), DefaultCritical: 5, DefaultFor: 3, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			return fmt.Sprintf("max by (db_instance, namespace) (mssql_processes_blocked%s)", integrationSelector(w))
		}},
	{Key: "mssql_connections_used", Label: "SQL Server connections against the server's limit", Unit: "percent", GroupedBy: "instance",
		DefaultWarn: floatPtr(80), DefaultCritical: 95, DefaultFor: 5, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			by, sel := "db_instance, namespace", integrationSelector(w)
			return fmt.Sprintf("100 * max by (%s) (mssql_user_connections%s) / max by (%s) (mssql_max_connections%s)", by, sel, by, sel)
		}},
	{Key: "mssql_deadlocks", Label: "SQL Server deadlocks, per 15 minutes", Unit: "count", GroupedBy: "instance",
		DefaultCritical: 1, DefaultFor: 0, groupLabels: []string{"db_instance", "namespace"},
		expr: func(w Workspace, _ Monitor) string {
			return fmt.Sprintf("sum by (db_instance, namespace) (increase(mssql_deadlocks_total%s[15m]))", integrationSelector(w))
		}},
	// Tables under 10,000 dead rows are left out: a small table at 50% dead
	// is no vacuum problem.
	{Key: "pg_dead_rows", Label: "PostgreSQL table dead rows (vacuum behind)", Unit: "percent", GroupedBy: "table",
		DefaultWarn: floatPtr(20), DefaultCritical: 40, DefaultFor: 60, groupLabels: []string{"db_instance", "datname", "schemaname", "relname"},
		expr: func(w Workspace, _ Monitor) string {
			by, sel := "db_instance, datname, schemaname, relname", integrationSelector(w)
			dead := fmt.Sprintf("max by (%s) (pg_stat_user_tables_n_dead_tup%s)", by, sel)
			return fmt.Sprintf("100 * (%s > 10000) / (%s + max by (%s) (pg_stat_user_tables_n_live_tup%s))", dead, dead, by, sel)
		}},
	{Key: "threat_signal", Label: "High or critical threat signals, per 15 minutes", Unit: "count", GroupedBy: "workload",
		DefaultCritical: 1, DefaultFor: 0, groupLabels: []string{"namespace", "workload", "rule"},
		expr: func(w Workspace, _ Monitor) string {
			return inNamespaces(w, fmt.Sprintf("sum by (cluster, namespace, workload, rule) (increase(artemis_threat_signals_total%s[15m]))", nodeSelector(w, `severity=~"critical|high"`)))
		}},
	{Key: "critical_vulnerabilities", Label: "Critical image vulnerabilities", Unit: "count", GroupedBy: "workload",
		DefaultCritical: 1, DefaultFor: 60, groupLabels: []string{"namespace", "workload"},
		expr: func(w Workspace, _ Monitor) string {
			return inNamespaces(w, fmt.Sprintf("sum by (cluster, namespace, workload) (%s)", fromMatcher("kubescape_vulnerabilities_total_workload_critical"+nodeSelector(w))))
		}},
	{Key: "security_scan_silent", Label: "Configuration checks stopped reporting", Unit: "minutes", GroupedBy: "cluster",
		DefaultWarn: floatPtr(30), DefaultCritical: 120, DefaultFor: 0, groupLabels: []string{"cluster"}, noData: true,
		expr: func(w Workspace, _ Monitor) string {
			return inCluster(w, fmt.Sprintf("(time() - max by (cluster) (artemis_posture_scan_timestamp_seconds%s)) / 60", nodeSelector(w)))
		}},
	{Key: "synthetic_down", Label: "Synthetic check failing", Unit: "failing", GroupedBy: "check",
		DefaultCritical: 1, DefaultFor: 3, groupLabels: []string{"probe"}, noData: true,
		expr: func(w Workspace, _ Monitor) string { return "1 - " + probes(w) }},
	{Key: "log_pattern", Label: "Log lines matching text, per 5 minutes", Unit: "count", GroupedBy: "service", Service: true, Pattern: true,
		DefaultWarn: floatPtr(10), DefaultCritical: 50, DefaultFor: 5, groupLabels: []string{"service_name"}, logs: true,
		expr: func(w Workspace, m Monitor) string {
			labels := []string{"cluster=" + quote(w.Cluster), "project=" + quote(w.Project)}
			labels = append(labels, monitorServiceFilter(m)...)
			return fmt.Sprintf("sum by (service_name) (count_over_time({%s} |= %s [%s]))", strings.Join(labels, ","), quote(m.Pattern), promDuration(monitorWindow))
		}},
	// Web apps (web_monitors.go), judged over 15 minutes of browser events.
	{Key: "web_error_sessions", Label: "Web sessions with a JavaScript error", Unit: "percent", GroupedBy: "service", Service: true,
		DefaultWarn: floatPtr(5), DefaultCritical: 20, DefaultFor: 5, groupLabels: []string{"service_name"},
		eval: webSessionShare(webErrorSession)},
	{Key: "web_failed_sessions", Label: "Web sessions with a request the server failed (5xx)", Unit: "percent", GroupedBy: "service", Service: true,
		DefaultWarn: floatPtr(2), DefaultCritical: 10, DefaultFor: 5, groupLabels: []string{"service_name"},
		eval: webSessionShare(webFailingSession)},
	{Key: "web_lcp", Label: "Web page load: largest paint (LCP p75)", Unit: "ms", GroupedBy: "service", Service: true,
		DefaultWarn: floatPtr(2500), DefaultCritical: 4000, DefaultFor: 10, groupLabels: []string{"service_name"}, eval: webVitalP75("lcp")},
	{Key: "web_inp", Label: "Web page response to input (INP p75)", Unit: "ms", GroupedBy: "service", Service: true,
		DefaultWarn: floatPtr(200), DefaultCritical: 500, DefaultFor: 10, groupLabels: []string{"service_name"}, eval: webVitalP75("inp")},
	// Mobile apps (mobile_more.go), judged in Go over the last hour's lines.
	{Key: "mobile_crash_free", Label: "Mobile sessions that crashed", Unit: "percent", GroupedBy: "service", Service: true,
		DefaultWarn: floatPtr(1), DefaultCritical: 5, DefaultFor: 0, groupLabels: []string{"service_name"},
		eval: mobileMonitor(func(m *Mobile) *float64 { return m.CrashFree })},
	{Key: "mobile_anr", Label: "Mobile sessions with an ANR", Unit: "percent", GroupedBy: "service", Service: true,
		DefaultWarn: floatPtr(0.5), DefaultCritical: 2, DefaultFor: 0, groupLabels: []string{"service_name"},
		eval: mobileMonitor(func(m *Mobile) *float64 { return m.ANRFree })},
	// Mobile issues (mobile_issues.go): open ones only; a resolved issue that
	// came back counts as open again.
	{Key: "mobile_new_issue", Label: "Mobile issues new in the app's newest version (24 hours)", Unit: "count", GroupedBy: "service", Service: true,
		DefaultWarn: floatPtr(1), DefaultCritical: 3, DefaultFor: 0, groupLabels: []string{"service_name"},
		eval: mobileIssueMonitor(func(issues []MobileIssue) float64 {
			n := 0
			for _, i := range issues {
				if i.NewIn != "" {
					n++
				}
			}
			return float64(n)
		})},
	// Security (security_more.go): one group per vulnerability, workload or feed.
	{Key: "security_known_exploited", Label: "Known exploited vulnerability running (CISA KEV)", Unit: "workloads", GroupedBy: "vulnerability",
		DefaultCritical: 1, DefaultFor: 0, groupLabels: []string{"vuln"}, eval: knownExploitedRunning},
	{Key: "security_threat_signals", Label: "High or critical threat signals on a workload", Unit: "signals", GroupedBy: "workload",
		DefaultCritical: 1, DefaultFor: 0, groupLabels: []string{"namespace", "workload"}, expr: threatSignalsExpr},
	{Key: "security_vulndb_age", Label: "Vulnerability database age", Unit: "hours", GroupedBy: "feed",
		DefaultWarn: floatPtr(24), DefaultCritical: 48, DefaultFor: 30, groupLabels: []string{"source"}, expr: vulnDBAgeExpr},
	{Key: "mobile_issue_users", Label: "Most people hit by one open mobile issue (24 hours)", Unit: "count", GroupedBy: "service", Service: true,
		DefaultWarn: floatPtr(5), DefaultCritical: 20, DefaultFor: 0, groupLabels: []string{"service_name"},
		eval: mobileIssueMonitor(func(issues []MobileIssue) float64 {
			most := 0
			for _, i := range issues {
				if i.Users != nil && *i.Users > most {
					most = *i.Users
				}
			}
			return float64(most)
		})},
}

// mobileIssueRange is what the mobile issue monitors read.
const mobileIssueRange = "24h"

// mobileIssueMonitor judges each app's open issues of the last day.
func mobileIssueMonitor(value func([]MobileIssue) float64) func(ctx context.Context, s *Service, w Workspace, m Monitor) ([]Sample, error) {
	return func(ctx context.Context, s *Service, w Workspace, m Monitor) ([]Sample, error) {
		r, _ := ParseRange(mobileIssueRange)
		page, err := s.MobileIssuesOf(ctx, w, r, RumFilter{App: m.Service})
		if err != nil {
			if errors.Is(err, ErrLogsUnavailable) {
				return []Sample{}, nil
			}
			return nil, err
		}
		byApp := map[string][]MobileIssue{}
		for _, i := range page.Issues {
			if i.Status == "open" {
				byApp[i.App] = append(byApp[i.App], i)
			} else if _, ok := byApp[i.App]; !ok {
				byApp[i.App] = nil
			}
		}
		out := []Sample{}
		for app, issues := range byApp {
			out = append(out, Sample{Labels: map[string]string{"service_name": app}, Value: value(issues)})
		}
		sort.Slice(out, func(i, j int) bool { return out[i].Labels["service_name"] < out[j].Labels["service_name"] })
		return out, nil
	}
}

// mobileMonitorRange is what a mobile monitor reads each minute.
const mobileMonitorRange = "1h"

// mobileMonitor turns a share of good sessions (crash-free, ANR-free) into the
// percent of sessions that were not, per app.
func mobileMonitor(good func(*Mobile) *float64) func(ctx context.Context, s *Service, w Workspace, m Monitor) ([]Sample, error) {
	return func(ctx context.Context, s *Service, w Workspace, m Monitor) ([]Sample, error) {
		r, _ := ParseRange(mobileMonitorRange)
		page, err := s.MobileOf(ctx, w, r, RumFilter{})
		if err != nil {
			if errors.Is(err, ErrLogsUnavailable) {
				return []Sample{}, nil
			}
			return nil, err
		}
		out := []Sample{}
		for _, app := range page.Apps {
			if m.Service != "" && app != m.Service {
				continue
			}
			one, err := s.MobileOf(ctx, w, r, RumFilter{App: app})
			if err != nil {
				return nil, err
			}
			if share := good(one); share != nil {
				out = append(out, Sample{Labels: map[string]string{"service_name": app}, Value: 100 * (1 - *share)})
			}
		}
		return out, nil
	}
}

// Thresholds shared by the APM templates below.
const (
	apmMinRPS        = 0.05
	apdexMinRPS      = 0.1
	apdexWindow      = 15 * time.Minute
	apdexToleratedMs = 2000
	apdexTargetMs    = 500
	newFailureWindow = 24 * time.Hour
	// faultyDeploymentRange is how far back a deployment is judged: a worse
	// release stops being news once it is older than this.
	faultyDeploymentRange = "6h"
)

// monitorExclusions are what every endpoint-level APM monitor leaves out:
// long polls and probes (static lists; a service's own health checks are not
// known here).
func monitorExclusions(m Monitor) []string {
	return withMatchers(monitorServiceFilter(m), latencyExclusions())
}

// endpointErrorRate is the error share of each endpoint (service and span
// name) over five minutes, for endpoints with enough traffic to judge.
func endpointErrorRate(w Workspace, m Monitor) string {
	by, ex := "service_name, span_name", monitorExclusions(m)
	busy := fmt.Sprintf("(%s >= %g)", requestRate(w, by, monitorWindow, ex...), apmMinRPS)
	return fmt.Sprintf("(%s) and on (%s) %s", errorPercent(w, by, monitorWindow, ex...), by, busy)
}

// newFailingEndpoint counts the failed server spans of endpoints that had none
// in the 24 hours before the last five minutes. The span metrics carry no HTTP
// status (only the span's own status), so a 5xx cannot be told from other
// failures here; a first failure on a quiet endpoint is the closest signal.
func newFailingEndpoint(w Workspace, m Monitor) string {
	by := "service_name, span_name"
	sel := apmSelector(w, withMatchers(withMatchers(monitorServiceFilter(m), latencyExclusions()), []string{errorSpans})...)
	now := fmt.Sprintf("sum by (%s) (increase(%s%s[%s]))", by, callsMetric, sel, promDuration(monitorWindow))
	before := fmt.Sprintf("sum by (%s) (increase(%s%s[%s] offset %s)) > 0", by, callsMetric, sel, promDuration(newFailureWindow), promDuration(monitorWindow))
	return fmt.Sprintf("(%s > 0) unless on (%s) (%s)", now, by, before)
}

// apdexShortfall is 100 less 100 x Apdex over fifteen minutes (satisfied under
// 500 ms, tolerating under 2 s), so that "worse" is "higher" like every other
// monitor: a shortfall of 15 is an Apdex of 0.85.
func apdexShortfall(w Workspace, m Monitor) string {
	ex := monitorExclusions(m)
	total := fmt.Sprintf("sum by (service_name) (%s)", rateExpr(strings.TrimSuffix(durationMetric, "_bucket")+"_count", apmSelector(w, ex...), apdexWindow))
	// A failed request is frustrated however fast it was; a service whose
	// every request failed has no satisfied series, so it counts 0.
	bucket := func(ms int) string {
		return fmt.Sprintf("(sum by (service_name) (%s) or on (service_name) 0 * %s)", rateExpr(durationMetric, apmSelector(w, withMatchers(ex, []string{"le=" + quote(leValue(ms)), okSpans})...), apdexWindow), total)
	}
	busy := fmt.Sprintf("(%s >= %g)", requestRate(w, "service_name", apdexWindow, ex...), apdexMinRPS)
	return fmt.Sprintf("clamp_min(100 - 100 * ((%s + %s) / 2) / %s, 0) and on (service_name) %s", bucket(apdexTargetMs), bucket(apdexToleratedMs), total, busy)
}

// dependencyFailing is, per calling service, the worst failure share among the
// edges it calls with enough traffic. The called side is left out of the
// result on purpose: many peers are addresses.
func dependencyFailing(w Workspace, m Monitor) string {
	// A tracer failing to reach its own agent is not the app's dependency.
	sel := fmt.Sprintf("client_k8s_cluster_name=%s,client_artemis_project=%s,server!~%s", quote(w.Cluster), quote(w.Project), quote(tracerGraphPeerRegex))
	if m.Service != "" {
		sel += ",client=" + quote(m.Service)
	}
	by := "client, server"
	total := fmt.Sprintf("sum by (%s) (%s)", by, rateExpr(graphRequests, "{"+sel+"}", monitorWindow))
	failed := fmt.Sprintf("sum by (%s) (%s)", by, rateExpr(graphRequests, "{"+sel+`,failed="true"}`, monitorWindow))
	return fmt.Sprintf("max by (client) ((100 * (%s or %s * 0) / %s) and on (%s) (%s >= %g))", failed, total, total, by, total, apmMinRPS)
}

// faultyDeployments marks each service whose newest deployment got worse
// (deploy_check.go decides), one reading of 1 per service.
func faultyDeployments(ctx context.Context, s *Service, w Workspace, m Monitor) ([]Sample, error) {
	r, _ := ParseRange(faultyDeploymentRange)
	checks, err := s.DeploymentChecks(ctx, w, r)
	if err != nil {
		return nil, err
	}
	seen := map[string]bool{}
	out := []Sample{}
	for _, d := range checks.Faulty {
		if seen[d.Service] || (m.Service != "" && d.Service != m.Service) {
			continue
		}
		seen[d.Service] = true
		out = append(out, Sample{Labels: map[string]string{"service_name": d.Service}, Value: 1})
	}
	return out, nil
}

func monitorTemplate(key string) (MonitorTemplate, bool) {
	for _, t := range MonitorTemplates {
		if t.Key == key {
			return t, true
		}
	}
	return MonitorTemplate{}, false
}

// Monitor is one configured check of one workspace.
type Monitor struct {
	ID         int64    `json:"id"`
	Name       string   `json:"name"`
	Template   string   `json:"template"`
	Service    string   `json:"service"`
	Pattern    string   `json:"pattern"`
	Warn       *float64 `json:"warn"`
	Critical   float64  `json:"critical"`
	ForMinutes int      `json:"for_minutes"`
	Enabled    bool     `json:"enabled"`
	// Channels are the alert channels it sends to (NotifyTeamsChatID for the
	// Teams chat); none: its teams' usual ones. Saving nil keeps the choice.
	Channels []int64 `json:"channels"`

	CreatedBy   string     `json:"created_by"`
	UpdatedBy   string     `json:"updated_by"`
	UpdatedAt   time.Time  `json:"updated_at"`
	EvaluatedAt *time.Time `json:"evaluated_at"`
	EvalFailed  bool       `json:"evaluation_failed"`

	Status string         `json:"status"`
	Groups []MonitorState `json:"groups"`

	workspace Workspace
}

// MonitorState is where one group of a monitor stands. Pending is a status
// that was observed but has not lasted long enough to count.
type MonitorState struct {
	Group        string     `json:"group"`
	Status       string     `json:"status"`
	Value        *float64   `json:"value"`
	Since        time.Time  `json:"since"`
	Pending      string     `json:"pending,omitempty"`
	PendingSince *time.Time `json:"pending_since,omitempty"`
	SeenAt       time.Time  `json:"-"`
	// Labels are the group's own, for silences; SilencedBy is the silence that
	// covers it now, set when listed.
	Labels     map[string]string `json:"-"`
	SilencedBy string            `json:"silenced_by,omitempty"`
}

// MonitorEvent is one status change.
type MonitorEvent struct {
	MonitorID int64     `json:"monitor_id"`
	Monitor   string    `json:"monitor"`
	Group     string    `json:"group"`
	From      string    `json:"from"`
	To        string    `json:"to"`
	Value     *float64  `json:"value"`
	At        time.Time `json:"at"`

	Labels map[string]string `json:"-"`
}

// MonitorReading is one group's value in one evaluation.
type MonitorReading struct {
	Group  string
	Value  float64
	Labels map[string]string
}

// ErrInvalidMonitor is a monitor that fails validation.
var ErrInvalidMonitor = errors.New("artemis: invalid monitor")

// ErrMonitorNotFound is a monitor that does not exist in the workspace.
var ErrMonitorNotFound = errors.New("artemis: monitor not found")

// Validate checks a monitor. A warning must come before the critical
// threshold, so a value can only get worse on its way up.
func (m Monitor) Validate() error {
	t, ok := monitorTemplate(m.Template)
	name := strings.TrimSpace(m.Name)
	if !ok || name == "" || len(name) > 120 || m.ForMinutes < 0 || m.ForMinutes > 1440 || m.Critical <= 0 {
		return ErrInvalidMonitor
	}
	if m.Warn != nil && (*m.Warn <= 0 || *m.Warn >= m.Critical) {
		return ErrInvalidMonitor
	}
	if m.Service != "" && (!t.Service || !ValidLabel(m.Service)) {
		return ErrInvalidMonitor
	}
	pattern := strings.TrimSpace(m.Pattern)
	if t.Pattern != (pattern != "") || len(pattern) > monitorPatternMax {
		return ErrInvalidMonitor
	}
	return nil
}

func (m Monitor) classify(value float64) string {
	switch {
	case value >= m.Critical:
		return MonitorCritical
	case m.Warn != nil && value >= *m.Warn:
		return MonitorWarn
	}
	return MonitorOK
}

func statusRank(status string) int {
	switch status {
	case MonitorCritical:
		return 3
	case MonitorWarn:
		return 2
	case MonitorNoData:
		return 1
	}
	return 0
}

// advanceState moves a group towards what was just observed. A new status
// counts once it has lasted hold; warn turning critical keeps its clock, since
// the problem has been there all along.
func advanceState(state MonitorState, observed string, value *float64, now time.Time, hold time.Duration) (MonitorState, bool) {
	state.Value = value
	state.SeenAt = now
	if observed == state.Status {
		state.Pending, state.PendingSince = "", nil
		return state, false
	}
	bothBad := func(a, b string) bool {
		return (a == MonitorWarn || a == MonitorCritical) && (b == MonitorWarn || b == MonitorCritical)
	}
	if state.PendingSince == nil || (state.Pending != observed && !bothBad(state.Pending, observed)) {
		since := now
		state.PendingSince = &since
	}
	state.Pending = observed
	if observed == MonitorNoData && hold < noDataMinFor {
		hold = noDataMinFor
	}
	if now.Sub(*state.PendingSince) < hold {
		return state, false
	}
	state.Status, state.Since = observed, now
	state.Pending, state.PendingSince = "", nil
	return state, true
}

// applyReadings works out every group's next state and the changes. A group
// without a reading is no-data or back to OK as the template says; one that
// has been healthy or absent for a day is forgotten.
func applyReadings(m Monitor, t MonitorTemplate, states []MonitorState, readings []MonitorReading, now time.Time) ([]MonitorState, []MonitorEvent, []string) {
	hold := time.Duration(m.ForMinutes) * time.Minute
	known := map[string]MonitorState{}
	for _, s := range states {
		known[s.Group] = s
	}
	next := []MonitorState{}
	events := []MonitorEvent{}
	move := func(prev MonitorState, observed string, value *float64) {
		from := prev.Status
		state, changed := advanceState(prev, observed, value, now, hold)
		if changed {
			events = append(events, MonitorEvent{MonitorID: m.ID, Monitor: m.Name, Group: state.Group, From: from, To: state.Status, Value: value, At: now, Labels: state.Labels})
		}
		next = append(next, state)
	}
	seen := map[string]bool{}
	for _, reading := range readings {
		seen[reading.Group] = true
		state, exists := known[reading.Group]
		if !exists {
			state = MonitorState{Group: reading.Group, Status: MonitorOK, Since: now}
		}
		state.Labels = reading.Labels
		value := reading.Value
		move(state, m.classify(value), &value)
	}
	forgotten := []string{}
	for _, state := range states {
		if seen[state.Group] {
			continue
		}
		if t.noData {
			if state.Status == MonitorNoData && now.Sub(state.Since) >= stateForgetAfter {
				forgotten = append(forgotten, state.Group)
				continue
			}
			move(state, MonitorNoData, nil)
			continue
		}
		if state.Status == MonitorOK && state.Pending == "" {
			// Quiet and healthy: nothing to remember once it has been gone a while.
			if now.Sub(state.SeenAt) >= stateForgetAfter {
				forgotten = append(forgotten, state.Group)
				continue
			}
			next = append(next, state)
			continue
		}
		move(state, MonitorOK, nil)
	}
	return next, events, forgotten
}

func monitorGroup(labels []string, sample map[string]string) string {
	parts := make([]string, 0, len(labels))
	for _, label := range labels {
		if v := sample[label]; v != "" {
			parts = append(parts, v)
		}
	}
	return strings.Join(parts, "/")
}

// EvaluateMonitor reads a monitor's current values, one per group.
func (s *Service) EvaluateMonitor(ctx context.Context, w Workspace, m Monitor) ([]MonitorReading, error) {
	t, ok := monitorTemplate(m.Template)
	if !ok {
		return nil, ErrInvalidMonitor
	}
	var (
		samples []Sample
		err     error
	)
	switch {
	case t.eval != nil:
		samples, err = t.eval(ctx, s, w, m)
	case t.logs:
		if s.lt == nil {
			return nil, errors.New("artemis: logs cannot be read")
		}
		samples, err = s.lt.LokiVector(ctx, t.expr(w, m), s.now())
	default:
		samples, err = s.q.Query(ctx, t.expr(w, m), s.now())
	}
	if err != nil {
		return nil, err
	}
	readings := make([]MonitorReading, 0, len(samples))
	for _, sample := range samples {
		// 0/0 with no traffic is not a reading.
		if math.IsNaN(sample.Value) || math.IsInf(sample.Value, 0) {
			continue
		}
		if group := monitorGroup(t.groupLabels, sample.Labels); group != "" {
			labels := map[string]string{}
			for _, label := range t.groupLabels {
				if v := sample.Labels[label]; v != "" {
					labels[label] = v
				}
			}
			readings = append(readings, MonitorReading{Group: group, Value: sample.Value, Labels: labels})
		}
	}
	sort.Slice(readings, func(i, j int) bool { return readings[i].Value > readings[j].Value })
	if len(readings) > monitorMaxGroups {
		readings = readings[:monitorMaxGroups]
	}
	return readings, nil
}

// --- Store ---

const monitorColumns = `id, cluster, project, name, template, service, pattern, warn, critical, for_minutes, enabled,
	created_by, updated_by, updated_at, evaluated_at, evaluation_failed, channels::text`

type monitorScanner interface{ Scan(dest ...any) error }

func scanMonitor(row monitorScanner) (Monitor, error) {
	var (
		m         Monitor
		warn      sql.NullFloat64
		evaluated sql.NullTime
		channels  string
	)
	err := row.Scan(&m.ID, &m.workspace.Cluster, &m.workspace.Project, &m.Name, &m.Template, &m.Service, &m.Pattern, &warn, &m.Critical, &m.ForMinutes, &m.Enabled,
		&m.CreatedBy, &m.UpdatedBy, &m.UpdatedAt, &evaluated, &m.EvalFailed, &channels)
	if err != nil {
		return m, err
	}
	if warn.Valid {
		m.Warn = &warn.Float64
	}
	if evaluated.Valid {
		m.EvaluatedAt = &evaluated.Time
	}
	m.Status, m.Groups, m.Channels = MonitorOK, []MonitorState{}, decodeIDs(channels)
	return m, nil
}

func scanMonitors(rows *sql.Rows) ([]Monitor, error) {
	defer rows.Close()
	out := []Monitor{}
	for rows.Next() {
		m, err := scanMonitor(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, m)
	}
	return out, rows.Err()
}

func nullableWarn(warn *float64) any {
	if warn == nil {
		return nil
	}
	return *warn
}

// Monitors lists a workspace's monitors with where each group stands, worst first.
func (a *SQLAdapter) Monitors(ctx context.Context, w Workspace) ([]Monitor, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT `+monitorColumns+` FROM observability.observability_monitors
		WHERE cluster = $1 AND project = $2 ORDER BY name, id`, w.Cluster, w.Project)
	if err != nil {
		return nil, err
	}
	monitors, err := scanMonitors(rows)
	if err != nil {
		return nil, err
	}
	stateRows, err := a.db.QueryContext(ctx, `SELECT s.monitor_id, s.group_key, s.status, s.value, s.since, s.pending_status, s.pending_since, s.seen_at, s.labels::text
		FROM observability.observability_monitor_states s
		JOIN observability.observability_monitors m ON m.id = s.monitor_id
		WHERE m.cluster = $1 AND m.project = $2`, w.Cluster, w.Project)
	if err != nil {
		return nil, err
	}
	defer stateRows.Close()
	byMonitor := map[int64][]MonitorState{}
	for stateRows.Next() {
		var id int64
		state, err := scanMonitorState(stateRows, &id)
		if err != nil {
			return nil, err
		}
		byMonitor[id] = append(byMonitor[id], state)
	}
	if err := stateRows.Err(); err != nil {
		return nil, err
	}
	for i := range monitors {
		groups := byMonitor[monitors[i].ID]
		sort.Slice(groups, func(x, y int) bool {
			if statusRank(groups[x].Status) != statusRank(groups[y].Status) {
				return statusRank(groups[x].Status) > statusRank(groups[y].Status)
			}
			return groups[x].Group < groups[y].Group
		})
		if groups != nil {
			monitors[i].Groups = groups
			monitors[i].Status = groups[0].Status
		}
	}
	sort.SliceStable(monitors, func(x, y int) bool { return statusRank(monitors[x].Status) > statusRank(monitors[y].Status) })
	return monitors, nil
}

func scanMonitorState(row monitorScanner, id *int64) (MonitorState, error) {
	var (
		state   MonitorState
		value   sql.NullFloat64
		pending sql.NullTime
		labels  string
	)
	if err := row.Scan(id, &state.Group, &state.Status, &value, &state.Since, &state.Pending, &pending, &state.SeenAt, &labels); err != nil {
		return state, err
	}
	state.Labels = decodeLabels(labels)
	if value.Valid {
		state.Value = &value.Float64
	}
	if pending.Valid {
		state.PendingSince = &pending.Time
	}
	return state, nil
}

// MonitorEvents lists a workspace's latest status changes.
func (a *SQLAdapter) MonitorEvents(ctx context.Context, w Workspace, limit int) ([]MonitorEvent, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT e.monitor_id, m.name, e.group_key, e.from_status, e.to_status, e.value, e.at
		FROM observability.observability_monitor_events e
		JOIN observability.observability_monitors m ON m.id = e.monitor_id
		WHERE m.cluster = $1 AND m.project = $2 ORDER BY e.at DESC, e.id DESC LIMIT $3`, w.Cluster, w.Project, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []MonitorEvent{}
	for rows.Next() {
		var (
			e     MonitorEvent
			value sql.NullFloat64
		)
		if err := rows.Scan(&e.MonitorID, &e.Monitor, &e.Group, &e.From, &e.To, &value, &e.At); err != nil {
			return nil, err
		}
		if value.Valid {
			e.Value = &value.Float64
		}
		out = append(out, e)
	}
	return out, rows.Err()
}

// SaveMonitor creates (ID 0) or replaces a monitor. Changing what it measures
// starts its groups over; the history stays.
func (a *SQLAdapter) SaveMonitor(ctx context.Context, w Workspace, m Monitor, actor string) (*Monitor, error) {
	if err := m.Validate(); err != nil {
		return nil, err
	}
	a.ensureSchema(ctx)
	if err := a.validMonitorChannels(ctx, w, m.Channels); err != nil {
		return nil, err
	}
	name, pattern := strings.TrimSpace(m.Name), strings.TrimSpace(m.Pattern)
	var row *sql.Row
	if m.ID == 0 {
		row = a.db.QueryRowContext(ctx, `INSERT INTO observability.observability_monitors
			(cluster, project, name, template, service, pattern, warn, critical, for_minutes, enabled, created_by, updated_by, channels)
			VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $11, COALESCE($12::jsonb, '[]'::jsonb)) RETURNING `+monitorColumns,
			w.Cluster, w.Project, name, m.Template, m.Service, pattern, nullableWarn(m.Warn), m.Critical, m.ForMinutes, m.Enabled, actor, encodeIDs(m.Channels))
	} else {
		if _, err := a.db.ExecContext(ctx, `DELETE FROM observability.observability_monitor_states s
			USING observability.observability_monitors m
			WHERE m.id = s.monitor_id AND m.id = $1 AND m.cluster = $2 AND m.project = $3
			AND (m.template <> $4 OR m.service <> $5 OR m.pattern <> $6)`, m.ID, w.Cluster, w.Project, m.Template, m.Service, pattern); err != nil {
			return nil, err
		}
		row = a.db.QueryRowContext(ctx, `UPDATE observability.observability_monitors SET name = $4, template = $5, service = $6, pattern = $7,
			warn = $8, critical = $9, for_minutes = $10, enabled = $11, updated_by = $12, updated_at = NOW(),
			channels = COALESCE($13::jsonb, channels)
			WHERE cluster = $1 AND project = $2 AND id = $3 RETURNING `+monitorColumns,
			w.Cluster, w.Project, m.ID, name, m.Template, m.Service, pattern, nullableWarn(m.Warn), m.Critical, m.ForMinutes, m.Enabled, actor, encodeIDs(m.Channels))
	}
	saved, err := scanMonitor(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrMonitorNotFound
	}
	if err != nil {
		return nil, err
	}
	return &saved, nil
}

// DeleteMonitor removes a monitor with its groups and history.
func (a *SQLAdapter) DeleteMonitor(ctx context.Context, w Workspace, id int64) error {
	a.ensureSchema(ctx)
	result, err := a.db.ExecContext(ctx, `DELETE FROM observability.observability_monitors WHERE cluster = $1 AND project = $2 AND id = $3`, w.Cluster, w.Project, id)
	if err != nil {
		return err
	}
	if n, err := result.RowsAffected(); err == nil && n == 0 {
		return ErrMonitorNotFound
	}
	return nil
}

// enabledMonitors lists what the runner evaluates, across every workspace.
func (a *SQLAdapter) enabledMonitors(ctx context.Context) ([]Monitor, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT `+monitorColumns+` FROM observability.observability_monitors WHERE enabled ORDER BY id`)
	if err != nil {
		return nil, err
	}
	return scanMonitors(rows)
}

// recordFailure notes that a monitor could not be read. Its groups stay as
// they are: a broken query says nothing about the service it watches.
func (a *SQLAdapter) recordFailure(ctx context.Context, id int64) error {
	_, err := a.db.ExecContext(ctx, `UPDATE observability.observability_monitors SET evaluation_failed = TRUE WHERE id = $1`, id)
	return err
}

// applyEvaluation moves a monitor's groups in one transaction. The row lock
// means two processes overlapping during a deploy cannot record a change twice.
func (a *SQLAdapter) applyEvaluation(ctx context.Context, m Monitor, readings []MonitorReading, now time.Time) ([]MonitorEvent, error) {
	t, ok := monitorTemplate(m.Template)
	if !ok {
		return nil, ErrInvalidMonitor
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer func() { _ = tx.Rollback() }()
	var locked int64
	err = tx.QueryRowContext(ctx, `SELECT id FROM observability.observability_monitors WHERE id = $1 AND enabled FOR UPDATE`, m.ID).Scan(&locked)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil // deleted or switched off while it was being read
	}
	if err != nil {
		return nil, err
	}
	rows, err := tx.QueryContext(ctx, `SELECT monitor_id, group_key, status, value, since, pending_status, pending_since, seen_at, labels::text
		FROM observability.observability_monitor_states WHERE monitor_id = $1`, m.ID)
	if err != nil {
		return nil, err
	}
	states := []MonitorState{}
	for rows.Next() {
		var id int64
		state, err := scanMonitorState(rows, &id)
		if err != nil {
			rows.Close()
			return nil, err
		}
		states = append(states, state)
	}
	if err := rows.Close(); err != nil {
		return nil, err
	}
	next, events, forgotten := applyReadings(m, t, states, readings, now)
	for _, state := range next {
		var (
			value   any
			pending any
		)
		if state.Value != nil {
			value = *state.Value
		}
		if state.PendingSince != nil {
			pending = *state.PendingSince
		}
		if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_monitor_states
			(monitor_id, group_key, status, value, since, pending_status, pending_since, seen_at, labels)
			VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::jsonb)
			ON CONFLICT (monitor_id, group_key) DO UPDATE SET status = EXCLUDED.status, value = EXCLUDED.value, since = EXCLUDED.since,
			pending_status = EXCLUDED.pending_status, pending_since = EXCLUDED.pending_since, seen_at = EXCLUDED.seen_at, labels = EXCLUDED.labels`,
			m.ID, state.Group, state.Status, value, state.Since, state.Pending, pending, state.SeenAt, encodeLabels(state.Labels)); err != nil {
			return nil, err
		}
	}
	for _, group := range forgotten {
		if _, err := tx.ExecContext(ctx, `DELETE FROM observability.observability_monitor_states WHERE monitor_id = $1 AND group_key = $2`, m.ID, group); err != nil {
			return nil, err
		}
	}
	for _, event := range events {
		var value any
		if event.Value != nil {
			value = *event.Value
		}
		if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_monitor_events (monitor_id, group_key, from_status, to_status, value, at)
			VALUES ($1, $2, $3, $4, $5, $6)`, m.ID, event.Group, event.From, event.To, value, event.At); err != nil {
			return nil, err
		}
	}
	if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_monitors SET evaluated_at = $2, evaluation_failed = FALSE WHERE id = $1`, m.ID, now); err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, err
	}
	return events, nil
}

func (a *SQLAdapter) pruneMonitorEvents(ctx context.Context, before time.Time) error {
	_, err := a.db.ExecContext(ctx, `DELETE FROM observability.observability_monitor_events WHERE at < $1`, before)
	return err
}

// --- Runner ---

// MonitorRunner evaluates every enabled monitor once a minute.
type MonitorRunner struct {
	store    *SQLAdapter
	metrics  *Service
	interval time.Duration
	workers  int
	log      func(ctx context.Context, message string, err error)
	pruned   time.Time
	// onEvents receives each evaluation's status changes; it only writes the
	// notification outbox (Notifier.OnEvents).
	onEvents func(ctx context.Context, m Monitor, events []MonitorEvent)
}

// WithNotifier hands every status change to the notifier's outbox.
func (r *MonitorRunner) WithNotifier(n *Notifier) *MonitorRunner {
	r.onEvents = n.OnEvents
	return r
}

func NewMonitorRunner(store *SQLAdapter, metrics *Service, log func(ctx context.Context, message string, err error)) *MonitorRunner {
	return &MonitorRunner{store: store, metrics: metrics, interval: time.Minute, workers: 8, log: log}
}

// Run evaluates until ctx ends.
func (r *MonitorRunner) Run(ctx context.Context) {
	ticker := time.NewTicker(r.interval)
	defer ticker.Stop()
	for {
		r.pass(ctx)
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
	}
}

func (r *MonitorRunner) pass(ctx context.Context) {
	monitors, err := r.store.enabledMonitors(ctx)
	if err != nil {
		r.log(ctx, "observability monitors: list", err)
		return
	}
	slots := make(chan struct{}, r.workers)
	done := make(chan struct{})
	for _, m := range monitors {
		slots <- struct{}{}
		go func(m Monitor) {
			defer func() { <-slots; done <- struct{}{} }()
			r.evaluate(ctx, m)
		}(m)
	}
	for range monitors {
		<-done
	}
	if now := time.Now(); now.Sub(r.pruned) >= 24*time.Hour {
		r.pruned = now
		if err := r.store.pruneMonitorEvents(ctx, now.Add(-eventsKeptFor)); err != nil {
			r.log(ctx, "observability monitors: prune", err)
		}
	}
}

func (r *MonitorRunner) evaluate(ctx context.Context, m Monitor) {
	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	if m.workspace.Cluster == ProjectAzure {
		if err := r.store.LoadAzureScope(ctx, m.workspace); err != nil {
			r.log(ctx, fmt.Sprintf("observability monitor %d: azure scope", m.ID), err)
		}
	}
	readings, err := r.metrics.EvaluateMonitor(ctx, m.workspace, m)
	if err != nil {
		r.log(ctx, fmt.Sprintf("observability monitor %d: read", m.ID), err)
		if err := r.store.recordFailure(ctx, m.ID); err != nil {
			r.log(ctx, fmt.Sprintf("observability monitor %d: record failure", m.ID), err)
		}
		return
	}
	events, err := r.store.applyEvaluation(ctx, m, readings, time.Now())
	if err != nil {
		r.log(ctx, fmt.Sprintf("observability monitor %d: save", m.ID), err)
		return
	}
	if r.onEvents != nil && len(events) > 0 {
		r.onEvents(ctx, m, events)
	}
}
