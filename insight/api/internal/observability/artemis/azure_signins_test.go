package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

type fakeSignIns struct {
	list  []AzureSignIn
	ready bool
	err   error
	reads int
}

func (f *fakeSignIns) SignInsReady(context.Context) (bool, error) { return f.ready, f.err }

func (f *fakeSignIns) SignIns(_ context.Context, start, end time.Time) ([]AzureSignIn, error) {
	f.reads++
	out := []AzureSignIn{}
	for _, s := range f.list {
		if s.At.After(start) && !s.At.After(end) {
			out = append(out, s)
		}
	}
	return out, nil
}

func kqlTable(columns []string, rows ...[]any) any {
	named := []map[string]string{}
	for _, c := range columns {
		named = append(named, map[string]string{"name": c})
	}
	return map[string]any{"tables": []any{map[string]any{"columns": named, "rows": rows}}}
}

// azureLogsServer is a Log Analytics whose answers depend on the workspace.
func azureLogsServer(t *testing.T, answer func(workspace, kql string) (int, any)) (*AzureLogs, *AzureMonitor) {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasSuffix(r.URL.Path, "/oauth2/v2.0/token") {
			_ = json.NewEncoder(w).Encode(map[string]any{"access_token": "t", "expires_in": 3600})
			return
		}
		var body struct {
			Query string `json:"query"`
		}
		_ = json.NewDecoder(r.Body).Decode(&body)
		status, out := answer(strings.TrimSuffix(strings.TrimPrefix(r.URL.Path, "/v1/workspaces/"), "/query"), body.Query)
		w.WriteHeader(status)
		_ = json.NewEncoder(w).Encode(out)
	}))
	t.Cleanup(srv.Close)
	m := NewAzureMonitor(AzureMonitorConfig{TenantID: "t", ClientID: "c", ClientSecret: "s"})
	m.login, m.management = srv.URL, srv.URL
	l := NewAzureLogs(m)
	l.api = srv.URL
	return l, m
}

func TestSignInsAreReadWhereAWorkspaceHoldsThem(t *testing.T) {
	asked := map[string][]string{}
	l, m := azureLogsServer(t, func(workspace, kql string) (int, any) {
		asked[workspace] = append(asked[workspace], kql)
		switch workspace {
		case "ws-none":
			return 400, map[string]any{"error": map[string]any{"message": "'take' operator: Failed to resolve table or column expression named 'SigninLogs'"}}
		case "ws-closed":
			return 403, map[string]any{"error": map[string]any{"message": "The provided credentials have insufficient access"}}
		}
		if strings.HasPrefix(kql, "SigninLogs | take 1") {
			return 200, kqlTable([]string{"TimeGenerated"}, []any{"2026-12-15T09:00:00Z"})
		}
		return 200, kqlTable([]string{"account", "app", "ip", "country", "protocol", "risk", "n", "at", "failures"},
			[]any{"ana@example.com", "no", "203.0.113.9", "br", "deviceCode", "high", 2, "2026-12-15T09:55:00.5Z", 7},
			[]any{"Shop deploy", "yes", "198.51.100.4", "ID", "", "hidden", 1, "2026-12-15T09:50:00Z", 0})
	})
	l.graph = func(_ context.Context, query string) ([]map[string]any, error) {
		if !strings.Contains(query, "operationalinsights") {
			return nil, nil
		}
		// Two workspaces are sent the same log.
		return []map[string]any{{"id": "a", "customer": "ws-none"}, {"id": "b", "customer": "ws-closed"}, {"id": "c", "customer": "ws-1"}, {"id": "d", "customer": "ws-2"}}, nil
	}
	m.now = func() time.Time { return ruleNow }
	if ready, err := l.SignInsReady(context.Background()); err != nil || !ready {
		t.Fatalf("ready %v %v", ready, err)
	}
	got, err := l.SignIns(context.Background(), ruleNow.Add(-15*time.Minute), ruleNow)
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 2 || got[0] != (AzureSignIn{At: time.Date(2026, 12, 15, 9, 55, 0, 5e8, time.UTC), Account: "ana@example.com", IP: "203.0.113.9", Country: "BR", DeviceCode: true, Risk: "high", Failures: 7, Count: 2}) {
		t.Fatalf("sign-ins %+v", got)
	}
	if !got[1].App || got[1].Risk != "" || got[1].Failures != 0 {
		t.Fatalf("application %+v", got[1])
	}
	if len(asked["ws-none"]) != 1 || len(asked["ws-closed"]) != 1 || len(asked["ws-1"]) != 2 {
		t.Fatalf("a workspace without the log was read: %v", asked)
	}
	// Only Azure itself, not everyone's mail.
	if q := asked["ws-1"][1]; !strings.Contains(q, `resource == "`+azureManagementApp+`"`) {
		t.Fatalf("query %s", q)
	}
}

