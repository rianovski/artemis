package artemis

import (
	"context"
	"math"
	"strings"
	"sync"
	"testing"
	"time"
)

// rangeRecorder remembers the window each range query was asked for.
type rangeRecorder struct {
	fakeQuerier
	windows map[string][2]time.Time
}

func (f *rangeRecorder) QueryRange(ctx context.Context, expr string, start, end time.Time, step time.Duration) ([]Series, error) {
	f.mu.Lock()
	if f.windows == nil {
		f.windows = map[string][2]time.Time{}
	}
	f.windows[expr] = [2]time.Time{start, end}
	f.mu.Unlock()
	return f.fakeQuerier.QueryRange(ctx, expr, start, end, step)
}

func TestValidCompare(t *testing.T) {
	for _, ok := range []string{"", "day", "week"} {
		if !ValidCompare(ok) {
			t.Errorf("%q refused", ok)
		}
	}
	for _, bad := range []string{"month", "1d", "day\"}"} {
		if ValidCompare(bad) {
			t.Errorf("%q accepted", bad)
		}
	}
	if (ServiceFilter{Compare: "year"}).Valid() {
		t.Fatal("a filter with an unknown comparison is valid")
	}
}

func TestCompareReadsTheEarlierWindowAndMovesItForward(t *testing.T) {
	now := time.Date(2026, 11, 10, 12, 0, 0, 0, time.UTC)
	earlier := now.Add(-24 * time.Hour)
	f := &rangeRecorder{}
	f.ranges = []rule{
		{contains: "histogram_quantile(0.95", series: []Series{{Points: []Point{{T: earlier.Unix(), V: 0.2}}}}},
		{contains: "100 * (", series: []Series{{Points: []Point{{T: earlier.Unix(), V: 3}}}}},
		{contains: "sum by (service_name) (rate(", series: []Series{{Points: []Point{{T: earlier.Unix(), V: 7}, {T: earlier.Unix() + 60, V: 8}}}}},
	}
	f.instant = []rule{{contains: "histogram_quantile(0.95", samples: []Sample{{Value: 0.4}}}, {contains: "status_code=\"STATUS_CODE_ERROR\"", samples: []Sample{{Value: 10}}}, {contains: "increase(traces_span_metrics_calls_total", samples: []Sample{{Value: 3600}}}}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	sel := []string{serviceLabel("orders")}
	got := s.compareFor(context.Background(), demo, r, CompareDay, compareSelectors{by: "service_name", requests: sel, errors: sel, latency: sel})
	if got == nil || got.Offset != "1d" || got.Mode != "day" {
		t.Fatalf("compare = %+v", got)
	}
	if len(got.Requests) != 1 || got.Requests[0].Name != "requests" || got.Requests[0].Points[0].T != now.Unix()-0 {
		t.Fatalf("requests not moved forward: %+v", got.Requests)
	}
	if len(got.Latency) != 1 || got.Latency[0].Name != "p95" || got.Latency[0].Points[0].V != 200 {
		t.Fatalf("p95 should be milliseconds: %+v", got.Latency)
	}
	if len(got.ErrorPct) != 1 || got.ErrorPct[0].Name != "error %" {
		t.Fatalf("errors = %+v", got.ErrorPct)
	}
	// The earlier window is what is asked, so the store holding it answers.
	for expr, w := range f.windows {
		if !w[1].Equal(now.Truncate(cacheTTL).Add(-24*time.Hour)) || w[1].Sub(w[0]) != time.Hour {
			t.Fatalf("%s asked for %v", expr, w)
		}
		if strings.Contains(expr, "offset") {
			t.Fatalf("PromQL offset would hide the shift: %s", expr)
		}
	}
	if got.Previous.P95Ms == nil || math.Abs(*got.Previous.P95Ms-400) > 1e-9 || got.Previous.RPS == nil || *got.Previous.RPS != 1 {
		t.Fatalf("previous = %+v", got.Previous)
	}
	if got.Previous.ErrorPct == nil || math.Abs(*got.Previous.ErrorPct-100*10.0/3600) > 1e-9 {
		t.Fatalf("previous error %% = %v", got.Previous.ErrorPct)
	}
}

