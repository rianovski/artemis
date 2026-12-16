package artemis

import (
	"strings"
	"testing"
	"time"
)

func TestQueryIDsAreNumbersOrDigests(t *testing.T) {
	for id, want := range map[string]bool{
		"-3057436029904212683": true,
		"ae8ac87353e82e514155487a9df6d7a63aede2e4aa94487f3cf1d2c8a706ef7a": true,
		"AE8AC87353E82E514155487A9DF6D7A63AEDE2E4AA94487F3CF1D2C8A706EF7A": false,
		"03a5039a293f8632":   true,
		"03a5039a293f863":    false,
		`1"} or vector(1) #`: false,
		"":                   false,
	} {
		if got := isQueryID(id); got != want {
			t.Errorf("isQueryID(%q) = %v, want %v", id, got, want)
		}
	}
}

func TestStatementSumAddsMySQLDigests(t *testing.T) {
	w := Workspace{Cluster: "c", Project: "p"}
	got := statementSum("db_instance, datname, queryid", "pg_stat_statements_seconds_total", w, 5*time.Minute,
		[]string{`user!="artemis_monitor"`}, "ab")
	for _, part := range []string{
		`sum by (db_instance, datname, queryid) (rate(pg_stat_statements_seconds_total{cluster="c",project="p",user!="artemis_monitor"}[5m]))`,
		` or sum by (db_instance, datname, queryid) (label_replace(label_replace(rate(mysql_perf_schema_events_statements_seconds_total{cluster="c",project="p",digest="ab"}[5m]), "queryid", "$1", "digest", "(.+)"), "datname", "$1", "schema", "(.*)"))`,
		` or sum by (db_instance, datname, queryid) (label_replace(label_replace(rate(mssql_query_stats_elapsed_seconds_total{cluster="c",project="p",query_hash="ab"}[5m]), "queryid", "$1", "query_hash", "(.+)"), "datname", "$1", "database", "(.*)"))`,
	} {
		if !strings.Contains(got, part) {
			t.Errorf("statementSum lacks %s\n got %s", part, got)
		}
	}
	// A counter MySQL has no digest twin for stays PostgreSQL-only.
	if got := statementSum("", "pg_stat_statements_block_read_seconds_total", w, time.Minute, nil, ""); strings.Contains(got, "mysql") || strings.Contains(got, "mssql") {
		t.Errorf("block reads got a MySQL side: %s", got)
	}
}

func TestAMySQLInstanceFillsThePage(t *testing.T) {
	b := &batch{samples: map[string][]Sample{
		"my_up":       {{Labels: map[string]string{"namespace": "lab", "server_id": "abc"}, Value: 1}},
		"my_max_conn": {{Value: 60}},
		"my_idle_tx":  {{Value: 12}},
		"my_conn": {
			{Labels: map[string]string{"command": "query", "user": "app", "schema": "shop"}, Value: 3},
			{Labels: map[string]string{"command": "sleep", "user": "app", "schema": "shop"}, Value: 5},
		},
		"my_waits": {{Labels: map[string]string{"wait_event": "io:table"}, Value: 1.5}},
		"my_t_size": {
			{Labels: map[string]string{"schema": "shop", "table": "orders", "component": "data_length"}, Value: 100},
			{Labels: map[string]string{"schema": "shop", "table": "orders", "component": "index_length"}, Value: 10},
		},
		"my_t_rows": {{Labels: map[string]string{"schema": "shop", "table": "orders"}, Value: 7}},
	}, series: map[string][]Series{}}
	out := &DatabaseInstance{}
	if id := fillMySQL(out, b); id != "abc" || !out.Up || out.System != "mysql" || *out.MaxConnections != 60 {
		t.Fatalf("instance: id %q %+v", id, out)
	}
	if len(out.Connections) != 2 || out.Connections[0].State != "idle" || *out.Connections[0].LongestTxSec != 12 || out.Connections[1].State != "active" {
		t.Errorf("connections: %+v", out.Connections)
	}
	if len(out.Tables) != 1 || *out.Tables[0].SizeBytes != 100 || *out.Tables[0].IndexBytes != 10 || *out.Tables[0].LiveRows != 7 {
		t.Errorf("tables: %+v", out.Tables)
	}
	if len(out.Waits) != 1 || out.Waits[0].Name != "io:table" {
		t.Errorf("waits: %+v", out.Waits)
	}
}

func TestASQLServerInstanceFillsThePage(t *testing.T) {
	b := &batch{samples: map[string][]Sample{
		"ms_up":       {{Labels: map[string]string{"namespace": "lab", "server_id": "def"}, Value: 1}},
		"ms_max_conn": {{Value: 32767}},
		"ms_conn": {
			{Labels: map[string]string{"state": "idle in transaction", "user": "app", "app": "api", "database": "shop"}, Value: 1},
			{Labels: map[string]string{"state": "active", "user": "app", "app": "api", "database": "shop"}, Value: 4},
		},
		"ms_conn_tx": {{Labels: map[string]string{"state": "idle in transaction", "user": "app", "app": "api", "database": "shop"}, Value: 30}},
		"ms_waits":   {{Labels: map[string]string{"wait_event": "Lock:LCK_M_X"}, Value: 0.8}},
		"ms_t_size": {
			{Labels: map[string]string{"database": "shop", "schema": "dbo", "table": "orders", "component": "data"}, Value: 100},
			{Labels: map[string]string{"database": "shop", "schema": "dbo", "table": "orders", "component": "index"}, Value: 20},
		},
	}, series: map[string][]Series{}}
	out := &DatabaseInstance{}
	if id := fillMSSQL(out, b); id != "def" || out.System != "mssql" || !out.Up {
		t.Fatalf("instance: %q %+v", id, out)
	}
	if len(out.Connections) != 2 || out.Connections[0].State != "active" || out.Connections[1].LongestTxSec == nil || *out.Connections[1].LongestTxSec != 30 {
		t.Errorf("connections: %+v", out.Connections)
	}
	if len(out.Tables) != 1 || out.Tables[0].Schema != "dbo" || *out.Tables[0].IndexBytes != 20 {
		t.Errorf("tables: %+v", out.Tables)
	}
	if len(out.Waits) != 1 || out.Waits[0].Name != "Lock:LCK_M_X" {
		t.Errorf("waits: %+v", out.Waits)
	}
}
