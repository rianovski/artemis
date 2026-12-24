package artemis

import (
	"context"
	"strconv"
	"strings"
	"testing"
	"time"
)

type fakeMetadata struct {
	fakeQuerier
	names  map[string][]string // matcher → metric names
	labels []string
}

func (f *fakeMetadata) LabelNames(context.Context, []string, time.Time, time.Time) ([]string, error) {
	return f.labels, nil
}

func (f *fakeMetadata) Query(ctx context.Context, expr string, at time.Time) ([]Sample, error) {
	if strings.HasPrefix(expr, "count by (__name__)") {
		f.mu.Lock()
		f.asked = append(f.asked, expr)
		f.mu.Unlock()
		scope := scopePod
		if strings.Contains(expr, "and on (cluster, node)") {
			scope = scopeNode
		}
		out := []Sample{}
		for _, name := range f.names[scopeMatchers(demo)[scope]] {
			out = append(out, Sample{Labels: map[string]string{"__name__": name}, Value: 1})
		}
		return out, nil
	}
	if strings.Contains(expr, ") and on (") {
		f.mu.Lock()
		f.asked = append(f.asked, expr)
		f.mu.Unlock()
		return []Sample{{Labels: map[string]string{"namespace": "owned", "pod": "owned-pod", "node": "owned-node", "instance": "hidden"}, Value: 1}}, nil
	}
	return f.fakeQuerier.Query(ctx, expr, at)
}

func (f *fakeMetadata) LabelValues(_ context.Context, name string, matchers []string, _, _ time.Time) ([]string, error) {
	if name == "__name__" {
		return f.names[matchers[0]], nil
	}
	return []string{"a", "b"}, nil
}

func explorerFake() *fakeMetadata {
	m := scopeMatchers(demo)
	return &fakeMetadata{labels: []string{"namespace", "pod", "instance", "service_name", "le"}, names: map[string][]string{
		m[scopeAPM]:     {"traces_span_metrics_calls_total"},
		m[scopeProject]: {"probe_success", "traces_span_metrics_calls_total"},
		m[scopePod]:     {"container_memory_working_set_bytes"},
		m[scopeNode]:    {"node_load1", "container_memory_working_set_bytes"},
	}}
}

func TestMetricCatalogPicksTheStrongestScope(t *testing.T) {
	got, err := NewService(explorerFake()).MetricCatalog(context.Background(), demo)
	if err != nil {
		t.Fatal(err)
	}
	scopes := map[string]string{}
	for _, m := range got.Metrics {
		scopes[m.Name] = m.Scope + "/" + m.Kind
	}
	if scopes["traces_span_metrics_calls_total"] != "apm/counter" || scopes["probe_success"] != "project/gauge" ||
		scopes["container_memory_working_set_bytes"] != "pod/gauge" || scopes["node_load1"] != "node/gauge" {
		t.Fatalf("scopes = %v", scopes)
	}
}

// slowHosts answers the hosts' part of a catalog when told to.
type slowHosts struct {
	*fakeMetadata
	gate chan struct{}
}

func (f *slowHosts) Query(ctx context.Context, expr string, at time.Time) ([]Sample, error) {
	if strings.HasPrefix(expr, "group by (namespace) (") {
		return []Sample{{Labels: map[string]string{"namespace": "demo.b"}}, {Labels: map[string]string{"namespace": "demo-a"}}}, nil
	}
	if strings.Contains(expr, "and on (cluster, node)") {
		<-f.gate
	}
	return f.fakeMetadata.Query(ctx, expr, at)
}

