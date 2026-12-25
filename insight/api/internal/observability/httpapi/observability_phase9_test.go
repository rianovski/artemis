package httpapi

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strconv"
	"strings"
	"testing"
	"time"

	"artemis-insight/internal/observability/artemis"
)

func (f *fakeObservabilityMetrics) EndpointWith(_ context.Context, w artemis.Workspace, service, endpoint string, _ artemis.Range, _ string) (*artemis.EndpointDetail, error) {
	f.ask("endpoint " + w.Key())
	if !artemis.ValidLabel(service) || !artemis.ValidEndpoint(endpoint) || endpoint == "missing" {
		return nil, artemis.ErrUnknownService
	}
	return &artemis.EndpointDetail{Workspace: w, Service: service, Endpoint: endpoint}, nil
}

func (f *fakeObservabilityMetrics) SpanPercentile(_ context.Context, w artemis.Workspace, service, name string, _ float64, _ time.Time) (*int, error) {
	f.ask("span-percentile " + w.Key())
	if !artemis.ValidLabel(service) || !artemis.ValidEndpoint(name) {
		return nil, artemis.ErrInvalidQuery
	}
	p := 70
	return &p, nil
}

func (f *fakeObservabilityMetrics) PodMetricsOf(_ context.Context, w artemis.Workspace, _ artemis.Range, namespace, pod string) (*artemis.PodMetrics, error) {
	f.ask("pod " + w.Key())
	if pod != "owned" {
		return nil, artemis.ErrNotFound
	}
	return &artemis.PodMetrics{Workspace: w, Namespace: namespace, Pod: pod}, nil
}

func (f *fakeObservabilityMetrics) UniversalServicesOf(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.UniversalServices, error) {
	f.ask("usm " + w.Key())
	return &artemis.UniversalServices{Workspace: w}, nil
}

func (f *fakeObservabilityMetrics) ScorecardsOf(_ context.Context, w artemis.Workspace, entries map[string]artemis.CatalogEntry) (*artemis.Scorecards, error) {
	f.ask("scorecards " + w.Key())
	out := &artemis.Scorecards{Workspace: w}
	for name := range entries {
		out.Services = append(out.Services, artemis.ServiceScore{Service: name})
	}
	return out, nil
}

type fakeSavedViews struct{ saved map[int64]artemis.SavedView }

func (f *fakeSavedViews) SavedViews(_ context.Context, _ artemis.Workspace, page, person string) ([]artemis.SavedView, error) {
	out := []artemis.SavedView{}
	for _, v := range f.saved {
		if v.Page == page && (v.Shared || v.CreatedBy == person) {
			out = append(out, v)
		}
	}
	return out, nil
}

func (f *fakeSavedViews) SavedViewByID(_ context.Context, _ artemis.Workspace, id int64, person string) (*artemis.SavedView, error) {
	v, ok := f.saved[id]
	if !ok || (!v.Shared && v.CreatedBy != person) {
		return nil, artemis.ErrSavedViewNotFound
	}
	return &v, nil
}

func (f *fakeSavedViews) SaveSavedView(_ context.Context, _ artemis.Workspace, v artemis.SavedView, actor string) (*artemis.SavedView, error) {
	if err := v.Validate(); err != nil {
		return nil, err
	}
	if v.ID == 0 {
		v.ID, v.CreatedBy = int64(len(f.saved)+1), actor
	} else {
		v.CreatedBy = f.saved[v.ID].CreatedBy
	}
	f.saved[v.ID] = v
	return &v, nil
}

func (f *fakeSavedViews) DeleteSavedView(_ context.Context, _ artemis.Workspace, id int64) error {
	delete(f.saved, id)
	return nil
}

type fakeNotebooks struct{ saved map[int64]artemis.Notebook }

func (f *fakeNotebooks) Notebooks(context.Context, artemis.Workspace) ([]artemis.Notebook, error) {
	out := []artemis.Notebook{}
	for _, n := range f.saved {
		out = append(out, n)
	}
	return out, nil
}

