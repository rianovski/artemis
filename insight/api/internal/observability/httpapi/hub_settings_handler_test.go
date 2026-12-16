package httpapi

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"artemis-insight/internal/observability/artemis"
)

type fakeHubSettings struct {
	saved   *artemis.HubSettings
	by      string
	report  artemis.HubControlReport
	checked bool
}

func (f *fakeHubSettings) HubSettings(context.Context) (artemis.HubSettingsState, error) {
	return artemis.HubSettingsState{Revision: 3, AppliedRevision: 2}, nil
}

func (f *fakeHubSettings) SetHubSettings(_ context.Context, s artemis.HubSettings, by string) (artemis.HubSettingsState, error) {
	if err := artemis.ValidateHubSettings(s); err != nil {
		return artemis.HubSettingsState{}, err
	}
	f.saved, f.by = &s, by
	return artemis.HubSettingsState{Revision: 4}, nil
}

func (f *fakeHubSettings) HubCheckIn(_ context.Context, r artemis.HubControlReport) (artemis.HubControlAnswer, error) {
	f.report, f.checked = r, true
	return artemis.HubControlAnswer{Revision: 4, PollSeconds: 60}, nil
}

func TestHubSettingsAreForAdministratorsAndValidated(t *testing.T) {
	store := &fakeHubSettings{}
	call := func(role, method, body string) *httptest.ResponseRecorder {
		h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: role, permission: true, teams: "lab"}).(*ConsoleObservabilityHandler).WithHubSettings(store)
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(method, consoleObservabilityPath+"/hub-settings", strings.NewReader(body)))
		return response
	}
	if got := call("leader", http.MethodGet, ""); got.Code != http.StatusForbidden {
		t.Fatalf("leader GET = %d", got.Code)
	}
	if got := call("admin", http.MethodGet, ""); got.Code != http.StatusOK || !strings.Contains(got.Body.String(), `"applied_revision":2`) {
		t.Fatalf("admin GET = %d %s", got.Code, got.Body)
	}
	bad := call("admin", http.MethodPut, `{"guards":{"tempo":{"enabled":true,"high_percent":80,"low_percent":78,"min_age_minutes":360}}}`)
	if bad.Code != http.StatusBadRequest || strings.Contains(bad.Body.String(), "artemis:") {
		t.Fatalf("low too close to high = %d %s", bad.Code, bad.Body)
	}
	ok := call("admin", http.MethodPut, `{"guards":{"tempo":{"enabled":false,"high_percent":90,"low_percent":80,"min_age_minutes":120}}}`)
	if ok.Code != http.StatusOK || store.saved == nil || store.saved.Guards["tempo"].HighPercent != 90 || store.saved.Guards["tempo"].Enabled {
		t.Fatalf("admin PUT = %d %s %+v", ok.Code, ok.Body, store.saved)
	}
}

func TestHubControlNeedsItsOwnKey(t *testing.T) {
	post := func(h http.Handler, key string) *httptest.ResponseRecorder {
		request := httptest.NewRequest(http.MethodPost, "/api/public/artemis/hub-control", strings.NewReader(`{"applied_revision":3,"message":"ok"}`))
		if key != "" {
			request.Header.Set("X-API-Key", key)
		}
		response := httptest.NewRecorder()
		h.ServeHTTP(response, request)
		return response
	}
	store := &fakeHubSettings{}
	h := NewArtemisEnrollHandler(&fakeEnrollment{}).WithHubControl(store, "hub-key", "aira-key")
	for _, key := range []string{"", "wrong", "aira-key"} {
		if got := post(h, key); got.Code != http.StatusForbidden || store.checked {
			t.Fatalf("key %q = %d", key, got.Code)
		}
	}
	if got := post(h, "hub-key"); got.Code != http.StatusOK || !strings.Contains(got.Body.String(), `"revision":4`) || store.report.AppliedRevision != 3 {
		t.Fatalf("hub key = %d %s", got.Code, got.Body)
	}
	shared := NewArtemisEnrollHandler(&fakeEnrollment{}).WithHubControl(store, "aira-key", "aira-key")
	if got := post(shared, "aira-key"); got.Code != http.StatusForbidden {
		t.Fatalf("a key another integration holds = %d", got.Code)
	}
	if got := post(NewArtemisEnrollHandler(&fakeEnrollment{}), "hub-key"); got.Code != http.StatusForbidden {
		t.Fatalf("no store = %d", got.Code)
	}
}