func TestCompareIsNilWhenNotAskedAndSurvivesAFailedRead(t *testing.T) {
	f := &fakeQuerier{}
	s := NewService(f)
	r, _ := ParseRange("1h")
	if got := s.compareFor(context.Background(), demo, r, "", compareSelectors{by: "service_name"}); got != nil {
		t.Fatalf("compare = %+v", got)
	}
	f.err = context.DeadlineExceeded
	got := s.compareFor(context.Background(), demo, r, CompareWeek, compareSelectors{by: "service_name"})
	if got == nil || got.Offset != "7d" || len(got.Requests) != 0 || got.Previous.RPS != nil {
		t.Fatalf("failed reads left %+v", got)
	}
}

func TestServiceDetailCarriesTheComparisonAndKeysItsCache(t *testing.T) {
	f := &fakeQuerier{instant: []rule{{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{svcSample("orders", 1)}}}}
	s := NewService(f)
	r, _ := ParseRange("1h")
	plain, err := s.ServiceDetailFor(context.Background(), demo, "orders", r, ServiceFilter{})
	if err != nil || plain.Compare != nil {
		t.Fatalf("plain = %+v, %v", plain.Compare, err)
	}
	with, err := s.ServiceDetailFor(context.Background(), demo, "orders", r, ServiceFilter{Compare: CompareWeek})
	if err != nil || with.Compare == nil || with.Compare.Offset != "7d" {
		t.Fatalf("with = %+v, %v", with.Compare, err)
	}
}

func TestBuildHeatmapDecumulatesAndTrimsTheEmptyTop(t *testing.T) {
	cum := func(le string, a, b float64) Series {
		return Series{Labels: map[string]string{"le": le}, Points: []Point{{T: 60, V: a}, {T: 120, V: b}}}
	}
	got := buildHeatmap([]Series{cum("+Inf", 10, 12), cum("0.1", 4, 5), cum("0.5", 9, 10), cum("1.0", 10, 12), cum("5.0", 10, 12)}, time.Minute)
	if got == nil {
		t.Fatal("no heatmap")
	}
	// 0.1, 0.5, 1.0 hold requests; 5.0 and +Inf add none and are dropped.
	if len(got.BucketsMs) != 3 || *got.BucketsMs[0] != 100 || *got.BucketsMs[2] != 1000 {
		t.Fatalf("buckets = %v", got.BucketsMs)
	}
	want := [][]float64{{4, 5, 1}, {5, 5, 2}}
	for i, p := range got.Points {
		for j, c := range p.Counts {
			if c != want[i][j] {
				t.Fatalf("point %d = %v, want %v", i, p.Counts, want[i])
			}
		}
	}
	if got.StepSecs != 60 {
		t.Fatalf("step = %d", got.StepSecs)
	}
	if buildHeatmap(nil, time.Minute) != nil || buildHeatmap([]Series{cum("0.1", 0, 0)}, time.Minute) != nil {
		t.Fatal("a histogram without requests should be null")
	}
	open := buildHeatmap([]Series{cum("0.1", 1, 1), cum("+Inf", 3, 3)}, time.Minute)
	if len(open.BucketsMs) != 2 || open.BucketsMs[1] != nil {
		t.Fatalf("the open bucket should be null: %v", open.BucketsMs)
	}
}

func TestHeatmapIsReadWithTheServicesExclusionsAndAMinuteStep(t *testing.T) {
	f := &rangeRecorder{}
	s := NewService(f)
	r, _ := ParseRange("15m")
	s.heatmapFor(context.Background(), demo, r, withMatchers([]string{serviceLabel("orders")}, []string{`span_name!~"GET /health"`}))
	var asked string
	f.mu.Lock()
	for expr := range f.windows {
		asked = expr
	}
	f.mu.Unlock()
	if !strings.Contains(asked, "increase(traces_span_metrics_duration_seconds_bucket") || !strings.Contains(asked, `span_name!~"GET /health"`) || !strings.Contains(asked, "[1m]") {
		t.Fatalf("heatmap query = %s", asked)
	}
}

func TestEndpointStatusGroupsCodesAndClasses(t *testing.T) {
	pts := func(v float64) []Point { return []Point{{T: 60, V: v}, {T: 120, V: v}} }
	rows := []Series{
		{Labels: map[string]string{statusCodeKey: "200"}, Points: pts(2)},
		{Labels: map[string]string{statusCodeKey: "500"}, Points: pts(0.5)},
		{Labels: map[string]string{statusCodeKey: "nil", statusCodeOldKey: "404"}, Points: pts(0.25)},
		{Labels: map[string]string{statusCodeKey: "nil", statusCodeOldKey: "nil"}, Points: pts(9)},
	}
	got := endpointStatus(rows, time.Hour, time.Unix(120, 0))
	if got == nil || len(got.Codes) != 3 || got.Codes[0].Code != "200" || got.Codes[0].Requests != 7200 || got.Codes[2].Code != "404" {
		t.Fatalf("status = %+v", got)
	}
	classes := map[string]bool{}
	for _, line := range got.Series {
		classes[line.Name] = true
	}
	if !classes["2xx"] || !classes["4xx"] || !classes["5xx"] {
		t.Fatalf("classes = %v", classes)
	}
	if endpointStatus(nil, time.Hour, time.Now()) != nil {
		t.Fatal("no rows should be null")
	}
}