func (f *fakeNotebooks) NotebookByID(_ context.Context, _ artemis.Workspace, id int64) (*artemis.Notebook, error) {
	n, ok := f.saved[id]
	if !ok {
		return nil, artemis.ErrNotebookNotFound
	}
	return &n, nil
}

func (f *fakeNotebooks) SaveNotebook(_ context.Context, _ artemis.Workspace, n artemis.Notebook, actor string) (*artemis.Notebook, error) {
	if err := n.Validate(); err != nil {
		return nil, err
	}
	if n.ID == 0 {
		n.ID, n.CreatedBy = int64(len(f.saved)+1), actor
	} else {
		n.CreatedBy = f.saved[n.ID].CreatedBy
	}
	f.saved[n.ID] = n
	return &n, nil
}

func (f *fakeNotebooks) DeleteNotebook(_ context.Context, _ artemis.Workspace, id int64) error {
	delete(f.saved, id)
	return nil
}

func TestObservabilityPhase9Routes(t *testing.T) {
	views := &fakeSavedViews{saved: map[int64]artemis.SavedView{}}
	books := &fakeNotebooks{saved: map[int64]artemis.Notebook{}}
	catalog := &fakeObservabilityCatalog{entries: map[string]artemis.CatalogEntry{"orders": {Service: "orders", TeamID: "lab"}}}
	ws := "?cluster=shop-k3s&project=shop-platform"
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	as := func(role, user string) http.Handler {
		h := observabilityHandler(discovered(), grants, obsSession{role: role, permission: true, teams: "lab", username: user}).(*ObservabilityHandler)
		return h.WithSavedViews(views).WithNotebooks(books).WithCatalog(catalog)
	}
	call := func(h http.Handler, method, path, body string) *httptest.ResponseRecorder {
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(method, observabilityPath+path, strings.NewReader(body)))
		return response
	}

	// Endpoint names may carry characters a label value may not.
	if r := call(as("staff", "a"), http.MethodGet, "/endpoint"+ws+"&range=1h&service=orders&endpoint=GET%20%2Forders%2F%3Cint%3Aid%3E", ""); r.Code != http.StatusOK {
		t.Fatalf("endpoint = %d %s", r.Code, r.Body.String())
	}
	if r := call(as("staff", "a"), http.MethodGet, "/endpoint"+ws+"&range=1h&service=orders&endpoint=missing", ""); r.Code != http.StatusNotFound {
		t.Fatalf("missing endpoint = %d", r.Code)
	}
	if r := call(as("staff", "a"), http.MethodGet, "/endpoint?cluster=demo-prod&project=demo-prod&range=1h&service=orders&endpoint=x", ""); r.Code != http.StatusNotFound {
		t.Fatalf("ungranted endpoint = %d", r.Code)
	}
	if r := call(as("staff", "a"), http.MethodGet, "/usm"+ws+"&range=1h", ""); r.Code != http.StatusOK {
		t.Fatalf("usm = %d", r.Code)
	}
	if r := call(as("staff", "a"), http.MethodGet, "/scorecards"+ws, ""); r.Code != http.StatusOK || !strings.Contains(r.Body.String(), `"orders"`) {
		t.Fatalf("scorecards = %d %s", r.Code, r.Body.String())
	}

	// Saved views: private to their author unless shared.
	view := `{"page":"logs","name":"Errors","state":{"level":"error"}}`
	if r := call(as("guest", "g"), http.MethodPut, "/saved-views"+ws, view); r.Code != http.StatusForbidden {
		t.Fatalf("guest save = %d", r.Code)
	}
	if r := call(as("staff", "a"), http.MethodPut, "/saved-views"+ws, view); r.Code != http.StatusOK {
		t.Fatalf("save = %d %s", r.Code, r.Body.String())
	}
	if r := call(as("staff", "a"), http.MethodPut, "/saved-views"+ws, `{"page":"logs","name":"x","state":"not an object"}`); r.Code != http.StatusBadRequest {
		t.Fatalf("invalid view = %d", r.Code)
	}
	listed := func(user string) int {
		r := call(as("staff", user), http.MethodGet, "/saved-views"+ws+"&page=logs", "")
		var body struct {
			Views []json.RawMessage `json:"views"`
		}
		_ = json.Unmarshal(r.Body.Bytes(), &body)
		return len(body.Views)
	}
	if listed("a") != 1 || listed("b") != 0 {
		t.Fatalf("private view listing a=%d b=%d", listed("a"), listed("b"))
	}
	if r := call(as("staff", "a"), http.MethodPut, "/saved-views"+ws+"&id=1", `{"name":"Errors","state":{"level":"error"},"shared":true}`); r.Code != http.StatusOK {
		t.Fatalf("share = %d %s", r.Code, r.Body.String())
	}
	if listed("b") != 1 {
		t.Fatal("shared view not listed for others")
	}
	if r := call(as("staff", "b"), http.MethodDelete, "/saved-views"+ws+"&id=1", ""); r.Code != http.StatusForbidden {
		t.Fatalf("staff deleting another's view = %d", r.Code)
	}
	if r := call(as("leader", "c"), http.MethodDelete, "/saved-views"+ws+"&id=1", ""); r.Code != http.StatusOK {
		t.Fatalf("leader deleting a shared view = %d", r.Code)
	}
	if r := call(as("staff", "a"), http.MethodGet, "/saved-views"+ws+"&page=secret", ""); r.Code != http.StatusBadRequest {
		t.Fatalf("unknown page = %d", r.Code)
	}

	// Notebooks: edited under the dashboard rule.
	book := `{"title":"Checkout 402","cells":[{"type":"text","text":"Mulai dari error"},{"type":"metric","chart_type":"line","query":{"metric":"x_total","aggregation":"sum","function":"auto"}},{"type":"logs","service":"orders","level":"error"},{"type":"traces","service":"orders","errors":true}]}`
	if r := call(as("staff", "a"), http.MethodPut, "/notebook"+ws, book); r.Code != http.StatusOK {
		t.Fatalf("notebook create = %d %s", r.Code, r.Body.String())
	}
	if r := call(as("staff", "b"), http.MethodPut, "/notebook"+ws+"&id=1", book); r.Code != http.StatusForbidden {
		t.Fatalf("staff editing another's notebook = %d", r.Code)
	}
	if r := call(as("staff", "a"), http.MethodPut, "/notebook"+ws, `{"title":"x","cells":[{"type":"shell"}]}`); r.Code != http.StatusBadRequest {
		t.Fatalf("invalid cell = %d", r.Code)
	}
	if r := call(as("guest", "g"), http.MethodGet, "/notebooks"+ws, ""); r.Code != http.StatusOK || !strings.Contains(r.Body.String(), `"cells":4,"blocks":["text","metric","logs","traces"],"excerpt":"Mulai dari error"`) || !strings.Contains(r.Body.String(), `"can_create":false`) {
		t.Fatalf("notebook listing = %d %s", r.Code, r.Body.String())
	}
	if r := call(as("admin", "z"), http.MethodDelete, "/notebook"+ws+"&id=1", ""); r.Code != http.StatusOK {
		t.Fatalf("admin delete = %d", r.Code)
	}
}

