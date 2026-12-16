package httpapi

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"testing"

	"artemis-insight/internal/observability/artemis"
)

// The handler finds the overview's lines by interface: the real metrics must
// have them.
var _ observabilitySecurityOverviewTrend = (*artemis.Service)(nil)

const overviewPath = consoleObservabilityPath + "/security-overview?cluster=lab-k3s&project=lab-platform&range=1h"

// The overview answers from what it can read and names the rest; security
// signals are read only for a caller who may see them.
func TestObservabilitySecurityOverview(t *testing.T) {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	response, body := obsGet(t, h, overviewPath)
	if response.Code != http.StatusOK {
		t.Fatalf("security-overview = %d %s", response.Code, response.Body.String())
	}
	// This fake has the Security and checks reads only.
	if missing := fmt.Sprint(body["missing"]); missing != "[cluster decisions signals sla trend vulnerabilities]" || body["can_siem"] != true {
		t.Fatalf("missing = %s, can_siem = %v", missing, body["can_siem"])
	}
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	h = observabilityHandler(discovered(), grants, obsSession{role: "staff", permission: true, teams: "lab"})
	response, body = obsGet(t, h, overviewPath)
	if missing := fmt.Sprint(body["missing"]); response.Code != http.StatusOK || missing != "[cluster decisions sla trend vulnerabilities]" || body["can_siem"] != false {
		t.Fatalf("without the SIEM permission: %d, missing = %s, can_siem = %v", response.Code, missing, body["can_siem"])
	}
}

type failingSecurity struct{ *fakeObservabilityMetrics }

func (failingSecurity) Security(context.Context, artemis.Workspace, artemis.Range) (*artemis.Security, error) {
	return nil, errors.New("hub down")
}

type failingChecks struct{ *fakeObservabilityMetrics }

func (failingChecks) PostureFailuresOf(context.Context, artemis.Workspace, artemis.Range) (*artemis.PostureFailures, error) {
	return nil, errors.New("query exceeds storage limits")
}

// Without the Security read there is no overview; without another part it
// still answers and names that part.
func TestObservabilitySecurityOverviewWhenAReadFails(t *testing.T) {
	admin := func(*http.Request) Caller { return Caller{Authenticated: true, Role: "admin", Username: "tester"} }
	h := NewConsoleObservabilityHandler(failingSecurity{discovered()}, &fakeObservabilityGrants{}, admin)
	if response, _ := obsGet(t, h, overviewPath); response.Code != http.StatusBadGateway {
		t.Fatalf("without the Security read = %d", response.Code)
	}
	h = NewConsoleObservabilityHandler(failingChecks{discovered()}, &fakeObservabilityGrants{}, admin)
	response, body := obsGet(t, h, overviewPath)
	if missing := fmt.Sprint(body["missing"]); response.Code != http.StatusOK || missing != "[cluster decisions misconfigurations signals sla trend vulnerabilities]" {
		t.Fatalf("without the checks = %d, missing = %s", response.Code, missing)
	}
}
