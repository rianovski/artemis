package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

func TestErrorsPastADayComeFromTheErrorMetrics(t *testing.T) {
	f := &fakeLogsTraces{}
	f.ranges = []rule{{contains: errorMetric, series: []Series{{
		Labels: map[string]string{"service_name": "orders", "span_name": "GET /orders", "artemis_error_message": "declined", "http_status_code": "402"},
		Points: []Point{{T: 1000, V: 2}, {T: 2000, V: 3}},
	}}}}
	week, _ := ParseRange("7d")
	got, err := NewService(f).Errors(context.Background(), demo, week)
	if err != nil {
		t.Fatal(err)
	}
	if got.Capped || len(f.traceQL) != 0 {
		t.Fatalf("capped=%t, TraceQL asked %v", got.Capped, f.traceQL)
	}
	if len(got.Issues) != 1 || got.Issues[0].Count != 5 || got.Issues[0].ID != issueID("orders", "GET /orders", "declined", "402") {
		t.Fatalf("issues = %+v", got.Issues)
	}
	if !strings.Contains(f.asked[0], `k8s_cluster_name="shop-k3s",artemis_project="shop-platform"`) {
		t.Errorf("query not scoped: %s", f.asked[0])
	}
}

func TestAnomalyBandsCountPointsOutside(t *testing.T) {
	labels := map[string]string{"node": "n1"}
	series := []Series{{Labels: labels, Points: []Point{{T: 1, V: 10}, {T: 2, V: 30}, {T: 3, V: 11}}}}
	mean := []Series{{Labels: labels, Points: []Point{{T: 1, V: 10}, {T: 2, V: 10}, {T: 3, V: 10}}}}
	sd := []Series{{Labels: labels, Points: []Point{{T: 1, V: 1}, {T: 2, V: 1}, {T: 3, V: 1}}}}
	got := bands(series, mean, sd, []string{"node"})
	if len(got) != 1 || got[0].Name != "n1" || len(got[0].Points) != 3 || got[0].Outside != 1 {
		t.Fatalf("bands = %+v", got)
	}
	if p := got[0].Points[0]; p.Lo != 8 || p.Hi != 12 {
		t.Errorf("band = %+v", p)
	}
}

func TestSubqueriesCountAsLongWindows(t *testing.T) {
	if got := longestSelector(`avg_over_time((sum(rate(x[5m])))[168h:6h])`); got != 168*time.Hour {
		t.Errorf("longest = %s", got)
	}
	if got := capSelectors(`count_over_time(({a="b"})[2160h:1h])`, eventRetention); got != `count_over_time(({a="b"})[720h:1h])` {
		t.Errorf("capped = %s", got)
	}
	if err := (MetricQuery{Metric: "up", Aggregation: "avg", Function: "none", Overlay: "seasonal"}).Validate(); err == nil {
		t.Error("an unknown overlay was accepted")
	}
}
