package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"
)

func TestAzureSearchBecomesQuotedKQL(t *testing.T) {
	f, err := azureSearch(`service:app -service:other level:error -pod:"w1" bo"om or 1==1 //`, azureLogColumns, []string{"message"}, nil)
	if err != nil {
		t.Fatal(err)
	}
	if !f.keep("App") || f.keep("other") || f.keep("third") {
		t.Fatalf("service terms %v %v", f.only, f.not)
	}
	kql := f.kql()
	for _, want := range []string{`level in~ ("error")`, `host !in~ ("w1")`, `message contains "bo\"om"`, `message contains "or"`, `message contains "1==1"`} {
		if !strings.Contains(kql, want) {
			t.Fatalf("kql %q lacks %q", kql, want)
		}
	}
	if _, err := azureSearch("namespace:x", azureLogColumns, nil, nil); !errors.Is(err, ErrInvalidSearch) {
		t.Fatalf("unknown key: %v", err)
	}
	f, err = azureSearch("duration:>1.5s -duration:<20ms status:error", azureSpanColumns, []string{"Name"}, nil)
	if err != nil {
		t.Fatal(err)
	}
	if kql := f.kql(); !strings.Contains(kql, "DurationMs > 1500") || !strings.Contains(kql, "not(DurationMs < 20)") || !strings.Contains(kql, `status in~ ("error")`) {
		t.Fatalf("kql %q", kql)
	}
	if got := kqlString("a\\b\"c\nd"); got != `"a\\b\"c d"` {
		t.Fatalf("kqlString %s", got)
	}
}

// fakeLogAnalytics answers Log Analytics queries with canned rows and
// records them.
type fakeLogAnalytics struct {
	mu      sync.Mutex
	queries []string
}

func (f *fakeLogAnalytics) server(t *testing.T) *httptest.Server {
	return httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasSuffix(r.URL.Path, "/oauth2/v2.0/token") {
			_ = json.NewEncoder(w).Encode(map[string]any{"access_token": "t", "expires_in": 3600})
			return
		}
		var body struct {
			Query string `json:"query"`
		}
		_ = json.NewDecoder(r.Body).Decode(&body)
		f.mu.Lock()
		f.queries = append(f.queries, strings.TrimPrefix(r.URL.Path, "/v1/workspaces/")+"|"+body.Query)
		f.mu.Unlock()
		columns := []map[string]string{{"name": "TimeGenerated"}, {"name": "_ResourceId"}, {"name": "level"}, {"name": "host"}, {"name": "message"}, {"name": "trace"}}
		rows := [][]any{}
		switch {
		case strings.Contains(body.Query, "AppServiceConsoleLogs") && strings.Contains(body.Query, "take"):
			rows = append(rows, []any{"2026-12-16T03:00:02Z", "/subscriptions/00000000-0000-0000-0000-000000000001/resourcegroups/rg/providers/microsoft.web/sites/b", "error", "w1", "boom", ""},
				[]any{"2026-12-16T03:00:01Z", "/subscriptions/00000000-0000-0000-0000-000000000001/resourcegroups/rg/providers/microsoft.web/sites/a", "info", "w2", "hello", ""})
		case strings.Contains(body.Query, "AppTraces") && strings.Contains(body.Query, "take"):
			rows = append(rows, []any{"2026-12-16T03:00:03Z", "/subscriptions/00000000-0000-0000-0000-000000000001/resourcegroups/rg/providers/microsoft.insights/components/a", "warn", "w2", "slow", "0af7651916cd43dd8448eb211c80319c"})
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"tables": []any{map[string]any{"columns": columns, "rows": rows}}})
	}))
}

