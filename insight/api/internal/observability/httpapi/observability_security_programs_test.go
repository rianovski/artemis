package httpapi

import (
	"context"
	"errors"
	"net/http"
	"testing"

	"artemis-insight/internal/observability/artemis"
)

// The handler finds the program names by interface and answers 404 without
// them: the real metrics must have them.
var _ observabilitySecurityPrograms = (*artemis.Service)(nil)

func (f *fakeObservabilityMetrics) RuntimePrograms(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.RuntimePrograms, error) {
	f.ask("security-programs " + w.Key())
	return &artemis.RuntimePrograms{WindowSeconds: 3600, Workloads: []artemis.WorkloadPrograms{
		{Namespace: "apps", Workload: "orders", Programs: []artemis.NameCount{{Name: "/bin/cat", Count: 80}}},
	}}, f.err
}

func TestObservabilitySecurityPrograms(t *testing.T) {
	ws := "?cluster=shop-k3s&project=shop-platform&range=24h"
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	response, body := obsGet(t, h, observabilityPath+"/security-programs"+ws)
	if workloads, _ := body["workloads"].([]any); response.Code != http.StatusOK || len(workloads) != 1 || body["window_seconds"] != float64(3600) {
		t.Fatalf("security-programs = %d %s", response.Code, response.Body.String())
	}
	// A failed read says so: no name must not read as nothing started.
	metrics := discovered()
	metrics.err = errors.New("log store busy")
	h = observabilityHandler(metrics, &fakeObservabilityGrants{}, obsSession{role: "admin"})
	if response, _ := obsGet(t, h, observabilityPath+"/security-programs"+ws); response.Code != http.StatusBadGateway {
		t.Fatalf("without the log store = %d %s", response.Code, response.Body.String())
	}
}

// Another team's workspace answers as if it did not exist.
func TestObservabilitySecurityProgramsStayInTheCallersWorkspaces(t *testing.T) {
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	metrics := discovered()
	h := observabilityHandler(metrics, grants, obsSession{role: "staff", permission: true, teams: "lab"})
	if response, _ := obsGet(t, h, observabilityPath+"/security-programs?cluster=demo-prod&project=demo-prod&range=1h"); response.Code != http.StatusNotFound || len(metrics.asked) != 0 {
		t.Fatalf("another workspace = %d, asked %v", response.Code, metrics.asked)
	}
}
