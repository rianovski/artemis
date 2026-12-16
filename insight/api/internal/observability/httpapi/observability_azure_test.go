package httpapi

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/url"
	"slices"
	"strings"
	"testing"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// azureScope is a workspace and one of its applications (0: all of them).
type azureScope struct{ workspace, project int64 }

type fakeAzureSelections struct {
	byScope map[azureScope][]artemis.AzureCatalogItem
	set     []artemis.AzureCatalogItem
	setFor  azureScope
}

func (f *fakeAzureSelections) AzureSelection(_ context.Context, ws, project int64) ([]artemis.AzureCatalogItem, error) {
	if project != artemis.AzureAnyProject {
		return f.byScope[azureScope{ws, project}], nil
	}
	out := []artemis.AzureCatalogItem{}
	for scope, items := range f.byScope {
		if scope.workspace == ws {
			out = append(out, items...)
		}
	}
	return out, nil
}

func (f *fakeAzureSelections) AzureSelectionFor(_ context.Context, ws, project int64) ([]artemis.AzureCatalogItem, error) {
	return append(append([]artemis.AzureCatalogItem{}, f.byScope[azureScope{ws, 0}]...), f.byScope[azureScope{ws, project}]...), nil
}

func (f *fakeAzureSelections) SetAzureSelection(_ context.Context, ws, project int64, items []artemis.AzureCatalogItem, _ string) error {
	f.set, f.setFor = items, azureScope{ws, project}
	f.byScope[azureScope{ws, project}] = items
	return nil
}

type fakeAzureCatalog struct{}

func (fakeAzureCatalog) Catalog(context.Context, bool) (*artemis.AzureCatalog, error) {
	return &artemis.AzureCatalog{Resources: []artemis.AzureCatalogItem{
		{ID: "/subscriptions/x", Kind: "appservice", Type: "microsoft.web/sites", Name: "orders"},
		{ID: "/gone", Kind: "vm", Type: "microsoft.compute/virtualmachines", Name: "gone"},
	}}, nil
}

// An application's Azure page lists what was checked for it and for its whole
// workspace, for anyone who may open it; another application's checks and
// another workspace stay out.
func TestObservabilityAzureShowsTheApplicationsCheckedResources(t *testing.T) {
	selections := &fakeAzureSelections{byScope: map[azureScope][]artemis.AzureCatalogItem{
		{1, 0}: {{ID: "/subscriptions/x", Kind: "appservice", Name: "orders"}},
		{1, 1}: {{ID: "/gone", Kind: "vm", Name: "gone"}},
		{1, 2}: {{ID: "/mobile-only", Kind: "appservice", Name: "mobile api"}},
	}}
	staff := registryHandler(discovered(), demoShopRegistry(), obsSession{role: "staff", permission: true, teams: "demo-shop"}).(*ConsoleObservabilityHandler).WithAzure(selections, fakeAzureCatalog{})
	pair := "cluster=" + obsDemo.Cluster + "&project=" + obsDemo.Project
	response, body := obsGet(t, staff, consoleObservabilityPath+"/azure?"+pair)
	if response.Code != http.StatusOK || len(body["resources"].([]any)) != 2 {
		t.Fatalf("staff GET azure = %d %v", response.Code, body)
	}
	if response, _ := obsGet(t, staff, consoleObservabilityPath+"/azure?cluster=demo-prod&project=demo-prod"); response.Code != http.StatusNotFound {
		t.Fatalf("an ungranted workspace answered %d", response.Code)
	}
	resource := consoleObservabilityPath + "/azure-resource?range=1h&" + pair + "&id="
	for id, want := range map[string]int{"%2Fsubscriptions%2Fx": http.StatusOK, "%2FSUBSCRIPTIONS%2FX": http.StatusOK, "%2Fgone": http.StatusNotFound, "%2Fnot-checked": http.StatusNotFound, "%2Fmobile-only": http.StatusNotFound} {
		if response, _ := obsGet(t, staff, resource+id); response.Code != want {
			t.Errorf("azure-resource %s = %d, want %d", id, response.Code, want)
		}
	}
	if response, _ := obsGet(t, staff, consoleObservabilityPath+"/azure-resource?range=nope&"+pair+"&id=%2Fsubscriptions%2Fx"); response.Code != http.StatusBadRequest {
		t.Errorf("unknown range = %d", response.Code)
	}
	// A workspace that checked nothing answers empty without reading the store.
	empty := registryHandler(discovered(), demoShopRegistry(), obsSession{role: "admin"}).(*ConsoleObservabilityHandler).WithAzure(&fakeAzureSelections{byScope: map[azureScope][]artemis.AzureCatalogItem{}}, nil)
	if response, body := obsGet(t, empty, consoleObservabilityPath+"/azure?"+pair); response.Code != http.StatusOK || len(body["resources"].([]any)) != 0 {
		t.Fatalf("nothing checked = %d %v", response.Code, body)
	}
}

