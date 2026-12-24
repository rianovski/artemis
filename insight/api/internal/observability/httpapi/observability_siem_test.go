package httpapi

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// The handler finds both by their methods: one that no longer fits would only
// show as a page that is unavailable.
var (
	_ observabilitySiemMetrics = (*artemis.Service)(nil)
	_ observabilitySiemPaths   = (*artemis.Service)(nil)
	_ ObservabilitySiemStore   = (*artemis.SQLAdapter)(nil)
)

type siemMetrics struct {
	*fakeObservabilityMetrics
	namespaces []string
	trend      artemis.SiemTrend
}

func (m siemMetrics) WorkspaceNamespaces(context.Context, artemis.Workspace) ([]string, error) {
	return m.namespaces, nil
}

// SiemTrend asks the store it is given, as the real one does.
func (m siemMetrics) SiemTrend(ctx context.Context, w artemis.Workspace, _ artemis.Range, namespaces []string, rules artemis.SiemRuleDetections) artemis.SiemTrend {
	found, _ := rules.SiemRuleTrend(ctx, w.Cluster, namespaces, time.Time{}, time.Time{}, time.Minute)
	m.trend.Series, m.trend.RulesUncounted, m.trend.RulesFrom = found.Series, found.Uncounted, found.Since
	return m.trend
}

func (m siemMetrics) SiemPaths(_ context.Context, w artemis.Workspace, r artemis.Range, signals []artemis.SiemSignal) *artemis.SiemPaths {
	return &artemis.SiemPaths{Workspace: w, Range: r.Key, Signals: signals}
}

type fakeSiem struct {
	fakeIssueStates
	asked   []string
	since   time.Time
	from    *time.Time
	changes []artemis.SiemChange
	actor   string
}

func (f *fakeSiem) SiemRuleTrend(context.Context, string, []string, time.Time, time.Time, time.Duration) (artemis.SiemRuleCounts, error) {
	return artemis.SiemRuleCounts{Series: []artemis.NamedSeries{{Name: "high", Points: []artemis.Point{{T: 1, V: 388}}}}, Since: f.from, Uncounted: f.from != nil}, nil
}

func (f *fakeSiem) SiemCursor(context.Context, string) (*time.Time, error) { return nil, nil }

func (f *fakeSiem) SiemSignalList(_ context.Context, cluster string, namespaces []string, since time.Time) ([]artemis.SiemSignal, error) {
	f.since = since
	f.asked = append(f.asked, cluster+":"+strings.Join(namespaces, ","))
	return []artemis.SiemSignal{{ID: 7, Cluster: cluster, Namespace: namespaces[0], Rule: "TD-003"}}, nil
}

func (f *fakeSiem) SiemSignalDetail(_ context.Context, _ string, _ []string, id int64) (*artemis.SiemSignalDetail, error) {
	if id != 7 {
		return nil, artemis.ErrUnknownSignal
	}
	return &artemis.SiemSignalDetail{Signal: artemis.SiemSignal{ID: 7}}, nil
}

func (f *fakeSiem) UpdateSiemSignal(_ context.Context, _ string, _ []string, change artemis.SiemChange, actor string) error {
	if err := change.Validate(); err != nil {
		return err
	}
	f.changes, f.actor = append(f.changes, change), actor
	return nil
}

func siemHandler(store *fakeSiem, role string, siem bool) http.Handler {
	return siemHandlerWith(store, role, siem, artemis.SiemTrend{})
}

func siemHandlerWith(store *fakeSiem, role string, siem bool, trend artemis.SiemTrend) http.Handler {
	callers := func(*http.Request) Caller {
		return Caller{Authenticated: true, Role: role, Username: "ana", Observability: true, SIEM: siem, Teams: teamList("lab")}
	}
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	metrics := siemMetrics{fakeObservabilityMetrics: discovered(), namespaces: []string{"shop"}, trend: trend}
	return NewObservabilityHandler(metrics, grants, callers).WithIssueStates(store)
}

func siemRequest(h http.Handler, method, target, body string) *httptest.ResponseRecorder {
	response := httptest.NewRecorder()
	h.ServeHTTP(response, httptest.NewRequest(method, target, strings.NewReader(body)))
	return response
}