type fakeAgentControl struct {
	clusters  []artemis.AgentCluster
	namespace []string
	apm       []string
	restart   []string
}

func (f *fakeAgentControl) SetAgentApm(_ context.Context, cluster string, namespaces []string, overrides map[string]string, by string) (artemis.ApmPolicy, error) {
	namespaces, overrides, err := artemis.NormalizeApmPolicy(namespaces, overrides)
	if err != nil {
		return artemis.ApmPolicy{}, err
	}
	f.apm = append([]string{cluster, by}, namespaces...)
	for key, value := range overrides {
		f.apm = append(f.apm, key+"="+value)
	}
	return artemis.ApmPolicy{Revision: 1, Namespaces: namespaces, Overrides: overrides}, nil
}

func (f *fakeAgentControl) RestartApmWorkloads(_ context.Context, cluster string, workloads []artemis.ApmRestart, by string) (int, error) {
	f.restart = []string{cluster, by}
	for _, w := range workloads {
		if w.Kind != "Deployment" && w.Kind != "StatefulSet" && w.Kind != "DaemonSet" {
			return 0, artemis.ErrInvalidApmRestart
		}
		f.restart = append(f.restart, w.Namespace+"/"+w.Kind+"/"+w.Name)
	}
	return len(workloads), nil
}

func (f *fakeAgentControl) AgentClusters(context.Context) ([]artemis.AgentCluster, error) {
	return f.clusters, nil
}

func (f *fakeAgentControl) SetAgentCluster(context.Context, string, string, string, *artemis.AgentRelease) error {
	return nil
}

func (f *fakeAgentControl) SetAgentNamespaces(_ context.Context, cluster, mode string, names []string, by string) (artemis.NamespacePolicy, error) {
	mode, names, err := artemis.NormalizeNamespacePolicy(mode, names)
	if err != nil {
		return artemis.NamespacePolicy{}, err
	}
	f.namespace = append([]string{cluster, mode, by}, names...)
	return artemis.NamespacePolicy{Mode: mode, Namespaces: names, Revision: 1}, nil
}

func TestAgentNamespacesAreSetByAdministratorsOnly(t *testing.T) {
	put := func(role, body string) (*httptest.ResponseRecorder, *fakeAgentControl) {
		control := &fakeAgentControl{}
		h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: role}).(*ConsoleObservabilityHandler).WithAgentControl(control, nil)
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(http.MethodPut, consoleObservabilityPath+"/agent-clusters", strings.NewReader(body)))
		return response, control
	}
	response, control := put("admin", `{"cluster":"shop-prod","mode":"include","namespaces":["shop","api"]}`)
	if response.Code != http.StatusOK || strings.Join(control.namespace, ",") != "shop-prod,include,tester,api,shop" {
		t.Fatalf("admin = %d %s %v", response.Code, response.Body.String(), control.namespace)
	}
	if response, _ := put("admin", `{"cluster":"shop-prod","mode":"include","namespaces":[]}`); response.Code != http.StatusBadRequest {
		t.Errorf("include nothing = %d", response.Code)
	}
	if response, control := put("leader", `{"cluster":"shop-prod","mode":"all"}`); response.Code != http.StatusForbidden || control.namespace != nil {
		t.Errorf("leader = %d", response.Code)
	}
}

func TestRemovedClustersStayOffEveryPage(t *testing.T) {
	control := &fakeAgentControl{clusters: []artemis.AgentCluster{{Cluster: obsOther.Cluster, DesiredState: artemis.AgentRemoved}, {Cluster: obsDemo.Cluster, DesiredState: artemis.AgentRun}}}
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"}).(*ConsoleObservabilityHandler).WithAgentControl(control, nil)
	response, _ := obsGet(t, h, consoleObservabilityPath+"/workspaces")
	body := response.Body.String()
	if response.Code != http.StatusOK || strings.Contains(body, `"`+obsOther.Cluster+`"`) || !strings.Contains(body, `"`+obsDemo.Cluster+`"`) {
		t.Fatalf("workspaces = %d %s", response.Code, body)
	}
	other := consoleObservabilityPath + "/overview?range=1h&cluster=" + obsOther.Cluster + "&project=" + obsOther.Project
	if response, _ := obsGet(t, h, other); response.Code != http.StatusNotFound {
		t.Fatalf("a removed cluster's page = %d", response.Code)
	}
}