func TestSignInRules(t *testing.T) {
	store := newMemRuleStore()
	ref := func(workspace int64, project string) ProjectRef {
		return ProjectRef{Workspace: Workspace{Cluster: "c1", Project: project}, WorkspaceID: workspace}
	}
	store.projects = []ProjectRef{ref(1, "shop"), ref(2, "bank")}
	at, in := ruleNow.Add(25*time.Minute), ruleNow.Add(-5*time.Minute)
	usual := func(account string, days int) AzureSignIn {
		return AzureSignIn{At: in.Add(-time.Duration(days) * 24 * time.Hour), Account: account, IP: "198.51.100.4", Country: "ID", Count: 1}
	}
	reader := &fakeSignIns{list: []AzureSignIn{
		usual("ops@example.com", 0), usual("ops@example.com", 2),
		{At: in, Account: "ana@example.com", IP: "203.0.113.9", Country: "BR", DeviceCode: true, Risk: "medium", Failures: 5, Count: 3},
		{At: in, Account: "budi@example.com", IP: "198.51.100.4", Country: "ID", Risk: "low", Failures: 4, Count: 1},
	}}
	runner := testRunner(store, &ruleLogs{}, &at)
	runner.azure, runner.signIns = &fakeAzureLog{}, reader
	// Two resources of one project are one place to tell.
	runner.azureChecks = fakeAzureChecks{1: {azItem(azVM, "vm-erp-1"), azItem(azSite, "shop-admin")}, 2: {}}

	// Nobody sends the log anywhere: nothing runs, nothing fails.
	if err := runner.Pass(context.Background()); err != nil {
		t.Fatal(err)
	}
	reader.err = errors.New("down")
	if err := runner.Pass(context.Background()); err != nil {
		t.Fatal(err)
	}
	if st := store.states["SC-006"]; reader.reads != 0 || st.Failures != 0 || st.LastRun != nil {
		t.Fatalf("without a log: %d reads, %+v", reader.reads, st)
	}

	reader.ready, reader.err = true, nil
	if err := runner.Pass(context.Background()); err != nil {
		t.Fatal(err)
	}
	for id, says := range map[string]string{"SC-006": "failures=5", "SC-007": "country=BR", "SC-008": "risk=medium", "SC-009": "flow=device_code"} {
		got := store.ingested["rule:"+id]
		if len(got) != 1 || got[0].Key != (siemKey{"c1", "azure.shop", "Azure sign-in", id}) || got[0].Count != 3 {
			t.Errorf("%s: %+v", id, got)
			continue
		}
		e := got[0].Entities
		if len(e.Users) != 1 || e.Users[0].Name != "ana@example.com" || len(e.IPs) != 1 || e.IPs[0].Name != "203.0.113.9" || !strings.Contains(got[0].Samples[0].Line, says) {
			t.Errorf("%s names %+v in %q", id, e, got[0].Samples[0].Line)
		}
	}
	// One read of the window for all four rules, and seven days to learn.
	if reader.reads != 8 {
		t.Errorf("%d reads of the log, want 8", reader.reads)
	}
}
