package artemis

import (
	"context"
	"math"
	"net/http"
	"os"
	"testing"
	"time"
)

// One histogram query gives what the two queries it replaced gave
// (ARTEMIS_LIVE_TEMPO_URL etc. set, as live_test.go).
func TestLiveHistogramGivesRatesAndMedians(t *testing.T) {
	if os.Getenv("ARTEMIS_LIVE_PROMETHEUS_URL") == "" || os.Getenv("ARTEMIS_LIVE_TEMPO_URL") == "" {
		t.Skip("no live hub")
	}
	c := &Client{base: liveRoute(t, os.Getenv("ARTEMIS_LIVE_PROMETHEUS_URL")) + "/prometheus", http: &http.Client{Timeout: 60 * time.Second}}
	s := NewService(c)
	q := `{ resource.k8s.cluster.name="demo-shop-dev" && resource.artemis.project="demo-shop-dev" && kind=server } >> { kind=client }`
	const groups = "resource.service.name, span.server.address"
	end := time.Now().Add(-20 * time.Minute).Truncate(time.Minute)
	start, step := end.Add(-30*time.Minute), time.Minute
	began := time.Now()
	wantRates, err := c.TempoMetrics(context.Background(), q+" | rate() by ("+groups+")", start, end, step)
	if err != nil {
		t.Fatal(err)
	}
	wantMedians, err := c.TempoMetrics(context.Background(), q+" | quantile_over_time(duration, .5) by ("+groups+")", start, end, step)
	if err != nil {
		t.Fatal(err)
	}
	two := time.Since(began)
	began = time.Now()
	rates, medians, err := s.ratesAndMedians(context.Background(), q, groups, start, end, step)
	if err != nil {
		t.Fatal(err)
	}
	t.Logf("two queries %.1fs, one %.1fs; %d rates, %d medians", two.Seconds(), time.Since(began).Seconds(), len(rates), len(medians))
	same := func(what string, got, want []Series) {
		index := func(list []Series) map[string]Series {
			out := map[string]Series{}
			for _, series := range list {
				labels := map[string]string{}
				for name, value := range series.Labels {
					if name != "p" {
						labels[name] = value
					}
				}
				out[labelsKey(labels)] = series
			}
			return out
		}
		g, w := index(got), index(want)
		if len(g) != len(w) {
			t.Errorf("%s: %d series, want %d", what, len(g), len(w))
		}
		points := 0
		for key, series := range w {
			at := map[int64]float64{}
			for _, p := range g[key].Points {
				at[p.T] = p.V
			}
			if len(at) != len(series.Points) {
				t.Errorf("%s %q: %d points, want %d", what, key, len(at), len(series.Points))
			}
			for _, p := range series.Points {
				points++
				if v, ok := at[p.T]; !ok || math.Abs(v-p.V) > 1e-9*math.Max(1, p.V) {
					t.Fatalf("%s %q at %d: %v, want %v", what, key, p.T, v, p.V)
				}
			}
		}
		t.Logf("%s: %d series, %d points", what, len(w), points)
	}
	same("rates", rates, wantRates)
	same("medians", medians, wantMedians)
}
