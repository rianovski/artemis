package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"strconv"
	"sync"
	"time"
)

// Phase 15.3: APM capabilities. The range drawn again one day or week
// earlier (dashed lines and deltas), and the latency histogram over time
// (heatmap). Both are read beside a page and never fail it: a store that
// cannot answer leaves the field empty.

// Compare modes.
const (
	CompareDay  = "day"
	CompareWeek = "week"
)

// ValidCompare reports whether mode is none or a window the page offers.
func ValidCompare(mode string) bool {
	return mode == "" || mode == CompareDay || mode == CompareWeek
}

// compareOffset is how far back a comparison mode looks.
func compareOffset(mode string) (time.Duration, string, bool) {
	switch mode {
	case CompareDay:
		return 24 * time.Hour, "1d", true
	case CompareWeek:
		return 7 * 24 * time.Hour, "7d", true
	}
	return 0, "", false
}

// CompareStats are the headline figures of a whole range.
type CompareStats struct {
	RPS      *float64 `json:"rps"`
	ErrorPct *float64 `json:"error_pct"`
	P95Ms    *float64 `json:"p95_ms"`
	Apdex    *float64 `json:"apdex"`
}

// Compare is the range one day or week earlier. Its series are named like the
// current ones and their timestamps are moved forward by the offset, so a
// point lines up with the one it is compared with. Current and Previous are
// the same figures over the whole range now and then, so a delta compares
// like with like.
type Compare struct {
	Mode     string        `json:"mode"`
	Offset   string        `json:"offset"`
	Requests []NamedSeries `json:"requests"`
	ErrorPct []NamedSeries `json:"error_pct"`
	// Latency holds p95 only.
	Latency  []NamedSeries `json:"latency"`
	Current  CompareStats  `json:"current"`
	Previous CompareStats  `json:"previous"`
}

// shiftSeries moves every point forward by off.
func shiftSeries(series []NamedSeries, off time.Duration) []NamedSeries {
	out := make([]NamedSeries, 0, len(series))
	for _, line := range series {
		moved := NamedSeries{Name: line.Name, Points: make([]Point, 0, len(line.Points))}
		for _, p := range line.Points {
			moved.Points = append(moved.Points, Point{T: p.T + int64(off/time.Second), V: p.V})
		}
		out = append(out, moved)
	}
	return out
}

func finite(samples []Sample) (float64, bool) {
	for _, s := range samples {
		if !math.IsNaN(s.Value) && !math.IsInf(s.Value, 0) {
			return s.Value, true
		}
	}
	return 0, false
}

// compareSelectors are the matchers each figure of a comparison is read with:
// the service page leaves health checks, long polls and probes out of its
// latency and error rate, the endpoint page reads its one operation as it is.
type compareSelectors struct {
	by       string
	requests []string
	errors   []string
	latency  []string
	// apdex is set on the service page only; sel is the selector it counts on.
	apdex *noiseSet
	sel   []string
}

type serviceExtras struct {
	compare *Compare
	heatmap *Heatmap
}

func (s *Service) serviceExtras(ctx context.Context, w Workspace, r Range, mode string, sel, latEx, errEx []string, noise *noiseSet) serviceExtras {
	var out serviceExtras
	var wg sync.WaitGroup
	wg.Add(2)
	go func() {
		defer wg.Done()
		out.compare = s.compareFor(ctx, w, r, mode, compareSelectors{by: "service_name", requests: sel,
			errors: withMatchers(sel, errEx), latency: withMatchers(sel, latEx), apdex: noise, sel: sel})
	}()
	go func() {
		defer wg.Done()
		out.heatmap = s.heatmapFor(ctx, w, r, withMatchers(sel, latEx))
	}()
	wg.Wait()
	return out
}

