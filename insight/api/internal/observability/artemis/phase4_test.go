package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

func TestErrorsGroupIssuesAndCapTheRange(t *testing.T) {
	issue := func(service, op, message, status string, values ...float64) Series {
		points := []Point{}
		for i, v := range values {
			points = append(points, Point{T: int64(1000 + 60*i), V: v})
		}
		return Series{Labels: map[string]string{issueService: service, issueOperation: op, issueMessage: message, issueStatus: status}, Points: points}
	}
	f := &fakeLogsTraces{metrics: []Series{
		issue("orders", "GET /orders", "declined", "402", 0, 2, 0, 3),
		issue("payments", "POST /payments", "", "500", 1, 0, 0, 0),
		issue("quiet", "GET /", "", "", 0, 0),
	}}
	week, _ := ParseRange("15d")
	got, err := NewService(f).Errors(context.Background(), demo, week)
	if err != nil {
		t.Fatal(err)
	}
	if !got.Capped || f.spans[0] != tempoMetricsMax {
		t.Fatalf("a 15d range must be capped to 7d, capped=%t span=%v", got.Capped, f.spans)
	}
	if len(got.Issues) != 2 || got.Total != 6 || got.Services != 2 {
		t.Fatalf("issues %d total %d services %d", len(got.Issues), got.Total, got.Services)
	}
	top := got.Issues[0]
	if top.Service != "orders" || top.Count != 5 || top.FirstSeen.Unix() != 1060 || top.LastSeen.Unix() != 1180 || top.ID == "" {
		t.Fatalf("top issue = %+v", top)
	}
	if !strings.HasPrefix(f.traceQL[0], `{ resource.k8s.cluster.name="shop-k3s" && resource.artemis.project="shop-platform" && status=error }`) {
		t.Fatalf("TraceQL = %s", f.traceQL[0])
	}
}

func TestIssueSamplesQuoteTheIssue(t *testing.T) {
	f := &fakeLogsTraces{}
	r, _ := ParseRange("1h")
	s := NewService(f)
	ref := IssueRef{Service: "orders", Operation: `GET /x" || true || "`, Message: "a\"b", HTTPStatus: "402"}
	if _, err := s.IssueSamples(context.Background(), demo, r, ref); err != nil {
		t.Fatal(err)
	}
	q := f.traceQL[0]
	if !strings.Contains(q, `name="GET /x\" || true || \""`) || !strings.Contains(q, `statusMessage="a\"b"`) || !strings.Contains(q, "span.http.status_code=402") ||
		!strings.Contains(q, `resource.artemis.project="shop-platform"`) {
		t.Fatalf("TraceQL = %s", q)
	}
	for _, bad := range []IssueRef{{Service: `a"`, Operation: "x"}, {Service: "a", Operation: ""}, {Service: "a", Operation: "x", HTTPStatus: "5xx"}, {Service: "a", Operation: "x\ny"},
		{Service: "a", Operation: "x", Message: "bell\a"}, {Service: "a", Operation: "x", Message: "nul\x00"}, {Service: "a", Operation: "x", Message: "bad\xffutf8"},
		{Service: "a", Operation: "x", Message: strings.Repeat("m", maxIssueMessage+1)}} {
		if bad.Validate() == nil {
			t.Errorf("%+v passed validation", bad)
		}
	}
}

