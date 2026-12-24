package artemis

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

const (
	azSub  = "/subscriptions/11111111-1111-1111-1111-111111111111"
	azSite = azSub + "/resourcegroups/shop/providers/microsoft.web/sites/shop-admin"
	azVM   = azSub + "/resourcegroups/shop/providers/microsoft.compute/virtualmachines/vm-erp-1"
	azDB   = azSub + "/resourcegroups/data/providers/microsoft.sql/servers/shop-sql/databases/orders"
)

func azItem(id, name string) AzureCatalogItem {
	return AzureCatalogItem{ID: id, Name: name, SubscriptionID: "11111111-1111-1111-1111-111111111111", SubscriptionName: "Shop Production"}
}

func azEvent(at time.Time, op, resource, status, caller, ip, request string) map[string]any {
	return map[string]any{"eventTimestamp": at.Format(time.RFC3339Nano), "operationName": map[string]any{"value": op}, "status": map[string]any{"value": status},
		"caller": caller, "correlationId": "c-" + op, "resourceId": resource, "httpRequest": map[string]any{"clientIpAddress": ip},
		"properties": map[string]any{"requestbody": request}}
}

func TestAzureActivityLogReadsPagesAndJoinsAnOperationsEvents(t *testing.T) {
	end := ruleNow
	grant := `{"Properties":{"RoleDefinitionId":"` + azSub + `/providers/Microsoft.Authorization/roleDefinitions/8E3AF657-a8ff-443c-a75c-2fe8c4bcb635"}}`
	pages := 0
	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.Contains(r.URL.Path, "oauth2") {
			fmt.Fprint(w, `{"access_token":"t","expires_in":3600}`)
			return
		}
		if r.Header.Get("Authorization") != "Bearer t" {
			t.Errorf("no token on %s", r.URL)
		}
		pages++
		role := azSite + "/providers/microsoft.authorization/roleassignments/x"
		if pages == 1 {
			if f := r.URL.Query().Get("$filter"); !strings.HasPrefix(f, "eventTimestamp ge '2") || !strings.Contains(f, "' and eventTimestamp le '") {
				t.Errorf("filter %q", f)
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"nextLink": srv.URL + "/next", "value": []any{
				azEvent(end.Add(-time.Minute), "Microsoft.Authorization/roleAssignments/write", role, "Succeeded", "ana@example.com", "203.0.113.9", ""),
				azEvent(end.Add(-time.Hour), "Microsoft.Compute/virtualMachines/runCommand/action", azVM, "Succeeded", "ana@example.com", "", ""),
				azEvent(end.Add(-time.Minute), "Microsoft.Compute/virtualMachines/runCommand/action", azVM, "Failed", "ana@example.com", "", "")}})
			return
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"nextLink": "https://elsewhere.example.com/steal", "value": []any{
			azEvent(end.Add(-2*time.Minute), "Microsoft.Authorization/roleAssignments/write", role, "Started", "ana@example.com", "203.0.113.9", grant)}})
	}))
	defer srv.Close()
	m := NewAzureMonitor(AzureMonitorConfig{TenantID: "t", ClientID: "c", ClientSecret: "s"})
	m.login, m.management = srv.URL, srv.URL
	got, err := m.ActivityLog(context.Background(), "11111111-1111-1111-1111-111111111111", end.Add(-15*time.Minute), end)
	if err != nil {
		t.Fatal(err)
	}
	if pages != 2 {
		t.Fatalf("read %d pages, want 2: another host's link must not be followed", pages)
	}
	if len(got) != 1 || got[0].Caller != "ana@example.com" || got[0].IP != "203.0.113.9" || azureSays("SC-001", got[0]) != `role="Owner"` {
		t.Fatalf("activities %+v", got)
	}
}

