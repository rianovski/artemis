package artemis

import (
	"context"
	"fmt"
	"strings"
	"testing"
	"time"
)

// breakdownFixture is one request of orders' "server root" (1000 ms) that runs
// the same statement six times on its thread (an N+1) and calls inventory over
// a connection the agent keyed.
func breakdownFixture() *stitchTempo {
	f := &stitchTempo{}
	threadRoot(f)
	for i := 0; i < 6; i++ {
		f.add(spec{trace: trace(i + 1), id: fmt.Sprintf("q%d", i), service: "orders", pod: "orders-1", kind: "client", name: "SELECT items", startMs: int64(10 + 50*i), endMs: int64(50 + 50*i),
			attrs: map[string]string{"thread.id": "7", "db.system.name": "postgresql", "server.address": "10.0.0.9", "server.port": "5432"}})
	}
	f.add(spec{trace: trace(20), id: "call", service: "orders", pod: "orders-1", kind: "client", startMs: 400, endMs: 900,
		attrs: map[string]string{"thread.id": "7", "artemis.conn.key": "00000000000000aa", "server.address": "10.0.0.7", "server.port": "8080"}})
	f.add(spec{trace: trace(21), id: "inv", service: "inventory", pod: "inventory-1", kind: "server", startMs: 420, endMs: 880,
		attrs: map[string]string{"artemis.conn.key": "00000000000000aa"}})
	return f
}

func TestEndpointBreakdownAddsUpJoinedCalls(t *testing.T) {
	got, err := NewService(breakdownFixture()).EndpointBreakdownOf(context.Background(), demo, "orders", "server root", Live)
	if err != nil {
		t.Fatal(err)
	}
	if got.Joined != 1 || got.Sampled < 1 {
		t.Fatalf("sampled %d joined %d", got.Sampled, got.Joined)
	}
	if len(got.Calls) != 2 {
		t.Fatalf("calls = %+v", got.Calls)
	}
	inv := got.Calls[0]
	if inv.Kind != "service" || inv.System != "inventory" || inv.Name != "server inv" || inv.TimePerRequestMs != 500 || inv.SharePct != 50 {
		t.Errorf("joined callee = %+v", inv)
	}
	db := got.Calls[1]
	if db.Kind != "database" || db.System != "postgresql" || db.CallsPerRequest != 6 || db.MedianMs != 40 || db.MaxPerRequest != 6 {
		t.Errorf("database call = %+v", db)
	}
	// 6 × 40 ms and 500 ms of calls, no overlap: 260 ms in orders itself.
	if got.SelfMs == nil || *got.SelfMs != 260 {
		t.Errorf("self = %v", got.SelfMs)
	}
	if len(got.Repeated) != 1 || got.Repeated[0].MaxCalls != 6 || got.Repeated[0].MaxTotalMs != 240 || got.Repeated[0].Example != rootTrace {
		t.Errorf("repeated = %+v", got.Repeated)
	}
	for _, c := range got.Calls {
		if c.System == "10.0.0.9" || c.System == "10.0.0.7" {
			t.Errorf("an address left core-api: %+v", c)
		}
	}
}

// The page shows no log lines, and reading them held it for up to 4 s a trace.
func TestEndpointBreakdownReadsNoLogs(t *testing.T) {
	f := breakdownFixture()
	if got, err := NewService(f).EndpointBreakdownOf(context.Background(), demo, "orders", "server root", Live); err != nil || got.Joined != 1 {
		t.Fatalf("%+v, %v", got, err)
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	if len(f.logQL) != 0 {
		t.Errorf("asked the log store: %q", f.logQL)
	}
}

func TestEndpointBreakdownWithNothingJoined(t *testing.T) {
	f := &stitchTempo{}
	threadRoot(f)
	got, err := NewService(f).EndpointBreakdownOf(context.Background(), demo, "orders", "server root", Live)
	if err != nil {
		t.Fatal(err)
	}
	if got.Sampled != 1 || got.Joined != 0 || len(got.Calls) != 0 || got.RequestMs != nil {
		t.Fatalf("got %+v", got)
	}
}

func TestSelfTimeMergesOverlappingCalls(t *testing.T) {
	calls := []sampleCall{{start: 0, end: 100}, {start: 50, end: 150}, {start: 300, end: 1200}}
	if got := selfTime(calls, 1000); got != 1000-150-700 {
		t.Fatalf("self = %v", got)
	}
}

func TestBreakdownSamplesSlowestThenNewest(t *testing.T) {
	list := []TraceSummary{}
	for i := 0; i < 30; i++ {
		list = append(list, TraceSummary{TraceID: fmt.Sprintf("%032x", i+1), DurationMs: float64(i)})
	}
	ids := breakdownSampleIDs(list, 4)
	if len(ids) != 4 || ids[0] != fmt.Sprintf("%032x", 30) || ids[1] != fmt.Sprintf("%032x", 29) {
		t.Fatalf("ids = %v", ids)
	}
}

// lateRequest is breakdownFixture with eight sample requests, the last of
// which the trace store gives once gate closes.
type lateRequest struct {
	*stitchTempo
	gate chan struct{}
}

func (f *lateRequest) TempoSearch(ctx context.Context, q string, from, to time.Time, limit int) ([]TraceSummary, error) {
	if !strings.Contains(q, `name="server root"`) {
		return f.stitchTempo.TempoSearch(ctx, q, from, to, limit)
	}
	found := []TraceSummary{{TraceID: rootTrace, DurationMs: 1000}}
	for i := 1; i < 8; i++ {
		found = append(found, TraceSummary{TraceID: trace(100 + i), DurationMs: float64(100 - i)})
	}
	return found, nil
}

func (f *lateRequest) TempoTrace(ctx context.Context, id string, when TraceTime) (*OTLPTrace, error) {
	if id == trace(107) {
		select {
		case <-f.gate:
		case <-ctx.Done():
			return nil, ctx.Err()
		}
	}
	return f.stitchTempo.TempoTrace(ctx, id, when)
}

func TestEndpointBreakdownShowsItsFirstRequestsBeforeTheRest(t *testing.T) {
	shortPartials(t)
	f := &lateRequest{stitchTempo: breakdownFixture(), gate: make(chan struct{})}
	s := NewService(f)
	ctx, note := WithStaleNote(WithPartial(context.Background()))
	part, err := s.EndpointBreakdownOf(ctx, demo, "orders", "server root", Live)
	if err != nil || !note.Pending() || !part.Pending || part.Sampled != breakdownProbe || part.Joined != 1 || len(part.Calls) != 2 {
		t.Fatalf("part = %+v, pending %t, %v", part, note.Pending(), err)
	}
	// What a service page adds up is whole breakdowns only.
	if s.cachedBreakdown(breakdownKey(demo, "orders", "server root", s.endOf(Live))) != nil {
		t.Error("a part was kept as the breakdown")
	}
	close(f.gate)
	whole, err := s.EndpointBreakdownOf(context.Background(), demo, "orders", "server root", Live)
	if err != nil || whole.Pending || whole.Sampled != 8 || whole.Joined != 1 || len(whole.Calls) != 2 {
		t.Fatalf("whole = %+v, %v", whole, err)
	}
	if !part.Pending || part.Sampled != breakdownProbe {
		t.Error("a published part changed afterwards")
	}
}
