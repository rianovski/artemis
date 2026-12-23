package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

// Three environments run the same statement on one server, monitored in one
// project: a span of another project finds the query of the database it names,
// and only in the projects it is given.
func TestQueryMatchLooksInTheOtherProjectsOfTheCluster(t *testing.T) {
	const statement = "SELECT id FROM orders WHERE customer = $1"
	uat, sit := Workspace{Cluster: demo.Cluster, Project: "shop-uat"}, Workspace{Cluster: demo.Cluster, Project: "shop-sit"}
	elsewhere := Workspace{Cluster: "other-cluster", Project: "shop-sit"}
	row := func(database, id string) Sample {
		return Sample{Labels: map[string]string{"db_instance": "pg", "datname": database, "queryid": id}, Value: 1}
	}
	match := func(database string, also ...Workspace) (*QueryMatch, *fakeLogsTraces) {
		t.Helper()
		f := &fakeLogsTraces{trace: traceFixture()}
		for i := range f.trace.Trace.ResourceSpans {
			rs := &f.trace.Trace.ResourceSpans[i]
			rs.Resource.Attributes = []otlpAttribute{attr("k8s.cluster.name", uat.Cluster), attr("artemis.project", uat.Project), attr("service.name", "orders")}
			for j := range rs.ScopeSpans[0].Spans {
				rs.ScopeSpans[0].Spans[j].Attributes = []otlpAttribute{attr("db.statement", "SELECT id FROM orders WHERE customer = ?"), attr("db.name", database)}
			}
		}
		f.instant = []rule{{contains: `project="shop-sit"`, samples: []Sample{row("sit", "1"), row("uat", "2"), row("stg", "3")}}}
		var lines []LogEntry
		for _, id := range []string{"1", "2", "3"} {
			lines = append(lines, LogEntry{Time: time.Now(), Line: `queryid="` + id + `" querytext="` + statement + `"`})
		}
		f.streams = []LogStream{{Lines: lines}}
		r, _ := ParseRange("24h")
		got, err := NewService(f).QueryMatchOf(context.Background(), uat, also, r, "0af7651916cd43dd8448eb211c80319c", "c")
		if err != nil {
			t.Fatal(err)
		}
		return got, f
	}

	got, _ := match("uat", uat, elsewhere, sit)
	if !got.Exact || got.Project != "shop-sit" || len(got.Queries) != 1 || got.Queries[0].QueryID != "2" {
		t.Fatalf("other project = %+v", got)
	}
	// A project the caller may not open is not passed, so it is not read.
	got, f := match("uat")
	if len(got.Queries) != 0 || got.Project != "" {
		t.Fatalf("a project that was not given matched: %+v", got)
	}
	for _, q := range append(f.asked, f.logQL...) {
		if strings.Contains(q, "shop-sit") {
			t.Fatalf("a project that was not given was read: %s", q)
		}
	}
	// Another cluster's project of the same name is not read either.
	if got, _ = match("uat", elsewhere); len(got.Queries) != 0 {
		t.Fatalf("another cluster matched: %+v", got)
	}
	if got.Monitored != "" {
		t.Fatalf("an unmonitored database reads as monitored: %+v", got)
	}
	// The same statement in a database the span does not name is not its query.
	for _, database := range []string{"billing", ""} {
		if got, _ = match(database, sit); len(got.Queries) != 0 {
			t.Fatalf("database %q matched %+v", database, got)
		}
	}
}

// The parameters of .NET's Npgsql are named; the database numbers them. And a
// query the agent does not send says so when its database is monitored.
func TestQueryMatchOfNamedParametersAndUnsentQueries(t *testing.T) {
	const text = `SELECT p.id FROM orders.notifications AS p WHERE NOT (p.is_deleted) AND p.tenant_id = $1 LIMIT $3 OFFSET $2`
	match := func(statement string) *QueryMatch {
		t.Helper()
		f := &fakeLogsTraces{trace: traceFixture()}
		for i := range f.trace.Trace.ResourceSpans {
			for j := range f.trace.Trace.ResourceSpans[i].ScopeSpans[0].Spans {
				f.trace.Trace.ResourceSpans[i].ScopeSpans[0].Spans[j].Attributes = []otlpAttribute{attr("db.query.text", statement), attr("db.namespace", "orders")}
			}
		}
		f.instant = []rule{{contains: "pg_stat_statements", samples: []Sample{{Labels: map[string]string{"db_instance": "pg", "datname": "orders", "queryid": "1"}, Value: 1}}}}
		f.streams = []LogStream{{Lines: []LogEntry{{Time: time.Now(), Line: `queryid="1" querytext="` + text + `"`}}}}
		r, _ := ParseRange("24h")
		got, err := NewService(f).QueryMatchOf(context.Background(), demo, nil, r, "0af7651916cd43dd8448eb211c80319c", "c")
		if err != nil {
			t.Fatal(err)
		}
		return got
	}
	if got := match("SELECT p.id\nFROM orders.notifications AS p\nWHERE NOT (p.is_deleted) AND p.tenant_id = @tenantId\nLIMIT @p3 OFFSET @p"); !got.Exact || got.Monitored != "" {
		t.Fatalf("named parameters = %+v", got)
	}
	if got := match("SELECT count(*)::int FROM orders.other AS p WHERE p.tenant_id = @tenantId"); len(got.Queries) != 0 || got.Monitored != "orders" {
		t.Fatalf("unsent query = %+v", got)
	}
}