// Only administrators see the catalog and change what an application or a
// workspace monitors; an id the catalog does not hold, or an application of
// another workspace, is refused.
func TestObservabilityAzureChecklistIsForAdministrators(t *testing.T) {
	selections := &fakeAzureSelections{byScope: map[azureScope][]artemis.AzureCatalogItem{}}
	staff := registryHandler(discovered(), demoShopRegistry(), obsSession{role: "leader", permission: true, teams: "demo-shop"}).(*ConsoleObservabilityHandler).WithAzure(selections, fakeAzureCatalog{})
	for _, path := range []string{"/azure-catalog", "/azure-selection?workspace_id=1"} {
		if response, _ := obsGet(t, staff, consoleObservabilityPath+path); response.Code != http.StatusForbidden {
			t.Fatalf("leader GET %s = %d", path, response.Code)
		}
	}
	registry := demoShopRegistry()
	admin := registryHandler(discovered(), registry, obsSession{role: "admin"}).(*ConsoleObservabilityHandler).WithAzure(selections, fakeAzureCatalog{})
	if response, body := obsGet(t, admin, consoleObservabilityPath+"/azure-catalog"); response.Code != http.StatusOK || len(body["resources"].([]any)) != 2 {
		t.Fatalf("catalog = %d %v", response.Code, body)
	}
	put := func(body string) int {
		response := httptest.NewRecorder()
		admin.ServeHTTP(response, httptest.NewRequest(http.MethodPut, consoleObservabilityPath+"/azure-selection", strings.NewReader(body)))
		return response.Code
	}
	if code := put(`{"workspace_id":1,"ids":["/SUBSCRIPTIONS/X"]}`); code != http.StatusOK || len(selections.set) != 1 || selections.set[0].Name != "orders" || selections.setFor != (azureScope{1, 0}) {
		t.Fatalf("put = %d %+v %+v", code, selections.set, selections.setFor)
	}
	// The first save with something checked makes the workspace's Azure
	// application, once.
	if len(registry.created) != 1 || registry.created[0] != "project azure/demo-shop-azure tester" {
		t.Fatalf("created = %v", registry.created)
	}
	response := httptest.NewRecorder()
	admin.ServeHTTP(response, httptest.NewRequest(http.MethodPut, consoleObservabilityPath+"/azure-selection", strings.NewReader(`{"workspace_id":1,"ids":["/SUBSCRIPTIONS/X"]}`)))
	if !strings.Contains(response.Body.String(), `"cluster":"azure","project":"demo-shop-azure"`) {
		t.Fatalf("answer = %s", response.Body.String())
	}
	if code := put(`{"workspace_id":1,"ids":[]}`); code != http.StatusOK {
		t.Fatalf("clear = %d", code)
	}
	if code := put(`{"workspace_id":1,"ids":["/SUBSCRIPTIONS/X"]}`); code != http.StatusOK {
		t.Fatalf("put again = %d", code)
	}
	// Per workspace only: an application's own checklist is refused.
	for _, body := range []string{`{"workspace_id":1,"project_id":2,"ids":["/gone"]}`, `{"workspace_id":1,"project_id":-1,"ids":[]}`} {
		if code := put(body); code != http.StatusBadRequest {
			t.Errorf("%s = %d", body, code)
		}
	}

	if code := put(`{"workspace_id":1,"ids":["/subscriptions/unknown"]}`); code != http.StatusBadRequest {
		t.Fatalf("unknown id = %d", code)
	}
	if code := put(`{"ids":[]}`); code != http.StatusBadRequest {
		t.Fatalf("no workspace = %d", code)
	}
	if response, body := obsGet(t, admin, consoleObservabilityPath+"/azure-selection?workspace_id=1&project_id=0"); response.Code != http.StatusOK || len(body["resources"].([]any)) != 1 {
		t.Fatalf("get selection = %d %v", response.Code, body)
	}
	noPrincipal := registryHandler(discovered(), demoShopRegistry(), obsSession{role: "admin"}).(*ConsoleObservabilityHandler).WithAzure(selections, nil)
	if response, _ := obsGet(t, noPrincipal, consoleObservabilityPath+"/azure-catalog"); response.Code != http.StatusServiceUnavailable {
		t.Fatalf("no principal = %d", response.Code)
	}
}

