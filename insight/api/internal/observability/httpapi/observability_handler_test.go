package httpapi

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"

	"artemis-insight/internal/observability/artemis"
)

type fakeObservabilityMetrics struct {
	workspaces []artemis.WorkspaceSummary
	err        error
	mu         sync.Mutex
	asked      []string
}

// ask records a read: the handler may make several at once (the Security
// overview).
func (f *fakeObservabilityMetrics) ask(what string) {
	f.mu.Lock()
	f.asked = append(f.asked, what)
	f.mu.Unlock()
}

func (f *fakeObservabilityMetrics) RUMExplorerOf(_ context.Context, w artemis.Workspace, _ artemis.Range, _ artemis.RumFilter) (*artemis.RumExplorer, error) {
	f.ask("rum-explorer " + w.Key())
	return &artemis.RumExplorer{Workspace: w, Sessions: []artemis.RumSession{}, Pages: []artemis.RumPage{}, Events: []artemis.RumEvent{}}, f.err
}

func (f *fakeObservabilityMetrics) Workspaces(context.Context) ([]artemis.WorkspaceSummary, error) {
	return f.workspaces, f.err
}

func (f *fakeObservabilityMetrics) Overview(_ context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Overview, error) {
	f.ask("overview " + w.Key() + " " + r.Key)
	return &artemis.Overview{Workspace: w, Range: r.Key}, f.err
}

func (f *fakeObservabilityMetrics) ServiceDetailFor(_ context.Context, w artemis.Workspace, service string, r artemis.Range, _ artemis.ServiceFilter) (*artemis.ServiceDetail, error) {
	f.ask("service " + w.Key() + " " + service)
	if service != "orders" {
		return nil, artemis.ErrUnknownService
	}
	return &artemis.ServiceDetail{Workspace: w}, nil
}

func (f *fakeObservabilityMetrics) ServiceLinksOf(_ context.Context, w artemis.Workspace, service string, _ artemis.Range) (*artemis.ServiceLinks, error) {
	f.ask("service-links " + w.Key() + " " + service)
	if service != "orders" {
		return nil, artemis.ErrUnknownService
	}
	return &artemis.ServiceLinks{Workspace: w, Service: artemis.ServiceRow{Name: service}, Callers: []artemis.DependencyRow{}, Dependencies: []artemis.DependencyRow{{ID: "ep-1", Service: "PostgreSQL 1", Kind: "database"}}}, nil
}

func (f *fakeObservabilityMetrics) EndpointBreakdownOf(_ context.Context, w artemis.Workspace, service, endpoint string, _ artemis.Range) (*artemis.RequestBreakdown, error) {
	f.ask("endpoint-breakdown " + w.Key() + " " + service + " " + endpoint)
	if service != "orders" {
		return nil, artemis.ErrUnknownService
	}
	return &artemis.RequestBreakdown{Workspace: w, Service: service, Endpoint: endpoint, Sampled: 3, Joined: 2,
		Calls: []artemis.BreakdownCall{{Name: "SELECT items", Kind: "database", System: "postgresql", CallsPerRequest: 6}}, Repeated: []artemis.RepeatedCall{}}, nil
}

func (f *fakeObservabilityMetrics) SLOBudgetOf(_ context.Context, w artemis.Workspace, service string, _ map[string]artemis.SLOTarget) (*artemis.SLOBudget, error) {
	f.ask("slo-budget " + w.Key() + " " + service)
	if service != "orders" {
		return nil, artemis.ErrUnknownService
	}
	return &artemis.SLOBudget{Service: service, StepSeconds: 3600, Steps: []artemis.SLOBudgetStep{{T: 1, Requests: 2, Bad: 1}}}, nil
}

func (f *fakeObservabilityMetrics) ServiceCallsOf(_ context.Context, w artemis.Workspace, service string, _ artemis.Range) (*artemis.ServiceCalls, error) {
	f.ask("service-calls " + w.Key() + " " + service)
	if service != "orders" {
		return nil, artemis.ErrUnknownService
	}
	return &artemis.ServiceCalls{Workspace: w, Service: service, Endpoints: 2, Unjoined: []string{},
		Calls: []artemis.ServiceCall{{Kind: "service", System: "inventory", PeerID: "inventory", Peer: "inventory", Endpoints: []artemis.ServiceCallEndpoint{{Endpoint: "GET /a"}}}}}, nil
}

func (f *fakeObservabilityMetrics) ServiceInsightsOf(_ context.Context, w artemis.Workspace, service string, _ artemis.Range, _ artemis.ServiceFilter, _ map[string]artemis.SLOTarget) (*artemis.ServiceInsights, error) {
	f.ask("service-insights " + w.Key() + " " + service)
	if service != "orders" {
		return nil, artemis.ErrUnknownService
	}
	return &artemis.ServiceInsights{Workspace: w, Service: service, Findings: []artemis.Finding{
		{ID: "new-error-1", Severity: "warning", Kind: "new_error", Title: "New errors in GET /a", Target: artemis.FindingTarget{Type: "error", ID: "abc123abc123"}},
		{ID: "new-error-2", Severity: "warning", Kind: "new_error", Title: "New errors in GET /b", Target: artemis.FindingTarget{Type: "error", ID: "def456def456"}},
		{ID: "endpoint-1", Severity: "critical", Kind: "endpoint_failing", Title: "GET /c is failing", Target: artemis.FindingTarget{Type: "endpoint", Name: "GET /c"}},
	}, Checked: []string{"endpoints and dependencies"}, Unavailable: []string{}, TopStatusEndpoints: []artemis.StatusEndpoint{}}, nil
}

