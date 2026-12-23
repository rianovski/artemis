package artemis

import (
	"context"
	"sync"
	"testing"
	"time"
)

// timedTempo notes the time each trace was asked for at.
type timedTempo struct {
	fakeLogsTraces
	mu    sync.Mutex
	asked map[string][]TraceTime
}

func (f *timedTempo) TempoTrace(_ context.Context, id string, when TraceTime) (*OTLPTrace, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.asked == nil {
		f.asked = map[string][]TraceTime{}
	}
	f.asked[id] = append(f.asked[id], when)
	return nil, ErrNotFound
}

func TestTheFlowMapReadsEachTraceAtItsTimeOnce(t *testing.T) {
	start := time.Now().Add(-10 * time.Minute).UTC()
	f := &timedTempo{}
	f.traces = []TraceSummary{{TraceID: "0af7651916cd43dd8448eb211c80319c", Start: start, DurationMs: 1500}}
	r, _ := ParseRange("1h")
	if _, err := NewService(f).TraceFlow(context.Background(), demo, r, TraceFilter{}); err != nil {
		t.Fatal(err)
	}
	asked := f.asked["0af7651916cd43dd8448eb211c80319c"]
	if len(asked) != 1 {
		t.Fatalf("asked %d times: a trace that is gone is not asked for again", len(asked))
	}
	if !asked[0].From.Equal(start) || !asked[0].To.Equal(start.Add(1500*time.Millisecond)) {
		t.Errorf("asked for %v, want the trace's own time", asked[0])
	}
}

func TestTraceTimeQuery(t *testing.T) {
	at := time.Unix(1_700_000_000, 500).UTC()
	for _, c := range []struct {
		when TraceTime
		want string
	}{
		{TraceTime{}, ""},
		{TraceTime{From: at, To: at.Add(-time.Second)}, ""},
		{TraceTime{From: at, To: at.Add(2 * time.Second)}, "?end=1700000003&start=1700000000"},
	} {
		if got := c.when.query(); got != c.want {
			t.Errorf("%v: %q, want %q", c.when, got, c.want)
		}
	}
	if got := (TraceSummary{DurationMs: 5}).when(); got != (TraceTime{}) {
		t.Errorf("a trace without a start is read without a time, got %v", got)
	}
}
