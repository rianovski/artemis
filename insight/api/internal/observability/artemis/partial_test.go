package artemis

import (
	"context"
	"errors"
	"fmt"
	"strings"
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

// slowParts holds every trace store read whose query contains one of held.
type slowParts struct {
	endpointFake
	held []string
	// longer lets the held reads of at most this long through.
	longer time.Duration
	fail   string
	gate   chan struct{}
	// longest is the longest join asked for.
	longest time.Duration
}

func (q *slowParts) wait(ctx context.Context, query string) error {
	if q.fail != "" && strings.Contains(query, q.fail) {
		return errors.New("refused")
	}
	for _, part := range q.held {
		if strings.Contains(query, part) {
			select {
			case <-q.gate:
			case <-ctx.Done():
				return ctx.Err()
			}
		}
	}
	return nil
}

func (q *slowParts) TempoMetrics(ctx context.Context, query string, from, to time.Time, step time.Duration) ([]Series, error) {
	if strings.Contains(query, ">>") {
		q.mu.Lock()
		q.longest = max(q.longest, to.Sub(from))
		q.mu.Unlock()
	}
	if q.longer == 0 || to.Sub(from) > q.longer {
		if err := q.wait(ctx, query); err != nil {
			return nil, err
		}
	}
	return q.endpointFake.TempoMetrics(ctx, query, from, to, step)
}

func newSlowParts() *slowParts {
	q := &slowParts{gate: make(chan struct{})}
	q.instant = []rule{{contains: "traces_span_metrics_calls_total", samples: []Sample{{Labels: map[string]string{"span_name": "GET /a"}, Value: 2}}}}
	return q
}

func TestAnEndpointPageComesBeforeItsCalls(t *testing.T) {
	shortPartials(t)
	q := newSlowParts()
	q.held = []string{">>"}
	s := NewService(q)
	r, _ := ParseRange("1h")
	ctx, note := WithStaleNote(WithPartial(context.Background()))
	part, err := s.EndpointWith(ctx, demo, "orders", "GET /a", r, "")
	if err != nil || !note.Pending() || part.RPS == nil || *part.RPS != 2 || len(part.Calls) != 0 || !hasString(part.Pending, endpointCallsPart) {
		t.Fatalf("part = %+v, pending %t, %v", part, note.Pending(), err)
	}
	close(q.gate)
	whole, err := s.EndpointWith(context.Background(), demo, "orders", "GET /a", r, "")
	if err != nil || len(whole.Calls) != 1 || len(whole.Pending) != 0 || len(whole.Unavailable) != 0 {
		t.Fatalf("whole = %+v, %v", whole, err)
	}
	if len(part.Calls) != 0 || !hasString(part.Pending, endpointCallsPart) {
		t.Fatal("a published part changed afterwards")
	}
}

// A day of calls takes the trace store ten seconds, its newest hour one.
func TestAnEndpointPageListsItsNewestCallsBeforeTheWholeRange(t *testing.T) {
	shortPartials(t)
	q := newSlowParts()
	q.held, q.longer = []string{">>"}, recentWindow
	s := NewService(q)
	r, _ := ParseRange("24h")
	var part *EndpointDetail
	for i := 0; i < 200; i++ {
		ctx, note := WithStaleNote(WithPartial(context.Background()))
		got, err := s.EndpointWith(ctx, demo, "orders", "GET /a", r, "")
		if err != nil || !note.Pending() || !hasString(got.Pending, endpointCallsPart) {
			t.Fatalf("part = %+v, pending %t, %v", got, note.Pending(), err)
		}
		if part = got; len(part.Calls) > 0 {
			break
		}
		time.Sleep(5 * time.Millisecond)
	}
	if len(part.Calls) != 1 || part.CallsFrom == nil || !part.CallsFrom.Equal(part.RecentFrom) || *part.Calls[0].CallsPerRequest != 2 {
		t.Fatalf("part = %+v", part)
	}
	close(q.gate)
	whole, err := s.EndpointWith(context.Background(), demo, "orders", "GET /a", r, "")
	if err != nil || len(whole.Calls) != 1 || whole.CallsFrom != nil || len(whole.Pending) != 0 {
		t.Fatalf("whole = %+v, %v", whole, err)
	}
}

// What the newest hour showed stays when the rest cannot be read, and a week
// asks for a day of calls.
func TestAnEndpointPageKeepsItsNewestCallsWhenTheRestFails(t *testing.T) {
	shortPartials(t)
	q := newSlowParts()
	q.fail, q.longer = ">>", recentWindow
	s := NewService(q)
	r, _ := ParseRange("7d")
	var got *EndpointDetail
	for i := 0; i < 200; i++ {
		var err error
		if got, err = s.EndpointWith(WithPartial(context.Background()), demo, "orders", "GET /a", r, ""); err != nil {
			t.Fatal(err)
		}
		if len(got.Pending) == 0 {
			break
		}
		time.Sleep(5 * time.Millisecond)
	}
	if len(got.Calls) != 1 || got.CallsFrom == nil || !hasString(got.Unavailable, endpointCallsPart) || !got.CallsCapped || len(got.Pending) != 0 {
		t.Fatalf("got = %+v", got)
	}
	q.mu.Lock()
	defer q.mu.Unlock()
	if q.longest != endpointCallsMax {
		t.Errorf("the longest join asked for covers %s", q.longest)
	}
}

func TestAnEndpointPageWithoutItsCallsSaysSoAndIsReadAgainSoon(t *testing.T) {
	q := newSlowParts()
	q.fail = ">>"
	now := time.Date(2026, 12, 23, 3, 0, 0, 0, time.UTC)
	s := NewService(q).WithClock(func() time.Time { return now })
	r, _ := ParseRange("24h")
	got, err := s.EndpointWith(context.Background(), demo, "orders", "GET /a", r, "")
	if err != nil || !hasString(got.Unavailable, endpointCallsPart) || hasString(got.Unavailable, endpointTracesPart) {
		t.Fatalf("got = %+v, %v", got, err)
	}
	q.fail = ""
	now = now.Add(traceFreshMin + time.Second)
	// The old answer is served once more while the new one is read.
	for i := 0; i < 200; i++ {
		if got, err = s.EndpointWith(context.Background(), demo, "orders", "GET /a", r, ""); err == nil && len(got.Calls) == 1 {
			return
		}
		time.Sleep(5 * time.Millisecond)
	}
	t.Fatalf("never read again: %+v, %v", got, err)
}

// heldQuerier answers the metrics queries that contain held once gate closes.
type heldQuerier struct {
	fakeLogsTraces
	held string
	gate chan struct{}
}

func (q *heldQuerier) Query(ctx context.Context, expr string, at time.Time) ([]Sample, error) {
	if strings.Contains(expr, q.held) {
		select {
		case <-q.gate:
		case <-ctx.Done():
			return nil, ctx.Err()
		}
	}
	return q.fakeQuerier.Query(ctx, expr, at)
}

func TestAServicePageShowsItsChartsBeforeItsEndpoints(t *testing.T) {
	shortPartials(t)
	q := &heldQuerier{held: "sum by (span_name) (rate(traces_span_metrics_calls_total", gate: make(chan struct{})}
	q.instant = []rule{
		{contains: "group by (service_name", samples: []Sample{svcSample("orders", 1)}},
		{contains: "sum by (span_name)", samples: []Sample{{Labels: map[string]string{"span_name": "GET /a"}, Value: 2}}},
	}
	q.ranges = []rule{{contains: "traces_span_metrics_calls_total", series: []Series{{Labels: map[string]string{"service_name": "orders"}, Points: []Point{{T: 1, V: 3}}}}}}
	s := NewService(&q.fakeQuerier)
	s.q = q
	s.lt = q
	r, _ := ParseRange("1h")
	ctx, note := WithStaleNote(WithPartial(context.Background()))
	part, err := s.ServiceDetailFor(ctx, demo, "orders", r, ServiceFilter{})
	if err != nil || !note.Pending() || len(part.Requests) != 1 || !hasString(part.Pending, servicePartEndpoints) || part.Endpoints == nil || len(part.Endpoints) != 0 {
		t.Fatalf("part = %+v, pending %t, %v", part, note.Pending(), err)
	}
	// A read made for another answer waits for all of it, even when that
	// answer may itself come in parts.
	nested := make(chan *ServiceDetail, 1)
	go func() {
		value, err := s.shared(WithPartial(context.Background()), "outer", r, func(ctx context.Context) (any, error) {
			return s.ServiceDetailFor(ctx, demo, "orders", r, ServiceFilter{})
		})
		if err != nil {
			t.Error(err)
		}
		inner, _ := value.(*ServiceDetail)
		nested <- inner
	}()
	select {
	case got := <-nested:
		t.Fatalf("a part was taken for the whole: %+v", got)
	case <-time.After(20 * partialWait):
	}
	close(q.gate)
	if got := <-nested; got == nil || len(got.Endpoints) != 1 || len(got.Pending) != 0 {
		t.Fatalf("nested = %+v", got)
	}
	if len(part.Endpoints) != 0 || !hasString(part.Pending, servicePartEndpoints) {
		t.Fatal("a published part changed afterwards")
	}
}
