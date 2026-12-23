package artemis

import (
	"math"
	"testing"
	"time"
)

// The counts are the buckets' sum and the median is what the trace store
// interpolates from them (artemis-traces metrics.rs, quantile_values).
func TestOfHistogramGivesRatesAndMedians(t *testing.T) {
	bucket := func(name string, bound string, values ...float64) Series {
		points := []Point{}
		for i, v := range values {
			points = append(points, Point{T: int64(60 * (i + 1)), V: v})
		}
		return Series{Labels: map[string]string{"name": name, bucketLabel: bound}, Points: points}
	}
	// 2^20 ns, 2^21 ns and 2^24 ns.
	rates, medians := ofHistogram([]Series{
		bucket("a", "0.001048576", 3, 0, 1), bucket("a", "0.002097152", 0, 0, 1), bucket("a", "0.016777216", 1, 0, 4),
		bucket("b", "0.001048576", 0, 0, 0), {Labels: map[string]string{"name": "c", bucketLabel: "nil"}},
	}, time.Minute)
	if len(rates) != 2 || rates[0].Labels["name"] != "a" || rates[0].Labels[bucketLabel] != "" || len(rates[1].Points) != 3 {
		t.Fatalf("rates = %+v", rates)
	}
	for i, want := range []float64{4.0 / 60, 0, 6.0 / 60} {
		if got := rates[0].Points[i]; got.T != int64(60*(i+1)) || math.Abs(got.V-want) > 1e-12 {
			t.Errorf("rate %d = %+v, want %v", i, got, want)
		}
	}
	// A step or a group without spans has no median.
	if len(medians) != 1 || len(medians[0].Points) != 2 {
		t.Fatalf("medians = %+v", medians)
	}
	// Rank 2 of the 3 in the first bucket; rank 3 is the first of the 4
	// after two buckets of one, in the powers from 21 to 24.
	for i, want := range []float64{math.Exp2(19+2.0/3) / 1e9, math.Exp2(21+3.0/4) / 1e9} {
		if got := medians[0].Points[i].V; math.Abs(got-want) > 1e-12 {
			t.Errorf("median %d = %v, want %v", i, got, want)
		}
	}
}