func TestAgentApmIsSetByAdministratorsOnly(t *testing.T) {
	call := func(role, method, path, body string) (*httptest.ResponseRecorder, *fakeAgentControl) {
		control := &fakeAgentControl{clusters: []artemis.AgentCluster{{Cluster: "shop-prod", DesiredState: artemis.AgentRun,
			ApmPolicy: artemis.ApmPolicy{Revision: 2, Namespaces: []string{"shop"}, Overrides: map[string]string{"shop/Deployment/web": "nodejs"}}}}}
		h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: role}).(*ConsoleObservabilityHandler).WithAgentControl(control, nil)
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(method, consoleObservabilityPath+path, strings.NewReader(body)))
		return response, control
	}
	response, control := call("admin", http.MethodPut, "/agent-apm", `{"cluster":"shop-prod","namespaces":["shop","api","shop"],"overrides":{"shop/Deployment/orders":"java","shop/Deployment/redis":"off","shop/Deployment/web":"auto"}}`)
	if response.Code != http.StatusOK || strings.Join(control.apm[:4], ",") != "shop-prod,tester,api,shop" || len(control.apm) != 6 {
		t.Fatalf("admin put = %d %s %v", response.Code, response.Body.String(), control.apm)
	}
	if response, _ := call("admin", http.MethodPut, "/agent-apm", `{"cluster":"shop-prod","namespaces":["shop"],"overrides":{"shop/Deployment/orders":"cobol"}}`); response.Code != http.StatusBadRequest {
		t.Errorf("unknown language = %d", response.Code)
	}
	if response, _ := call("admin", http.MethodPut, "/agent-apm", `{"cluster":"shop-prod","namespaces":["Shop_1"]}`); response.Code != http.StatusBadRequest {
		t.Errorf("bad namespace = %d", response.Code)
	}
	if response, control := call("leader", http.MethodPut, "/agent-apm", `{"cluster":"shop-prod","namespaces":["shop"]}`); response.Code != http.StatusForbidden || control.apm != nil {
		t.Errorf("leader = %d", response.Code)
	}
	response, _ = call("admin", http.MethodGet, "/agent-apm?cluster=shop-prod", "")
	if response.Code != http.StatusOK || !strings.Contains(response.Body.String(), `"planned":[{"namespace":"shop","kind":"Deployment","name":"web","language":"nodejs","source":"override"}]`) {
		t.Fatalf("get = %d %s", response.Code, response.Body.String())
	}
	if response, _ := call("admin", http.MethodGet, "/agent-apm?cluster=nope", ""); response.Code != http.StatusNotFound {
		t.Errorf("unknown cluster = %d", response.Code)
	}
	response, control = call("admin", http.MethodPost, "/agent-apm", `{"cluster":"shop-prod","namespace":"shop","kind":"Deployment","name":"orders"}`)
	if response.Code != http.StatusAccepted || strings.Join(control.restart, ",") != "shop-prod,tester,shop/Deployment/orders" ||
		!strings.Contains(response.Body.String(), `"queued":1`) {
		t.Fatalf("restart = %d %v", response.Code, control.restart)
	}
	response, control = call("admin", http.MethodPost, "/agent-apm", `{"cluster":"shop-prod","workloads":[{"namespace":"shop","kind":"Deployment","name":"orders"},{"namespace":"shop","kind":"StatefulSet","name":"db"}]}`)
	if response.Code != http.StatusAccepted || strings.Join(control.restart, ",") != "shop-prod,tester,shop/Deployment/orders,shop/StatefulSet/db" ||
		!strings.Contains(response.Body.String(), `"queued":2`) {
		t.Fatalf("restart all = %d %v %s", response.Code, control.restart, response.Body.String())
	}
	if response, _ := call("admin", http.MethodPost, "/agent-apm", `{"cluster":"shop-prod","namespace":"shop","kind":"Job","name":"x"}`); response.Code != http.StatusBadRequest {
		t.Errorf("restart a Job = %d", response.Code)
	}
}

func (f *fakeAgentControl) ForgetAgentHost(context.Context, string, string, string) error { return nil }
