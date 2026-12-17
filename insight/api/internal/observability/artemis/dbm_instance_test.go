package artemis

import (
	"context"
	"encoding/base64"
	"strconv"
	"strings"
	"testing"
	"time"
)

func TestParseDBOLineReadsBlockers(t *testing.T) {
	l := parseDBOLine(time.Unix(0, 0), `datname="lab" pid="1084" user="postgres" state="active" wait_time="10.000257969s" wait_event_name="Lock:transactionid" blocked_by_pids="[1086 1090]" queryid="43"`)
	if l.pid != "1084" || l.queryID != "43" || len(l.blockers) != 2 || l.blockers[1] != "1090" || l.waitMs == nil || *l.waitMs < 10000 {
		t.Fatalf("line = %+v", l)
	}
	if l := parseDBOLine(time.Unix(0, 0), `pid="2" blocked_by_pids="[7,8]"`); len(l.blockers) != 2 || l.blockers[0] != "7" {
		t.Fatalf("comma blockers = %v", l.blockers)
	}
	if l := parseDBOLine(time.Unix(0, 0), `pid="1" blocked_by_pids="[]"`); len(l.blockers) != 0 {
		t.Fatalf("no blockers = %v", l.blockers)
	}
}

// 1085 holds a row lock (idle in transaction, known only from its query
// sample); 1086 waits on it and 1084 waits on 1086.
func TestBlockingTreeNestsWaitersUnderTheHolder(t *testing.T) {
	at := time.Unix(100, 0)
	blocked := []dboLine{
		{time: at, pid: "1086", queryID: "2", blockers: []string{"1085"}},
		{time: at, pid: "1084", queryID: "3", blockers: []string{"1086"}},
	}
	samples := map[string]dboLine{"1085": {pid: "1085", queryID: "1", state: "idle in transaction"}}
	roots := blockingTree(blocked, samples)
	if len(roots) != 1 || roots[0].PID != "1085" || roots[0].State != "idle in transaction" || roots[0].QueryID != "1" {
		t.Fatalf("roots = %+v", roots)
	}
	if len(roots[0].Children) != 1 || roots[0].Children[0].PID != "1086" || len(roots[0].Children[0].Children) != 1 || roots[0].Children[0].Children[0].PID != "1084" {
		t.Fatalf("tree = %+v", roots[0])
	}
}

func TestBlockingTreeCutsADeadlockCycle(t *testing.T) {
	roots := blockingTree([]dboLine{{pid: "1", blockers: []string{"2"}}, {pid: "2", blockers: []string{"1"}}}, nil)
	if len(roots) != 1 || len(roots[0].Children) != 1 || len(roots[0].Children[0].Children) != 0 {
		t.Fatalf("roots = %+v", roots)
	}
}

func TestPassesSplitOnGaps(t *testing.T) {
	at := time.Unix(100, 0)
	got := passes([]dboLine{{time: at.Add(15 * time.Second)}, {time: at}, {time: at.Add(100 * time.Millisecond)}}, 2*time.Second)
	if len(got) != 2 || len(got[0]) != 2 || len(got[1]) != 1 {
		t.Fatalf("passes = %d", len(got))
	}
}

func TestWaitNameCallsNoWaitCPU(t *testing.T) {
	if waitName(map[string]string{}) != "CPU" || waitName(map[string]string{"wait_event_type": "Lock", "wait_event": "tuple"}) != "Lock:tuple" {
		t.Fatal("wait names")
	}
}

func TestDatabaseInstanceRejectsSelectorInjection(t *testing.T) {
	r, _ := ParseRange("1h")
	if _, err := NewService(&fakeQuerier{}).DatabaseInstanceOf(context.Background(), demo, r, `lab"} or {x="`); err != ErrInvalidQuery {
		t.Fatalf("err = %v", err)
	}
}

func TestDatabaseInstanceScopesEveryQuery(t *testing.T) {
	f := &fakeQuerier{instant: []rule{{contains: "pg_up", samples: []Sample{{Labels: map[string]string{"namespace": "db", "server_id": "abc"}, Value: 1}}}}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).DatabaseInstanceOf(context.Background(), demo, r, "lab")
	if err != nil || !got.Up || got.Namespace != "db" {
		t.Fatalf("got %+v err %v", got, err)
	}
	for _, q := range f.asked {
		if !containsAll(q, `cluster="shop-k3s"`, `db_instance="lab"`) {
			t.Fatalf("unscoped: %s", q)
		}
	}
}

func containsAll(s string, parts ...string) bool {
	for _, p := range parts {
		if !strings.Contains(s, p) {
			return false
		}
	}
	return true
}