// A status message over several lines (LibreChat's Mongo E11000, with the
// Mongoose code on its own line) opens like any other: it was "invalid issue".
func TestIssueSamplesMultiLineMessage(t *testing.T) {
	f := &fakeLogsTraces{}
	r, _ := ParseRange("1h")
	s := NewService(f)
	msg := "Plan executor error during findAndModify :: caused by :: E11000 duplicate key error collection: LibreChat.openidrefreshflights index: key_1 dup key: { key: \"e82c870e40a15a978cfb48cf9a8b95bc9ae6c2149a847abf5161b67d3c6b6674\" }\nMongoose Error Code: 11000"
	ref := IssueRef{Service: "chat-librechat", Operation: "findOneAndUpdate openidrefreshflights", Message: msg}
	if err := ref.Validate(); err != nil {
		t.Fatalf("Validate: %v", err)
	}
	if _, err := s.IssueSamples(context.Background(), demo, r, ref); err != nil {
		t.Fatal(err)
	}
	if q := f.traceQL[0]; !strings.Contains(q, `{ key: \"e82c870e40a15a978cfb48cf9a8b95bc9ae6c2149a847abf5161b67d3c6b6674\" }\nMongoose Error Code: 11000"`) || strings.Contains(q, "\n") {
		t.Fatalf("TraceQL = %s", q)
	}
	if long := (IssueRef{Service: "a", Operation: "x", Message: strings.Repeat("at f (x.js:1)\n\t", 200)}); long.Validate() != nil {
		t.Fatalf("a %d-byte stack trace was refused", len(long.Message))
	}
}

func TestFlameNodesDecodeDeltaOffsets(t *testing.T) {
	f := &Flamebearer{Names: []string{"total", "a", "b", "c"}, Total: 10, Levels: [][]int64{
		{0, 10, 0, 0},
		{0, 6, 1, 1, 1, 3, 3, 2},
		{2, 4, 4, 3},
	}}
	nodes := flameNodes(f)
	want := []FlameNode{{0, 0, 10, 0, 0}, {1, 0, 6, 1, 1}, {1, 7, 3, 3, 2}, {2, 2, 4, 4, 3}}
	if len(nodes) != len(want) {
		t.Fatalf("nodes = %+v", nodes)
	}
	for i := range want {
		if nodes[i] != want[i] {
			t.Errorf("node %d = %+v, want %+v", i, nodes[i], want[i])
		}
	}
	self, _ := selfByName(f, nodes)
	if self["c"] != 4 || self["a"] != 1 || self["total"] != 0 {
		t.Fatalf("self = %v", self)
	}
}

type fakeProfiler struct {
	fakeQuerier
	selectors []string
	services  []string
	types     []string
	flame     *Flamebearer
}

func (f *fakeProfiler) ProfileLabelValues(_ context.Context, name, matcher string, _, _ time.Time) ([]string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.selectors = append(f.selectors, matcher)
	if name == "__profile_type__" {
		return f.types, nil
	}
	return f.services, nil
}

func (f *fakeProfiler) ProfileSeries(_ context.Context, _, selector, _ string, _ time.Duration, _, _ time.Time) ([]Series, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.selectors = append(f.selectors, selector)
	return nil, nil
}

func (f *fakeProfiler) ProfileMerge(_ context.Context, _, selector string, _, _ time.Time, _ int) (*Flamebearer, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.selectors = append(f.selectors, selector)
	return f.flame, nil
}

func TestProfilesStayInTheWorkspace(t *testing.T) {
	f := &fakeProfiler{services: []string{"orders"}, flame: &Flamebearer{Names: []string{"total", "work"}, Total: 4, Levels: [][]int64{{0, 4, 0, 0}, {0, 4, 4, 1}}}}
	r, _ := ParseRange("1h")
	s := NewService(f)
	got, err := s.ProfileOf(context.Background(), demo, r, "orders")
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Functions) != 1 || got.Functions[0].Name != "work" || got.Functions[0].SelfPct != 100 || got.Functions[0].BaselinePct == nil {
		t.Fatalf("functions = %+v", got.Functions)
	}
	if _, err := s.ProfileOf(context.Background(), demo, r, "billing"); err != ErrUnknownService {
		t.Fatalf("a service without profiles: %v", err)
	}
	for _, sel := range f.selectors {
		if !strings.Contains(sel, `cluster="shop-k3s",project="shop-platform"`) {
			t.Errorf("selector without the workspace: %s", sel)
		}
	}
}