// compareFor reads the range again one offset earlier, without PromQL's
// offset: the query itself moves back, so the store that holds that time is
// the one asked, and the points are moved forward afterwards. A read that
// fails leaves its part empty. Nil when no comparison was asked.
func (s *Service) compareFor(ctx context.Context, w Workspace, r Range, mode string, sels compareSelectors) *Compare {
	off, label, ok := compareOffset(mode)
	if !ok {
		return nil
	}
	at := s.batchEnd(r)
	out := &Compare{Mode: mode, Offset: label, Requests: []NamedSeries{}, ErrorPct: []NamedSeries{}, Latency: []NamedSeries{}}
	var mu sync.Mutex
	var wg sync.WaitGroup
	run := func(f func()) {
		wg.Add(1)
		go func() { defer wg.Done(); f() }()
	}
	line := func(name string, expr string, factor float64, dest *[]NamedSeries) {
		run(func() {
			series, err := s.q.QueryRange(ctx, expr, at.Add(-r.Duration-off), at.Add(-off), r.Step)
			if err != nil {
				return
			}
			lines := named(series, "", factor)
			for i := range lines {
				lines[i].Name = name
			}
			mu.Lock()
			*dest = shiftSeries(lines, off)
			mu.Unlock()
		})
	}
	line("requests", requestRate(w, sels.by, r.Window, sels.requests...), 1, &out.Requests)
	line("error %", errorPercent(w, sels.by, r.Window, sels.errors...), 1, &out.ErrorPct)
	line("p95", latencyQuantile(w, 0.95, sels.by, r.Window, sels.latency...), 1000, &out.Latency)

	for _, side := range []struct {
		stats *CompareStats
		shift time.Duration
	}{{&out.Current, 0}, {&out.Previous, off}} {
		side := side
		run(func() {
			stats := s.rangeStats(ctx, w, r, at.Add(-side.shift), sels)
			mu.Lock()
			*side.stats = stats
			mu.Unlock()
		})
	}
	wg.Wait()
	return out
}

// rangeStats are the figures of the whole range ending at end.
func (s *Service) rangeStats(ctx context.Context, w Workspace, r Range, end time.Time, sels compareSelectors) CompareStats {
	total := func(extra ...string) string {
		return fmt.Sprintf("sum(%s)", callIncrease(callsMetric, apmSelector(w, extra...), "", r.Duration, ""))
	}
	var stats CompareStats
	var mu sync.Mutex
	var wg sync.WaitGroup
	read := func(expr string, set func(float64)) {
		wg.Add(1)
		go func() {
			defer wg.Done()
			samples, err := s.q.Query(ctx, expr, end)
			if err != nil {
				return
			}
			if v, ok := finite(samples); ok {
				mu.Lock()
				set(v)
				mu.Unlock()
			}
		}()
	}
	read(total(sels.requests...), func(v float64) { stats.RPS = number(v / r.Duration.Seconds()) })
	// The error share is two reads joined here; a missing error series is zero.
	wg.Add(1)
	go func() {
		defer wg.Done()
		e, errE := s.q.Query(ctx, total(append(append([]string{}, sels.errors...), errorSpans)...), end)
		a, errA := s.q.Query(ctx, total(sels.errors...), end)
		if errE != nil || errA != nil {
			return
		}
		failed, _ := finite(e)
		if all, ok := finite(a); ok && all > 0 {
			mu.Lock()
			stats.ErrorPct = number(100 * failed / all)
			mu.Unlock()
		}
	}()
	p95Increase, _ := spanIncrease(durationMetric, apmSelector(w, sels.latency...), "le", r.Duration)
	read(fmt.Sprintf("histogram_quantile(0.95, sum by (le) (%s))", p95Increase),
		func(v float64) { stats.P95Ms = number(v * 1000) })
	if sels.apdex != nil {
		wg.Add(1)
		go func() {
			defer wg.Done()
			value := func(le string) (float64, bool) {
				samples, err := s.q.Query(ctx, apdexExpr(w, sels.sel, r.Duration, "", le, false, sels.apdex), end)
				if err != nil {
					return 0, false
				}
				return finite(samples)
			}
			sat, okS := value(leValue(apdexSatisfiedMs))
			tol, okT := value(leValue(apdexToleratingMs))
			all, okA := value("")
			if !okS || !okT || !okA {
				return
			}
			if score, ok := apdexScore(sat, tol, all); ok {
				mu.Lock()
				stats.Apdex = number(math.Round(score*1000) / 1000)
				mu.Unlock()
			}
		}()
	}
	wg.Wait()
	return stats
}

