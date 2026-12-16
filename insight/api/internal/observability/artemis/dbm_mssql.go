package artemis

import (
	"fmt"
	"sort"
)

// Phase 17.3c: SQL Server in Database Monitoring. The agent (0.17.6+)
// reports SQL Server as mssql_* metrics and the PostgreSQL db-o11y log ops,
// a query hash (16 hex) being the query id. Sessions already carry
// PostgreSQL's states (active, idle, idle in transaction), so the instance
// page reads them as it reads pg_stat_activity.

// mssqlSetupChecks are the SQL Server agent's checks (docs/dbm/sqlserver-setup.sql).
var mssqlSetupChecks = []setupCheckDef{
	{"ViewServerState", "The monitoring login has VIEW SERVER STATE (sessions, waits, query statistics, plans)",
		"GRANT VIEW SERVER STATE TO artemis_monitor;"},
	{"ViewAnyDefinition", "The monitoring login has VIEW ANY DEFINITION (table names, procedure text)",
		"GRANT VIEW ANY DEFINITION TO artemis_monitor;"},
	{"ConnectAnyDatabase", "The monitoring login has CONNECT ANY DATABASE (table sizes in every database)",
		"GRANT CONNECT ANY DATABASE TO artemis_monitor;"},
	{"QueryStatsHasRows", "The plan cache has query statistics", "-- Wait for traffic; a restart or DBCC FREEPROCCACHE empties it."},
}

// mssqlInstanceQueries adds the SQL Server side of the instance page to b,
// under "ms_" names; they are empty for other engines.
func mssqlInstanceQueries(b *batch, w Workspace, r Range, in string) {
	sel := integrationSelector(w, in)
	app := integrationSelector(w, in, `user!="artemis_monitor"`)
	group := "state, user, app, database"
	b.instant("ms_up", fmt.Sprintf("max by (namespace, server_id) (mssql_up%s)", sel))
	b.instant("ms_max_conn", fmt.Sprintf("max(mssql_max_connections%s)", sel))
	b.instant("ms_conn", fmt.Sprintf("sum by (%s) (mssql_sessions%s)", group, app))
	b.instant("ms_conn_tx", fmt.Sprintf("max by (%s) (mssql_sessions_max_tx_seconds%s)", group, app))
	b.instant("ms_waits", fmt.Sprintf("sort_desc(sum by (wait_event) (avg_over_time(mssql_active_sessions%s[%s])))", sel, promDuration(r.Duration)))
	b.instant("ms_t_size", fmt.Sprintf("max by (database, schema, table, component) (mssql_table_size_bytes%s)", sel))
	b.instant("ms_t_rows", fmt.Sprintf("max by (database, schema, table) (mssql_table_rows%s)", sel))
	b.rangeQuery("ms_by_state", fmt.Sprintf("sum by (state) (mssql_sessions%s)", app))
	b.rangeQuery("ms_by_wait", fmt.Sprintf("sum by (wait_event) (mssql_active_sessions%s)", sel))
	b.rangeQuery("ms_batches", sumBy("", rateExpr("mssql_batch_requests_total", sel, r.Window)))
}

// fillMSSQL fills the instance page from the "ms_" queries and returns the
// server id.
func fillMSSQL(out *DatabaseInstance, b *batch) string {
	out.System = "mssql"
	var serverID string
	for _, sample := range b.samples["ms_up"] {
		out.Up = out.Up || sample.Value >= 1
		out.Namespace = sample.Labels["namespace"]
		serverID = sample.Labels["server_id"]
	}
	if v := b.samples["ms_max_conn"]; len(v) > 0 {
		out.MaxConnections = number(v[0].Value)
	}
	key := func(l map[string]string) string {
		return l["state"] + "\x00" + l["user"] + "\x00" + l["app"] + "\x00" + l["database"]
	}
	longest := map[string]float64{}
	for _, sample := range b.samples["ms_conn_tx"] {
		longest[key(sample.Labels)] = sample.Value
	}
	for _, sample := range b.samples["ms_conn"] {
		if sample.Value <= 0 {
			continue
		}
		l := sample.Labels
		row := ConnectionGroup{State: l["state"], User: l["user"], Application: l["app"], Database: l["database"], Count: sample.Value}
		if v := longest[key(l)]; v > 0 {
			row.LongestTxSec = number(v)
		}
		out.Connections = append(out.Connections, row)
	}
	sort.Slice(out.Connections, func(i, j int) bool {
		if out.Connections[i].Count != out.Connections[j].Count {
			return out.Connections[i].Count > out.Connections[j].Count
		}
		a, c := out.Connections[i], out.Connections[j]
		return a.State+a.User+a.Application+a.Database < c.State+c.User+c.Application+c.Database
	})
	for _, sample := range b.samples["ms_waits"] {
		if sample.Value > 0 {
			out.Waits = append(out.Waits, NameCount{Name: sample.Labels["wait_event"], Count: sample.Value})
		}
	}
	sort.Slice(out.Waits, func(i, j int) bool { return out.Waits[i].Count > out.Waits[j].Count })

	tables := map[string]*TableStat{}
	tableOf := func(l map[string]string) *TableStat {
		k := l["database"] + "/" + l["schema"] + "/" + l["table"]
		if t, ok := tables[k]; ok {
			return t
		}
		t := &TableStat{Database: l["database"], Schema: l["schema"], Name: l["table"]}
		tables[k] = t
		return t
	}
	for _, sample := range b.samples["ms_t_size"] {
		t := tableOf(sample.Labels)
		switch sample.Labels["component"] {
		case "data":
			t.SizeBytes = number(sample.Value)
		case "index":
			t.IndexBytes = number(sample.Value)
		}
	}
	for _, sample := range b.samples["ms_t_rows"] {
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
	out.ByState = named(b.series["ms_by_state"], "state", 1)
	out.ByWait = named(b.series["ms_by_wait"], "wait_event", 1)
	out.TPS = named(b.series["ms_batches"], "", 1)
	return serverID
}