// Reads go to a replica nobody monitors: the primary's queries on the same
// table are not the span's, and the note names the server.
func TestQueryMatchNamesAnUnmonitoredServer(t *testing.T) {
	match := func(address, server string) *QueryMatch {
		t.Helper()
		f := &fakeLogsTraces{trace: traceFixture()}
		for i := range f.trace.Trace.ResourceSpans {
			for j := range f.trace.Trace.ResourceSpans[i].ScopeSpans[0].Spans {
				f.trace.Trace.ResourceSpans[i].ScopeSpans[0].Spans[j].Attributes = []otlpAttribute{
					attr("db.query.text", "SELECT count(*) FROM notes WHERE owner = @p"), attr("db.namespace", "pay"), attr("server.address", address)}
			}
		}
		f.instant = []rule{
			{contains: "pg_settings_max_connections", samples: []Sample{{Labels: map[string]string{"server": server}, Value: 1}}},
			{contains: "pg_stat_statements", samples: []Sample{{Labels: map[string]string{"db_instance": "pg", "datname": "pay", "queryid": "1"}, Value: 1}}},
		}
		f.streams = []LogStream{{Lines: []LogEntry{{Time: time.Now(), Line: `queryid="1" querytext="SELECT id, body FROM notes WHERE kind = $1"`}}}}
		r, _ := ParseRange("24h")
		got, err := NewService(f).QueryMatchOf(context.Background(), demo, nil, r, "0af7651916cd43dd8448eb211c80319c", "c")
		if err != nil {
			t.Fatal(err)
		}
		return got
	}
	if got := match("10.0.0.39", "10.0.0.37:5432"); got.Server != "10.0.0.39" || len(got.Queries) != 0 {
		t.Fatalf("replica = %+v", got)
	}
	// The monitored server, or one that cannot be told apart, keeps the candidates.
	for _, server := range []string{"10.0.0.39:5432", "pay.postgres.example.com:5432"} {
		if got := match("10.0.0.39", server); got.Server != "" || len(got.Queries) != 1 || got.Exact {
			t.Fatalf("%s = %+v", server, got)
		}
	}
	if got := match("pay-replica.example.com", "10.0.0.37:5432"); got.Server != "" || len(got.Queries) != 1 {
		t.Fatalf("host name = %+v", got)
	}
}

func TestDatabaseOfASpan(t *testing.T) {
	for want, attrs := range map[string]map[string]string{
		"shop": {"db.name": "shop", "db.namespace": "x"}, "orders": {"db.namespace": "orders|public"}, "": {},
	} {
		if got := databaseOf(attrs); got != want {
			t.Errorf("%v = %q, want %q", attrs, got, want)
		}
	}
}

// A statement the agent first saw after it ran has a counter that has not
// grown: the page leaves it out, a span still finds it.
func TestMatchableQueriesKeepAStatementThatRanOnce(t *testing.T) {
	f := &fakeLogsTraces{}
	f.instant = []rule{{contains: "topk", samples: []Sample{{Labels: map[string]string{"db_instance": "pg", "datname": "d", "queryid": "1"}, Value: 0}}}}
	r, _ := ParseRange("24h")
	got, err := NewService(f).matchableQueries(context.Background(), demo, r)
	if err != nil || len(got.Queries) != 1 || got.Queries[0].MeanMs != nil {
		t.Fatalf("queries = %+v, %v", got, err)
	}
	for _, q := range f.asked {
		if strings.HasPrefix(q, "topk") && strings.Contains(q, "> 0") {
			t.Fatalf("a match leaves out statements that have not grown: %s", q)
		}
	}
}

// A text only sent earlier in the day is still found, and that day's read asks
// for the queries of the span's database alone.
func TestQueryMatchReadsOlderTextsOfTheSpansDatabase(t *testing.T) {
	now := time.Date(2026, 12, 23, 8, 0, 0, 0, time.UTC)
	f := &textLoki{now: now, age: map[string]time.Duration{"1": 5 * time.Hour, "2": 5 * time.Hour}}
	f.trace = traceFixture()
	for i := range f.trace.Trace.ResourceSpans {
		for j := range f.trace.Trace.ResourceSpans[i].ScopeSpans[0].Spans {
			f.trace.Trace.ResourceSpans[i].ScopeSpans[0].Spans[j].Attributes = []otlpAttribute{attr("db.query.text", "SELECT number_one"), attr("db.namespace", "pay")}
		}
	}
	f.text = map[string]string{"1": "SELECT number_one", "2": "SELECT number_two"}
	f.instant = []rule{{contains: "pg_stat_statements", samples: []Sample{
		{Labels: map[string]string{"db_instance": "pg", "datname": "pay", "queryid": "1"}, Value: 1},
		{Labels: map[string]string{"db_instance": "pg", "datname": "other", "queryid": "2"}, Value: 1}}}}
	r, _ := ParseRange("24h")
	got, err := NewService(f).WithClock(func() time.Time { return now }).QueryMatchOf(context.Background(), demo, nil, r, "0af7651916cd43dd8448eb211c80319c", "c")
	if err != nil || !got.Exact || len(got.Queries) != 1 || got.Queries[0].QueryID != "1" {
		t.Fatalf("match = %+v, %v", got, err)
	}
	if last := f.patterns[len(f.patterns)-1]; last != "^(1)$" {
		t.Fatalf("the day's read asked for %s", last)
	}
}