// Heatmap is the latency histogram over time: for each step, how many
// requests fell in each duration bucket. Health checks, long polls and probes
// are left out, as everywhere in the service page's latency.
type Heatmap struct {
	// BucketsMs are the buckets' upper bounds in milliseconds, shortest first;
	// null is the open top bucket.
	BucketsMs []*float64     `json:"buckets_ms"`
	StepSecs  int64          `json:"step_s"`
	Points    []HeatmapPoint `json:"points"`
}

// HeatmapPoint is one step: Counts[i] requests took longer than bucket i-1
// and at most BucketsMs[i].
type HeatmapPoint struct {
	T      int64     `json:"t"`
	Counts []float64 `json:"counts"`
}

// heatmapFor reads the histogram's increase per step. A step is at least a
// minute and the window is the step itself, so a request is in one column.
func (s *Service) heatmapFor(ctx context.Context, w Workspace, r Range, latency []string) *Heatmap {
	step := r.Step
	if step < time.Minute {
		step = time.Minute
	}
	at := s.batchEnd(r)
	increase, _ := spanIncrease(durationMetric, apmSelector(w, latency...), "le", step)
	// A column of an hour or more is made of the hours' counts: per minute, a
	// week of them took 12 s.
	if sel, ok := rollupSelector(durationMetric, apmSelector(w, latency...)); ok && step >= time.Hour && step%time.Hour == 0 {
		increase = fmt.Sprintf("sum_over_time(%s%s[%s])", hoursRollup(sel, "le"), sel, promDuration(step))
	}
	expr := fmt.Sprintf("sum by (le) (%s)", increase)
	series, err := s.q.QueryRange(ctx, expr, at.Add(-r.Duration), at, step)
	if err != nil {
		return nil
	}
	return buildHeatmap(series, step)
}

// buildHeatmap turns Prometheus's cumulative buckets into one count per
// bucket per step. Buckets above the slowest request ever seen are dropped.
func buildHeatmap(series []Series, step time.Duration) *Heatmap {
	type bucket struct {
		le     float64
		points map[int64]float64
	}
	buckets := []bucket{}
	times := map[int64]bool{}
	for _, se := range series {
		le, err := strconv.ParseFloat(se.Labels["le"], 64)
		if err != nil || math.IsNaN(le) {
			continue
		}
		b := bucket{le: le, points: map[int64]float64{}}
		for _, p := range se.Points {
			if math.IsNaN(p.V) || math.IsInf(p.V, 0) {
				continue
			}
			b.points[p.T] = p.V
			times[p.T] = true
		}
		buckets = append(buckets, b)
	}
	if len(buckets) == 0 {
		return nil
	}
	sort.Slice(buckets, func(i, j int) bool { return buckets[i].le < buckets[j].le })
	stamps := make([]int64, 0, len(times))
	for t := range times {
		stamps = append(stamps, t)
	}
	sort.Slice(stamps, func(i, j int) bool { return stamps[i] < stamps[j] })
	out := &Heatmap{StepSecs: int64(step / time.Second), BucketsMs: make([]*float64, 0, len(buckets)), Points: make([]HeatmapPoint, 0, len(stamps))}
	used := 0
	for _, t := range stamps {
		counts := make([]float64, len(buckets))
		previous := 0.0
		for i, b := range buckets {
			cum := math.Max(b.points[t], previous)
			counts[i] = math.Round(math.Max(cum-previous, 0)*10) / 10
			previous = cum
			if counts[i] > 0 && i+1 > used {
				used = i + 1
			}
		}
		out.Points = append(out.Points, HeatmapPoint{T: t, Counts: counts})
	}
	if used == 0 {
		return nil
	}
	for _, b := range buckets[:used] {
		if math.IsInf(b.le, 1) {
			out.BucketsMs = append(out.BucketsMs, nil)
			continue
		}
		upper := b.le * 1000
		out.BucketsMs = append(out.BucketsMs, &upper)
	}
	for i := range out.Points {
		out.Points[i].Counts = out.Points[i].Counts[:used]
	}
	return out
}