// The handler test above calls the handler directly; this keeps the paths
// registered with the router, which is what production reaches.
func TestObservabilityAzureIsRouted(t *testing.T) {
	for _, path := range []string{"/azure", "/azure-resource", "/azure-catalog", "/azure-selection"} {
		if !slices.Contains(ConsoleObservabilityRoutes, consoleObservabilityPath+path) {
			t.Errorf("%s is not in ConsoleObservabilityRoutes", path)
		}
	}
}

type fixedAzureCost struct{}

func (fixedAzureCost) AzureCost(context.Context) (*artemis.AzureCost, error) {
	return &artemis.AzureCost{Through: "2026-11-01"}, nil
}

func TestObservabilityAzureCostIsForAdministratorsOnly(t *testing.T) {
	path := consoleObservabilityPath + "/azure-cost"
	staff := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "leader", permission: true, teams: "lab"}).(*ConsoleObservabilityHandler).WithAzureCost(fixedAzureCost{})
	if response, _ := obsGet(t, staff, path); response.Code != http.StatusForbidden {
		t.Fatalf("leader = %d", response.Code)
	}
	admin := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"}).(*ConsoleObservabilityHandler)
	if response, body := obsGet(t, admin, path); response.Code != http.StatusOK || body["kinds"] == nil {
		t.Fatalf("no billing = %d %s", response.Code, body)
	}
	if response, _ := obsGet(t, admin.WithAzureCost(fixedAzureCost{}), path); response.Code != http.StatusOK {
		t.Fatalf("admin = %d", response.Code)
	}
}

func TestObservabilityHubIsForAdministratorsOnly(t *testing.T) {
	path := consoleObservabilityPath + "/hub"
	if !slices.Contains(ConsoleObservabilityRoutes, path) {
		t.Fatalf("%s is not routed", path)
	}
	staff := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "leader", permission: true, teams: "lab"})
	if response, _ := obsGet(t, staff, path); response.Code != http.StatusForbidden {
		t.Fatalf("leader GET hub = %d", response.Code)
	}
	admin := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	if response, _ := obsGet(t, admin, path); response.Code != http.StatusOK {
		t.Fatalf("admin GET hub = %d", response.Code)
	}
}

func (f *fakeObservabilityMetrics) AzureOverview(_ context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, _ artemis.Range) (*artemis.Overview, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.asked = append(f.asked, "azure-overview "+w.Key()+" "+azureIDs(items))
	return &artemis.Overview{Workspace: w, Services: []artemis.ServiceRow{}}, nil
}

func (f *fakeObservabilityMetrics) AzureUniversalServices(_ context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, _ artemis.Range) (*artemis.UniversalServices, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.asked = append(f.asked, "azure-usm "+w.Key()+" "+azureIDs(items))
	return &artemis.UniversalServices{Workspace: w, Services: []artemis.UniversalService{}}, nil
}

func azureIDs(items []artemis.AzureCatalogItem) string {
	ids := []string{}
	for _, item := range items {
		ids = append(ids, item.ID)
	}
	return strings.Join(ids, ",")
}

// An Azure application's Performance and Discovered Services pages are read
// from its workspace's checked App Services, not from traces.
func TestObservabilityAzureApplicationAPMPages(t *testing.T) {
	azureApp := artemis.Workspace{Cluster: artemis.ProjectAzure, Project: "demo-shop-azure"}
	registry := demoShopRegistry()
	registry.projects = append(registry.projects, artemis.ProjectRef{Workspace: azureApp, ProjectID: 3, ProjectName: "Demo Shop Azure", Kind: artemis.ProjectAzure, WorkspaceID: 1, WorkspaceSlug: "demo-shop", WorkspaceName: "Demo Shop"})
	metrics := discovered()
	selections := &fakeAzureSelections{byScope: map[azureScope][]artemis.AzureCatalogItem{{1, 0}: {{ID: "/site", Kind: "appservice"}}}}
	h := registryHandler(metrics, registry, obsSession{role: "admin"}).(*ConsoleObservabilityHandler).WithAzure(selections, fakeAzureCatalog{})
	for _, page := range []string{"overview", "usm"} {
		if response, _ := obsGet(t, h, consoleObservabilityPath+"/"+page+"?cluster=azure&project=demo-shop-azure&range=1h"); response.Code != http.StatusOK {
			t.Fatalf("%s = %d %s", page, response.Code, response.Body.String())
		}
	}
	want := []string{"azure-overview azure/demo-shop-azure /site", "azure-usm azure/demo-shop-azure /site"}
	got := []string{}
	for _, asked := range metrics.asked {
		if strings.HasPrefix(asked, "azure-") {
			got = append(got, asked)
		}
	}
	if strings.Join(got, "|") != strings.Join(want, "|") {
		t.Fatalf("asked = %v", metrics.asked)
	}
}