func TestObservabilityAcceptsAbsoluteRanges(t *testing.T) {
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	h := observabilityHandler(discovered(), grants, obsSession{role: "staff", permission: true, teams: "lab"})
	now := time.Now().Unix()
	for query, want := range map[string]int{
		fmt.Sprintf("&range=abs:%d-%d", now-7200, now-3600):           http.StatusOK,
		fmt.Sprintf("&range=abs:%d-%d", now-3600, now-7200):           http.StatusBadRequest,
		fmt.Sprintf("&range=abs:%d-%d", now-400*86400, now-399*86400): http.StatusBadRequest,
		"&range=abs:x-y": http.StatusBadRequest,
	} {
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(http.MethodGet, observabilityPath+"/overview?cluster=shop-k3s&project=shop-platform"+query, nil))
		if response.Code != want {
			t.Errorf("%s = %d, want %d", query, response.Code, want)
		}
	}
}

func TestObservabilitySpanPercentileAndPod(t *testing.T) {
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	h := observabilityHandler(discovered(), grants, obsSession{role: "staff", permission: true, teams: "lab"})
	ws := "?cluster=shop-k3s&project=shop-platform"
	for path, want := range map[string]int{
		"/span-percentile" + ws + "&service=orders&name=GET%20%2Fx&duration_ms=120&at=1792750000": http.StatusOK,
		"/span-percentile" + ws + "&service=orders&name=x&duration_ms=abc&at=1":                   http.StatusBadRequest,
		"/span-percentile" + ws + "&service=a%22b&name=x&duration_ms=1&at=1":                      http.StatusBadRequest,
		"/pod" + ws + "&range=1h&namespace=shop&pod=owned":                                        http.StatusOK,
		"/pod" + ws + "&range=1h&namespace=shop&pod=foreign":                                      http.StatusNotFound,
		"/pod?cluster=demo-prod&project=demo-prod&range=1h&namespace=shop&pod=owned":        http.StatusNotFound,
	} {
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(http.MethodGet, observabilityPath+path, nil))
		if response.Code != want {
			t.Errorf("%s = %d, want %d", path, response.Code, want)
		}
	}
}

