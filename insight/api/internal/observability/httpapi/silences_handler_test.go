package httpapi

import (
	"context"
	"net/http"
	"strings"
	"testing"
	"time"

	"artemis-insight/internal/observability/artemis"
)

type fakeSilences struct{ saved, deleted int }

func (f *fakeSilences) Silences(context.Context, artemis.Workspace) ([]artemis.Silence, error) {
	start, end := time.Now().Add(-time.Hour), time.Now().Add(time.Hour)
	return []artemis.Silence{{ID: 1, Name: "deploy", StartsAt: &start, EndsAt: &end}}, nil
}
func (f *fakeSilences) SaveSilence(_ context.Context, _ artemis.Workspace, s artemis.Silence, _ string) (artemis.Silence, error) {
	s, err := s.Valid(time.Now())
	if err == nil {
		f.saved++
	}
	return s, err
}
func (f *fakeSilences) DeleteSilence(_ context.Context, _ artemis.Workspace, id int64, _ string) error {
	if id != 1 {
		return artemis.ErrSilenceNotFound
	}
	f.deleted++
	return nil
}

func TestSilences(t *testing.T) {
	store := &fakeSilences{}
	q := "?cluster=" + obsDemo.Cluster + "&project=" + obsDemo.Project
	as := func(s obsSession) http.Handler {
		return monitorsHandler(&fakeMonitors{}, s).(*ObservabilityHandler).WithSilences(store)
	}
	staff := as(obsSession{role: "staff", permission: true, teams: "lab"})
	good := `{"name":"nights","repeats":true,"timezone":"Asia/Jakarta","days":[1],"from":"22:00","to":"07:00"}`
	for name, s := range map[string]obsSession{"another team": {role: "staff", permission: true, teams: "network"}, "a viewer": {role: "guest", permission: true, teams: "lab"}} {
		if r := monitorRequest(as(s), http.MethodPut, "/monitor-silence"+q, good); r.Code != http.StatusForbidden && r.Code != http.StatusNotFound {
			t.Errorf("%s = %d", name, r.Code)
		}
	}
	if store.saved != 0 {
		t.Fatal("saved for someone who may not")
	}
	if r := monitorRequest(staff, http.MethodPut, "/monitor-silence"+q, good); r.Code != 200 || store.saved != 1 {
		t.Errorf("save = %d %s", r.Code, r.Body)
	}
	if r := monitorRequest(staff, http.MethodPut, "/monitor-silence"+q, `{"name":"x","repeats":true}`); r.Code != 400 || !strings.Contains(r.Body.String(), "time zone") {
		t.Errorf("no zone = %d %s", r.Code, r.Body)
	}
	if r := monitorRequest(staff, http.MethodDelete, "/monitor-silence"+q+"&id=1", ""); r.Code != 200 || store.deleted != 1 {
		t.Errorf("delete = %d", r.Code)
	}
	if r := monitorRequest(staff, http.MethodDelete, "/monitor-silence"+q+"&id=2", ""); r.Code != 404 {
		t.Errorf("delete of nothing = %d", r.Code)
	}
	if r := monitorRequest(staff, http.MethodGet, "/monitors"+q, ""); !strings.Contains(r.Body.String(), `"active":true`) || !strings.Contains(r.Body.String(), `"silence_labels":[`) {
		t.Errorf("list = %s", r.Body)
	}
}
