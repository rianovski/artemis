package artemis

import (
	"regexp"
	"strings"
	"testing"
)

func TestStatementPatternMatchesTheSentStatement(t *testing.T) {
	normalized := "SELECT id, total FROM orders WHERE customer_id = $1 AND status = $2 ORDER BY created_at DESC"
	re := regexp.MustCompile("^(?:" + statementPattern(normalized) + ")$")
	for _, sent := range []string{
		"SELECT id, total FROM orders WHERE customer_id = 42 AND status = 'paid' ORDER BY created_at DESC",
		"select id, total\n  from orders where customer_id = $1 and status = $2 order by created_at desc limit 10",
	} {
		if !re.MatchString(sent) {
			t.Errorf("does not match %q", sent)
		}
	}
	for _, other := range []string{"SELECT id FROM customers WHERE id = 1", "UPDATE orders SET status = 'x'"} {
		if re.MatchString(other) {
			t.Errorf("matches another statement %q", other)
		}
	}
	if statementPattern("SELECT 1") != "" {
		t.Error("a statement too short to tell apart gives no pattern")
	}
	long := "SELECT " + strings.Repeat("column_name, ", 40) + "x FROM t WHERE a = $1"
	if p := statementPattern(long); !strings.HasSuffix(p, ".*") || strings.Contains(p, "FROM") {
		t.Errorf("a long statement is compared by its opening only: %s", p)
	}
	if strings.Contains(statementPattern(`SELECT "a" FROM b WHERE c = $1`), `"a"`) && !strings.Contains(quote(statementPattern(`SELECT "a" FROM b WHERE c = $1`)), `\"a\"`) {
		t.Error("quotes survive TraceQL quoting")
	}

	for text, want := range map[string]string{
		"SELECT id FROM public.executions WHERE shard_id = $1": "SELECT executions",
		`INSERT INTO "buffered_events" (a) VALUES ($1)`:        "INSERT buffered_events",
		"update ONLY orders set x = $1":                        "UPDATE orders",
		"DELETE FROM s.t WHERE a = $1":                         "DELETE t",
		"WITH x AS (SELECT 1) SELECT * FROM x":                 " ",
	} {
		op, table := statementTable(text)
		if op+" "+table != want {
			t.Errorf("%q: %q %q, want %q", text, op, table, want)
		}
	}
	q := queryServicesTraceQL(Workspace{Cluster: "c", Project: "p"}, "SELECT id FROM executions WHERE shard_id = $1 AND x = $2")
	for _, part := range []string{`span.db.statement =~`, `span.db.query.text =~`, `span.db.operation.name = "SELECT" && span.db.collection.name =~`, `by (resource.service.name)`} {
		if !strings.Contains(q, part) {
			t.Errorf("TraceQL lacks %s: %s", part, q)
		}
	}
}