func TestSiemNeedsItsOwnPermission(t *testing.T) {
	store := &fakeSiem{}
	ws := "cluster=shop-k3s&project=shop-platform"
	closed := siemHandler(store, "staff", false)
	if r := siemRequest(closed, http.MethodGet, observabilityPath+"/siem-signals?range=24h&"+ws, ""); r.Code != http.StatusForbidden {
		t.Fatalf("without observability:siem: %d", r.Code)
	}
	_, body := obsGet(t, closed, observabilityPath+"/workspaces")
	if body["can_siem"] != false {
		t.Fatalf("can_siem = %v", body["can_siem"])
	}
	if r := siemRequest(closed, http.MethodGet, observabilityPath+"/siem-paths?range=24h&"+ws, ""); r.Code != http.StatusForbidden {
		t.Fatalf("paths without observability:siem: %d", r.Code)
	}
	open := siemHandler(store, "staff", true)
	if _, body := obsGet(t, open, observabilityPath+"/workspaces"); body["can_siem"] != true {
		t.Fatalf("can_siem = %v", body["can_siem"])
	}
	if r := siemRequest(open, http.MethodGet, observabilityPath+"/siem-signals?range=24h&"+ws, ""); r.Code != http.StatusOK || !strings.Contains(r.Body.String(), `"TD-003"`) {
		t.Fatalf("list: %d %s", r.Code, r.Body.String())
	}
	if len(store.asked) != 1 || store.asked[0] != "shop-k3s:shop,azure.shop-platform" {
		t.Fatalf("scope asked: %v", store.asked)
	}
	if r := siemRequest(open, http.MethodGet, observabilityPath+"/siem-paths?range=24h&"+ws, ""); r.Code != http.StatusOK || !strings.Contains(r.Body.String(), `"TD-003"`) {
		t.Fatalf("paths: %d %s", r.Code, r.Body.String())
	}
	// A workspace the team was not granted is not found, signals or not.
	if r := siemRequest(open, http.MethodGet, observabilityPath+"/siem-signals?range=24h&cluster=demo-prod&project=demo-prod", ""); r.Code != http.StatusNotFound {
		t.Fatalf("ungranted workspace: %d", r.Code)
	}
	if r := siemRequest(open, http.MethodGet, observabilityPath+"/siem-signal?id=8&"+ws, ""); r.Code != http.StatusNotFound {
		t.Fatalf("unknown signal: %d", r.Code)
	}
}

func TestSiemTriage(t *testing.T) {
	store := &fakeSiem{}
	ws := "?cluster=shop-k3s&project=shop-platform"
	h := siemHandler(store, "staff", true)
	if r := siemRequest(h, http.MethodPut, observabilityPath+"/siem-signal"+ws, `{"id":7,"action":"assign","assignee":"me"}`); r.Code != http.StatusOK {
		t.Fatalf("assign: %d %s", r.Code, r.Body.String())
	}
	if store.changes[0].Assignee != "ana" || store.actor != "ana" {
		t.Fatalf("assigned %+v by %s", store.changes[0], store.actor)
	}
	if r := siemRequest(h, http.MethodPut, observabilityPath+"/siem-signal"+ws, `{"id":7,"action":"assign","assignee":"budi"}`); r.Code != http.StatusBadRequest {
		t.Fatalf("assigning someone else by name: %d", r.Code)
	}
	if r := siemRequest(h, http.MethodPut, observabilityPath+"/siem-signal"+ws, `{"id":7,"action":"status","status":"closed"}`); r.Code != http.StatusBadRequest || !strings.Contains(r.Body.String(), "resolution") {
		t.Fatalf("closing without a resolution: %d %s", r.Code, r.Body.String())
	}
	guest := siemHandler(store, "guest", true)
	if r := siemRequest(guest, http.MethodPut, observabilityPath+"/siem-signal"+ws, `{"id":7,"action":"note","note":"x"}`); r.Code != http.StatusForbidden {
		t.Fatalf("guest triage: %d", r.Code)
	}
	if r := siemRequest(h, http.MethodDelete, observabilityPath+"/siem-signal"+ws, ""); r.Code != http.StatusMethodNotAllowed {
		t.Fatalf("delete: %d", r.Code)
	}
}

func TestSiemSignalsCarryTheChartAndWhatItLeavesOut(t *testing.T) {
	from := time.Date(2026, 12, 23, 12, 5, 0, 0, time.UTC)
	store := &fakeSiem{from: &from}
	h := siemHandlerWith(store, "staff", true, artemis.SiemTrend{Missing: []string{"agents"}})
	ws := "cluster=shop-k3s&project=shop-platform"
	r := siemRequest(h, http.MethodGet, observabilityPath+"/siem-signals?range=24h&"+ws, "")
	for _, want := range []string{`"trend":[{"name":"high","points":[{"t":1,"v":388}]}]`, `"trend_missing":["agents"]`, `"trend_rules_uncounted":true`, `"trend_rules_from":"2026-12-23T12:05:00Z"`} {
		if !strings.Contains(r.Body.String(), want) {
			t.Fatalf("%s is not in %s", want, r.Body.String())
		}
	}
	// A window that ended lists what was closed since it began.
	end := time.Now().Add(-48 * time.Hour).Truncate(time.Second)
	start := end.Add(-time.Hour)
	if r := siemRequest(h, http.MethodGet, fmt.Sprintf("%s/siem-signals?range=abs:%d-%d&%s", observabilityPath, start.Unix(), end.Unix(), ws), ""); r.Code != http.StatusOK || !store.since.Equal(start) {
		t.Fatalf("%d, listed since %s, want %s", r.Code, store.since, start)
	}
}
