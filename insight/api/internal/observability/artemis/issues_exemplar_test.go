package artemis

import (
	"context"
	"strings"
	"testing"
)

// An issue whose trace search comes back empty takes its samples from the
// traces its own count was made from.
func TestIssueSamplesFallBackToExemplars(t *testing.T) {
	older := "690026b34062494fe48abff07cd4caed"
	newer := "790026b34062494fe48abff07cd4caed"
	f := &fakeLogsTraces{trace: traceFixture(), metrics: []Series{{
		Labels:    map[string]string{},
		Points:    []Point{{T: 100, V: 2}},
		Exemplars: []Exemplar{{TraceID: older, T: 90}, {TraceID: newer, T: 95}, {TraceID: older, T: 80}},
	}}}
	s := NewService(f)
	r, _ := ParseRange("1h")
	detail, err := s.IssueDetailOf(context.Background(), demo, r, IssueRef{Service: "orders", Operation: "GET /orders", Message: "", HTTPStatus: "404"})
	if err != nil {
		t.Fatal(err)
	}
	if len(detail.Samples) != 2 || detail.Samples[0].TraceID != newer {
		t.Fatalf("samples = %+v", detail.Samples)
	}
	got := detail.Samples[0]
	if got.RootService != "orders" || got.RootName != "GET /orders" || got.Spans != 3 || got.Errors != 1 || got.DurationMs != 50 {
		t.Fatalf("sample = %+v", got)
	}
}

// The timeline and every breakdown come from one TraceQL metrics query: Tempo
// scans the issue's spans once, not once per breakdown.
func TestIssueDetailReadsTempoMetricsOnce(t *testing.T) {
	f := &fakeLogsTraces{trace: traceFixture(), metrics: []Series{
		{Labels: map[string]string{"resource.k8s.pod.name": "a", "span.http.route": "/x"}, Points: []Point{{T: 100, V: 2}, {T: 160, V: 1}}},
		{Labels: map[string]string{"resource.k8s.pod.name": "b", "span.http.route": "/x"}, Points: []Point{{T: 100, V: 4}}},
	}}
	s := NewService(f)
	r, _ := ParseRange("1h")
	detail, err := s.IssueDetailOf(context.Background(), demo, r, IssueRef{Service: "orders", Operation: "GET /orders", HTTPStatus: "500"})
	if err != nil {
		t.Fatal(err)
	}
	metrics := 0
	for _, q := range f.traceQL {
		if strings.Contains(q, "count_over_time()") {
			metrics++
		}
	}
	if metrics != 1 {
		t.Fatalf("metrics queries = %d: %q", metrics, f.traceQL)
	}
	if detail.Issue.Count != 7 || len(detail.Issue.Points) != 2 || detail.Issue.Points[0].V != 6 {
		t.Fatalf("timeline = %+v", detail.Issue)
	}
	byKey := map[string][]NameCount{}
	for _, b := range detail.Breakdowns {
		byKey[b.Key] = b.Values
	}
	if pods := byKey["pod"]; len(pods) != 2 || pods[0].Name != "b" || pods[0].Count != 4 {
		t.Fatalf("pods = %+v", pods)
	}
	if routes := byKey["route"]; len(routes) != 1 || routes[0].Count != 7 {
		t.Fatalf("routes = %+v", routes)
	}
}

// The summary reads the samples and stack without counting the issue's spans.
func TestIssueSummarySkipsTheCount(t *testing.T) {
	f := &fakeLogsTraces{trace: traceFixture(), traces: []TraceSummary{{TraceID: "690026b34062494fe48abff07cd4caed"}}}
	s := NewService(f)
	r, _ := ParseRange("1h")
	got, err := s.IssueSummaryOf(context.Background(), demo, r, IssueRef{Service: "orders", Operation: "GET /orders", HTTPStatus: "500"})
	if err != nil {
		t.Fatal(err)
	}
	for _, q := range f.traceQL {
		if strings.Contains(q, "count_over_time()") {
			t.Fatalf("summary counted the spans: %q", q)
		}
	}
	if !got.Partial || len(got.Samples) != 1 || got.Issue.ID == "" {
		t.Fatalf("summary = %+v", got)
	}
}

// The traffic an issue is held against counts every request to its operation,
// not only the failed ones, broken down the same way.
func TestIssueTrafficCountsEveryRequest(t *testing.T) {
	f := &fakeLogsTraces{metrics: []Series{
		{Labels: map[string]string{"resource.service.version": "2"}, Points: []Point{{T: 100, V: 30}, {T: 160, V: 20}}},
		{Labels: map[string]string{"resource.service.version": "1"}, Points: []Point{{T: 100, V: 50}}},
	}}
	s := NewService(f)
	r, _ := ParseRange("1h")
	got, err := s.IssueTrafficOf(context.Background(), demo, r, IssueRef{Service: "orders", Operation: "GET /orders", Message: "boom", HTTPStatus: "500"})
	if err != nil {
		t.Fatal(err)
	}
	if got.Counted != 100 || got.Breakdowns[0].Key != "version" || len(got.Breakdowns[0].Values) != 2 || got.Breakdowns[0].Values[0].Count != 50 {
		t.Fatalf("traffic = %+v", got)
	}
	if len(f.traceQL) != 1 || strings.Contains(f.traceQL[0], "status") || strings.Contains(f.traceQL[0], "boom") {
		t.Fatalf("query = %q", f.traceQL)
	}
}
