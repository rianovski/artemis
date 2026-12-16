package httpapi

import (
	"context"
	"net/http"
	"testing"

	"artemis-insight/internal/observability/artemis"
)

// The handler finds the By check reads by interface and answers 404 without
// them: the real metrics must have them.
var _ observabilitySecurityChecks = (*artemis.Service)(nil)

func (f *fakeObservabilityMetrics) PostureFailuresOf(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.PostureFailures, error) {
	f.ask("security-checks " + w.Key())
	return &artemis.PostureFailures{Titles: map[string]string{"AE-017": "Service account token mounted automatically"}, Failures: []artemis.PostureFailure{
		{Namespace: "apps", Workload: "orders", Kind: "Deployment", Control: "AE-017", Severity: "low"},
		{Namespace: "apps", Workload: "web", Kind: "Deployment", Control: "AE-017", Severity: "low"},
	}}, f.err
}

func TestObservabilitySecurityChecks(t *testing.T) {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	ws := "?cluster=lab-k3s&project=lab-platform&range=1h"
	response, body := obsGet(t, h, consoleObservabilityPath+"/security-checks"+ws)
	checks, _ := body["checks"].([]any)
	if response.Code != http.StatusOK || len(checks) != 1 || body["findings"] != float64(2) {
		t.Fatalf("security-checks = %d %s", response.Code, response.Body.String())
	}
	response, body = obsGet(t, h, consoleObservabilityPath+"/security-check"+ws+"&control=AE-017")
	if workloads, _ := body["workloads"].([]any); response.Code != http.StatusOK || len(workloads) != 2 {
		t.Fatalf("security-check = %d %s", response.Code, response.Body.String())
	}
	if response, _ := obsGet(t, h, consoleObservabilityPath+"/security-check"+ws+"&control=AE-001"); response.Code != http.StatusNotFound {
		t.Fatalf("a check no workload fails = %d", response.Code)
	}
}

// Another team's workspace answers as if it did not exist.
func TestObservabilitySecurityChecksStayInTheCallersWorkspaces(t *testing.T) {
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	h := observabilityHandler(discovered(), grants, obsSession{role: "staff", permission: true, teams: "lab"})
	if response, _ := obsGet(t, h, consoleObservabilityPath+"/security-checks?cluster=demo-prod&project=demo-prod&range=1h"); response.Code != http.StatusNotFound {
		t.Fatalf("another workspace = %d", response.Code)
	}
}
