package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

// webLoki answers the web monitors' queries: 100 sessions of shop, 5 of a
// quiet app, and two frontends behind one key.
type webLoki struct{ fakeLogsTraces }

func (f *webLoki) LokiVector(_ context.Context, q string, _ time.Time) ([]Sample, error) {
	of := func(app, component string, v float64) Sample {
		return Sample{Labels: map[string]string{"service_name": app, "app_component": component}, Value: v}
	}
	switch {
	case strings.Contains(q, "quantile_over_time"):
		return []Sample{of("shop", "", 3100), of("quiet", "", 9000), of("web", "promo", 1200)}, nil
	case strings.Contains(q, `lcp!=""`):
		return []Sample{of("shop", "", 80), of("quiet", "", 3), of("web", "promo", 40)}, nil
	case strings.Contains(q, `kind="exception"`):
		return []Sample{of("shop", "", 12), of("quiet", "", 5)}, nil
	}
	return []Sample{of("shop", "", 100), of("quiet", "", 5), of("web", "promo", 40)}, nil
}

func TestWebMonitors(t *testing.T) {
	s := NewService(&webLoki{})
	w := Workspace{Cluster: "c", Project: "p"}
	read := func(template, service string) map[string]float64 {
		t.Helper()
		got, err := s.EvaluateMonitor(context.Background(), w, Monitor{Template: template, Service: service})
		if err != nil {
			t.Fatal(err)
		}
		out := map[string]float64{}
		for _, r := range got {
			out[r.Group] = r.Value
		}
		return out
	}
	// The quiet app has too few sessions to judge; an app without errors reads 0.
	if got := read("web_error_sessions", ""); len(got) != 2 || got["shop"] != 12 || got["promo"] != 0 {
		t.Errorf("errors = %v", got)
	}
	if got := read("web_error_sessions", "promo"); len(got) != 1 {
		t.Errorf("one app = %v", got)
	}
	if got := read("web_lcp", ""); len(got) != 2 || got["shop"] != 3100 || got["promo"] != 1200 {
		t.Errorf("lcp = %v", got)
	}
}
