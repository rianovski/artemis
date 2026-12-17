package artemis

import (
	"context"
	"strings"
	"testing"
)

func TestKubernetesAndEventsStayInTheWorkspace(t *testing.T) {
	f := &fakeQuerier{}
	r, _ := ParseRange("1h")
	s := NewService(f)
	if _, err := s.Kubernetes(context.Background(), demo, r); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Events(context.Background(), demo, r); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Watchdog(context.Background(), demo); err != nil {
		t.Fatal(err)
	}
	for _, expr := range f.asked {
		if !strings.Contains(expr, `project="shop-platform"`) && !strings.Contains(expr, `artemis_project="shop-platform"`) {
			t.Errorf("query is not limited to the workspace: %s", expr)
		}
	}
}

func TestWatchdogFlagsOnlyRealOutliers(t *testing.T) {
	svc := func(name string, v float64) Sample {
		return Sample{Labels: map[string]string{"service_name": name}, Value: v}
	}
	f := &fakeQuerier{instant: []rule{
		// Order matters: the baseline expressions contain the current one.
		{contains: "avg_over_time((sum by (service_name) (rate(traces_span_metrics_calls_total", samples: []Sample{svc("busy", 10), svc("steady", 10), svc("tiny", 0.01)}},
		// Mean of squares = sd² + mean²: sd 1, 1 and 0.001.
		{contains: "avg_over_time(((sum by (service_name) (rate(traces_span_metrics_calls_total", samples: []Sample{svc("busy", 101), svc("steady", 101), svc("tiny", 0.000101)}},
		{contains: "offset 1w", samples: []Sample{svc("busy", 9)}},
		{contains: "sum by (service_name) (rate(traces_span_metrics_calls_total", samples: []Sample{svc("busy", 20), svc("steady", 11), svc("tiny", 0.03)}},
	}}
	got, err := NewService(f).Watchdog(context.Background(), demo)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Anomalies) != 1 || got.Anomalies[0].Service != "busy" || got.Anomalies[0].Signal != "requests" || got.Anomalies[0].LastWeek == nil {
		t.Fatalf("anomalies = %+v", got.Anomalies)
	}
}

func TestRightsizingAdvice(t *testing.T) {
	v := func(f float64) *float64 { return &f }
	for _, c := range []struct {
		req, lim, peak *float64
		needLimit      bool
		want           string
	}{
		{nil, v(1), v(0.5), false, "missing"},
		{v(0.5), v(1), v(0.6), false, "under"},
		{v(0.5), v(1), v(0.95), false, "under"},
		{v(1), v(2), v(0.1), false, "over"},
		{v(0.005), v(1), v(0.0001), false, ""},
		{v(0.5), v(1), v(0.3), false, ""},
		// No CPU limit is fine; no memory limit is not.
		{v(0.5), nil, v(0.3), false, ""},
		{v(0.5), nil, v(0.3), true, "missing"},
	} {
		if got := advice(c.req, c.lim, c.peak, 0.01, c.needLimit); got != c.want {
			t.Errorf("advice(%v,%v,%v) = %q, want %q", c.req, c.lim, c.peak, got, c.want)
		}
	}
}

func TestCatalogEntryValidation(t *testing.T) {
	ok := CatalogEntry{Service: "orders", TeamID: "lab", Tier: "tier-2", RepositoryURL: "https://tfs.example.com/x", RunbookURL: ""}
	if ok.Validate() != nil {
		t.Fatal("a valid entry was refused")
	}
	for _, bad := range []CatalogEntry{
		{Service: "orders", RepositoryURL: "javascript:alert(1)"},
		{Service: "orders", RunbookURL: "ftp://x"},
		{Service: "orders", Tier: "gold"},
		{Service: `o"`},
		{Service: "orders", TeamID: "a,b"},
	} {
		if bad.Validate() == nil {
			t.Errorf("%+v passed", bad)
		}
	}
}
