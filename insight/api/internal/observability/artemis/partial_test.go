package artemis

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

// slowTempo answers the newest window at once and holds the rest until let go.
type slowTempo struct {
	fakeLogsTraces
	now     time.Time
	gate    chan struct{}
	asked   atomic.Int32
	mu      sync.Mutex
	windows [][2]time.Time
	fail    func(start, end time.Time) bool
}

func (q *slowTempo) TempoSearch(ctx context.Context, _ string, start, end time.Time, _ int) ([]TraceSummary, error) {
	q.asked.Add(1)
	q.mu.Lock()
	q.windows = append(q.windows, [2]time.Time{start, end})
	q.mu.Unlock()
	if q.fail != nil && q.fail(start, end) {
		return nil, errors.New("refused")
	}
	if q.gate != nil && end.Before(q.now) {
		select {
		case <-q.gate:
		case <-ctx.Done():
			return nil, ctx.Err()
		}
	}
	return []TraceSummary{{TraceID: fmt.Sprintf("%032x", end.Unix()), Start: end.Add(-time.Second)}}, nil
}

func shortPartials(t *testing.T) {
	wait, idle := partialWait, abandonAfter
	partialWait = 20 * time.Millisecond
	t.Cleanup(func() { partialWait, abandonAfter = wait, idle })
}

func TestATraceListAnswersWithTheSlicesReadSoFar(t *testing.T) {
	shortPartials(t)
	now := time.Date(2026, 12, 22, 15, 0, 0, 0, time.UTC)
	q := &slowTempo{now: now, gate: make(chan struct{})}
	s := NewService(q).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")

	ctx, note := WithStaleNote(WithPartial(context.Background()))
	part, err := s.Traces(ctx, demo, r, TraceFilter{Service: "api"})
	if err != nil || !note.Pending() || len(part.Traces) != 1 {
		t.Fatalf("part = %+v, pending %t, %v", part, note.Pending(), err)
	}
	close(q.gate)
	// A caller that takes no parts gets the whole list, from the same read.
	whole, err := s.Traces(context.Background(), demo, r, TraceFilter{Service: "api"})
	if err != nil || len(whole.Traces) != spreadSlices || int(q.asked.Load()) != spreadSlices {
		t.Fatalf("%d traces from %d searches, %v", len(whole.Traces), q.asked.Load(), err)
	}
	if len(part.Traces) != 1 {
		t.Fatal("a published part changed afterwards")
	}
}

func TestAnAbandonedSearchStops(t *testing.T) {
	shortPartials(t)
	abandonAfter = 0
	now := time.Date(2026, 12, 22, 15, 0, 0, 0, time.UTC)
	q := &slowTempo{now: now, gate: make(chan struct{})}
	s := NewService(q).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	if _, err := s.Traces(WithPartial(context.Background()), demo, r, TraceFilter{Service: "api"}); err != nil {
		t.Fatal(err)
	}
	time.Sleep(5 * time.Millisecond)
	close(q.gate)
	for i := 0; ; i++ {
		s.mu.Lock()
		running := len(s.inflight)
		s.mu.Unlock()
		if running == 0 {
			break
		}
		if i > 200 {
			t.Fatal("the read never ended")
		}
		time.Sleep(5 * time.Millisecond)
	}
	if n := int(q.asked.Load()); n >= spreadSlices {
		t.Fatalf("%d searches sent for a page nobody waits for", n)
	}
}

func TestAFailedSliceLeavesTheRest(t *testing.T) {
	now := time.Date(2026, 12, 22, 15, 0, 0, 0, time.UTC)
	q := &slowTempo{now: now, fail: func(_, end time.Time) bool { return end.Equal(now) }}
	s := NewService(q).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	got, err := s.Traces(context.Background(), demo, r, TraceFilter{})
	if err != nil || got.Failed != 1 || len(got.Traces) != spreadSlices-1 {
		t.Fatalf("%+v %v", got, err)
	}
	q.fail = func(time.Time, time.Time) bool { return true }
	if _, err := s.Traces(context.Background(), demo, r, TraceFilter{Service: "api"}); err == nil {
		t.Fatal("no slice could be read, yet no error")
	}
}

func TestPastSlicesKeepTheirBounds(t *testing.T) {
	end := time.Date(2026, 12, 22, 15, 1, 7, 0, time.UTC)
	for _, span := range []time.Duration{7 * time.Second, 15 * time.Minute, time.Hour, 24 * time.Hour, 7 * 24 * time.Hour, 95*time.Minute + 11*time.Second} {
		a, b := spreadWindows(end.Add(-span), end, spreadSlices), spreadWindows(end.Add(40*time.Second-span), end.Add(40*time.Second), spreadSlices)
		// No gap, newest first, all of the range.
		if !a[0].to.Equal(end) || !a[len(a)-1].from.Equal(end.Add(-span)) || len(a) > spreadSlices+3 {
			t.Fatalf("%v: %d windows %v", span, len(a), a)
		}
		for i := 1; i < len(a); i++ {
			if !a[i].to.Equal(a[i-1].from) || !a[i].from.Before(a[i].to) {
				t.Fatalf("%v: window %d %v after %v", span, i, a[i], a[i-1])
			}
		}
		if span < time.Hour {
			continue
		}
		same := 0
		for _, x := range a {
			for _, y := range b {
				if x == y {
					same++
				}
			}
		}
		if same < spreadSlices-3 {
			t.Errorf("%v: only %d windows are the same 40 s later", span, same)
		}
	}
	if w := spreadWindows(end.Add(-24*time.Hour), end, spreadSlices); w[0].to.Sub(w[0].from) != newestFirst {
		t.Errorf("a long range starts with %v", w[0])
	}
}

// slowLogs holds every log read.
type slowLogs struct {
	fakeLogsTraces
	gate chan struct{}
}

func (l *slowLogs) LokiStreams(ctx context.Context, q string, start, end time.Time, limit int) ([]LogStream, error) {
	select {
	case <-l.gate:
	case <-ctx.Done():
	}
	return nil, ctx.Err()
}

func TestATraceShowsItsSpansBeforeItsLogs(t *testing.T) {
	shortPartials(t)
	l := &slowLogs{gate: make(chan struct{})}
	l.trace = traceFixture()
	s := NewService(l)
	const id = "690026b34062494fe48abff07cd4caed"
	ctx, note := WithStaleNote(WithPartial(context.Background()))
	part, err := s.TraceDetail(ctx, demo, id)
	if err != nil || !note.Pending() || !part.LogsPending || len(part.Spans) == 0 {
		t.Fatalf("%+v pending %t %v", part, note.Pending(), err)
	}
	close(l.gate)
	whole, err := s.TraceDetail(context.Background(), demo, id)
	if err != nil || whole.LogsPending || len(whole.Spans) != len(part.Spans) {
		t.Fatalf("%+v %v", whole, err)
	}
}