func TestAzureLogsAskOneQueryPerWorkspaceAndKeepAnswers(t *testing.T) {
	fake := &fakeLogAnalytics{}
	server := fake.server(t)
	defer server.Close()
	now := time.Date(2026, 12, 16, 3, 0, 10, 0, time.UTC)
	m := NewAzureMonitor(AzureMonitorConfig{TenantID: "tn", ClientID: "c", ClientSecret: "s"})
	m.login, m.now = server.URL, func() time.Time { return now }
	l := NewAzureLogs(m)
	l.api = server.URL
	siteA, siteB := "/subscriptions/00000000-0000-0000-0000-000000000001/resourcegroups/rg/providers/microsoft.web/sites/a", "/subscriptions/00000000-0000-0000-0000-000000000001/resourcegroups/rg/providers/microsoft.web/sites/b"
	component := "/subscriptions/00000000-0000-0000-0000-000000000001/resourcegroups/rg/providers/microsoft.insights/components/a"
	graphs := 0
	l.graph = func(_ context.Context, q string) ([]map[string]any, error) {
		graphs++
		switch {
		case strings.Contains(q, "operationalinsights"):
			return []map[string]any{{"id": "/ws/logs", "customer": "logs-ws"}, {"id": "/ws/ai", "customer": "ai-ws"}}, nil
		case strings.Contains(q, "microsoft.insights/components"):
			return []map[string]any{{"id": component, "name": "a", "workspace": "/ws/ai"}}, nil
		default:
			return []map[string]any{{"id": siteA, "name": "a", "insights": component}, {"id": siteB, "name": "b", "insights": ""}}, nil
		}
	}
	diag := 0
	l.diagnostics = func(_ context.Context, id string) ([]string, error) {
		diag++
		return []string{"/ws/logs"}, nil
	}
	items := []AzureCatalogItem{{ID: siteA, Name: "a", Type: "microsoft.web/sites"}, {ID: siteB, Name: "b", Type: "microsoft.web/sites"},
		{ID: "/subscriptions/00000000-0000-0000-0000-000000000001/resourcegroups/rg/providers/microsoft.compute/virtualmachines/vm", Name: "vm", Type: "microsoft.compute/virtualmachines"}}
	r := Range{Key: "1h", Duration: time.Hour, Step: time.Minute}
	logs, err := l.Logs(context.Background(), Workspace{Cluster: "azure", Project: "x"}, items, r, LogFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if len(logs.Lines) != 3 || logs.Lines[0].Message != "slow" || logs.Lines[0].Service != "a" || logs.Lines[0].TraceID == "" || logs.Lines[1].Service != "b" {
		t.Fatalf("lines %+v", logs.Lines)
	}
	if strings.Join(logs.Services, ",") != "a,b" {
		t.Fatalf("services %v", logs.Services)
	}
	// Lines and volume, each: diagnostic logs (both sites, one query),
	// Application Insights (a), and b's HTTP log (b has no Insights).
	if len(fake.queries) != 6 {
		t.Fatalf("%d queries: %v", len(fake.queries), fake.queries)
	}
	for _, q := range fake.queries {
		isHTTP := strings.Contains(q, "AppServiceHTTPLogs")
		if strings.HasPrefix(q, "logs-ws/query|") && !isHTTP && (!strings.Contains(q, siteA) || !strings.Contains(q, siteB)) {
			t.Fatalf("one query per workspace, both sites: %s", q)
		}
		if isHTTP && (strings.Contains(q, siteA) || strings.Contains(q, "CsUriQuery") || strings.Contains(q, "Cookie")) {
			t.Fatalf("HTTP log query reads a site with Insights or the query string: %s", q)
		}
		if strings.Contains(q, "virtualmachines") {
			t.Fatalf("a VM has no App Service logs: %s", q)
		}
	}
	// Read again within the keep: no new query, no new lookups.
	now = now.Add(10 * time.Second)
	if _, err := l.Logs(context.Background(), Workspace{Cluster: "azure", Project: "x"}, items, r, LogFilter{}); err != nil {
		t.Fatal(err)
	}
	if len(fake.queries) != 6 || graphs != 3 || diag != 2 {
		t.Fatalf("queries %d graphs %d diag %d", len(fake.queries), graphs, diag)
	}
	// The search's service term leaves the other site out of the queries.
	now = now.Add(time.Minute)
	if _, err := l.Logs(context.Background(), Workspace{Cluster: "azure", Project: "x"}, items, r, LogFilter{Query: "service:b"}); err != nil {
		t.Fatal(err)
	}
	for _, q := range fake.queries[6:] {
		if strings.Contains(q, siteA) || strings.HasPrefix(q, "ai-ws|") {
			t.Fatalf("service:b read a: %s", q)
		}
	}
}

func TestAzureTraceOfBuildsTheTree(t *testing.T) {
	rows := []map[string]any{
		{"skind": "server", "Id": "r1", "ParentId": "op", "Name": "GET /orders", "_site": "api", "TimeGenerated": "2026-12-16T03:00:00Z", "DurationMs": 120.0, "Success": true, "ResultCode": "200", "Url": "https://x/orders"},
		{"skind": "client", "Id": "d1", "ParentId": "r1", "Name": "", "dtype": "SQL", "target": "db.x", "_site": "api", "TimeGenerated": "2026-12-16T03:00:00.010Z", "DurationMs": 80.0, "Success": false, "ResultCode": "1205", "Data": "select 1"},
		{"skind": "exception", "ParentId": "d1", "ExceptionType": "SqlException", "OuterMessage": "deadlock", "TimeGenerated": "2026-12-16T03:00:00.090Z"},
		{"skind": "log", "Message": "retrying", "SeverityLevel": 2.0, "_site": "api", "TimeGenerated": "2026-12-16T03:00:00.050Z"},
	}
	d, err := azureTraceOf("0af7651916cd43dd8448eb211c80319c", rows)
	if err != nil {
		t.Fatal(err)
	}
	if len(d.Spans) != 2 || d.Spans[0].ID != "r1" || d.Spans[0].ParentID != "" || d.Spans[1].Depth != 1 || d.Spans[1].StartMs != 10 {
		t.Fatalf("spans %+v", d.Spans)
	}
	if d.Spans[1].Name != "SQL db.x" || !d.Spans[1].Error || len(d.Spans[1].Events) != 1 || d.Spans[1].Events[0].Attributes["exception.type"] != "SqlException" {
		t.Fatalf("dependency %+v", d.Spans[1])
	}
	if d.Spans[0].SelfMs != 40 || d.DurationMs != 120 {
		t.Fatalf("self %v duration %v", d.Spans[0].SelfMs, d.DurationMs)
	}
	if len(d.Logs) != 1 || d.Logs[0].Level != "warn" {
		t.Fatalf("logs %+v", d.Logs)
	}
	if _, err := azureTraceOf("x", nil); !errors.Is(err, ErrNotFound) {
		t.Fatalf("empty trace: %v", err)
	}
}