// fakeAzureLogs records what an Azure application's telemetry pages asked.
type fakeAzureLogs struct{ asked []string }

func (f *fakeAzureLogs) note(page string, items []artemis.AzureCatalogItem) {
	ids := []string{}
	for _, it := range items {
		ids = append(ids, it.ID)
	}
	f.asked = append(f.asked, page+" "+strings.Join(ids, ","))
}
func (f *fakeAzureLogs) Logs(_ context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, _ artemis.Range, lf artemis.LogFilter) (*artemis.Logs, error) {
	f.note("logs:"+lf.Query, items)
	return &artemis.Logs{Workspace: w, Lines: []artemis.LogLine{{Service: "site", Message: "hello"}}}, nil
}
func (f *fakeAzureLogs) LogFacets(_ context.Context, _ artemis.Workspace, items []artemis.AzureCatalogItem, _ artemis.Range, _ string) (*artemis.Facets, error) {
	f.note("log-facets", items)
	return &artemis.Facets{Facets: []artemis.Facet{}}, nil
}
func (f *fakeAzureLogs) LogPatterns(_ context.Context, _ artemis.Workspace, items []artemis.AzureCatalogItem, _ artemis.Range, _ artemis.LogFilter) (*artemis.LogPatterns, error) {
	f.note("log-patterns", items)
	return &artemis.LogPatterns{Patterns: []artemis.LogPattern{}}, nil
}
func (f *fakeAzureLogs) LogAnalytics(_ context.Context, _ artemis.Workspace, items []artemis.AzureCatalogItem, _ artemis.Range, _ artemis.LogFilter, groupBy string) (*artemis.LogAnalytics, error) {
	if groupBy == "container" {
		return nil, artemis.ErrInvalidGrouping
	}
	f.note("log-analytics", items)
	return &artemis.LogAnalytics{}, nil
}
func (f *fakeAzureLogs) Traces(_ context.Context, _ artemis.Workspace, items []artemis.AzureCatalogItem, _ artemis.Range, _ artemis.TraceFilter) (*artemis.Traces, error) {
	f.note("traces", items)
	return &artemis.Traces{Traces: []artemis.TraceSummary{}}, nil
}
func (f *fakeAzureLogs) Spans(_ context.Context, _ artemis.Workspace, items []artemis.AzureCatalogItem, _ artemis.Range, _ artemis.TraceFilter) (*artemis.SpanHits, error) {
	f.note("spans", items)
	return &artemis.SpanHits{}, nil
}
func (f *fakeAzureLogs) TraceFlow(_ context.Context, _ artemis.Workspace, items []artemis.AzureCatalogItem, _ artemis.Range, _ artemis.TraceFilter) (*artemis.TraceFlow, error) {
	f.note("trace-flow", items)
	return &artemis.TraceFlow{}, nil
}
func (f *fakeAzureLogs) TraceFacets(_ context.Context, _ artemis.Workspace, items []artemis.AzureCatalogItem, _ artemis.Range, _ string) (*artemis.Facets, error) {
	f.note("trace-facets", items)
	return &artemis.Facets{}, nil
}
func (f *fakeAzureLogs) TraceAnalytics(_ context.Context, _ artemis.Workspace, items []artemis.AzureCatalogItem, _ artemis.Range, _ artemis.TraceAnalyticsQuery) (*artemis.TraceAnalytics, error) {
	f.note("trace-analytics", items)
	return &artemis.TraceAnalytics{}, nil
}
func (f *fakeAzureLogs) TraceDetail(_ context.Context, _ artemis.Workspace, items []artemis.AzureCatalogItem, traceID string, _ time.Time) (*artemis.TraceDetail, error) {
	f.note("trace:"+traceID, items)
	if traceID != "0af7651916cd43dd8448eb211c80319c" {
		return nil, artemis.ErrNotFound
	}
	return &artemis.TraceDetail{TraceID: traceID}, nil
}
func (f *fakeAzureLogs) Endpoints(_ context.Context, item artemis.AzureCatalogItem, _ artemis.Range) (*artemis.AzureEndpoints, error) {
	f.note("endpoints", []artemis.AzureCatalogItem{item})
	return &artemis.AzureEndpoints{Endpoints: []artemis.AzureEndpoint{}}, nil
}
func (f *fakeAzureLogs) SiteP95(_ context.Context, items []artemis.AzureCatalogItem, _ artemis.Range) (map[string]float64, error) {
	f.note("p95", items)
	return map[string]float64{}, nil
}