func TestAzureSays(t *testing.T) {
	act := func(action string, d azureActivityDetail) AzureActivity {
		return AzureActivity{Action: action, Detail: d}
	}
	for _, c := range []struct {
		rule string
		a    AzureActivity
		want string
	}{
		{"SC-001", act("microsoft.authorization/roleassignments/write", azureActivityDetail{Roles: []string{"acdd72a7-3385-48ef-bd42-f606fba81ae7"}}), ""}, // Reader
		{"SC-001", act("microsoft.authorization/roleassignments/write", azureActivityDetail{}), "role=unknown"},
		{"SC-001", act("microsoft.authorization/roleassignments/delete", azureActivityDetail{}), ""},
		{"SC-002", act("microsoft.compute/virtualmachines/runcommands/write", azureActivityDetail{}), "status=succeeded"},
		{"SC-002", act("microsoft.compute/virtualmachines/start/action", azureActivityDetail{}), ""},
		{"SC-003", act("microsoft.web/sites/config/list/action", azureActivityDetail{}), "status=succeeded"},
		{"SC-003", act("microsoft.servicebus/namespaces/queues/authorizationrules/listkeys/action", azureActivityDetail{}), "status=succeeded"},
		{"SC-003", act("microsoft.web/sites/restart/action", azureActivityDetail{}), ""},
		{"SC-004", act("microsoft.dbforpostgresql/flexibleservers/firewallrules/write", azureActivityDetail{From: "0.0.0.0", To: "255.255.255.255"}), "from=0.0.0.0 to=255.255.255.255"},
		{"SC-005", act("microsoft.insights/diagnosticsettings/delete", azureActivityDetail{}), "status=succeeded"},
	} {
		if got := azureSays(c.rule, c.a); got != c.want {
			t.Errorf("%s %s: %q, want %q", c.rule, c.a.Action, got, c.want)
		}
	}
}

func TestAzureTouches(t *testing.T) {
	db := azItem(azDB, "shop-sql/orders")
	site := azItem(azSite, "shop-admin")
	for _, c := range []struct {
		resource string
		item     AzureCatalogItem
		name     string
		ok       bool
	}{
		{azSite, site, "shop-admin", true},
		{azSite + "/slots/staging", site, "shop-admin", true},
		{azSite + "-2", site, "", false},
		{azSub + "/resourcegroups/data/providers/microsoft.sql/servers/shop-sql/firewallrules/all", db, "shop-sql", true},
		{azSub + "/resourcegroups/shop/providers/microsoft.authorization/roleassignments/x", site, "shop", true},
		{azSub + "/providers/microsoft.authorization/roleassignments/x", site, "Shop Production", true},
		{azSub + "/resourcegroups/other/providers/microsoft.authorization/roleassignments/x", site, "", false},
		{azSub + "/providers/microsoft.authorization/roleassignments/x", AzureCatalogItem{ID: azSite, Name: "shop-admin", SubscriptionID: "11111111-1111-1111-1111-111111111111", SubscriptionName: "Shop (prod)"}, "11111111-1111-1111-1111-111111111111", true},
		{"", site, "", false},
	} {
		if name, ok := azureTouches(azureActedOn(c.resource), c.item); name != c.name || ok != c.ok {
			t.Errorf("%s: %q %v, want %q %v", c.resource, name, ok, c.name, c.ok)
		}
	}
}

type fakeAzureLog struct {
	acts  []AzureActivity
	reads int
}

func (f *fakeAzureLog) ActivityLog(_ context.Context, _ string, start, end time.Time) ([]AzureActivity, error) {
	f.reads++
	out := []AzureActivity{}
	for _, a := range f.acts {
		if a.At.After(start) && !a.At.After(end) {
			out = append(out, a)
		}
	}
	return out, nil
}

type fakeAzureChecks map[int64][]AzureCatalogItem

func (f fakeAzureChecks) AzureSelection(_ context.Context, workspace, _ int64) ([]AzureCatalogItem, error) {
	return f[workspace], nil
}

