package httpapi

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"artemis-insight/internal/observability/artemis"
)

type fakeMonitors struct {
	saved   []artemis.Monitor
	deleted []int64
	actor   string
}

func (f *fakeMonitors) Monitors(context.Context, artemis.Workspace) ([]artemis.Monitor, error) {
	return []artemis.Monitor{{ID: 1, Name: "Errors"}}, nil
}

func (f *fakeMonitors) MonitorEvents(context.Context, artemis.Workspace, int) ([]artemis.MonitorEvent, error) {
	return []artemis.MonitorEvent{}, nil
}

func (f *fakeMonitors) SaveMonitor(_ context.Context, _ artemis.Workspace, m artemis.Monitor, actor string) (*artemis.Monitor, error) {
	if err := m.Validate(); err != nil {
		return nil, err
	}
	f.saved, f.actor = append(f.saved, m), actor
	return &m, nil
}

func (f *fakeMonitors) DeleteMonitor(_ context.Context, _ artemis.Workspace, id int64) error {
	f.deleted = append(f.deleted, id)
	return nil
}

func monitorsHandler(store *fakeMonitors, s obsSession) http.Handler {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}, s)
	return h.(*ConsoleObservabilityHandler).WithMonitors(store)
}

func monitorRequest(h http.Handler, method, query, body string) *httptest.ResponseRecorder {
	request := httptest.NewRequest(method, consoleObservabilityPath+query, strings.NewReader(body))
	response := httptest.NewRecorder()
	h.ServeHTTP(response, request)
	return response
}

func TestMonitorsListNeedsAGrant(t *testing.T) {
	store := &fakeMonitors{}
	staff := obsSession{role: "staff", permission: true, teams: "lab"}
	q := "cluster=" + obsDemo.Cluster + "&project=" + obsDemo.Project
	response := monitorRequest(monitorsHandler(store, staff), http.MethodGet, "/monitors?"+q, "")
	if response.Code != http.StatusOK {
		t.Fatalf("status = %d", response.Code)
	}
	var body struct {
		Monitors  []artemis.Monitor         `json:"monitors"`
		Templates []artemis.MonitorTemplate `json:"templates"`
		CanEdit   bool                      `json:"can_edit"`
	}
	if err := json.Unmarshal(response.Body.Bytes(), &body); err != nil || len(body.Monitors) != 1 || len(body.Templates) == 0 || !body.CanEdit {
		t.Fatalf("body = %+v, %v", body, err)
	}
	stranger := obsSession{role: "staff", permission: true, teams: "network"}
	if response := monitorRequest(monitorsHandler(store, stranger), http.MethodGet, "/monitors?"+q, ""); response.Code != http.StatusForbidden && response.Code != http.StatusNotFound {
		t.Fatalf("another team's status = %d", response.Code)
	}
	body2 := `{"name":"x","template":"host_cpu","critical":90}`
	if response := monitorRequest(monitorsHandler(store, stranger), http.MethodPut, "/monitor?"+q, body2); response.Code != http.StatusForbidden && response.Code != http.StatusNotFound {
		t.Fatalf("another team's save = %d", response.Code)
	}
	if len(store.saved) != 0 {
		t.Fatalf("saved for a stranger: %+v", store.saved)
	}
}

func TestMonitorWrites(t *testing.T) {
	q := "cluster=" + obsDemo.Cluster + "&project=" + obsDemo.Project
	body := `{"name":"CPU","template":"host_cpu","critical":90,"enabled":true}`

	store := &fakeMonitors{}
	staff := monitorsHandler(store, obsSession{role: "staff", permission: true, teams: "lab", username: "ana"})
	if response := monitorRequest(staff, http.MethodPut, "/monitor?"+q, body); response.Code != http.StatusOK || store.actor != "ana" {
		t.Fatalf("staff save = %d, actor %q", response.Code, store.actor)
	}
	if response := monitorRequest(staff, http.MethodPut, "/monitor?"+q, `{"name":"x","template":"promql","critical":1}`); response.Code != http.StatusBadRequest {
		t.Fatalf("bad template = %d", response.Code)
	}
	if response := monitorRequest(staff, http.MethodDelete, "/monitor?id=7&"+q, ""); response.Code != http.StatusOK || len(store.deleted) != 1 || store.deleted[0] != 7 {
		t.Fatalf("delete = %d, %v", response.Code, store.deleted)
	}

	guest := monitorsHandler(&fakeMonitors{}, obsSession{role: "guest", permission: true, teams: "lab"})
	if response := monitorRequest(guest, http.MethodPut, "/monitor?"+q, body); response.Code != http.StatusForbidden {
		t.Fatalf("guest save = %d", response.Code)
	}
	if response := monitorRequest(guest, http.MethodDelete, "/monitor?id=7&"+q, ""); response.Code != http.StatusForbidden {
		t.Fatalf("guest delete = %d", response.Code)
	}
}
