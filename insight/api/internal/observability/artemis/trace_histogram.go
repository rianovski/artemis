package artemis

import (
	"context"
	"math"
	"sort"
	"strconv"
	"time"
)

// bucketLabel is the upper bound of a histogram_over_time bucket, in seconds
// for durations.
const bucketLabel = "__bucket"

// ratesAndMedians is `rate() by (groups)` and `quantile_over_time(duration,
// .5) by (groups)` of the spans q takes, from one read of their histogram: the
// trace store joins the spans of a structural query for each metric asked of
// it, and that join is all the work (8 s over a day, 2026-12-23).
func (s *Service) ratesAndMedians(ctx context.Context, q, groups string, start, end time.Time, step time.Duration) (rates, medians []Series, err error) {
	buckets, err := s.lt.TempoMetrics(ctx, q+" | histogram_over_time(duration) by ("+groups+")", start, end, step)
	if err != nil {
		return nil, nil, err
	}
	rates, medians = ofHistogram(buckets, step)
	return rates, medians, nil
}

// ofHistogram gives each group's spans per second, a point for every step it
// has, and their median in seconds where it has spans.
func ofHistogram(buckets []Series, step time.Duration) (rates, medians []Series) {
	type group struct {
		labels map[string]string
		// Per step, how many spans each power of two nanoseconds holds.
		steps map[int64]map[int]float64
	}
	groups, order := map[string]*group{}, []string{}
	for _, series := range buckets {
		bound, err := strconv.ParseFloat(series.Labels[bucketLabel], 64)
		if err != nil || !(bound*1e9 >= 2) {
			continue
		}
		power := int(math.Round(math.Log2(bound*1e9))) - 1
		labels := make(map[string]string, len(series.Labels))
		for name, value := range series.Labels {
			if name != bucketLabel {
				labels[name] = value
			}
		}
		key := labelsKey(labels)
		g := groups[key]
		if g == nil {
			g = &group{labels: labels, steps: map[int64]map[int]float64{}}
			groups[key] = g
			order = append(order, key)
		}
		for _, p := range series.Points {
			if g.steps[p.T] == nil {
				g.steps[p.T] = map[int]float64{}
			}
			g.steps[p.T][power] += p.V
		}
	}
	for _, key := range order {
		g := groups[key]
		times := make([]int64, 0, len(g.steps))
		for t := range g.steps {
			times = append(times, t)
		}
		sort.Slice(times, func(i, j int) bool { return times[i] < times[j] })
		rate, median := Series{Labels: g.labels}, Series{Labels: g.labels}
		for _, t := range times {
			total := 0.0
			for _, count := range g.steps[t] {
				total += count
			}
			rate.Points = append(rate.Points, Point{T: t, V: total / step.Seconds()})
			if total > 0 {
				median.Points = append(median.Points, Point{T: t, V: histogramMedian(g.steps[t], total) / 1e9})
			}
		}
		rates = append(rates, rate)
		if len(median.Points) > 0 {
			medians = append(medians, median)
		}
	}
	return rates, medians
}

// histogramMedian is the median of total spans counted by power of two, as
// the trace store interpolates it (metrics.rs, quantile_values).
func histogramMedian(counts map[int]float64, total float64) float64 {
	powers := make([]int, 0, len(counts))
	for power, count := range counts {
		if count > 0 {
			powers = append(powers, power)
		}
	}
	sort.Ints(powers)
	rank, consumed := math.Max(1, math.Ceil(total/2)), 0.0
	for i, power := range powers {
		count := counts[power]
		if consumed+count < rank {
			consumed += count
			continue
		}
		if consumed+count == rank {
			return math.Exp2(float64(power + 1))
		}
		lower := power
		if i > 0 {
			lower = powers[i-1] + 1
		}
		return math.Exp2(float64(lower) + float64(power+1-lower)*(rank-consumed)/count)
	}
	return 0
}
