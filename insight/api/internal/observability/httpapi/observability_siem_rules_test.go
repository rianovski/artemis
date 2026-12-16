package httpapi

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"strings"
	"testing"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// fakeSiemRules keeps custom rules and settings in memory.
type fakeSiemRules struct {
	fakeSiem
	custom   []artemis.SiemDetectionRule
	settings []artemis.SiemRuleSetting
	next     int
}

func (f *fakeSiemRules) CustomSiemRules(_ context.Context, cluster, project string) ([]artemis.SiemDetectionRule, error) {
	out := []artemis.SiemDetectionRule{}
	for _, r := range f.custom {
		if cluster == "" || (r.Cluster == cluster && r.Project == project) {
			out = append(out, r)
		}
	}
	return out, nil
}

func (f *fakeSiemRules) CreateSiemRule(_ context.Context, w artemis.Workspace, r artemis.SiemDetectionRule, actor string) (artemis.SiemDetectionRule, error) {
	if err := r.Normalize(); err != nil {
		return r, err
	}
	f.next++
	r.ID, r.Cluster, r.Project, r.CreatedBy = fmt.Sprintf("CR-%d", f.next), w.Cluster, w.Project, actor
	f.custom = append(f.custom, r)
	return r, nil
}

func (f *fakeSiemRules) UpdateSiemRule(_ context.Context, w artemis.Workspace, r artemis.SiemDetectionRule, actor string) (artemis.SiemDetectionRule, error) {
	if err := r.Normalize(); err != nil {
		return r, err
	}
	for i, old := range f.custom {
		if old.ID == r.ID && old.Cluster == w.Cluster && old.Project == w.Project {
			r.Cluster, r.Project, r.UpdatedBy = w.Cluster, w.Project, actor
			f.custom[i] = r
			return r, nil
		}
	}
	return r, artemis.ErrUnknownSiemRule
}

func (f *fakeSiemRules) DeleteSiemRule(_ context.Context, w artemis.Workspace, id, _ string) error {
	for i, old := range f.custom {
		if old.ID == id && old.Cluster == w.Cluster && old.Project == w.Project {
			f.custom = append(f.custom[:i], f.custom[i+1:]...)
			return nil
		}
	}
	return artemis.ErrUnknownSiemRule
}

func (f *fakeSiemRules) SiemRuleSettings(context.Context) ([]artemis.SiemRuleSetting, error) {
	return f.settings, nil
}

func (f *fakeSiemRules) SetSiemRuleSetting(_ context.Context, w artemis.Workspace, rule string, enabled bool, actor string) error {
	f.settings = append(f.settings, artemis.SiemRuleSetting{Cluster: w.Cluster, Project: w.Project, Rule: rule, Enabled: enabled, UpdatedBy: actor})
	return nil
}

func (f *fakeSiemRules) SiemRuleStates(context.Context) (map[string]artemis.SiemRuleState, error) {
	return map[string]artemis.SiemRuleState{}, nil
}

func (f *fakeSiemRules) SiemRuleCounts(context.Context, string, []string, time.Time) (map[string]artemis.SiemRuleCount, error) {
	return map[string]artemis.SiemRuleCount{"SH-001": {Open: 2, Recent: 1}}, nil
}

type siemRulesMetrics struct {
	siemMetrics
	tested []string
}

func (m *siemRulesMetrics) TestSiemRule(_ context.Context, w artemis.Workspace, namespaces []string, r artemis.SiemDetectionRule) (*artemis.SiemRuleTest, error) {
	if err := r.Normalize(); err != nil {
		return nil, err
	}
	m.tested = append(m.tested, w.Cluster+":"+strings.Join(namespaces, ",")+":"+r.Query)
	return &artemis.SiemRuleTest{Range: "24h", Windows: 2, Signals: 1, Matches: 14, Targets: []artemis.NameCount{}, Samples: []artemis.SiemSample{}}, nil
}

func siemRulesHandler(store *fakeSiemRules, metrics *siemRulesMetrics, role string, siem bool) http.Handler {
	callers := func(*http.Request) Caller {
		return Caller{Authenticated: true, Role: role, Username: "ana", Observability: true, SIEM: siem, Teams: teamList("lab")}
	}
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	return NewConsoleObservabilityHandler(metrics, grants, callers).WithIssueStates(store)
}