// recentFake answers the endpoint page's searches by what they ask for.
type recentFake struct {
	endpointFake
	searches []string
	smu      sync.Mutex
}

func (f *recentFake) TempoSearch(_ context.Context, q string, start, end time.Time, _ int) ([]TraceSummary, error) {
	f.smu.Lock()
	defer f.smu.Unlock()
	f.searches = append(f.searches, q)
	if end.Sub(start) != time.Hour {
		return []TraceSummary{{TraceID: "range"}}, nil
	}
	if strings.Contains(q, "status=error") {
		return []TraceSummary{{TraceID: "old-fail", Start: time.Unix(1, 0)}, {TraceID: "new-fail", Start: time.Unix(2, 0)}}, nil
	}
	return []TraceSummary{{TraceID: "fast", DurationMs: 5}, {TraceID: "slow", DurationMs: 900}, {TraceID: "mid", DurationMs: 50}}, nil
}

func TestEndpointListsSlowAndFailingRequestsOfTheLastHour(t *testing.T) {
	f := &recentFake{}
	f.instant = []rule{
		{contains: "histogram_quantile(0.5", samples: []Sample{{Labels: map[string]string{"span_name": "POST"}, Value: 0.04}}},
		// Past 6 hours the buckets are read as now minus range ago (bucketIncrease), not increase().
		{contains: "traces_span_metrics_duration_seconds_bucket", samples: []Sample{
			{Labels: map[string]string{"le": "0.1"}, Value: 3}, {Labels: map[string]string{"le": "+Inf"}, Value: 4}}},
		{contains: "traces_span_metrics_calls_total", samples: []Sample{{Labels: map[string]string{"span_name": "POST"}, Value: 2}}},
	}
	s := NewService(f)
	r, _ := ParseRange("24h")
	got, err := s.EndpointWith(context.Background(), demo, "orders", "POST", r, CompareDay)
	if err != nil {
		t.Fatal(err)
	}
	if got.DisplayName != "POST (path not captured)" || got.Endpoint != "POST" {
		t.Fatalf("name = %q / %q", got.Endpoint, got.DisplayName)
	}
	if len(got.SlowTraces) != 3 || got.SlowTraces[0].TraceID != "slow" || got.SlowTraces[2].TraceID != "fast" {
		t.Fatalf("slow = %+v", got.SlowTraces)
	}
	if len(got.FailingTraces) != 2 || got.FailingTraces[0].TraceID != "new-fail" {
		t.Fatalf("failing = %+v", got.FailingTraces)
	}
	if got.RecentTo.Sub(got.RecentFrom) != time.Hour {
		t.Fatalf("recent window = %v", got.RecentTo.Sub(got.RecentFrom))
	}
	if len(got.LatencyBuckets) != 2 || got.LatencyBuckets[0].Count != 3 || got.LatencyBuckets[1].Count != 1 {
		t.Fatalf("buckets = %+v", got.LatencyBuckets)
	}
	if got.Compare == nil || got.Compare.Offset != "1d" {
		t.Fatalf("compare = %+v", got.Compare)
	}
	f.smu.Lock()
	defer f.smu.Unlock()
	sawSlowFilter, sawStatus := false, false
	for _, q := range f.searches {
		if !strings.Contains(q, `resource.k8s.cluster.name="shop-k3s"`) {
			t.Fatalf("unscoped search: %s", q)
		}
		if strings.Contains(q, "duration > 40ms") {
			sawSlowFilter = true
		}
		if strings.Contains(q, statusCodeKey+" >= 500") {
			sawStatus = true
		}
	}
	if !sawSlowFilter || !sawStatus {
		t.Fatalf("searches = %v", f.searches)
	}
	if _, err := s.EndpointWith(context.Background(), demo, "orders", "POST", r, "month"); err != ErrUnknownService {
		t.Fatalf("bad compare = %v", err)
	}
}
