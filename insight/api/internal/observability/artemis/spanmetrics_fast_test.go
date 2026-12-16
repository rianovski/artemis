package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

func TestUnfilteredTraceAnalyticsReadsSpanMetrics(t *testing.T) {
	now := time.Date(2026, 11, 13, 12, 0, 0, 0, time.UTC)
	f := &fakeLogsTraces{}
	f.ranges = []rule{{contains: callsMetric, series: []Series{
		{Labels: map[string]string{"status_code": "STATUS_CODE_ERROR"}, Points: []Point{{T: now.Unix() - 60, V: 2}, {T: now.Unix(), V: 4}}},
	}}}
	s := NewService(f).WithClock(func() time.Time { return now })
	day, _ := ParseRange("24h")
	out, err := s.TraceAnalyticsOf(context.Background(), demo, day, TraceAnalyticsQuery{GroupBy: "status", Measure: "count"})
	if err != nil {
		t.Fatal(err)
	}
	if len(f.traceQL) != 0 {
		t.Fatalf("asked the trace store: %v", f.traceQL)
	}
	if len(out.Totals) != 1 || out.Totals[0].Name != "error" || out.Capped {
		t.Fatalf("totals = %+v capped %t", out.Totals, out.Capped)
	}
	asked := strings.Join(f.asked, "\n")
	if !strings.Contains(asked, `sum by (status_code) (rate(traces_span_metrics_calls_total{k8s_cluster_name=`) {
		t.Fatalf("query = %s", asked)
	}

	// A search, or a grouping the span metrics lack, goes to the trace store.
	if _, err := s.TraceAnalyticsOf(context.Background(), demo, day, TraceAnalyticsQuery{GroupBy: "status", Measure: "count", Query: "service:orders"}); err != nil {
		t.Fatal(err)
	}
	if _, err := s.TraceAnalyticsOf(context.Background(), demo, day, TraceAnalyticsQuery{GroupBy: "span.http.route", Measure: "p95"}); err != nil {
		t.Fatal(err)
	}
	if len(f.traceQL) != 2 {
		t.Fatalf("trace store asked %d times, want 2: %v", len(f.traceQL), f.traceQL)
	}
}

func TestUnfilteredTraceFacetsComeFirstFromSpanMetrics(t *testing.T) {
	now := time.Date(2026, 11, 13, 12, 0, 0, 0, time.UTC)
	f := &fakeLogsTraces{}
	f.instant = []rule{
		{contains: "sum by (span_kind)", samples: []Sample{{Labels: map[string]string{"span_kind": "SPAN_KIND_SERVER"}, Value: 41.6}}},
		{contains: "sum by (service_name)", samples: []Sample{{Labels: map[string]string{"service_name": "orders"}, Value: 10}}},
	}
	f.metrics = []Series{{Labels: map[string]string{"span.http.method": "GET"}, Points: []Point{{T: now.Unix(), V: 3}}}}
	s := NewService(f).WithClock(func() time.Time { return now })
	day, _ := ParseRange("24h")

	first, err := s.TraceFacetsOf(context.Background(), demo, day, "")
	if err != nil {
		t.Fatal(err)
	}
	byKey := map[string]Facet{}
	for _, facet := range first.Facets {
		byKey[facet.Key] = facet
	}
	if k := byKey["kind"]; len(k.Values) != 1 || k.Values[0].Value != "server" || k.Values[0].Count != 42 {
		t.Fatalf("kind facet = %+v", k)
	}
	// The trace store's facets either came already or are named as pending,
	// never silently missing.
	if len(first.Facets)+len(first.Pending) != len(traceFacetKeys) {
		t.Fatalf("facets %d + pending %v != %d", len(first.Facets), first.Pending, len(traceFacetKeys))
	}
	for i := 0; i < 200; i++ {
		again, err := s.TraceFacetsOf(context.Background(), demo, day, "")
		if err != nil {
			t.Fatal(err)
		}
		if len(again.Pending) == 0 {
			if len(again.Facets) != len(traceFacetKeys) {
				t.Fatalf("facets = %d", len(again.Facets))
			}
			for _, q := range f.traceQL {
				if strings.Contains(q, "resource.service.name)") || strings.Contains(q, "by (kind)") {
					t.Fatalf("asked the trace store for a span-metrics facet: %s", q)
				}
			}
			return
		}
		time.Sleep(5 * time.Millisecond)
	}
	t.Fatal("pending facets never arrived")
}