func TestSiemRulesPermissionsAndChanges(t *testing.T) {
	store := &fakeSiemRules{}
	metrics := &siemRulesMetrics{siemMetrics: siemMetrics{fakeObservabilityMetrics: discovered(), namespaces: []string{"shop"}}}
	ws := "?cluster=lab-k3s&project=lab-platform"
	path := consoleObservabilityPath
	if r := siemRequest(siemRulesHandler(store, metrics, "staff", false), http.MethodGet, path+"/siem-rules"+ws, ""); r.Code != http.StatusForbidden {
		t.Fatalf("without observability:siem: %d", r.Code)
	}
	staff := siemRulesHandler(store, metrics, "staff", true)
	r := siemRequest(staff, http.MethodGet, path+"/siem-rules"+ws, "")
	var page artemis.SiemRulesPage
	if r.Code != http.StatusOK || json.Unmarshal(r.Body.Bytes(), &page) != nil || page.CanEdit || len(page.Rules) < 15 {
		t.Fatalf("staff list: %d can_edit=%v rules=%d", r.Code, page.CanEdit, len(page.Rules))
	}
	for _, row := range page.Rules {
		if row.ID == "SH-001" && (!row.Enabled || row.OpenSignals != 2) {
			t.Fatalf("SH-001 row %+v", row)
		}
		if row.ID == "SA-001" && row.Enabled {
			t.Fatal("application-log rules start off")
		}
	}
	if r := siemRequest(staff, http.MethodPut, path+"/siem-rule-setting"+ws, `{"rule":"SA-001","enabled":true}`); r.Code != http.StatusForbidden {
		t.Fatalf("staff turned a rule on: %d", r.Code)
	}
	if r := siemRequest(staff, http.MethodPost, path+"/siem-rule-test"+ws, `{}`); r.Code != http.StatusForbidden {
		t.Fatalf("staff tested a rule: %d", r.Code)
	}

	leader := siemRulesHandler(store, metrics, "leader", true)
	if r := siemRequest(leader, http.MethodPut, path+"/siem-rule-setting"+ws, `{"rule":"SA-001","enabled":true}`); r.Code != http.StatusOK || len(store.settings) != 1 || store.settings[0].UpdatedBy != "ana" {
		t.Fatalf("leader turned a rule on: %d %+v", r.Code, store.settings)
	}
	if r := siemRequest(leader, http.MethodPut, path+"/siem-rule-setting"+ws, `{"rule":"XX-9","enabled":true}`); r.Code != http.StatusNotFound {
		t.Fatalf("unknown rule: %d", r.Code)
	}
	if r := siemRequest(leader, http.MethodPost, path+"/siem-rule"+ws, `{"title":"x","severity":"low","source":"hosts","query":"a","window_minutes":5,"threshold":1}`); r.Code != http.StatusBadRequest || !strings.Contains(r.Body.String(), "title") {
		t.Fatalf("bad rule: %d %s", r.Code, r.Body.String())
	}
	good := `{"title":"Kernel oops","severity":"medium","source":"hosts","query":"oops","window_minutes":10,"threshold":5,"built_in":true}`
	r = siemRequest(leader, http.MethodPost, path+"/siem-rule"+ws, good)
	var saved artemis.SiemDetectionRule
	if r.Code != http.StatusCreated || json.Unmarshal(r.Body.Bytes(), &saved) != nil || saved.ID != "CR-1" || saved.BuiltIn || saved.CreatedBy != "ana" {
		t.Fatalf("create: %d %s", r.Code, r.Body.String())
	}
	if r := siemRequest(leader, http.MethodPut, path+"/siem-rule"+ws, strings.Replace(good, `"title"`, `"id":"CR-1","title"`, 1)); r.Code != http.StatusOK {
		t.Fatalf("update: %d %s", r.Code, r.Body.String())
	}
	// The rule's title explains its signals on the Signals page.
	if r := siemRequest(leader, http.MethodGet, path+"/siem-signals?range=24h&cluster=lab-k3s&project=lab-platform", ""); r.Code != http.StatusOK || !strings.Contains(r.Body.String(), `"CR-1"`) || !strings.Contains(r.Body.String(), `"SH-002"`) {
		t.Fatalf("signals catalog: %d", r.Code)
	}
	if r := siemRequest(leader, http.MethodPost, path+"/siem-rule-test"+ws, good); r.Code != http.StatusOK || !strings.Contains(r.Body.String(), `"windows":2`) || metrics.tested[0] != "lab-k3s:shop:oops" {
		t.Fatalf("test: %d %s %v", r.Code, r.Body.String(), metrics.tested)
	}
	if r := siemRequest(leader, http.MethodGet, path+"/siem-rule"+ws, ""); r.Code != http.StatusMethodNotAllowed {
		t.Fatalf("GET siem-rule: %d", r.Code)
	}
	if r := siemRequest(leader, http.MethodDelete, path+"/siem-rule"+ws+"&id=CR-1", ""); r.Code != http.StatusOK || len(store.custom) != 0 {
		t.Fatalf("delete: %d", r.Code)
	}
	if r := siemRequest(leader, http.MethodDelete, path+"/siem-rule"+ws+"&id=CR-1", ""); r.Code != http.StatusNotFound {
		t.Fatalf("delete twice: %d", r.Code)
	}
	// A workspace the team was not granted is not found.
	if r := siemRequest(leader, http.MethodGet, path+"/siem-rules?cluster=other&project=other", ""); r.Code != http.StatusNotFound {
		t.Fatalf("ungranted workspace: %d", r.Code)
	}
}