func TestSiemAzureRulesReachOnlyTheWorkspaceThatCheckedTheResource(t *testing.T) {
	store := newMemRuleStore()
	ref := func(workspace int64, project string) ProjectRef {
		return ProjectRef{Workspace: Workspace{Cluster: "c1", Project: project}, WorkspaceID: workspace}
	}
	store.projects = []ProjectRef{ref(1, "shop"), ref(2, "bank")}
	at := ruleNow.Add(25 * time.Minute)
	inWindow := ruleNow.Add(-5 * time.Minute)
	act := func(at time.Time, caller, action, resource string) AzureActivity {
		return AzureActivity{At: at, Caller: caller, IP: "203.0.113.9", Action: action, Resource: resource}
	}
	const list = "microsoft.web/sites/config/list/action"
	log := &fakeAzureLog{acts: []AzureActivity{
		act(inWindow, "ana@example.com", "microsoft.compute/virtualmachines/runcommand/action", azVM),
		act(inWindow.Add(-48*time.Hour), "usual@example.com", list, azSite),
		act(inWindow, "usual@example.com", list, azSite),
		act(inWindow, "ana@example.com", list, azSite),
	}}
	runner := testRunner(store, &ruleLogs{}, &at)
	runner.azure = log
	runner.azureChecks = fakeAzureChecks{1: {azItem(azVM, "vm-erp-1"), azItem(azSite, "shop-admin")}, 2: {}}
	if err := runner.Pass(context.Background()); err != nil {
		t.Fatal(err)
	}
	ran := store.ingested["rule:SC-002"]
	if len(ran) != 1 || ran[0].Key != (siemKey{"c1", "azure.shop", "vm-erp-1", "SC-002"}) || ran[0].Count != 1 {
		t.Fatalf("run command: %+v", ran)
	}
	if line := ran[0].Samples[0].Line; !strings.Contains(line, "user=ana@example.com ip=203.0.113.9") {
		t.Fatalf("sample %q", line)
	}
	keys := store.ingested["rule:SC-003"]
	if len(keys) != 1 || keys[0].Key.Workload != "shop-admin" || len(keys[0].Samples) != 1 || !strings.Contains(keys[0].Samples[0].Line, "user=ana@") {
		t.Fatalf("keys read by a new account: %+v", keys)
	}
	// One read of the window for all five rules, and seven days to learn.
	if log.reads != 8 {
		t.Fatalf("%d reads of the activity log, want 8", log.reads)
	}
	if got := SiemNamespaces(Workspace{Cluster: "c1", Project: "shop"}, []string{"web"}); len(got) != 2 || got[1] != "azure.shop" {
		t.Fatalf("namespaces %v", got)
	}
}

func TestSiemPathFollowsAnAzureCommandIntoItsMachine(t *testing.T) {
	signal := func(id int64, rule, namespace, name string, at time.Time) SiemSignal {
		return SiemSignal{ID: id, Rule: rule, Namespace: namespace, Workload: name, Severity: "high", Status: "open", FirstSeen: at, LastSeen: at}
	}
	groups := siemPathGroups([]SiemSignal{
		signal(1, "SC-002", "azure.shop", "VM-ERP-1", ruleNow),
		signal(2, "SW-004", "", "vm-erp-1", ruleNow.Add(4*time.Minute)),
		signal(3, "SW-004", "", "vm-other", ruleNow.Add(5*time.Minute)),
	})
	paths, _, alone := siemPathsOf(groups, siemPathFacts{})
	if len(paths) != 1 || alone != 1 || paths[0].Targets[0].Kind != "cloud" || paths[0].Moves[0].Evidence != SiemMoveMachine {
		t.Fatalf("paths %+v alone %d", paths, alone)
	}
}

func TestHealthNamesWhatASecuritySignalIsAbout(t *testing.T) {
	for _, c := range []struct {
		signal SiemSignal
		want   HealthEntity
	}{
		{SiemSignal{Rule: "SC-002", Namespace: "azure.shop", Workload: "vm-erp-1"}, HealthEntity{Kind: "azure", Name: "vm-erp-1"}},
		{SiemSignal{Rule: "SW-004", Workload: "vm-erp-1"}, HealthEntity{Kind: "node", Name: "vm-erp-1"}},
		{SiemSignal{Rule: "TD-002", Namespace: "shop", Workload: "web"}, HealthEntity{Kind: "workload", Namespace: "shop", Name: "web"}},
	} {
		if got := healthSignalEntity(c.signal); got != c.want {
			t.Errorf("%s: %+v, want %+v", c.signal.Rule, got, c.want)
		}
	}
}