// An Azure application's Logs and Traces read its workspace's checked
// resources from Log Analytics, never the agent stores.
func TestObservabilityAzureApplicationLogsAndTraces(t *testing.T) {
	azureApp := artemis.Workspace{Cluster: artemis.ProjectAzure, Project: "demo-shop-azure"}
	registry := demoShopRegistry()
	registry.projects = append(registry.projects, artemis.ProjectRef{Workspace: azureApp, ProjectID: 3, ProjectName: "Demo Shop Azure", Kind: artemis.ProjectAzure, WorkspaceID: 1, WorkspaceSlug: "demo-shop", WorkspaceName: "Demo Shop"})
	metrics := discovered()
	site := "/subscriptions/00000000-0000-0000-0000-000000000000/resourcegroups/rg/providers/microsoft.web/sites/app"
	selections := &fakeAzureSelections{byScope: map[azureScope][]artemis.AzureCatalogItem{{1, 0}: {{ID: site, Kind: "appservice", Type: "microsoft.web/sites", Name: "app"}}}}
	logs := &fakeAzureLogs{}
	h := registryHandler(metrics, registry, obsSession{role: "admin"}).(*ConsoleObservabilityHandler).WithAzure(selections, fakeAzureCatalog{}).WithAzureLogs(logs)
	base := consoleObservabilityPath + "/%s?cluster=azure&project=demo-shop-azure&range=1h"
	for _, page := range []string{"logs", "log-facets", "log-patterns", "log-analytics", "traces", "spans", "trace-flow", "trace-facets", "trace-analytics"} {
		if response, _ := obsGet(t, h, fmt.Sprintf(base, page)); response.Code != http.StatusOK {
			t.Fatalf("%s = %d %s", page, response.Code, response.Body.String())
		}
	}
	if response, _ := obsGet(t, h, fmt.Sprintf(base, "trace")+"&trace_id=0af7651916cd43dd8448eb211c80319c"); response.Code != http.StatusOK {
		t.Fatalf("trace = %d", response.Code)
	}
	if response, _ := obsGet(t, h, fmt.Sprintf(base, "trace")+"&trace_id=ffffffffffffffffffffffffffffffff"); response.Code != http.StatusNotFound {
		t.Fatalf("unknown trace = %d", response.Code)
	}
	if response, _ := obsGet(t, h, fmt.Sprintf(base, "log-analytics")+"&group_by=container"); response.Code != http.StatusBadRequest {
		t.Fatalf("bad grouping = %d", response.Code)
	}
	if response, _ := obsGet(t, h, fmt.Sprintf(base, "azure-endpoints")+"&id="+url.QueryEscape(site)); response.Code != http.StatusOK {
		t.Fatalf("endpoints = %d", response.Code)
	}
	// A resource the workspace did not check is not read.
	if response, _ := obsGet(t, h, fmt.Sprintf(base, "azure-endpoints")+"&id="+url.QueryEscape(strings.Replace(site, "/app", "/other", 1))); response.Code != http.StatusNotFound {
		t.Fatalf("unchecked endpoints = %d", response.Code)
	}
	for _, asked := range logs.asked {
		if !strings.HasSuffix(asked, " "+site) {
			t.Fatalf("asked %q, want only the checked App Service", asked)
		}
	}
	if len(logs.asked) != 12 {
		t.Fatalf("asked %v", logs.asked)
	}
	for _, asked := range metrics.asked {
		if strings.HasPrefix(asked, "logs") || strings.HasPrefix(asked, "traces") {
			t.Fatalf("the agent stores were read: %v", metrics.asked)
		}
	}
	// Performance puts the p95 on the rows when Log Analytics has one.
	if response, _ := obsGet(t, h, fmt.Sprintf(base, "overview")); response.Code != http.StatusOK {
		t.Fatalf("overview = %d", response.Code)
	}
}
