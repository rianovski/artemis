package artemis

import (
	"context"
	"fmt"
	"math"
	"strings"
	"time"
)

// The trace explorers' answers that need no trace store. Alloy's
// spanmetricsconnector writes every span's count and duration histogram to
// Prometheus by service, span name, kind, status, namespace and environment,
// so an unfiltered trace analytics query grouped by one of those, and the
// facets on them, are read there: on DemoShop over 24 h about 0.5 s, against
// 7-25 s from TraceQL metrics, with the same numbers (2026-11-13: gateway
// 3.182/s from span metrics, 3.184/s from Tempo; status and kind counts
// within 0.5 %). A search, or a grouping the span metrics do not carry,
// still goes to the trace store.

// spanMetricLabels: trace attribute → span-metrics label.
var spanMetricLabels = map[string]string{
	"resource.service.name":                "service_name",
	"name":                                 "span_name",
	"status":                               "status_code",
	"kind":                                 "span_kind",
	"resource.k8s.namespace.name":          "k8s_namespace_name",
	"resource.deployment.environment.name": "deployment_environment_name",
}

const (
	durationSumMetric   = "traces_span_metrics_duration_seconds_sum"
	durationCountMetric = "traces_span_metrics_duration_seconds_count"
)

// spanMetricValue spells a span-metrics value as TraceQL does, so a facet
// value or group name clicked into a search matches: STATUS_CODE_ERROR is
// error, SPAN_KIND_SERVER is server.
func spanMetricValue(attr, v string) string {
	switch attr {
	case "status":
		return strings.ToLower(strings.TrimPrefix(v, "STATUS_CODE_"))
	case "kind":
		return strings.ToLower(strings.TrimPrefix(v, "SPAN_KIND_"))
	}
	return v
}

// allSpansSelector is every span of the workspace (not only entry spans, as
// apmSelector is): the trace explorers count all of them.
func allSpansSelector(w Workspace, extra ...string) string {
	parts := append([]string{"k8s_cluster_name=" + quote(w.Cluster), "artemis_project=" + quote(w.Project)}, extra...)
	return "{" + strings.Join(parts, ",") + "}"
}

// analyticsFromSpanMetrics answers an unfiltered trace analytics query from
// the span metrics; ok is false when it needs the trace store.
func (s *Service) analyticsFromSpanMetrics(ctx context.Context, w Workspace, r Range, q TraceAnalyticsQuery, end time.Time) (series []Series, ok bool, err error) {
	label, carried := spanMetricLabels[q.GroupBy]
	if !carried || strings.TrimSpace(q.Query) != "" {
		return nil, false, nil
	}
	extra := []string{}
	if q.Service != "" {
		extra = append(extra, serviceLabel(q.Service))
	}
	win := promDuration(r.Window)
	sel := allSpansSelector(w, extra...)
	var expr string
	switch q.Measure {
	case "count":
		expr = fmt.Sprintf("sum by (%s) (rate(%s%s[%s]))", label, callsMetric, sel, win)
	case "errors":
		expr = fmt.Sprintf("sum by (%s) (rate(%s%s[%s]))", label, callsMetric, allSpansSelector(w, append(extra, `status_code="STATUS_CODE_ERROR"`)...), win)
	case "avg":
		expr = fmt.Sprintf("sum by (%[1]s) (rate(%[2]s%[4]s[%[5]s])) / sum by (%[1]s) (rate(%[3]s%[4]s[%[5]s]))", label, durationSumMetric, durationCountMetric, sel, win)
	case "p50", "p95", "p99":
		expr = fmt.Sprintf("histogram_quantile(0.%s, sum by (%s, le) (rate(%s%s[%s])))", strings.TrimPrefix(q.Measure, "p"), label, durationMetric, sel, win)
	default:
		return nil, false, nil
	}
	raw, err := s.q.QueryRange(ctx, expr, end.Add(-r.Duration), end, r.Step)
	if err != nil {
		return nil, true, err
	}
	// New series: what the querier returned is not ours to change.
	series = make([]Series, 0, len(raw))
	for _, se := range raw {
		series = append(series, Series{Labels: map[string]string{q.GroupBy: spanMetricValue(q.GroupBy, se.Labels[label])}, Points: finitePoints(se.Points)})
	}
	return series, true, nil
}

// finitePoints copies the finite points: a quantile or average over a step
// with no spans is NaN, which would otherwise poison a mean.
func finitePoints(points []Point) []Point {
	out := make([]Point, 0, len(points))
	for _, p := range points {
		if !math.IsNaN(p.V) && !math.IsInf(p.V, 0) {
			out = append(out, p)
		}
	}
	return out
}

// facetsFromSpanMetrics counts the unfiltered facets the span metrics carry,
// keyed like traceFacetKeys; the rest are left to the trace store.
func (s *Service) facetsFromSpanMetrics(ctx context.Context, w Workspace, r Range, end time.Time) (map[string]Facet, error) {
	out := map[string]Facet{}
	jobs := []func() error{}
	results := make([]Facet, len(traceFacetKeys))
	found := make([]bool, len(traceFacetKeys))
	for i, pair := range traceFacetKeys {
		label, carried := spanMetricLabels[pair[1]]
		if !carried {
			continue
		}
		i, pair, label := i, pair, label
		jobs = append(jobs, func() error {
			samples, err := s.q.Query(ctx, fmt.Sprintf("sum by (%s) (increase(%s%s[%s]))", label, callsMetric, allSpansSelector(w), promDuration(r.Duration)), end)
			if err != nil {
				return err
			}
			counts := map[string]float64{}
			for _, sm := range samples {
				if !math.IsNaN(sm.Value) && !math.IsInf(sm.Value, 0) {
					counts[spanMetricValue(pair[1], sm.Labels[label])] += math.Round(sm.Value)
				}
			}
			results[i], found[i] = facetOf(pair[0], counts), true
			return nil
		})
	}
	if err := parallel(jobs...); err != nil {
		return nil, err
	}
	for i, pair := range traceFacetKeys {
		if found[i] {
			out[pair[0]] = results[i]
		}
	}
	return out, nil
}