func (f *fakeObservabilityMetrics) TraceFacetsOf(_ context.Context, w artemis.Workspace, _ artemis.Range, search string) (*artemis.Facets, error) {
	f.ask("trace-facets " + w.Key())
	if _, err := artemis.ParseSearch(search); err != nil {
		return nil, err
	}
	return &artemis.Facets{Workspace: w}, nil
}

func (f *fakeObservabilityMetrics) LogFacetsOf(_ context.Context, w artemis.Workspace, _ artemis.Range, search string) (*artemis.Facets, error) {
	f.ask("log-facets " + w.Key())
	if err := (artemis.LogFilter{Query: search}).Validate(); err != nil {
		return nil, err
	}
	return &artemis.Facets{Workspace: w}, nil
}

func (f *fakeObservabilityMetrics) IssueDetailOf(_ context.Context, w artemis.Workspace, _ artemis.Range, ref artemis.IssueRef) (*artemis.IssueDetail, error) {
	return &artemis.IssueDetail{Workspace: w, Issue: artemis.Issue{ID: "0123456789ab", Service: ref.Service}}, nil
}

type fakeIssueStates struct{ states map[string]artemis.IssueState }

func (f *fakeIssueStates) IssueStates(context.Context, artemis.Workspace) (map[string]artemis.IssueState, error) {
	return f.states, nil
}

func (f *fakeIssueStates) SetIssueState(_ context.Context, _ artemis.Workspace, id, status, actor string) error {
	if len(id) != 12 || (status != "open" && status != "ignored" && status != "resolved") {
		return artemis.ErrInvalidIssueStatus
	}
	f.states[id] = artemis.IssueState{Status: status, UpdatedBy: actor}
	return nil
}