func (f *fakeObservabilityMetrics) Workloads(_ context.Context, w artemis.Workspace, r artemis.Range) (*artemis.Workloads, error) {
	f.ask("workloads " + w.Key())
	return &artemis.Workloads{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) ServiceMap(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.ServiceMap, error) {
	f.ask("map " + w.Key())
	return &artemis.ServiceMap{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) Synthetics(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Synthetics, error) {
	f.ask("synthetics " + w.Key())
	return &artemis.Synthetics{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) Databases(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Databases, error) {
	f.ask("databases " + w.Key())
	return &artemis.Databases{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) Queues(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Queues, error) {
	f.ask("queues " + w.Key())
	return &artemis.Queues{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) Logs(_ context.Context, w artemis.Workspace, _ artemis.Range, flt artemis.LogFilter) (*artemis.Logs, error) {
	f.ask("logs " + w.Key() + " " + flt.Text)
	return &artemis.Logs{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) Spans(_ context.Context, w artemis.Workspace, _ artemis.Range, _ artemis.TraceFilter) (*artemis.SpanHits, error) {
	f.ask("spans " + w.Key())
	return &artemis.SpanHits{Workspace: w}, nil
}

func (f *fakeObservabilityMetrics) TraceFlow(_ context.Context, w artemis.Workspace, _ artemis.Range, _ artemis.TraceFilter) (*artemis.TraceFlow, error) {
	f.ask("trace-flow " + w.Key())
	return &artemis.TraceFlow{Workspace: w}, nil
}

func (f *fakeObservabilityMetrics) Traces(_ context.Context, w artemis.Workspace, _ artemis.Range, flt artemis.TraceFilter) (*artemis.Traces, error) {
	f.ask("traces " + w.Key())
	return &artemis.Traces{Workspace: w}, f.err
}

// The one trace the fake knows, and the commit its span ran.
const (
	tracedID     = "690026b34062494fe48abff07cd4caed"
	tracedCommit = "0123456789abcdef0123456789abcdef01234567"
)

func (f *fakeObservabilityMetrics) TraceDetail(_ context.Context, w artemis.Workspace, id string) (*artemis.TraceDetail, error) {
	f.ask("trace " + w.Key() + " " + id)
	if id != "690026b34062494fe48abff07cd4caed" {
		return nil, artemis.ErrNotFound
	}
	return &artemis.TraceDetail{TraceID: id, Spans: []artemis.SpanRow{{Service: "orders", Resource: map[string]string{
		"vcs.repository.url.full": "https://git.example.com/tfs/Shop/_git/orders", "vcs.ref.head.revision": tracedCommit}}}}, f.err
}

func (f *fakeObservabilityMetrics) ConnectedTrace(_ context.Context, w artemis.Workspace, id string, _ artemis.Range) (*artemis.ConnectedTraceDetail, error) {
	f.ask("trace-connected " + w.Key() + " " + id)
	if id != "690026b34062494fe48abff07cd4caed" {
		return nil, artemis.ErrNotFound
	}
	return &artemis.ConnectedTraceDetail{TraceDetail: artemis.TraceDetail{TraceID: "stitched:" + id}}, f.err
}

func (f *fakeObservabilityMetrics) MobileOf(_ context.Context, w artemis.Workspace, _ artemis.Range, _ artemis.RumFilter) (*artemis.Mobile, error) {
	f.ask("mobile " + w.Key())
	return &artemis.Mobile{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) MobileCountsOf(_ context.Context, w artemis.Workspace, _ artemis.Range, filter artemis.RumFilter) (*artemis.MobileCounts, error) {
	f.ask("mobile-counts " + w.Key() + " " + filter.Search)
	return &artemis.MobileCounts{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) MobileIssuesOf(_ context.Context, w artemis.Workspace, _ artemis.Range, filter artemis.RumFilter) (*artemis.MobileIssues, error) {
	f.ask("mobile-issues " + w.Key() + " " + filter.Search)
	return &artemis.MobileIssues{Workspace: w, Issues: []artemis.MobileIssue{}}, nil
}

func (f *fakeObservabilityMetrics) MobileIssueOf(_ context.Context, w artemis.Workspace, _ artemis.Range, _ artemis.RumFilter, id string) (*artemis.MobileIssueDetail, error) {
	f.ask("mobile-issue " + w.Key() + " " + id)
	if id == "mobile:000000000000" {
		return nil, artemis.ErrMobileIssueNotFound
	}
	return &artemis.MobileIssueDetail{Workspace: w, Issue: artemis.MobileIssue{ID: id}}, nil
}

func (f *fakeObservabilityMetrics) MobileSummaryOf(_ context.Context, w artemis.Workspace, _ artemis.Range, filter artemis.RumFilter) (*artemis.MobileSummary, error) {
	f.ask("mobile-summary " + w.Key() + " " + filter.Search)
	return &artemis.MobileSummary{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) MobileVitalOf(_ context.Context, w artemis.Workspace, _ artemis.Range, _ artemis.RumFilter, key string) (*artemis.MobileVitalDetail, error) {
	f.ask("mobile-vital " + w.Key() + " " + key)
	if key == "nope" {
		return nil, artemis.ErrInvalidMobileVital
	}
	return &artemis.MobileVitalDetail{Workspace: w}, nil
}

func (f *fakeObservabilityMetrics) MobileExplorerOf(_ context.Context, w artemis.Workspace, _ artemis.Range, _ artemis.RumFilter, q artemis.MobileExplorerQuery) (*artemis.MobileExplorer, error) {
	f.ask(fmt.Sprintf("mobile-explorer %s %s/%s/%s/%s %v %v", w.Key(), q.Type, q.Viz, q.Group, q.Measure, q.Steps, q.With))
	if q.Type == "nope" {
		return nil, artemis.ErrInvalidMobileExplorer
	}
	return &artemis.MobileExplorer{Workspace: w}, nil
}

func (f *fakeObservabilityMetrics) MobileFacetsOf(_ context.Context, w artemis.Workspace, _ artemis.Range, filter artemis.RumFilter) (*artemis.MobileFacets, error) {
	f.ask("mobile-facets " + w.Key() + " " + filter.Search)
	return &artemis.MobileFacets{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) MobileReplayIndexOf(_ context.Context, w artemis.Workspace, _ artemis.Range, _ artemis.RumFilter) (*artemis.MobileReplay, error) {
	f.ask("mobile-replay " + w.Key())
	return &artemis.MobileReplay{}, nil
}

func (f *fakeObservabilityMetrics) MobileReplaySegmentsOf(_ context.Context, w artemis.Workspace, _ artemis.Range, _ artemis.RumFilter, _, _ int) (*artemis.MobileReplay, error) {
	f.ask("mobile-replay-data " + w.Key())
	return &artemis.MobileReplay{}, nil
}

func (f *fakeObservabilityMetrics) WebReplayIndexOf(_ context.Context, w artemis.Workspace, _ artemis.Range, filter artemis.RumFilter) (*artemis.MobileReplay, error) {
	f.ask("web-replay " + w.Key() + " " + filter.Session)
	return &artemis.MobileReplay{}, nil
}

func (f *fakeObservabilityMetrics) WebReplaySegmentsOf(_ context.Context, w artemis.Workspace, _ artemis.Range, filter artemis.RumFilter, from, to int) (*artemis.MobileReplay, error) {
	f.ask(fmt.Sprintf("web-replay-data %s %s %d-%d", w.Key(), filter.Session, from, to))
	return &artemis.MobileReplay{}, nil
}

func (f *fakeObservabilityMetrics) RUM(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.RUM, error) {
	f.ask("rum " + w.Key())
	return &artemis.RUM{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) Errors(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Errors, error) {
	f.ask("errors " + w.Key())
	return &artemis.Errors{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) IssueSamples(_ context.Context, w artemis.Workspace, _ artemis.Range, i artemis.IssueRef) (*artemis.Traces, error) {
	f.ask("error-samples " + w.Key() + " " + i.Operation)
	return &artemis.Traces{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) Hosts(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Hosts, error) {
	f.ask("hosts " + w.Key())
	return &artemis.Hosts{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) Processes(_ context.Context, w artemis.Workspace, node string) (*artemis.Processes, error) {
	f.ask("processes " + w.Key() + " " + node)
	if node == "bad node" {
		return nil, artemis.ErrInvalidQuery
	}
	return &artemis.Processes{Workspace: w, Node: node}, f.err
}

func (f *fakeObservabilityMetrics) Agents(context.Context) (*artemis.Agents, error) {
	return &artemis.Agents{Agents: []artemis.Agent{}}, nil
}

func (f *fakeObservabilityMetrics) AgentHistory(context.Context, artemis.Range, string, string) (*artemis.AgentDetail, error) {
	return &artemis.AgentDetail{}, nil
}

func (f *fakeObservabilityMetrics) Hub(context.Context) (*artemis.Hub, error) {
	return &artemis.Hub{}, nil
}

func (f *fakeObservabilityMetrics) Azure(context.Context) (*artemis.Azure, error) {
	f.ask("azure")
	return &artemis.Azure{Kinds: []artemis.AzureKind{}, Resources: []artemis.AzureResource{}}, f.err
}

func (f *fakeObservabilityMetrics) AzureResource(_ context.Context, _ artemis.Range, id string) (*artemis.AzureDetail, error) {
	f.ask("azure-resource " + id)
	if id == "bad" {
		return nil, artemis.ErrInvalidQuery
	}
	if id == "/gone" {
		return nil, nil
	}
	return &artemis.AzureDetail{}, f.err
}

func (f *fakeObservabilityMetrics) Profiling(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Profiling, error) {
	f.ask("profiling " + w.Key())
	return &artemis.Profiling{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) ProfileFor(_ context.Context, w artemis.Workspace, _ artemis.Range, service, kind string, _ artemis.ProfileFilter) (*artemis.Profile, error) {
	f.ask("profile " + w.Key() + " " + service)
	if kind != "cpu" {
		return nil, artemis.ErrInvalidQuery
	}
	if service != "orders" {
		return nil, artemis.ErrUnknownService
	}
	return &artemis.Profile{Workspace: w, Service: service}, f.err
}

func (f *fakeObservabilityMetrics) Deployments(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Deployments, error) {
	f.ask("deployments " + w.Key())
	return &artemis.Deployments{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) SLOs(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.SLOs, error) {
	f.ask("slos " + w.Key())
	return &artemis.SLOs{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) Security(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Security, error) {
	f.ask("security " + w.Key())
	return &artemis.Security{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) Network(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Network, error) {
	f.ask("network " + w.Key())
	return &artemis.Network{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) Kubernetes(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Kubernetes, error) {
	f.ask("kubernetes " + w.Key())
	return &artemis.Kubernetes{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) Events(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Events, error) {
	f.ask("events " + w.Key())
	return &artemis.Events{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) Watchdog(_ context.Context, w artemis.Workspace) (*artemis.Watchdog, error) {
	f.ask("watchdog " + w.Key())
	return &artemis.Watchdog{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) MetricCatalog(_ context.Context, w artemis.Workspace) (*artemis.MetricCatalog, error) {
	f.ask("metrics-catalog " + w.Key())
	return &artemis.MetricCatalog{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) MetricLabelsOf(_ context.Context, w artemis.Workspace, metric string) (*artemis.MetricLabels, error) {
	f.ask("metrics-labels " + w.Key())
	if metric != "x_total" {
		return nil, artemis.ErrInvalidQuery
	}
	return &artemis.MetricLabels{Metric: metric}, f.err
}

func (f *fakeObservabilityMetrics) RunMetricQuery(_ context.Context, w artemis.Workspace, _ artemis.Range, q artemis.MetricQuery) (*artemis.MetricResult, error) {
	f.ask("metrics-query " + w.Key() + " " + q.Metric)
	if q.Validate() != nil {
		return nil, artemis.ErrInvalidQuery
	}
	return &artemis.MetricResult{Query: q}, f.err
}

func (f *fakeObservabilityMetrics) LogPatternsOf(_ context.Context, w artemis.Workspace, _ artemis.Range, _ artemis.LogFilter) (*artemis.LogPatterns, error) {
	f.ask("log-patterns " + w.Key())
	return &artemis.LogPatterns{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) LogAnalyticsOf(_ context.Context, w artemis.Workspace, _ artemis.Range, _ artemis.LogFilter, groupBy string) (*artemis.LogAnalytics, error) {
	f.ask("log-analytics " + w.Key())
	if groupBy != "service_name" {
		return nil, artemis.ErrInvalidGrouping
	}
	return &artemis.LogAnalytics{Workspace: w}, f.err
}

func (f *fakeObservabilityMetrics) TraceAnalyticsOf(_ context.Context, w artemis.Workspace, _ artemis.Range, q artemis.TraceAnalyticsQuery) (*artemis.TraceAnalytics, error) {
	f.ask("trace-analytics " + w.Key())
	if q.GroupBy != "name" {
		return nil, artemis.ErrInvalidGrouping
	}
	return &artemis.TraceAnalytics{Workspace: w}, f.err
}

type fakeObservabilityDashboards struct {
	saved map[int64]artemis.Dashboard
	next  int64
}

func (f *fakeObservabilityDashboards) Dashboards(context.Context, artemis.Workspace) ([]artemis.Dashboard, error) {
	out := []artemis.Dashboard{}
	for _, d := range f.saved {
		out = append(out, d)
	}
	return out, nil
}

func (f *fakeObservabilityDashboards) DashboardByID(_ context.Context, _ artemis.Workspace, id int64) (*artemis.Dashboard, error) {
	d, ok := f.saved[id]
	if !ok {
		return nil, artemis.ErrDashboardNotFound
	}
	return &d, nil
}

func (f *fakeObservabilityDashboards) SaveDashboard(_ context.Context, _ artemis.Workspace, d artemis.Dashboard, actor string) (*artemis.Dashboard, error) {
	if err := d.Validate(); err != nil {
		return nil, err
	}
	if d.ID == 0 {
		f.next++
		d.ID, d.CreatedBy = f.next, actor
	} else {
		d.CreatedBy = f.saved[d.ID].CreatedBy
	}
	d.UpdatedBy = actor
	f.saved[d.ID] = d
	return &d, nil
}

func (f *fakeObservabilityDashboards) DeleteDashboard(_ context.Context, _ artemis.Workspace, id int64) error {
	delete(f.saved, id)
	return nil
}

type fakeObservabilityCatalog struct {
	entries map[string]artemis.CatalogEntry
	saved   []string
}

func (f *fakeObservabilityCatalog) CatalogEntries(context.Context, artemis.Workspace) (map[string]artemis.CatalogEntry, error) {
	return f.entries, nil
}

func (f *fakeObservabilityCatalog) SaveCatalogEntry(_ context.Context, w artemis.Workspace, e artemis.CatalogEntry, actor string) error {
	if err := e.Validate(); err != nil {
		return err
	}
	f.saved = append(f.saved, w.Key()+" "+e.Service+" "+e.TeamID+" "+actor)
	f.entries[e.Service] = e
	return nil
}

type fakeObservabilityGrants struct {
	allowed map[string]map[string]bool // team -> workspace key
	err     error
	set     []string
}

func (f *fakeObservabilityGrants) Grants(context.Context) ([]artemis.Grant, error) {
	return []artemis.Grant{}, nil
}

func (f *fakeObservabilityGrants) AllowedWorkspaces(_ context.Context, teams []string) (map[string]bool, error) {
	if f.err != nil {
		return nil, f.err
	}
	out := map[string]bool{}
	for _, team := range teams {
		for key := range f.allowed[team] {
			out[key] = true
		}
	}
	return out, nil
}

func (f *fakeObservabilityGrants) SetGrant(_ context.Context, team string, w artemis.Workspace, allowed bool, actor string) error {
	if team == "" || w.Cluster == "" {
		return artemis.ErrInvalidGrant
	}
	f.set = append(f.set, team+" "+w.Key()+" "+actor)
	return nil
}

var (
	obsDemo  = artemis.Workspace{Cluster: "shop-k3s", Project: "shop-platform"}
	obsOther = artemis.Workspace{Cluster: "demo-prod", Project: "demo-prod"}
)

type obsSession struct {
	role       string
	permission bool
	teams      string
	username   string
	// projects: pairs granted to the caller directly (Manage permissions).
	projects []string
}

func observabilityHandler(metrics *fakeObservabilityMetrics, grants *fakeObservabilityGrants, s obsSession) http.Handler {
	username := s.username
	if username == "" {
		username = "tester"
	}
	callers := func(*http.Request) Caller {
		return Caller{Authenticated: true, Role: s.role, Username: username, Observability: s.permission, Teams: teamList(s.teams), Projects: s.projects}
	}
	return NewObservabilityHandler(metrics, grants, callers)
}

func obsGet(t *testing.T, h http.Handler, target string) (*httptest.ResponseRecorder, map[string]any) {
	t.Helper()
	response := httptest.NewRecorder()
	h.ServeHTTP(response, httptest.NewRequest(http.MethodGet, target, nil))
	body := map[string]any{}
	_ = json.Unmarshal(response.Body.Bytes(), &body)
	return response, body
}

func discovered() *fakeObservabilityMetrics {
	return &fakeObservabilityMetrics{workspaces: []artemis.WorkspaceSummary{{Workspace: obsDemo}, {Workspace: obsOther}}}
}

func TestObservabilityNeedsTheOptInPermission(t *testing.T) {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "staff", permission: false, teams: "lab"})
	if response, _ := obsGet(t, h, observabilityPath+"/workspaces"); response.Code != http.StatusForbidden {
		t.Fatalf("status = %d, want 403", response.Code)
	}
}

func TestObservabilityShowsATeamOnlyItsGrantedWorkspaces(t *testing.T) {
	metrics := discovered()
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	h := observabilityHandler(metrics, grants, obsSession{role: "staff", permission: true, teams: "network, lab"})
	response, body := obsGet(t, h, observabilityPath+"/workspaces")
	if response.Code != http.StatusOK {
		t.Fatalf("status = %d", response.Code)
	}
	list := body["workspaces"].([]any)
	if len(list) != 1 || list[0].(map[string]any)["project"] != "shop-platform" || body["can_manage"] != false {
		t.Fatalf("body = %v", body)
	}
	if response, _ := obsGet(t, h, observabilityPath+"/overview?cluster=demo-prod&project=demo-prod"); response.Code != http.StatusNotFound {
		t.Fatalf("an ungranted workspace answered %d", response.Code)
	}
	for _, page := range []string{"overview", "workloads", "map", "synthetics", "databases", "queues", "logs", "traces", "rum", "mobile", "errors", "hosts", "processes", "profiling", "deployments", "slos", "security", "network", "kubernetes", "events", "watchdog", "metrics-catalog", "log-patterns"} {
		if response, _ := obsGet(t, h, observabilityPath+"/"+page+"?cluster=shop-k3s&project=shop-platform&range=6h"); response.Code != http.StatusOK {
			t.Fatalf("%s for a granted workspace answered %d", page, response.Code)
		}
		if response, _ := obsGet(t, h, observabilityPath+"/"+page+"?cluster=demo-prod&project=demo-prod"); response.Code != http.StatusNotFound {
			t.Fatalf("%s for an ungranted workspace answered %d", page, response.Code)
		}
	}
	for _, asked := range metrics.asked {
		if strings.Contains(asked, "demo-prod") {
			t.Fatalf("metrics were queried for an ungranted workspace: %v", metrics.asked)
		}
	}
}

func TestObservabilityFailsClosedWhenGrantsCannotBeRead(t *testing.T) {
	grants := &fakeObservabilityGrants{err: errors.New("relation does not exist")}
	h := observabilityHandler(discovered(), grants, obsSession{role: "leader", permission: true, teams: "lab"})
	_, body := obsGet(t, h, observabilityPath+"/workspaces")
	if list := body["workspaces"].([]any); len(list) != 0 {
		t.Fatalf("workspaces = %v", list)
	}
}

func TestObservabilityOpensAProjectGrantedDirectly(t *testing.T) {
	// No team grant, and the team grants cannot even be read: the project
	// given to the caller on Manage permissions still opens, and only it.
	grants := &fakeObservabilityGrants{err: errors.New("relation does not exist")}
	h := observabilityHandler(discovered(), grants, obsSession{role: "guest", permission: true, projects: []string{obsOther.Key()}})
	_, body := obsGet(t, h, observabilityPath+"/workspaces")
	list := body["workspaces"].([]any)
	if len(list) != 1 {
		t.Fatalf("workspaces = %v, want only %s", list, obsOther.Key())
	}
	got := list[0].(map[string]any)
	if got["cluster"] != obsOther.Cluster || got["project"] != obsOther.Project {
		t.Fatalf("workspace = %v, want %s", got, obsOther.Key())
	}
}

func TestObservabilityAdministratorSeesEveryWorkspace(t *testing.T) {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	_, body := obsGet(t, h, observabilityPath+"/workspaces")
	if list := body["workspaces"].([]any); len(list) != 2 || body["can_manage"] != true {
		t.Fatalf("body = %v", body)
	}
}

func TestObservabilityNeverTellsThePageWhyMetricsFailed(t *testing.T) {
	metrics := discovered()
	metrics.err = errors.New("Post \"https://platform.example.com/query/prometheus/api/v1/query\": dial tcp 10.0.1.11:443: i/o timeout")
	h := observabilityHandler(metrics, &fakeObservabilityGrants{}, obsSession{role: "admin"})
	response, _ := obsGet(t, h, observabilityPath+"/workspaces")
	if response.Code != http.StatusBadGateway {
		t.Fatalf("status = %d", response.Code)
	}
	for _, leak := range []string{"platform", "10.252", "prometheus", "tcp"} {
		if strings.Contains(strings.ToLower(response.Body.String()), leak) {
			t.Fatalf("response names %q: %s", leak, response.Body.String())
		}
	}
}

func TestObservabilityServiceAndRangeValidation(t *testing.T) {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	base := observabilityPath + "/service?cluster=shop-k3s&project=shop-platform"
	if response, _ := obsGet(t, h, base+"&service=orders"); response.Code != http.StatusOK {
		t.Fatalf("known service answered %d", response.Code)
	}
	if response, _ := obsGet(t, h, base+"&service=nope"); response.Code != http.StatusNotFound {
		t.Fatalf("unknown service answered %d", response.Code)
	}
	if response, _ := obsGet(t, h, base+"&service=orders&range=2y"); response.Code != http.StatusBadRequest {
		t.Fatalf("unknown range answered %d", response.Code)
	}
}

func TestObservabilityAccessIsForAdministrators(t *testing.T) {
	grants := &fakeObservabilityGrants{}
	staff := observabilityHandler(discovered(), grants, obsSession{role: "leader", permission: true, teams: "lab"})
	put := func(h http.Handler, body string) int {
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(http.MethodPut, observabilityPath+"/access", strings.NewReader(body)))
		return response.Code
	}
	grant := `{"team_id":"network","cluster":"shop-k3s","project":"shop-platform","allowed":true}`
	if code := put(staff, grant); code != http.StatusForbidden {
		t.Fatalf("leader PUT = %d", code)
	}
	admin := observabilityHandler(discovered(), grants, obsSession{role: "admin"})
	if code := put(admin, grant); code != http.StatusOK || len(grants.set) != 1 || grants.set[0] != "network shop-k3s/shop-platform tester" {
		t.Fatalf("admin PUT = %d, set = %v", code, grants.set)
	}
	if code := put(admin, `{"team_id":"","cluster":"","project":""}`); code != http.StatusBadRequest {
		t.Fatalf("empty grant = %d", code)
	}
}

func TestSourceNeedsATraceThatRanTheCode(t *testing.T) {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"}).(*ObservabilityHandler).
		WithSources(artemis.NewSourceReader([]string{"git.example.com"}, func() string { return "" }))
	code := "/source?cluster=shop-k3s&project=shop-platform&file=/src/app.js&line=3&repository=" +
		"https%3A%2F%2Fgit.example.com%2Ftfs%2FShop%2F_git%2Forders&commit="
	for path, want := range map[string]int{
		code + tracedCommit + "&trace_id=" + tracedID:           http.StatusOK,
		code + tracedCommit:                                     http.StatusNotFound,
		code + tracedCommit + "&trace_id=0000000000000000":      http.StatusNotFound,
		code + "ffffffffffffffffffff" + "&trace_id=" + tracedID: http.StatusNotFound,
	} {
		if response, _ := obsGet(t, h, observabilityPath+path); response.Code != want {
			t.Errorf("%s: status %d, want %d", path, response.Code, want)
		}
	}
}

func TestObservabilityLogAndTraceFilters(t *testing.T) {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	base := observabilityPath
	ws := "cluster=shop-k3s&project=shop-platform"
	for path, want := range map[string]int{
		"/logs?" + ws + "&level=error&q=timeout":                                  http.StatusOK,
		"/logs?" + ws + "&level=fatal":                                            http.StatusBadRequest,
		"/logs?" + ws + "&trace_id=not-a-trace":                                   http.StatusBadRequest,
		"/traces?" + ws + "&errors=1&min_ms=500":                                  http.StatusOK,
		"/traces?" + ws + "&min_ms=-1":                                            http.StatusBadRequest,
		"/traces?" + ws + "&service=a%22b":                                        http.StatusBadRequest,
		"/trace?" + ws + "&trace_id=690026b34062494fe48abff07cd4caed":             http.StatusOK,
		"/trace?" + ws + "&trace_id=0000000000000000":                             http.StatusNotFound,
		"/trace?" + ws + "&connected=1&trace_id=690026b34062494fe48abff07cd4caed": http.StatusOK,
		"/trace?" + ws + "&connected=1&trace_id=0000000000000000":                 http.StatusNotFound,
	} {
		if response, _ := obsGet(t, h, base+path); response.Code != want {
			t.Errorf("%s: status %d, want %d", path, response.Code, want)
		}
	}
}

func TestObservabilityPhase4Parameters(t *testing.T) {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	ws := "cluster=shop-k3s&project=shop-platform"
	for path, want := range map[string]int{
		"/error-samples?" + ws + "&service=orders&operation=GET%20%2Forders&message=&status=402": http.StatusOK,
		"/error-samples?" + ws + "&service=orders&operation=":                                    http.StatusBadRequest,
		"/error-samples?" + ws + "&service=orders&operation=x&status=abc":                        http.StatusBadRequest,
		"/profile?" + ws + "&service=orders":                                                     http.StatusOK,
		"/profile?" + ws + "&service=billing":                                                    http.StatusNotFound,
	} {
		if response, _ := obsGet(t, h, observabilityPath+path); response.Code != want {
			t.Errorf("%s: status %d, want %d", path, response.Code, want)
		}
	}
}

func TestObservabilityServiceCatalog(t *testing.T) {
	metrics := discovered()
	catalog := &fakeObservabilityCatalog{entries: map[string]artemis.CatalogEntry{"retired": {Service: "retired", TeamID: "network"}}}
	ws := "?cluster=shop-k3s&project=shop-platform"
	staff := observabilityHandler(metrics, &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}},
		obsSession{role: "staff", permission: true, teams: "lab"}).(*ObservabilityHandler).WithCatalog(catalog)
	put := func(h http.Handler, body string) int {
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(http.MethodPut, observabilityPath+"/catalog"+ws, strings.NewReader(body)))
		return response.Code
	}
	entry := `{"service":"orders","team_id":"lab","tier":"tier-1","repository_url":"https://tfs.example/orders"}`
	if code := put(staff, entry); code != http.StatusForbidden {
		t.Fatalf("staff PUT = %d", code)
	}
	leader := observabilityHandler(metrics, &fakeObservabilityGrants{}, obsSession{role: "admin"}).(*ObservabilityHandler).WithCatalog(catalog)
	if code := put(leader, entry); code != http.StatusOK || len(catalog.saved) != 1 {
		t.Fatalf("admin PUT = %d, saved %v", code, catalog.saved)
	}
	for _, bad := range []string{`{"service":"orders","repository_url":"javascript:alert(1)"}`, `{"service":"orders","tier":"gold"}`, `{"service":"a\"b"}`} {
		if code := put(leader, bad); code != http.StatusBadRequest {
			t.Errorf("%s: %d", bad, code)
		}
	}
	response, body := obsGet(t, staff, observabilityPath+"/catalog"+ws)
	if response.Code != http.StatusOK || body["can_edit"] != false {
		t.Fatalf("GET = %d %v", response.Code, body)
	}
	rows := body["services"].([]any)
	if len(rows) != 2 {
		t.Fatalf("rows = %v", rows)
	}
	orders := rows[0].(map[string]any)
	if orders["service"] != "orders" || orders["tier"] != "tier-1" {
		t.Fatalf("orders row = %v", orders)
	}
	if response, _ := obsGet(t, staff, observabilityPath+"/catalog?cluster=demo-prod&project=demo-prod"); response.Code != http.StatusNotFound {
		t.Fatalf("ungranted workspace catalog = %d", response.Code)
	}
}

func TestObservabilityServiceLinks(t *testing.T) {
	catalog := &fakeObservabilityCatalog{entries: map[string]artemis.CatalogEntry{"orders": {Service: "orders", TeamID: "lab", Tier: "tier-1"}}}
	ws := "?cluster=shop-k3s&project=shop-platform"
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"}).(*ObservabilityHandler).WithCatalog(catalog)
	response, body := obsGet(t, h, observabilityPath+"/service-links"+ws+"&service=orders")
	if response.Code != http.StatusOK || body["on_call"] != nil || body["catalog"].(map[string]any)["tier"] != "tier-1" {
		t.Fatalf("GET = %d %v", response.Code, body)
	}
	if deps := body["dependencies"].([]any); len(deps) != 1 || deps[0].(map[string]any)["service"] != "PostgreSQL 1" {
		t.Fatalf("dependencies = %v", body["dependencies"])
	}
	if response, _ := obsGet(t, h, observabilityPath+"/service-links"+ws+"&service=ghost"); response.Code != http.StatusNotFound {
		t.Fatalf("unknown service = %d", response.Code)
	}
	staff := observabilityHandler(discovered(), &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}},
		obsSession{role: "staff", permission: true, teams: "lab"})
	if response, _ := obsGet(t, staff, observabilityPath+"/service-links?cluster=demo-prod&project=demo-prod&service=orders"); response.Code != http.StatusNotFound {
		t.Fatalf("ungranted workspace = %d", response.Code)
	}
}

func TestObservabilityEndpointBreakdown(t *testing.T) {
	ws := "?cluster=shop-k3s&project=shop-platform"
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	response, body := obsGet(t, h, observabilityPath+"/endpoint-breakdown"+ws+"&service=orders&endpoint=GET%20%2Fa")
	if response.Code != http.StatusOK || body["joined"] != float64(2) || len(body["calls"].([]any)) != 1 {
		t.Fatalf("GET = %d %v", response.Code, body)
	}
	if response, _ := obsGet(t, h, observabilityPath+"/endpoint-breakdown"+ws+"&service=ghost&endpoint=x"); response.Code != http.StatusNotFound {
		t.Fatalf("unknown endpoint = %d", response.Code)
	}
	staff := observabilityHandler(discovered(), &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}},
		obsSession{role: "staff", permission: true, teams: "lab"})
	if response, _ := obsGet(t, staff, observabilityPath+"/endpoint-breakdown?cluster=demo-prod&project=demo-prod&service=orders&endpoint=x"); response.Code != http.StatusNotFound {
		t.Fatalf("ungranted workspace = %d", response.Code)
	}
}

func TestObservabilitySLOBudget(t *testing.T) {
	ws := "?cluster=shop-k3s&project=shop-platform"
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	response, body := obsGet(t, h, observabilityPath+"/slo-budget"+ws+"&service=orders")
	if response.Code != http.StatusOK || len(body["steps"].([]any)) != 1 {
		t.Fatalf("GET = %d %v", response.Code, body)
	}
	if response, _ := obsGet(t, h, observabilityPath+"/slo-budget"+ws+"&service=ghost"); response.Code != http.StatusNotFound {
		t.Fatalf("unknown service = %d", response.Code)
	}
}

func TestObservabilityServiceCalls(t *testing.T) {
	ws := "?cluster=shop-k3s&project=shop-platform"
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	response, body := obsGet(t, h, observabilityPath+"/service-calls"+ws+"&service=orders")
	if response.Code != http.StatusOK || len(body["calls"].([]any)) != 1 {
		t.Fatalf("GET = %d %v", response.Code, body)
	}
	if response, _ := obsGet(t, h, observabilityPath+"/service-calls"+ws+"&service=ghost"); response.Code != http.StatusNotFound {
		t.Fatalf("unknown service = %d", response.Code)
	}
}

func TestObservabilityServiceInsights(t *testing.T) {
	ws := "?cluster=shop-k3s&project=shop-platform"
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	response, body := obsGet(t, h, observabilityPath+"/service-insights"+ws+"&service=orders")
	if response.Code != http.StatusOK || len(body["findings"].([]any)) != 3 {
		t.Fatalf("GET = %d %v", response.Code, body)
	}
	if response, _ := obsGet(t, h, observabilityPath+"/service-insights"+ws+"&service=ghost"); response.Code != http.StatusNotFound {
		t.Fatalf("unknown service = %d", response.Code)
	}
	if response, _ := obsGet(t, h, observabilityPath+"/service-insights"+ws+"&service=orders&env=a%22b"); response.Code != http.StatusBadRequest {
		t.Fatalf("invalid filter = %d", response.Code)
	}
	withStates := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"}).(*ObservabilityHandler).
		WithIssueStates(&fakeIssueStates{states: map[string]artemis.IssueState{"abc123abc123": {Status: "resolved"}, "def456def456": {Status: "open"}}})
	if _, body := obsGet(t, withStates, observabilityPath+"/service-insights"+ws+"&service=orders"); len(body["findings"].([]any)) != 2 {
		t.Fatalf("a resolved error issue stays in findings: %v", body["findings"])
	}
	staff := observabilityHandler(discovered(), &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}},
		obsSession{role: "staff", permission: true, teams: "lab"})
	if response, _ := obsGet(t, staff, observabilityPath+"/service-insights?cluster=demo-prod&project=demo-prod&service=orders"); response.Code != http.StatusNotFound {
		t.Fatalf("ungranted workspace = %d", response.Code)
	}
}

func TestObservabilityDashboardsAndExplorer(t *testing.T) {
	store := &fakeObservabilityDashboards{saved: map[int64]artemis.Dashboard{}}
	ws := "?cluster=shop-k3s&project=shop-platform"
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	as := func(role string) http.Handler {
		h := observabilityHandler(discovered(), grants, obsSession{role: role, permission: true, teams: "lab"}).(*ObservabilityHandler)
		return h.WithDashboards(store)
	}
	call := func(h http.Handler, method, path, body string) int {
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(method, observabilityPath+path, strings.NewReader(body)))
		return response.Code
	}
	board := `{"name":"Orders","widgets":[{"title":"RPS","type":"line","query":{"metric":"x_total","aggregation":"sum","function":"auto"}}]}`
	if code := call(as("guest"), http.MethodPut, "/dashboard"+ws, board); code != http.StatusForbidden {
		t.Fatalf("guest create = %d", code)
	}
	if code := call(as("staff"), http.MethodPut, "/dashboard"+ws, board); code != http.StatusOK || store.saved[1].CreatedBy != "tester" {
		t.Fatalf("staff create = %d, %+v", code, store.saved)
	}
	other := store.saved[1]
	other.CreatedBy = "someone-else"
	store.saved[1] = other
	for _, role := range []string{"guest", "staff", "leader", "admin"} {
		response := httptest.NewRecorder()
		as(role).ServeHTTP(response, httptest.NewRequest(http.MethodGet, observabilityPath+"/dashboards"+ws, nil))
		var list struct {
			Dashboards []struct {
				CanEdit bool `json:"can_edit"`
			} `json:"dashboards"`
			CanCreate bool `json:"can_create"`
		}
		if err := json.Unmarshal(response.Body.Bytes(), &list); err != nil || len(list.Dashboards) != 1 {
			t.Fatalf("%s listing = %s, %v", role, response.Body.String(), err)
		}
		if list.CanCreate != (role != "guest") || list.Dashboards[0].CanEdit != (role == "leader" || role == "admin") {
			t.Errorf("%s listing permissions = %+v", role, list)
		}
	}
	if code := call(as("staff"), http.MethodPut, "/dashboard"+ws+"&id=1", board); code != http.StatusForbidden {
		t.Fatalf("staff editing another's dashboard = %d", code)
	}
	if code := call(as("leader"), http.MethodDelete, "/dashboard"+ws+"&id=1", ""); code != http.StatusOK {
		t.Fatalf("leader delete = %d", code)
	}
	if code := call(as("staff"), http.MethodPut, "/dashboard"+ws, `{"name":"x","widgets":[{"type":"pie","query":{"metric":"x_total","aggregation":"sum","function":"auto"}}]}`); code != http.StatusBadRequest {
		t.Fatalf("invalid dashboard = %d", code)
	}
	if code := call(as("staff"), http.MethodGet, "/dashboard"+ws+"&id=99", ""); code != http.StatusNotFound {
		t.Fatalf("missing dashboard = %d", code)
	}
	if code := call(as("staff"), http.MethodPost, "/metrics-query"+ws+"&range=1h", `{"metric":"x_total","aggregation":"sum","function":"auto"}`); code != http.StatusOK {
		t.Fatalf("query = %d", code)
	}
	if code := call(as("staff"), http.MethodPost, "/metrics-query"+ws+"&range=1h", `{"metric":"x_total","aggregation":"median","function":"auto"}`); code != http.StatusBadRequest {
		t.Fatalf("invalid query = %d", code)
	}
	if code := call(as("staff"), http.MethodPost, "/metrics-query?cluster=demo-prod&project=demo-prod&range=1h", `{"metric":"x_total","aggregation":"sum","function":"auto"}`); code != http.StatusNotFound {
		t.Fatalf("ungranted query = %d", code)
	}
	if code := call(as("staff"), http.MethodGet, "/metrics-labels"+ws+"&metric=other", ""); code != http.StatusNotFound {
		t.Fatalf("unknown metric labels = %d", code)
	}
	if code := call(as("staff"), http.MethodGet, "/log-analytics"+ws+"&group_by=secret", ""); code != http.StatusBadRequest {
		t.Fatalf("invalid log grouping = %d", code)
	}
	if code := call(as("staff"), http.MethodGet, "/trace-analytics"+ws+"&group_by=name&measure=count", ""); code != http.StatusOK {
		t.Fatalf("trace analytics = %d", code)
	}
	if code := call(as("staff"), http.MethodGet, "/logs"+ws+"&live=1", ""); code != http.StatusOK {
		t.Fatalf("live logs = %d", code)
	}
}

func TestObservabilityRumExplorerChecksWorkspaceAndFilters(t *testing.T) {
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	h := observabilityHandler(discovered(), grants, obsSession{role: "staff", permission: true, teams: "lab"})
	for _, tc := range []struct {
		query  string
		status int
	}{
		{"?cluster=shop-k3s&project=shop-platform&range=7d", http.StatusOK},
		{"?cluster=shop-k3s&project=shop-platform&session_id=x%22or%20true", http.StatusBadRequest},
		{"?cluster=demo-prod&project=demo-prod", http.StatusNotFound},
	} {
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(http.MethodGet, observabilityPath+"/rum-explorer"+tc.query, nil))
		if response.Code != tc.status {
			t.Errorf("%s = %d, want %d", tc.query, response.Code, tc.status)
		}
	}
}

func TestObservabilityProcessesRefusesABadHost(t *testing.T) {
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	h := observabilityHandler(discovered(), grants, obsSession{role: "staff", permission: true, teams: "lab"})
	if response, _ := obsGet(t, h, observabilityPath+"/processes?cluster=shop-k3s&project=shop-platform&node=bad+node"); response.Code != http.StatusBadRequest {
		t.Fatalf("bad host answered %d", response.Code)
	}
}

func (f *fakeObservabilityMetrics) SecurityWorkloadOf(_ context.Context, w artemis.Workspace, _ artemis.Range, namespace, workload, kind string) (*artemis.SecurityWorkload, error) {
	f.ask("security-workload " + w.Key())
	return &artemis.SecurityWorkload{Namespace: namespace, Workload: workload, Kind: kind, Controls: []artemis.FailedControl{}, Vulnerabilities: []artemis.ImageVulnerability{}}, f.err
}

// The page reads every list's length: an empty one is [], never null.
func TestObservabilitySecurityListsAreNeverNull(t *testing.T) {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	ws := "?cluster=shop-k3s&project=shop-platform&range=1h"
	response, body := obsGet(t, h, observabilityPath+"/security-workload"+ws+"&namespace=apps&workload=orders&kind=Deployment")
	if response.Code != http.StatusOK || body["controls"] == nil || body["vulnerabilities"] == nil {
		t.Fatalf("security-workload = %d %s", response.Code, response.Body.String())
	}
	if response, body := obsGet(t, h, observabilityPath+"/security"+ws); response.Code != http.StatusOK || body["signals"] == nil {
		t.Fatalf("security = %d %s", response.Code, response.Body.String())
	}
}

func (f *fakeObservabilityMetrics) VulnerabilityOf(_ context.Context, w artemis.Workspace, _ artemis.Range, id string) (*artemis.VulnerabilityUsage, error) {
	f.ask("vulnerability " + w.Key())
	if id == "CVE-0000-0" {
		return nil, artemis.ErrUnknownFinding
	}
	return &artemis.VulnerabilityUsage{ID: id, Packages: []artemis.VulnerablePackage{}, Affected: []artemis.Placement{}}, f.err
}

func (f *fakeObservabilityMetrics) ImageOf(_ context.Context, w artemis.Workspace, _ artemis.Range, image string) (*artemis.ImageUsage, error) {
	f.ask("image " + w.Key())
	return &artemis.ImageUsage{ImageID: image, Placements: []artemis.Placement{}, Vulnerabilities: []artemis.ImageVuln{}}, f.err
}

// A vulnerability or image panel answers for the caller's workspace, and 404 when it does not run there.
func TestObservabilityEntityPanels(t *testing.T) {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	ws := "?cluster=shop-k3s&project=shop-platform&range=1h"
	if response, body := obsGet(t, h, observabilityPath+"/vulnerability"+ws+"&id=CVE-2024-1"); response.Code != http.StatusOK || body["affected"] == nil {
		t.Fatalf("vulnerability = %d %s", response.Code, response.Body.String())
	}
	if response, _ := obsGet(t, h, observabilityPath+"/vulnerability"+ws+"&id=CVE-0000-0"); response.Code != http.StatusNotFound {
		t.Fatalf("unknown vulnerability = %d", response.Code)
	}
	if response, body := obsGet(t, h, observabilityPath+"/image"+ws+"&image=sha256:abc"); response.Code != http.StatusOK || body["placements"] == nil {
		t.Fatalf("image = %d %s", response.Code, response.Body.String())
	}
}

func TestObservabilityMobileSummaryAndVital(t *testing.T) {
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	h := observabilityHandler(discovered(), grants, obsSession{role: "staff", permission: true, teams: "lab"})
	ws := "?cluster=shop-k3s&project=shop-platform&range=7d"
	for _, tc := range []struct {
		path   string
		status int
	}{
		{"/mobile-summary" + ws + "&search=os:Android", http.StatusOK},
		{"/mobile-summary" + ws + "&search=kind:anything", http.StatusBadRequest},
		{"/mobile-vital" + ws + "&vital=ttid_cold", http.StatusOK},
		{"/mobile-vital" + ws + "&vital=nope", http.StatusBadRequest},
		{"/mobile-explorer" + ws + "&type=views&viz=funnel&step=Home&step=Cart&with=replay,crash", http.StatusOK},
		{"/mobile-explorer" + ws + "&type=nope", http.StatusBadRequest},
		{"/mobile-vital?cluster=demo-prod&project=demo-prod&vital=ttid_cold", http.StatusNotFound},
	} {
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(http.MethodGet, observabilityPath+tc.path, nil))
		if response.Code != tc.status {
			t.Errorf("%s = %d, want %d (%s)", tc.path, response.Code, tc.status, response.Body.String())
		}
	}
}

func TestObservabilityWebReplayChecksWorkspaceAndSession(t *testing.T) {
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	h := observabilityHandler(discovered(), grants, obsSession{role: "staff", permission: true, teams: "lab"})
	ws := "?cluster=shop-k3s&project=shop-platform&range=1h"
	for _, tc := range []struct {
		path   string
		status int
	}{
		{"/web-replay" + ws + "&session_id=4uyXYT4Bs1", http.StatusOK},
		{"/web-replay-data" + ws + "&session_id=4uyXYT4Bs1&from=0&to=5", http.StatusOK},
		{"/web-replay" + ws, http.StatusBadRequest},
		{"/web-replay" + ws + "&session_id=x%22or%20true", http.StatusBadRequest},
		{"/web-replay-data" + ws + "&session_id=s1&from=4&to=1", http.StatusBadRequest},
		{"/web-replay?cluster=demo-prod&project=demo-prod&session_id=s1", http.StatusNotFound},
	} {
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(http.MethodGet, observabilityPath+tc.path, nil))
		if response.Code != tc.status {
			t.Errorf("%s = %d, want %d", tc.path, response.Code, tc.status)
		}
	}
}
