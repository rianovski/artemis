package httpapi

import (
	"context"
	"errors"
	"net/http"
	"testing"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// healthMetrics answers the pages Home joins without recording calls: the
// handler reads them in parallel.
type healthMetrics struct {
	*fakeObservabilityMetrics
	failing map[string]bool
	all     bool
	// slowDatabases, when set, holds the databases page until it is closed.
	slowDatabases chan struct{}
}

func (m *healthMetrics) fail(page string) error {
	if m.all || m.failing[page] {
		return errors.New("dial tcp 10.0.0.9:8445: connection refused")
	}
	return nil
}

func (m *healthMetrics) Overview(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Overview, error) {
	pct := 9.0
	return &artemis.Overview{Workspace: w, Services: []artemis.ServiceRow{{Name: "orders", ErrorPct: &pct}}}, m.fail("overview")
}
func (m *healthMetrics) Errors(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Errors, error) {
	return &artemis.Errors{Workspace: w}, m.fail("errors")
}
func (m *healthMetrics) Watchdog(_ context.Context, w artemis.Workspace) (*artemis.Watchdog, error) {
	return &artemis.Watchdog{Workspace: w}, m.fail("watchdog")
}
func (m *healthMetrics) Kubernetes(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Kubernetes, error) {
	if err := m.fail("kubernetes"); err != nil {
		return nil, err
	}
	return &artemis.Kubernetes{Workspace: w}, nil
}
func (m *healthMetrics) Workloads(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Workloads, error) {
	return &artemis.Workloads{Workspace: w}, m.fail("workloads")
}
func (m *healthMetrics) Hosts(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Hosts, error) {
	return &artemis.Hosts{Workspace: w}, m.fail("hosts")
}
func (m *healthMetrics) Synthetics(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Synthetics, error) {
	return &artemis.Synthetics{Workspace: w}, m.fail("synthetics")
}
func (m *healthMetrics) Events(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Events, error) {
	return &artemis.Events{Workspace: w}, m.fail("events")
}
func (m *healthMetrics) DNSOf(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.DNS, error) {
	return &artemis.DNS{Workspace: w, Pods: []artemis.DNSPod{}}, m.fail("dns")
}
func (m *healthMetrics) Databases(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Databases, error) {
	if m.slowDatabases != nil {
		<-m.slowDatabases
	}
	return &artemis.Databases{Workspace: w}, m.fail("databases")
}
func (m *healthMetrics) Queues(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.Queues, error) {
	return &artemis.Queues{Workspace: w}, m.fail("queues")
}
func (m *healthMetrics) SLOs(_ context.Context, w artemis.Workspace, _ artemis.Range) (*artemis.SLOs, error) {
	return &artemis.SLOs{Workspace: w}, m.fail("slos")
}

func healthHandler(metrics *healthMetrics, s obsSession) http.Handler {
	callers := func(*http.Request) Caller {
		return Caller{Authenticated: true, Role: s.role, Username: "tester", Observability: s.permission, Teams: teamList(s.teams)}
	}
	grants := &fakeObservabilityGrants{allowed: map[string]map[string]bool{"lab": {obsDemo.Key(): true}}}
	return NewObservabilityHandler(metrics, grants, callers)
}

const healthDemo = observabilityPath + "/health?range=1h&cluster=shop-k3s&project=shop-platform"

func healthSources(t *testing.T, body map[string]any) map[string]string {
	t.Helper()
	out := map[string]string{}
	for _, raw := range body["sources"].([]any) {
		s := raw.(map[string]any)
		out[s["key"].(string)] = s["status"].(string)
	}
	return out
}

func TestObservabilityHealthJoinsThePagesAndNamesWhatItCouldNotRead(t *testing.T) {
	metrics := &healthMetrics{fakeObservabilityMetrics: discovered(), failing: map[string]bool{"kubernetes": true}}
	h := healthHandler(metrics, obsSession{role: "staff", permission: true, teams: "lab"})
	response, body := obsGet(t, h, healthDemo)
	if response.Code != http.StatusOK {
		t.Fatalf("status = %d: %s", response.Code, response.Body.String())
	}
	if body["status"] != "critical" {
		t.Fatalf("status = %v, want critical for a service failing 9%% of its requests", body["status"])
	}
	issues := body["issues"].([]any)
	if len(issues) != 1 || issues[0].(map[string]any)["entity"].(map[string]any)["name"] != "orders" {
		t.Fatalf("issues = %v", issues)
	}
	sources := healthSources(t, body)
	if sources["kubernetes"] != "unavailable" || sources["services"] != "ok" {
		t.Fatalf("sources = %v", sources)
	}
	// No monitor store is wired here: unread, never "nothing firing".
	if sources["monitors"] != "unavailable" {
		t.Fatalf("monitors = %q", sources["monitors"])
	}
	if _, ok := sources["security"]; ok {
		t.Fatal("staff without the SIEM permission must not get a security source")
	}
}

func TestObservabilityHealthKeepsToTheCallersWorkspaces(t *testing.T) {
	metrics := &healthMetrics{fakeObservabilityMetrics: discovered()}
	h := healthHandler(metrics, obsSession{role: "staff", permission: true, teams: "lab"})
	other := observabilityPath + "/health?range=1h&cluster=" + obsOther.Cluster + "&project=" + obsOther.Project
	if response, _ := obsGet(t, h, other); response.Code != http.StatusNotFound {
		t.Fatalf("another team's workspace = %d, want 404", response.Code)
	}
	if response, _ := obsGet(t, h, observabilityPath+"/health?range=nope&cluster=shop-k3s&project=shop-platform"); response.Code != http.StatusBadRequest {
		t.Fatalf("unknown range = %d, want 400", response.Code)
	}
	denied := healthHandler(metrics, obsSession{role: "staff", permission: false, teams: "lab"})
	if response, _ := obsGet(t, denied, healthDemo); response.Code != http.StatusForbidden {
		t.Fatalf("without the permission = %d, want 403", response.Code)
	}
}

func TestObservabilityHealthNeverSaysWhyNothingCouldBeRead(t *testing.T) {
	metrics := &healthMetrics{fakeObservabilityMetrics: discovered(), all: true}
	h := healthHandler(metrics, obsSession{role: "admin", permission: true})
	response, body := obsGet(t, h, healthDemo)
	if response.Code != http.StatusBadGateway || body["error"] != observabilityUnavailable {
		t.Fatalf("status = %d body = %v", response.Code, body)
	}
}

func TestHomeShowsEachSourceAsItIsRead(t *testing.T) {
	slow := make(chan struct{})
	metrics := &healthMetrics{fakeObservabilityMetrics: discovered(), slowDatabases: slow}
	h := &ObservabilityHandler{metrics: metrics}
	var reports []*artemis.Health
	got := make(chan *artemis.Health, 1)
	reported := make(chan *artemis.Health, 64)
	go func() {
		out, _ := h.readHealth(context.Background(), artemis.Workspace{Cluster: "c", Project: "p"}, artemis.Range{Key: "1h", Duration: time.Hour}, observabilityCaller{}, func(partial *artemis.Health) {
			reported <- partial
		})
		got <- out
	}()
	// Every part but the databases is read, one report each, the first
	// before any.
	parts := 0
	for {
		last := <-reported
		reports = append(reports, last)
		if last.Progress == nil {
			t.Fatalf("a part of the answer without its progress: %+v", last)
		}
		parts = last.Progress.Total
		if last.Progress.Done == last.Progress.Total-1 {
			break
		}
	}
	first := reports[0]
	if !first.Pending || first.Progress.Done != 0 || len(first.Sources) == 0 {
		t.Fatalf("first report = %+v, want every source pending and 0 done", first)
	}
	for _, src := range first.Sources {
		if src.Status != "pending" && src.Key != "monitors" {
			t.Fatalf("first report: %s is %q before anything was read", src.Key, src.Status)
		}
	}
	soFar := reports[len(reports)-1]
	statuses := map[string]string{}
	for _, src := range soFar.Sources {
		statuses[src.Key] = src.Status
	}
	if statuses["database"] != "pending" || statuses["services"] != "ok" || len(soFar.Issues) != 1 {
		t.Fatalf("before the databases: sources %v, %d issues; want databases pending, the failing service found", statuses, len(soFar.Issues))
	}
	close(slow)
	whole := <-got
	for len(reported) > 0 {
		reports = append(reports, <-reported)
	}
	if whole == nil || whole.Pending || whole.Progress != nil {
		t.Fatalf("whole answer = %+v, want it without pending or progress", whole)
	}
	if len(reports) != parts {
		t.Fatalf("%d reports for %d parts: one before any part and one for each but the last", len(reports), parts)
	}
	for _, src := range whole.Sources {
		if src.Status == "pending" {
			t.Fatalf("the whole answer still has %s pending", src.Key)
		}
	}
}