// The hosts' metrics take longest: the others are given before them, and the
// pods' are read from the workspace's namespaces alone.
func TestMetricCatalogComesInParts(t *testing.T) {
	shortPartials(t)
	f := &slowHosts{fakeMetadata: explorerFake(), gate: make(chan struct{})}
	s := NewService(f)
	names := func(c *MetricCatalog) string {
		out := []string{}
		for _, m := range c.Metrics {
			out = append(out, m.Name+"/"+m.Scope)
		}
		return strings.Join(out, " ")
	}
	const before = "container_memory_working_set_bytes/pod probe_success/project traces_span_metrics_calls_total/apm"
	waitFor(t, "the pods and what comes before them", func() bool {
		part, err := s.MetricCatalog(WithPartial(context.Background()), demo)
		if err != nil {
			t.Fatal(err)
		}
		return names(part) == before
	})
	close(f.gate)
	whole, err := s.MetricCatalog(context.Background(), demo)
	if err != nil {
		t.Fatal(err)
	}
	if got := names(whole); got != strings.Replace(before, " probe", " node_load1/node probe", 1) {
		t.Fatalf("whole = %s", got)
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	named := 0
	for _, expr := range f.asked {
		if strings.Contains(expr, `namespace=~"demo-a|demo\\.b",pod!=""`) {
			named++
		}
	}
	if named != 2 {
		t.Fatalf("the pods' series are not limited to the workspace's namespaces: %q", f.asked)
	}
}

func TestMetricQueriesAreScopedAndChecked(t *testing.T) {
	f := explorerFake()
	s := NewService(f)
	r, _ := ParseRange("1h")
	ctx := context.Background()
	if _, err := s.RunMetricQuery(ctx, demo, r, MetricQuery{Metric: "container_memory_working_set_bytes", Aggregation: "sum", Function: "auto", GroupBy: []string{"namespace"},
		Filters: []MetricFilter{{Label: "pod", Op: "=~", Value: `demo-"} or vector\(1\)`}}}); err != nil {
		t.Fatal(err)
	}
	if _, err := s.RunMetricQuery(ctx, demo, r, MetricQuery{Metric: "node_load1", Aggregation: "max", Function: "none"}); err != nil {
		t.Fatal(err)
	}
	for _, expr := range f.asked {
		if !strings.Contains(expr, `project="shop-platform"`) {
			t.Errorf("explorer query not limited to the workspace: %s", expr)
		}
		if strings.Contains(expr, "or vector") && !strings.Contains(expr, `pod=~"demo-\"} or vector`) {
			t.Errorf("filter value not quoted: %s", expr)
		}
	}
	for _, bad := range []MetricQuery{
		{Metric: "probe_success", Aggregation: "sum", Function: "auto", GroupBy: []string{"not_a_label"}},
		{Metric: "unknown_metric", Aggregation: "sum", Function: "auto"},
		{Metric: "probe_success", Aggregation: "median", Function: "auto"},
		{Metric: "probe_success", Aggregation: "sum", Function: "p95"},
		{Metric: "probe_success", Aggregation: "sum", Function: "auto", Filters: []MetricFilter{{Label: "pod", Op: "=~", Value: "("}}},
		{Metric: "probe_success{x=\"y\"}", Aggregation: "sum", Function: "auto"},
	} {
		if _, err := s.RunMetricQuery(ctx, demo, r, bad); err == nil {
			t.Errorf("%+v was accepted", bad)
		}
	}
}

func TestMetricLabelsUseTheWorkspaceJoin(t *testing.T) {
	f := explorerFake()
	s := NewService(f)
	for _, metric := range []string{"container_memory_working_set_bytes", "node_load1"} {
		got, err := s.MetricLabelsOf(context.Background(), demo, metric)
		if err != nil {
			t.Fatal(err)
		}
		if contains(got.Labels, "instance") || !contains(got.Values["pod"], "owned-pod") || contains(got.Values["pod"], "a") {
			t.Fatalf("labels were taken from unjoined metadata: %+v", got)
		}
		for _, label := range got.Labels {
			if got.Counts[label] != len(got.Values[label]) {
				t.Errorf("%s counts %d values, has %d", label, got.Counts[label], len(got.Values[label]))
			}
		}
	}
	for _, query := range f.asked {
		if !strings.Contains(query, `project="shop-platform"`) {
			t.Errorf("metadata query has no project join: %s", query)
		}
	}
}

func TestDashboardValidation(t *testing.T) {
	ok := Dashboard{Name: "Orders", Widgets: []Widget{{Title: "RPS", Type: "line", Query: MetricQuery{Metric: "x_total", Aggregation: "sum", Function: "auto"}}}}
	if ok.Validate() != nil {
		t.Fatal("a valid dashboard was refused")
	}
	for _, bad := range []Dashboard{
		{Name: " "},
		{Name: "x", Widgets: []Widget{{Type: "pie", Query: ok.Widgets[0].Query}}},
		{Name: "x", Widgets: []Widget{{Type: "line", Query: MetricQuery{Metric: "x", Aggregation: "sum", Function: "eval"}}}},
		{Name: "x", Widgets: make([]Widget, maxWidgets+1)},
	} {
		if bad.Validate() == nil {
			t.Errorf("%+v passed", bad.Name)
		}
	}
}

func TestLogTemplate(t *testing.T) {
	a := LogTemplate(`service=orders status=500 duration_ms=12.5 trace_id=690026b34062494fe48abff07cd4caed from 10.42.1.7:8080`)
	b := LogTemplate(`service=orders status=402 duration_ms=3 trace_id=0c36e4bfa9677de3e04def3b98986154 from 10.42.9.1:8080`)
	if a != b || !strings.Contains(a, "<hex>") || !strings.Contains(a, "<ip>") {
		t.Fatalf("templates differ: %q vs %q", a, b)
	}
}

func TestAnalyticsRefuseUnknownGroupings(t *testing.T) {
	f := &fakeLogsTraces{}
	s := NewService(f)
	r, _ := ParseRange("1h")
	if _, err := s.LogAnalyticsOf(context.Background(), demo, r, LogFilter{}, "secret_label"); err != ErrInvalidGrouping {
		t.Fatalf("log grouping: %v", err)
	}
	if _, err := s.TraceAnalyticsOf(context.Background(), demo, r, TraceAnalyticsQuery{GroupBy: "span.anything", Measure: "count"}); err != ErrInvalidGrouping {
		t.Fatalf("trace grouping: %v", err)
	}
	if _, err := s.TraceAnalyticsOf(context.Background(), demo, r, TraceAnalyticsQuery{GroupBy: "span.http.route", Measure: "p95", Service: "orders"}); err != nil {
		t.Fatal(err)
	}
	q := f.traceQL[len(f.traceQL)-1]
	if !strings.Contains(q, traceQLWorkspace(demo)) || !strings.Contains(q, "quantile_over_time(duration, .95) by (span.http.route)") {
		t.Fatalf("TraceQL = %s", q)
	}
}

func TestLiveLogsBypassTheNormalCache(t *testing.T) {
	f := &fakeLogsTraces{}
	s := NewService(f)
	ctx := context.Background()
	r, _ := ParseRange("1h")
	for i := 0; i < 2; i++ {
		if _, err := s.Logs(ctx, demo, r, LogFilter{}); err != nil {
			t.Fatal(err)
		}
	}
	normalCalls := len(f.logQL)
	for i := 0; i < 2; i++ {
		if _, err := s.Logs(ctx, demo, Live, LogFilter{}); err != nil {
			t.Fatal(err)
		}
	}
	if len(f.logQL) != 3*normalCalls {
		t.Fatalf("live requests reused the cache: normal=%d total=%d", normalCalls, len(f.logQL))
	}
}

func TestPatternSamplesPreferTraces(t *testing.T) {
	base := time.Date(2026, 11, 10, 0, 0, 0, 0, time.UTC)
	var samples []LogLine
	for i := 0; i < 8; i++ {
		line := LogLine{Time: base.Add(time.Duration(i) * time.Minute), Message: strconv.Itoa(i)}
		if i == 1 {
			line.TraceID = "abc"
		}
		samples = addSample(samples, line)
	}
	if len(samples) != patternSamples {
		t.Fatalf("kept %d samples", len(samples))
	}
	traced, newest := false, false
	for _, s := range samples {
		traced = traced || s.TraceID == "abc"
		newest = newest || s.Message == "7"
	}
	if !traced || !newest {
		t.Fatalf("samples should keep the traced line and the newest: %+v", samples)
	}
}
