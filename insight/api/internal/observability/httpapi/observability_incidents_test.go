package httpapi

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// fakeIncidents keeps incidents in memory and applies the same rules as the store.
type fakeIncidents struct{ saved map[int64]artemis.Incident }

func (f *fakeIncidents) Incidents(context.Context, artemis.Workspace) ([]artemis.Incident, error) {
	out := []artemis.Incident{}
	for _, in := range f.saved {
		out = append(out, in)
	}
	return out, nil
}

func (f *fakeIncidents) IncidentByID(_ context.Context, _ artemis.Workspace, id int64) (*artemis.Incident, error) {
	in, ok := f.saved[id]
	if !ok {
		return nil, artemis.ErrIncidentNotFound
	}
	return &in, nil
}

func (f *fakeIncidents) CreateIncident(_ context.Context, _ artemis.Workspace, in artemis.Incident, actor string) (*artemis.Incident, error) {
	opened, err := artemis.NewIncident(in, actor, time.Now())
	if err != nil {
		return nil, err
	}
	opened.ID = int64(len(f.saved) + 1)
	f.saved[opened.ID] = opened
	return &opened, nil
}

func (f *fakeIncidents) UpdateIncident(_ context.Context, _ artemis.Workspace, id int64, ch artemis.IncidentChange, actor string) (*artemis.Incident, error) {
	in, ok := f.saved[id]
	if !ok {
		return nil, artemis.ErrIncidentNotFound
	}
	if err := artemis.ApplyIncidentChange(&in, ch, actor, time.Now()); err != nil {
		return nil, err
	}
	f.saved[id] = in
	return &in, nil
}

func TestObservabilityIncidentRoutes(t *testing.T) {
	store := &fakeIncidents{saved: map[int64]artemis.Incident{}}
	ws := "?cluster=shop-k3s&project=shop-platform"
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	as := func(role, user string) http.Handler {
		h := observabilityHandler(discovered(), grants, obsSession{role: role, permission: true, teams: "lab", username: user}).(*ObservabilityHandler)
		return h.WithIncidents(store)
	}
	call := func(h http.Handler, method, path, body string) *httptest.ResponseRecorder {
		response := httptest.NewRecorder()
		h.ServeHTTP(response, httptest.NewRequest(method, observabilityPath+path, strings.NewReader(body)))
		return response
	}

	open := `{"title":"checkout: 5xx after 2.14.0","service":"checkout","severity":"high","summary":"Error rate 7%","issue_id":"svc-checkout"}`
	if r := call(as("guest", "g"), http.MethodPost, "/incident"+ws, open); r.Code != http.StatusForbidden {
		t.Fatalf("guest open = %d", r.Code)
	}
	if r := call(as("staff", "a"), http.MethodPost, "/incident"+ws, `{"title":"","severity":"high"}`); r.Code != http.StatusBadRequest {
		t.Fatalf("empty title = %d", r.Code)
	}
	r := call(as("staff", "a"), http.MethodPost, "/incident"+ws, open)
	if r.Code != http.StatusOK {
		t.Fatalf("open = %d %s", r.Code, r.Body.String())
	}
	var body struct {
		Incident artemis.Incident `json:"incident"`
	}
	_ = json.Unmarshal(r.Body.Bytes(), &body)
	if body.Incident.ID != 1 || body.Incident.Status != "open" || body.Incident.CreatedBy != "a" {
		t.Fatalf("opened incident %+v", body.Incident)
	}

	if r := call(as("staff", "b"), http.MethodPatch, "/incident"+ws+"&id=1", `{"status":"acknowledged"}`); r.Code != http.StatusOK || !strings.Contains(r.Body.String(), `"assignee":"b"`) {
		t.Fatalf("ack = %d %s", r.Code, r.Body.String())
	}
	if r := call(as("staff", "b"), http.MethodPatch, "/incident"+ws+"&id=1", `{"status":"acknowledged"}`); r.Code != http.StatusBadRequest {
		t.Fatalf("repeat ack = %d", r.Code)
	}
	if r := call(as("staff", "b"), http.MethodPatch, "/incident"+ws+"&id=9", `{"note":"x"}`); r.Code != http.StatusNotFound {
		t.Fatalf("missing incident = %d", r.Code)
	}
	if r := call(as("guest", "g"), http.MethodPatch, "/incident"+ws+"&id=1", `{"status":"resolved"}`); r.Code != http.StatusForbidden {
		t.Fatalf("guest resolve = %d", r.Code)
	}
	if r := call(as("staff", "b"), http.MethodPatch, "/incident"+ws+"&id=1", `{"status":"resolved","note":"rolled back to 2.13.4"}`); r.Code != http.StatusOK {
		t.Fatalf("resolve = %d %s", r.Code, r.Body.String())
	}

	// Guests read: the list says they cannot change anything.
	if r := call(as("guest", "g"), http.MethodGet, "/incidents"+ws, ""); r.Code != http.StatusOK || !strings.Contains(r.Body.String(), `"status":"resolved"`) || !strings.Contains(r.Body.String(), `"can_edit":false`) {
		t.Fatalf("list = %d %s", r.Code, r.Body.String())
	}
	if r := call(as("staff", "a"), http.MethodGet, "/incident"+ws+"&id=1", ""); r.Code != http.StatusOK || !strings.Contains(r.Body.String(), `rolled back`) {
		t.Fatalf("get = %d %s", r.Code, r.Body.String())
	}
	if r := call(as("staff", "a"), http.MethodGet, "/incidents?cluster=demo-prod&project=demo-prod", ""); r.Code != http.StatusNotFound && r.Code != http.StatusForbidden {
		t.Fatalf("ungranted workspace = %d", r.Code)
	}
}