func TestObservabilityExplorerSearchAndIssues(t *testing.T) {
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	states := &fakeIssueStates{states: map[string]artemis.IssueState{}}
	as := func(role string) http.Handler {
		return observabilityHandler(discovered(), grants, obsSession{role: role, permission: true, teams: "lab"}).(*ObservabilityHandler).WithIssueStates(states)
	}
	ws := "?cluster=shop-k3s&project=shop-platform&range=1h"
	call := func(h http.Handler, method, path, body string) *httptest.ResponseRecorder {
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(method, observabilityPath+path, strings.NewReader(body)))
		return response
	}
	for path, want := range map[string]int{
		"/trace-facets" + ws + "&search=service%3Aorders%20-status%3Aerror": http.StatusOK,
		"/trace-facets" + ws + "&search=" + strings.Repeat("x", 1200):       http.StatusBadRequest,
		"/log-facets" + ws + "&search=level%3Aerror%20timeout":              http.StatusOK,
		"/log-facets" + ws + "&search=trace_id%3Anot-a-trace":               http.StatusBadRequest,
		"/traces" + ws + "&search=duration%3A%3E100ms":                      http.StatusOK,
		"/traces" + ws + "&search=" + strings.Repeat("y", 1200):             http.StatusBadRequest,
		"/issue" + ws + "&service=orders&operation=GET%20%2Fx&message=boom": http.StatusOK,
		"/issue" + ws + "&service=orders&operation=&message=boom":           http.StatusBadRequest,
	} {
		if r := call(as("staff"), http.MethodGet, path, ""); r.Code != want {
			t.Errorf("%s = %d, want %d (%s)", path, r.Code, want, r.Body.String())
		}
	}
	if r := call(as("guest"), http.MethodPut, "/issue-status"+ws, `{"id":"0123456789ab","status":"resolved"}`); r.Code != http.StatusForbidden {
		t.Fatalf("guest triage = %d", r.Code)
	}
	if r := call(as("staff"), http.MethodPut, "/issue-status"+ws, `{"id":"0123456789ab","status":"resolved"}`); r.Code != http.StatusOK || states.states["0123456789ab"].Status != "resolved" {
		t.Fatalf("triage = %d %+v", r.Code, states.states)
	}
	if r := call(as("staff"), http.MethodPut, "/issue-status"+ws, `{"id":"0123456789ab","status":"deleted"}`); r.Code != http.StatusBadRequest {
		t.Fatalf("unknown status = %d", r.Code)
	}
	if r := call(as("staff"), http.MethodGet, "/issue"+ws+"&service=orders&operation=GET%20%2Fx&message=boom", ""); !strings.Contains(r.Body.String(), `"status":"resolved"`) {
		t.Fatalf("issue state not merged: %s", r.Body.String())
	}
}

func (f *fakeObservabilityMetrics) QueryDetailOf(_ context.Context, w artemis.Workspace, _ artemis.Range, id string) (*artemis.QueryDetail, error) {
	if _, err := strconv.ParseInt(id, 10, 64); err != nil {
		return nil, artemis.ErrInvalidQuery
	}
	return &artemis.QueryDetail{Workspace: w, QueryID: id}, nil
}

func (f *fakeObservabilityMetrics) NetworkFlowsOf(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.NetworkFlows, error) {
	f.ask("network-flows " + w.Key())
	return &artemis.NetworkFlows{Workspace: w, Flows: []artemis.NetworkFlow{}}, f.err
}

func (f *fakeObservabilityMetrics) DNSOf(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.DNS, error) {
	f.ask("dns " + w.Key())
	return &artemis.DNS{Workspace: w, Pods: []artemis.DNSPod{}}, f.err
}

func (f *fakeObservabilityMetrics) QueryMetricsOf(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.QueryMetrics, error) {
	f.ask("db-queries " + w.Key())
	return &artemis.QueryMetrics{Workspace: w, Queries: []artemis.QueryMetricRow{}}, f.err
}

func (f *fakeObservabilityMetrics) DatabaseInstanceOf(_ context.Context, w artemis.Workspace, _ artemis.Range, instance string) (*artemis.DatabaseInstance, error) {
	if instance == "bad" {
		return nil, artemis.ErrInvalidQuery
	}
	f.ask("db-instance " + w.Key() + " " + instance)
	return &artemis.DatabaseInstance{Workspace: w, Instance: instance}, f.err
}