// Estimates move with statistics; only a new shape is a new plan.
func TestPlanVersionsGroupByShape(t *testing.T) {
	line := func(op string, cost float64) string {
		plan := `{"plan":{"operation":"Limit","details":{"estimatedCost":0.5},"children":[{"operation":"` + op + `","details":{"alias":"o","estimatedCost":` + strconv.FormatFloat(cost, 'f', 1, 64) + `,"estimatedRows":10}}]}}`
		return `schema="lab" digest="1" explain_plan_output="` + base64.StdEncoding.EncodeToString([]byte(plan)) + `"`
	}
	at := time.Unix(1000, 0)
	got := planVersions([]LogStream{{Lines: []LogEntry{
		{Time: at.Add(3 * time.Minute), Line: line("Seq Scan", 900)},
		{Time: at.Add(2 * time.Minute), Line: line("Index Scan", 8)},
		{Time: at.Add(time.Minute), Line: line("Index Scan", 9)},
		{Time: at, Line: `explain_plan_output="not base64!"`},
	}}})
	if len(got) != 2 || got[0].Count != 1 || got[1].Count != 2 {
		t.Fatalf("versions = %+v", got)
	}
	if !strings.Contains(string(got[0].Plan), "Seq Scan") || *got[0].Cost != 900.5 || *got[1].Cost != 8.5 || !got[1].FirstSeen.Equal(at.Add(time.Minute).UTC()) {
		t.Fatalf("latest = %s cost %v / %v first %v", got[0].Plan, *got[0].Cost, *got[1].Cost, got[1].FirstSeen)
	}
}

// The page reads the agent's latest checks, with the fix for a failing one,
// and every LogQL keeps the workspace and the instance's server.
func TestDatabaseInstanceSetupAndBlocking(t *testing.T) {
	at := time.Unix(1_800_000_000, 0)
	f := &fakeLogsTraces{fakeQuerier: fakeQuerier{instant: []rule{{contains: "pg_up", samples: []Sample{{Labels: map[string]string{"namespace": "db", "server_id": "abc"}, Value: 1}}}}},
		streams: []LogStream{{Lines: []LogEntry{
			{Time: at.Add(-2 * time.Hour), Line: `check="ExplainFunction" result="true" value=""`},
			{Time: at, Line: `check="ExplainFunction" result="false" value=""`},
			{Time: at, Line: `check="TrackIoTiming" result="true" value="on"`},
			{Time: at, Line: `check="AlloyVersion" result="true" value="artemis-sensor v0.17.2"`},
			{Time: at, Line: `pid="10" state="idle in transaction" queryid="1" blocked_by_pids="[]"`},
			{Time: at, Line: `pid="11" state="active" queryid="2" wait_event_name="Lock:transactionid" blocked_by_pids="[10]"`},
		}}}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).WithClock(func() time.Time { return at }).DatabaseInstanceOf(context.Background(), demo, r, "lab")
	if err != nil {
		t.Fatal(err)
	}
	if got.AgentVersion != "v0.17.2" || len(got.Setup) != 2 || got.Setup[0].Name != "TrackIoTiming" || !got.Setup[0].OK || got.Setup[1].OK || got.Setup[1].Fix == "" {
		t.Fatalf("setup %+v version %q", got.Setup, got.AgentVersion)
	}
	if len(got.Blocking) != 1 || got.Blocking[0].Roots[0].PID != "10" || got.Blocking[0].Roots[0].Children[0].PID != "11" {
		t.Fatalf("blocking %+v", got.Blocking)
	}
	for _, q := range f.logQL {
		if !containsAll(q, `cluster="shop-k3s"`, `project="shop-platform"`) || (strings.Contains(q, "activity") || strings.Contains(q, "health_status")) && !strings.Contains(q, `server_id="abc"`) {
			t.Fatalf("unscoped LogQL: %s", q)
		}
	}
}

func TestMatchQueriesPrefersTheStatementThenTheTable(t *testing.T) {
	row := func(id, text string) QueryMetricRow {
		return QueryMetricRow{StatementRow: StatementRow{QueryID: id, Text: text}}
	}
	queries := []QueryMetricRow{
		row("1", "SELECT id FROM orders WHERE customer = $1"),
		row("2", "SELECT id FROM orders WHERE customer = $1 AND status = $2"),
		row("3", "UPDATE orders SET status = $1 WHERE id = $2"),
	}
	got := matchQueries(queries, "select id from orders where customer = 42 and status = 'paid'", "", "")
	if !got.Exact || len(got.Queries) != 2 || got.Queries[0].QueryID != "2" {
		t.Fatalf("statement match = %+v", got)
	}
	got = matchQueries(queries, "", "UPDATE", "public.orders")
	if got.Exact || len(got.Queries) != 0 {
		t.Fatalf("schema-qualified table should be cut by statementOf, not here: %+v", got)
	}
	_, op, table := statementOf(map[string]string{"db.operation.name": "update", "db.collection.name": "public.orders"})
	got = matchQueries(queries, "", op, table)
	if got.Exact || len(got.Queries) != 1 || got.Queries[0].QueryID != "3" {
		t.Fatalf("table match = %+v", got)
	}
	if got := matchQueries(queries, "DELETE FROM carts WHERE id = 1", "", ""); len(got.Queries) != 0 {
		t.Fatalf("unrelated = %+v", got)
	}
}
