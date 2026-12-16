package artemis

import (
	"context"
	"errors"
	"strings"
	"sync"
	"testing"
	"time"
)

// countingLoki answers scorecard log counts and records how often each was asked.
type countingLoki struct {
	fakeLogsTraces
	countMu    sync.Mutex
	logs       int
	linked     int
	failLinked bool
	times      []time.Time
	hold       chan struct{}
}

func (f *countingLoki) LokiVector(_ context.Context, q string, at time.Time) ([]Sample, error) {
	if f.hold != nil {
		<-f.hold
	}
	f.countMu.Lock()
	defer f.countMu.Unlock()
	if !strings.Contains(q, "[6h]") {
		return nil, errors.New("not a 6h window: " + q)
	}
	f.times = append(f.times, at)
	if strings.Contains(q, "trace_id|traceid") {
		f.linked++
		if f.failLinked {
			return nil, errors.New("loki timeout")
		}
		return []Sample{{Labels: map[string]string{"service_name": "orders"}, Value: 3}}, nil
	}
	f.logs++
	return []Sample{{Labels: map[string]string{"service_name": "orders"}, Value: 9}}, nil
}

func (f *countingLoki) asked() (int, int) {
	f.countMu.Lock()
	defer f.countMu.Unlock()
	return f.logs, f.linked
}

func TestScorecardLogCountsAreReusedAndRefreshedInTheBackground(t *testing.T) {
	f := &countingLoki{}
	now := time.Date(2026, 11, 3, 3, 0, 0, 0, time.UTC)
	var clockMu sync.Mutex
	s := NewService(f).WithClock(func() time.Time { clockMu.Lock(); defer clockMu.Unlock(); return now })
	advance := func(d time.Duration) { clockMu.Lock(); now = now.Add(d); clockMu.Unlock() }

	logs, linked := s.scorecardLogs(context.Background(), demo)
	if logs["orders"] != 36 || linked["orders"] != 12 {
		t.Fatalf("four windows must be summed: logs = %v, linked = %v", logs, linked)
	}
	seen := map[time.Time]bool{}
	for _, at := range f.times {
		seen[at] = true
	}
	if len(seen) != 4 || !seen[now] || !seen[now.Add(-18*time.Hour)] {
		t.Fatalf("window ends = %v", f.times)
	}
	advance(10 * time.Minute)
	s.scorecardLogs(context.Background(), demo)
	if l, k := f.asked(); l != 4 || k != 4 {
		t.Fatalf("asked logs %d, linked %d within the ttl", l, k)
	}

	advance(10 * time.Minute)
	f.failLinked = true
	logs, linked = s.scorecardLogs(context.Background(), demo)
	if logs["orders"] != 36 || linked["orders"] != 12 {
		t.Fatal("stale counts must be served while refreshing")
	}
	deadline := time.Now().Add(2 * time.Second)
	for {
		if l, k := f.asked(); l == 8 && k == 8 {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("no background refresh")
		}
		time.Sleep(5 * time.Millisecond)
	}
	for s.refreshing(demo) {
		time.Sleep(5 * time.Millisecond)
	}
	if _, linked = s.scorecardLogs(context.Background(), demo); linked["orders"] != 12 {
		t.Fatal("a failed refresh must keep the last linked counts")
	}
}

func TestScorecardLogsDoNotHoldThePageOnASlowFirstCount(t *testing.T) {
	defer func(w time.Duration) { scorecardLogsWait = w }(scorecardLogsWait)
	scorecardLogsWait = 20 * time.Millisecond
	f := &countingLoki{hold: make(chan struct{})}
	s := NewService(f)
	if logs, linked := s.scorecardLogs(context.Background(), demo); logs != nil || linked != nil {
		t.Fatal("a slow first count must show unknown")
	}
	close(f.hold)
	for s.refreshing(demo) {
		time.Sleep(5 * time.Millisecond)
	}
	if logs, _ := s.scorecardLogs(context.Background(), demo); logs["orders"] != 36 {
		t.Fatalf("the background count must be kept, got %v", logs)
	}
}

func TestScorecardLinkedCheckUnknownWhenLokiFails(t *testing.T) {
	f := &countingLoki{failLinked: true}
	f.instant = []rule{{contains: "group by (service_name", samples: []Sample{{Labels: map[string]string{"service_name": "orders"}}}}}
	got, err := NewService(f).ScorecardsOf(context.Background(), demo, map[string]CatalogEntry{})
	if err != nil {
		t.Fatal(err)
	}
	for _, c := range got.Services[0].Checks {
		switch c.ID {
		case "logs":
			if c.Pass == nil || !*c.Pass {
				t.Fatalf("logs = %+v", c)
			}
		case "log_traces":
			if c.Pass != nil {
				t.Fatalf("an unanswered count must be unknown, got %+v", c)
			}
		}
	}
}

func (s *Service) refreshing(w Workspace) bool {
	s.logsMu.Lock()
	defer s.logsMu.Unlock()
	return s.logRefreshing[w.Key()]
}