func (f *fakeObservabilityMetrics) QueryMatchOf(_ context.Context, w artemis.Workspace, also []artemis.Workspace, _ artemis.Range, traceID, spanID string) (*artemis.QueryMatch, error) {
	if spanID == "" {
		return nil, artemis.ErrInvalidQuery
	}
	asked := "db-query-match " + w.Key() + " " + traceID + " " + spanID
	for _, other := range also {
		asked += " also " + other.Key()
	}
	f.ask(asked)
	return &artemis.QueryMatch{Queries: []artemis.StatementRow{}}, f.err
}

func TestObservabilityDatabaseQuery(t *testing.T) {
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	h := observabilityHandler(discovered(), grants, obsSession{role: "staff", permission: true, teams: "lab"})
	for path, want := range map[string]int{
		"/db-query?cluster=shop-k3s&project=shop-platform&range=1h&query_id=-2439163490342110424":     http.StatusOK,
		"/db-query?cluster=shop-k3s&project=shop-platform&range=1h&query_id=1%7D%20or%20%7B":          http.StatusBadRequest,
		"/db-query?cluster=demo-prod&project=demo-prod&range=1h&query_id=1":                   http.StatusNotFound,
		"/db-queries?cluster=shop-k3s&project=shop-platform&range=1h":                                 http.StatusOK,
		"/network-flows?cluster=shop-k3s&project=shop-platform&range=1h":                              http.StatusOK,
		"/dns?cluster=shop-k3s&project=shop-platform&range=1h":                                        http.StatusOK,
		"/network-flows?cluster=demo-prod&project=demo-prod&range=1h":                         http.StatusNotFound,
		"/dns?cluster=demo-prod&project=demo-prod&range=1h":                                   http.StatusNotFound,
		"/db-queries?cluster=demo-prod&project=demo-prod&range=1h":                            http.StatusNotFound,
		"/db-instance?cluster=shop-k3s&project=shop-platform&range=1h&instance=lab":                   http.StatusOK,
		"/db-instance?cluster=shop-k3s&project=shop-platform&range=1h&instance=bad":                   http.StatusBadRequest,
		"/db-instance?cluster=demo-prod&project=demo-prod&range=1h&instance=lab":              http.StatusNotFound,
		"/db-query-match?cluster=shop-k3s&project=shop-platform&range=1h&trace_id=ab&span_id=cd":      http.StatusOK,
		"/db-query-match?cluster=shop-k3s&project=shop-platform&range=1h&trace_id=ab":                 http.StatusNotFound,
		"/db-query-match?cluster=demo-prod&project=demo-prod&range=1h&trace_id=ab&span_id=cd": http.StatusNotFound,
	} {
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(http.MethodGet, observabilityPath+path, nil))
		if response.Code != want {
			t.Errorf("%s = %d, want %d", path, response.Code, want)
		}
	}
}

// A trace's query is also looked up in the cluster's other projects, but only
// in those the caller may open.
func TestObservabilityQueryMatchOnlyLooksInGrantedProjects(t *testing.T) {
	granted := artemis.Workspace{Cluster: obsDemo.Cluster, Project: "granted"}
	secret := artemis.Workspace{Cluster: obsDemo.Cluster, Project: "secret"}
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true, granted.Key(): true, obsOther.Key(): true}}}
	metrics := discovered()
	metrics.workspaces = append(metrics.workspaces, artemis.WorkspaceSummary{Workspace: granted}, artemis.WorkspaceSummary{Workspace: secret})
	h := observabilityHandler(metrics, grants, obsSession{role: "staff", permission: true, teams: "lab"})
	response := httptest.NewRecorder()
	h.ServeHTTP(response, httptest.NewRequest(http.MethodGet, observabilityPath+"/db-query-match?cluster=shop-k3s&project=shop-platform&range=1h&trace_id=ab&span_id=cd", nil))
	if response.Code != http.StatusOK {
		t.Fatalf("status = %d", response.Code)
	}
	want := "db-query-match " + obsDemo.Key() + " ab cd also " + granted.Key()
	if last := metrics.asked[len(metrics.asked)-1]; last != want {
		t.Fatalf("asked %q, want %q", last, want)
	}
}
