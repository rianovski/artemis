package artemis

import (
	"context"
	"testing"
	"time"
)

// heldTempo answers TraceQL metrics only once released.
type heldTempo struct {
	fakeLogsTraces
	release chan struct{}
}

func (h *heldTempo) TempoMetrics(ctx context.Context, q string, start, end time.Time, step time.Duration) ([]Series, error) {
	select {
	case <-h.release:
	case <-ctx.Done():
		return nil, ctx.Err()
	}
	return h.fakeLogsTraces.TempoMetrics(ctx, q, start, end, step)
}

// A busy trace store does not hold the service page: the page says what is
// still read, is kept only shortly, and is whole once the read is done.
func TestServiceDetailDoesNotWaitForTheTraceStore(t *testing.T) {
	f := &heldTempo{release: make(chan struct{})}
	f.instant = []rule{{contains: "group by (service_name", samples: []Sample{svcSample("orders", 1)}}}
	s := NewService(&f.fakeQuerier)
	s.lt = f
	r, _ := ParseRange("1h")
	began := time.Now()
	first, err := s.ServiceDetailFor(context.Background(), demo, "orders", r, ServiceFilter{})
	if err != nil || first == nil {
		t.Fatalf("first = %+v, %v", first, err)
	}
	if took := time.Since(began); took > noiseTraceWait+2*time.Second {
		t.Fatalf("the page waited %s", took)
	}
	s.mu.Lock()
	entry := s.cache["service|"+demo.Key()+"|orders|1h|||"]
	s.mu.Unlock()
	if !entry.holes || entry.fresh() > traceFreshMin {
		t.Fatalf("a page without its noise is kept as whole for %s", entry.fresh())
	}

	close(f.release)
	for i := 0; ; i++ {
		s.mu.Lock()
		_, noise := s.cache["noise-traces|"+demo.Key()+"|orders|false|1h"]
		_, peers := s.cache["peer-spans|"+demo.Key()]
		s.mu.Unlock()
		if noise && peers {
			break
		}
		if i > 200 {
			t.Fatal("the trace read never finished")
		}
		time.Sleep(10 * time.Millisecond)
	}
	if _, err := s.ServiceDetailFor(context.Background(), demo, "orders", r, ServiceFilter{Env: "prod"}); err != nil {
		t.Fatal(err)
	}
	s.mu.Lock()
	entry = s.cache["service|"+demo.Key()+"|orders|1h|prod||"]
	s.mu.Unlock()
	if entry.value == nil || entry.holes {
		t.Fatalf("after the read: kept %v, holes %v", entry.value != nil, entry.holes)
	}
}

// The last answer is used while it is read again; past staleFor it is waited for.
func TestSharedWithinUsesTheLastAnswer(t *testing.T) {
	s := NewService(&fakeQuerier{})
	reads := make(chan struct{}, 4)
	slow := func(context.Context) (any, error) {
		reads <- struct{}{}
		time.Sleep(200 * time.Millisecond)
		return "new", nil
	}
	s.mu.Lock()
	s.store("k", cacheEntry{at: s.now().Add(-10 * time.Minute), value: "old", ttl: time.Minute, keep: time.Hour})
	s.mu.Unlock()
	if v, ok := s.sharedWithin(context.Background(), "k", time.Minute, time.Hour, time.Millisecond, slow); !ok || v != "old" {
		t.Fatalf("stale = %v, %v", v, ok)
	}
	<-reads
	if v, ok := s.sharedWithin(context.Background(), "none", time.Minute, time.Hour, time.Millisecond, slow); ok {
		t.Fatalf("answered %v before the read was done", v)
	}
	if v, ok := s.sharedWithin(context.Background(), "none", time.Minute, time.Hour, 5*time.Second, slow); !ok || v != "new" {
		t.Fatalf("waited = %v, %v", v, ok)
	}
}
