package artemis

import (
	"fmt"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Phase 17.3b: MySQL in Database Monitoring. The agent (0.17.4+) reports
// MySQL with mysqld_exporter's metric names and the PostgreSQL db-o11y log
// ops, a statement digest (64 hex) being the query id. The pages read both
// engines: statement counters are the digest counters with their labels
// renamed (digest → queryid, schema → datname), and an instance page is
// filled from whichever engine reports the instance.

// A MySQL digest (64 hex) or a SQL Server query hash (16 hex).
var mysqlDigest = regexp.MustCompile(`^(?:[0-9a-f]{64}|[0-9a-f]{16})$`)

// isQueryID is a pg_stat_statements query id, a MySQL digest or a SQL
// Server query hash.
func isQueryID(id string) bool {
	if _, err := strconv.ParseInt(id, 10, 64); err == nil {
		return true
	}
	return mysqlDigest.MatchString(id)
}

// statementEngine is another engine's statement counters: the counter for
// each pg_stat_statements one, and the labels that are its query id and
// database.
type statementEngine struct {
	metrics      map[string]string
	id, database string
}

var statementEngines = []statementEngine{
	{metrics: map[string]string{
		"pg_stat_statements_calls_total":   "mysql_perf_schema_events_statements_total",
		"pg_stat_statements_seconds_total": "mysql_perf_schema_events_statements_seconds_total",
		"pg_stat_statements_rows_total":    "mysql_perf_schema_events_statements_rows_sent_total",
	}, id: "digest", database: "schema"},
	{metrics: map[string]string{
		"pg_stat_statements_calls_total":   "mssql_query_stats_executions_total",
		"pg_stat_statements_seconds_total": "mssql_query_stats_elapsed_seconds_total",
		"pg_stat_statements_rows_total":    "mssql_query_stats_rows_total",
	}, id: "query_hash", database: "database"},
}

// asStatement gives an engine's series pg_stat_statements' labels.
func (e statementEngine) asStatement(expr string) string {
	return fmt.Sprintf(`label_replace(label_replace(%s, "queryid", "$1", %q, "(.+)"), "datname", "$1", %q, "(.*)")`, expr, e.id, e.database)
}

func sumBy(by, expr string) string {
	if by == "" {
		return "sum(" + expr + ")"
	}
	return fmt.Sprintf("sum by (%s) (%s)", by, expr)
}

// statementSum is a pg_stat_statements counter's rate summed by the labels
// in by, MySQL's and SQL Server's counters of the same meaning included.
// pgExtra narrows PostgreSQL's series; queryID, when set, narrows the
// others to one query.
func statementSum(by, metric string, w Workspace, window time.Duration, pgExtra []string, queryID string) string {
	parts := []string{sumBy(by, rateExpr(metric, integrationSelector(w, pgExtra...), window))}
	for _, e := range statementEngines {
		other, ok := e.metrics[metric]
		if !ok {
			continue
		}
		var extra []string
		if queryID != "" {
			extra = append(extra, e.id+"="+quote(queryID))
		}
		parts = append(parts, sumBy(by, e.asStatement(rateExpr(other, integrationSelector(w, extra...), window))))
	}
	if len(parts) == 1 {
		return parts[0]
	}
	return "(" + strings.Join(parts, " or ") + ")"
}

// mysqlSetupChecks are the MySQL agent's checks (docs/dbm/mysql-setup.sql).
var mysqlSetupChecks = []setupCheckDef{
	{"PerformanceSchemaEnabled", "performance_schema is on", "-- my.cnf (restart): performance_schema = ON"},
	{"StatementsConsumers", "Statement history is kept (query samples)",
		"CALL artemis.enable_events_statements_consumers();\n-- my.cnf: performance-schema-consumer-events-statements-history-long = ON"},
	{"WaitsConsumer", "Current waits are kept (wait events)",
		"CALL artemis.enable_events_statements_consumers();\n-- my.cnf: performance-schema-consumer-events-waits-current = ON"},
	{"DigestLength", "Query text is long enough to read (4096 or more)",
		"-- my.cnf (restart): max_digest_length = 4096, performance_schema_max_digest_length = 4096"},
	{"MonitoringUserPrivileges", "The monitoring user has PROCESS and reads performance_schema",
		"GRANT REPLICATION CLIENT, PROCESS ON *.* TO 'artemis_monitor'@'%';\nGRANT SELECT ON performance_schema.* TO 'artemis_monitor'@'%';"},
	{"TableSizes", "Table sizes are read through artemis.table_sizes", "-- Run step 2 of the agent's docs/dbm/mysql-setup.sql."},
	{"ExplainFunction", "Plans are taken through <schema>.explain_statement (no table access)",
		"-- Run step 3 of the agent's docs/dbm/mysql-setup.sql in each schema that should have plans."},
}

// mysqlInstanceQueries adds the MySQL side of the instance page to b, under
// "my_" names; they are empty for a PostgreSQL instance.
func mysqlInstanceQueries(b *batch, w Workspace, r Range, in string) {
	sel := integrationSelector(w, in)
	app := integrationSelector(w, in, `user!="artemis_monitor"`)
	b.instant("my_up", fmt.Sprintf("max by (namespace, server_id) (mysql_up%s)", sel))
	b.instant("my_max_conn", fmt.Sprintf("max(mysql_global_variables_max_connections%s)", sel))
	b.instant("my_conn", fmt.Sprintf("sum by (command, user, schema) (mysql_info_schema_processlist_threads%s)", app))
	b.instant("my_idle_tx", fmt.Sprintf("max(mysql_innodb_trx_idle_max_seconds%s)", sel))
	b.instant("my_longest_tx", fmt.Sprintf("max(mysql_innodb_trx_max_seconds%s)", sel))
	b.instant("my_waits", fmt.Sprintf("sort_desc(sum by (wait_event) (avg_over_time(mysql_perf_schema_active_sessions%s[%s])))", sel, promDuration(r.Duration)))
	b.instant("my_t_size", fmt.Sprintf("max by (schema, table, component) (mysql_info_schema_table_size%s)", sel))
	b.instant("my_t_rows", fmt.Sprintf("max by (schema, table) (mysql_info_schema_table_rows%s)", sel))
	b.instant("my_replica", fmt.Sprintf("max(mysql_slave_status_slave_io_running%s)", sel))
	b.instant("my_lag", fmt.Sprintf("max(mysql_slave_status_seconds_behind_master%s)", sel))
	b.rangeQuery("my_by_state", fmt.Sprintf("sum by (command) (mysql_info_schema_processlist_threads%s)", app))
	b.rangeQuery("my_by_wait", fmt.Sprintf("sum by (wait_event) (mysql_perf_schema_active_sessions%s)", sel))
	b.rangeQuery("my_qps", sumBy("", rateExpr("mysql_global_status_questions", sel, r.Window)))
}

// mysqlState is a processlist command as PostgreSQL's session state.
func mysqlState(command string) string {
	switch command {
	case "query", "execute":
		return "active"
	case "sleep":
		return "idle"
	}
	return command
}

// fillMySQL fills the instance page from the "my_" queries and returns the
// server id.
func fillMySQL(out *DatabaseInstance, b *batch) string {
	out.System = "mysql"
	var serverID string
	for _, sample := range b.samples["my_up"] {
		out.Up = out.Up || sample.Value >= 1
		out.Namespace = sample.Labels["namespace"]
		serverID = sample.Labels["server_id"]
	}
	if v := b.samples["my_max_conn"]; len(v) > 0 {
		out.MaxConnections = number(v[0].Value)
	}
	var idleTx, longestTx *float64
	if v := b.samples["my_idle_tx"]; len(v) > 0 && v[0].Value > 0 {
		idleTx = number(v[0].Value)
	}
	if v := b.samples["my_longest_tx"]; len(v) > 0 && v[0].Value > 0 {
		longestTx = number(v[0].Value)
	}
	for _, sample := range b.samples["my_conn"] {
		if sample.Value <= 0 {
			continue
		}
		l := sample.Labels
		row := ConnectionGroup{State: mysqlState(l["command"]), User: l["user"], Database: l["schema"], Count: sample.Value}
		// InnoDB reports transaction ages per server, not per session group.
		if row.State == "idle" {
			row.LongestTxSec = idleTx
		} else if row.State == "active" {
			row.LongestTxSec = longestTx
		}
		out.Connections = append(out.Connections, row)
	}
	sort.Slice(out.Connections, func(i, j int) bool {
		if out.Connections[i].Count != out.Connections[j].Count {
			return out.Connections[i].Count > out.Connections[j].Count
		}
		a, c := out.Connections[i], out.Connections[j]
		return a.State+a.User+a.Database < c.State+c.User+c.Database
	})
	for _, sample := range b.samples["my_waits"] {
		if sample.Value > 0 {
			out.Waits = append(out.Waits, NameCount{Name: sample.Labels["wait_event"], Count: sample.Value})
		}
	}
	sort.Slice(out.Waits, func(i, j int) bool { return out.Waits[i].Count > out.Waits[j].Count })

	tables := map[string]*TableStat{}
	tableOf := func(l map[string]string) *TableStat {
		k := l["schema"] + "/" + l["table"]
		if t, ok := tables[k]; ok {
			return t
		}
		t := &TableStat{Database: l["schema"], Schema: l["schema"], Name: l["table"]}
		tables[k] = t
		return t
	}
	for _, sample := range b.samples["my_t_size"] {
		t := tableOf(sample.Labels)
		switch sample.Labels["component"] {
		case "data_length":
			t.SizeBytes = number(sample.Value)
		case "index_length":
			t.IndexBytes = number(sample.Value)
		}
	}
	for _, sample := range b.samples["my_t_rows"] {
		tableOf(sample.Labels).LiveRows = number(sample.Value)
	}
	for _, t := range tables {
		out.Tables = append(out.Tables, *t)
	}
	sort.Slice(out.Tables, func(i, j int) bool {
		a, c := out.Tables[i].SizeBytes, out.Tables[j].SizeBytes
		if a == nil || c == nil {
			if a == nil && c == nil {
				return out.Tables[i].Name < out.Tables[j].Name
			}
			return c == nil
		}
		return *a > *c
	})
	if len(out.Tables) > maxInstanceTables {
		out.Tables = out.Tables[:maxInstanceTables]
	}
	if v := b.samples["my_replica"]; len(v) > 0 {
		out.Replication.IsReplica = v[0].Value >= 1
	}
	if v := b.samples["my_lag"]; len(v) > 0 && out.Replication.IsReplica {
		out.Replication.LagSeconds = number(v[0].Value)
	}
	out.ByState = named(b.series["my_by_state"], "command", 1)
	for i := range out.ByState {
		out.ByState[i].Name = mysqlState(out.ByState[i].Name)
	}
	out.ByWait = named(b.series["my_by_wait"], "wait_event", 1)
	out.TPS = named(b.series["my_qps"], "", 1)
	return serverID
}
