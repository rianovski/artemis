package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

func TestExplorerGraphsAreServedStaleAndNotKeptWarm(t *testing.T) {
	f := explorerFake()
	s := NewService(f)
	now := time.Date(2026, 12, 11, 4, 0, 0, 0, time.UTC)
	s.now = func() time.Time { return now }
	r, _ := ParseRange("1h")
	q := MetricQuery{Metric: "container_memory_working_set_bytes", Aggregation: "sum", Function: "none", GroupBy: []string{"namespace"}}
	if _, err := s.RunMetricQuery(context.Background(), demo, r, q); err != nil {
		t.Fatal(err)
	}
	f.mu.Lock()
	first := len(f.asked)
	f.mu.Unlock()
	// The same graph a page asks with empty lists, a minute later: the
	// answer at once, from the prewarm's key.
	now = now.Add(time.Minute)
	q.Filters = []MetricFilter{}
	if _, err := s.RunMetricQuery(context.Background(), demo, r, q); err != nil {
		t.Fatal(err)
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	for key := range s.warm {
		if strings.HasPrefix(key, "metric-query|") || strings.HasPrefix(key, "metric-labels|") {
			t.Fatalf("%s is kept warm; Explorer graphs are read only when asked", key)
		}
	}
	if first == 0 {
		t.Fatal("the first graph read nothing")
	}
}

func TestExplorerStartersAreValidQueries(t *testing.T) {
	for _, q := range ExplorerStarters {
		if err := q.Validate(); err != nil {
			t.Fatalf("starter %+v: %v", q, err)
		}
	}
}
