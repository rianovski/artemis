package artemis

import (
	"fmt"
	"math"
	"sort"
	"strconv"
)

// chartQuantiles are the percentiles a latency chart draws.
var chartQuantiles = []struct {
	name string
	q    float64
}{{"p50", 0.5}, {"p95", 0.95}, {"p99", 0.99}}

// latencyBucketsPart is the batch's name for the buckets of percentileChart.
const latencyBucketsPart = "percentiles"

// percentileChart reads the buckets a latency chart is drawn from, once: a
// query per percentile read the same buckets three times, 2.5-4.6 s each over
// a month of the gateway (2026-12-23).
func (b *batch) percentileChart(w Workspace, by string, extra ...string) {
	b.rangeQuery(latencyBucketsPart, fmt.Sprintf("sum by (%s, le) (%s)", by, spanRate(durationMetric, apmSelector(w, extra...), by, b.r.Window)))
}

// percentileLines are the chart's lines in ms, by percentile and then by the
// label the buckets are grouped by.
func (b *batch) percentileLines(by string) []NamedSeries {
	groups := map[string]map[int64][]bucketEdge{}
	for _, series := range b.series[latencyBucketsPart] {
		le, err := strconv.ParseFloat(series.Labels["le"], 64)
		if err != nil {
			continue
		}
		points := groups[series.Labels[by]]
		if points == nil {
			points = map[int64][]bucketEdge{}
			groups[series.Labels[by]] = points
		}
		for _, p := range series.Points {
			if !math.IsNaN(p.V) {
				points[p.T] = append(points[p.T], bucketEdge{le, p.V})
			}
		}
	}
	names := make([]string, 0, len(groups))
	for name, points := range groups {
		names = append(names, name)
		for _, edges := range points {
			sort.Slice(edges, func(i, j int) bool { return edges[i].le < edges[j].le })
			// Each bucket is rated on its own, so a wider one can come out a
			// hair below a narrower one: cumulative counts never fall.
			for i := 1; i < len(edges); i++ {
				edges[i].count = math.Max(edges[i].count, edges[i-1].count)
			}
		}
	}
	sort.Strings(names)
	out := []NamedSeries{}
	for _, quantile := range chartQuantiles {
		for _, name := range names {
			line := NamedSeries{Name: quantile.name, Points: []Point{}}
			for t, edges := range groups[name] {
				if v := bucketQuantile(edges, quantile.q); !math.IsNaN(v) && !math.IsInf(v, 0) {
					line.Points = append(line.Points, Point{T: t, V: v * 1000})
				}
			}
			sort.Slice(line.Points, func(i, j int) bool { return line.Points[i].T < line.Points[j].T })
			out = append(out, line)
		}
	}
	return out
}