func TestHostsAndReleasesStayInTheWorkspace(t *testing.T) {
	f := &fakeQuerier{}
	r, _ := ParseRange("1h")
	s := NewService(f)
	if _, err := s.Hosts(context.Background(), demo, r); err != nil {
		t.Fatal(err)
	}
	for _, expr := range f.asked {
		if strings.Contains(expr, "node_") && !strings.Contains(expr, `artemis_pod_tags{cluster="shop-k3s",project="shop-platform"}`) {
			t.Errorf("host query not joined to the workspace's hosts: %s", expr)
		}
	}
	f.asked = nil
	if _, err := s.Deployments(context.Background(), demo, r); err != nil {
		t.Fatal(err)
	}
	if _, err := s.SLOs(context.Background(), demo, r); err != nil {
		t.Fatal(err)
	}
	for _, expr := range f.asked {
		// Span metrics carry artemis_project; the image and pod series are scoped by the pod tags' project.
		if !strings.Contains(expr, `project="shop-platform"`) {
			t.Errorf("query is not limited to the workspace: %s", expr)
		}
	}
}

func TestSLOBudgetMath(t *testing.T) {
	ratio := func(v float64) []Sample {
		return []Sample{{Labels: map[string]string{"service_name": "orders"}, Value: v}}
	}
	// Computed from span metrics (phase 13.4): first matching rule wins.
	f := &fakeQuerier{instant: []rule{
		{contains: `le="0.5"}[168h]`, samples: ratio(0.10)},
		{contains: `le="0.5"}[1h]`, samples: ratio(0.10)},
		{contains: `STATUS_CODE_ERROR"}[168h])) or`, samples: ratio(0.0025)},
		{contains: `STATUS_CODE_ERROR"}[1h])) or`, samples: ratio(0.01)},
		{contains: `STATUS_CODE_ERROR"}[6h])) or`, samples: ratio(0.005)},
		{contains: `STATUS_CODE_ERROR"}[168h]))`, samples: ratio(25)},
		{contains: `increase(`, samples: ratio(10000)},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).SLOs(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	row := got.Services[0]
	near := func(v *float64, want float64) bool { return v != nil && *v > want-1e-9 && *v < want+1e-9 }
	if !near(row.AvailabilityBudget, 0.5) || !near(row.LatencyBudget, -1) || !near(row.Burn1h, 2) || !near(row.Burn6h, 1) || !near(row.Availability, 0.9975) {
		t.Fatalf("row = avail %v budget %v latency budget %v burn %v/%v", *row.Availability, *row.AvailabilityBudget, *row.LatencyBudget, *row.Burn1h, *row.Burn6h)
	}
	// 10,000 requests at 99.5% may fail 50; 25 did. Latency is spent, so breached.
	if !near(row.Requests, 10000) || !near(row.BadRequests, 25) || !near(row.AllowedBad, 50) || row.Status != "breached" || row.Target.ThresholdMs != 500 || row.Target.Custom {
		t.Fatalf("row = %+v", row)
	}
	// A custom target is used for its service: 99% leaves 0.0025/0.01 = 75% budget.
	custom, err := NewService(f).SLOsWith(context.Background(), demo, r, map[string]SLOTarget{"orders": {Service: "orders", Availability: 0.99, Latency: 0.9, ThresholdMs: 500, WindowDays: 7, Custom: true}})
	if err != nil {
		t.Fatal(err)
	}
	if c := custom.Services[0]; !near(c.AvailabilityBudget, 0.75) || !near(c.LatencyBudget, 0) || !c.Target.Custom {
		t.Fatalf("custom row = %+v", c)
	}
}

func TestFlameNodesDropANameOutsideTheList(t *testing.T) {
	f := &Flamebearer{Names: []string{"total"}, Total: 10, Levels: [][]int64{{0, 10, 0, 0}, {0, 5, 5, 1 << 32, 0, 5, 5, -7}}}
	nodes := flameNodes(f)
	if nodes[0].Name != 0 || nodes[1].Name != -1 || nodes[2].Name != -1 {
		t.Fatalf("names = %+v", nodes)
	}
}
