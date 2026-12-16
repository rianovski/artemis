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

// gateQuerier holds every query until released and counts how many wait at once.
type gateQuerier struct {
	release       chan struct{}
	now, most     atomic.Int32
	labelsAnswers []string
}

func (g *gateQuerier) Query(ctx context.Context, _ string, _ time.Time) ([]Sample, error) {
	in := g.now.Add(1)
	defer g.now.Add(-1)
	for {
		most := g.most.Load()
		if in <= most || g.most.CompareAndSwap(most, in) {
			break
		}
	}
	select {
	case <-g.release:
	case <-ctx.Done():
		return nil, ctx.Err()
	}
	return nil, nil
}

func (g *gateQuerier) QueryRange(ctx context.Context, expr string, _, _ time.Time, _ time.Duration) ([]Series, error) {
	_, err := g.Query(ctx, expr, time.Time{})
	return nil, err
}

func (g *gateQuerier) LabelNames(context.Context, []string, time.Time, time.Time) ([]string, error) {
	return g.labelsAnswers, nil
}

func (g *gateQuerier) LabelValues(context.Context, string, []string, time.Time, time.Time) ([]string, error) {
	return g.labelsAnswers, nil
}

func waitFor(t *testing.T, what string, ok func() bool) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for !ok() {
		if time.Now().After(deadline) {
			t.Fatalf("timed out waiting for %s", what)
		}
		time.Sleep(2 * time.Millisecond)
	}
}

func TestBackgroundReadsShareAFewHubQueries(t *testing.T) {
	g := &gateQuerier{release: make(chan struct{})}
	s := NewService(g)
	var wg sync.WaitGroup
	for _, ctx := range []context.Context{WithPrewarm(context.Background()), withBackground(context.Background())} {
		for range 3 * backgroundQueries {
			wg.Add(1)
			go func() { defer wg.Done(); _, _ = s.q.Query(ctx, "up", time.Time{}) }()
		}
	}
	waitFor(t, "the background slots to fill", func() bool { return g.now.Load() == backgroundQueries })
	time.Sleep(20 * time.Millisecond)
	if most := g.most.Load(); most != backgroundQueries {
		t.Fatalf("%d background queries ran at once, want %d", most, backgroundQueries)
	}
	// A read someone waits for is not held behind them.
	asked := make(chan struct{})
	go func() {
		defer close(asked)
		_, _ = s.q.QueryRange(context.Background(), "up", time.Time{}, time.Time{}, time.Minute)
	}()
	waitFor(t, "a page's query to reach the hub", func() bool { return g.now.Load() == backgroundQueries+1 })
	close(g.release)
	wg.Wait()
	<-asked
}

func TestTheLimitKeepsLabelLookupsAndNoQuerier(t *testing.T) {
	g := &gateQuerier{release: make(chan struct{}), labelsAnswers: []string{"namespace"}}
	md, ok := NewService(g).q.(Metadata)
	if !ok {
		t.Fatal("the Metric Explorer lost its label lookups")
	}
	if names, err := md.LabelNames(context.Background(), nil, time.Time{}, time.Time{}); err != nil || len(names) != 1 {
		t.Fatalf("label names: %v %v", names, err)
	}
	if NewService(nil).q != nil {
		t.Fatal("a service without a querier got one")
	}
}

func limiterOf(q Querier) limitedQuerier {
	switch l := q.(type) {
	case limitedQuerier:
		return l
	case limitedMetadataQuerier:
		return l.limitedQuerier
	}
	return limitedQuerier{}
}

func TestLongQueriesShareAFewSlots(t *testing.T) {
	g := &gateQuerier{release: make(chan struct{})}
	s := NewService(g)
	now := time.Now()
	var wg sync.WaitGroup
	for i := range 3 * longQueries {
		wg.Add(1)
		go func() {
			defer wg.Done()
			if i%2 == 0 {
				_, _ = s.q.Query(context.Background(), "sum(increase(x[360h]))", now)
				return
			}
			_, _ = s.q.QueryRange(context.Background(), "sum(rate(x[6h]))", now.Add(-15*24*time.Hour), now, 3*time.Hour)
		}()
	}
	waitFor(t, "the long slots to fill", func() bool { return g.now.Load() == longQueries })
	time.Sleep(20 * time.Millisecond)
	if most := g.most.Load(); most != longQueries {
		t.Fatalf("%d long queries ran at once, want %d", most, longQueries)
	}
	// A week's page and an hour's are not held behind them.
	var short sync.WaitGroup
	short.Add(3)
	go func() { defer short.Done(); _, _ = s.q.Query(context.Background(), "sum(increase(x[168h]))", now) }()
	go func() {
		defer short.Done()
		_, _ = s.q.QueryRange(context.Background(), "sum(rate(x[2h]))", now.Add(-7*24*time.Hour), now, time.Hour)
	}()
	go func() { defer short.Done(); _, _ = s.q.Query(context.Background(), "sum(rate(x[5m]))", now) }()
	waitFor(t, "the shorter queries to reach the hub", func() bool { return g.now.Load() == longQueries+3 })
	// A background read that gives up while it waits gives its slot back.
	ctx, cancel := context.WithTimeout(withBackground(context.Background()), 20*time.Millisecond)
	defer cancel()
	if _, err := s.q.Query(ctx, "sum(increase(x[720h]))", now); err == nil {
		t.Fatal("a long background query ran past the limit")
	}
	if held := len(limiterOf(s.q).slots); held != 0 {
		t.Fatalf("%d background slots held after the read gave up", held)
	}
	close(g.release)
	wg.Wait()
	short.Wait()
}

// overloadedHub answers every query and trace search with err, counting them.
type overloadedHub struct {
	fakeLogsTraces
	err   error
	calls atomic.Int32
}

func (o *overloadedHub) Query(context.Context, string, time.Time) ([]Sample, error) {
	o.calls.Add(1)
	return nil, o.err
}

func (o *overloadedHub) QueryRange(context.Context, string, time.Time, time.Time, time.Duration) ([]Series, error) {
	o.calls.Add(1)
	return nil, o.err
}

func (o *overloadedHub) TempoSearch(context.Context, string, time.Time, time.Time, int) ([]TraceSummary, error) {
	o.calls.Add(1)
	return nil, o.err
}

func TestAnOverloadedHubPausesTheBackgroundReads(t *testing.T) {
	o := &overloadedHub{err: fmt.Errorf("%w: status 503 unavailable: metrics cluster unavailable: too many ingesters unavailable", ErrUnavailable)}
	s := NewService(o)
	limit, _ := limiterFor(s.q)
	clock := time.Date(2026, 12, 14, 3, 0, 0, 0, time.UTC)
	limit.hub.now = func() time.Time { return clock }
	now := time.Now()
	background := withBackground(context.Background())

	// A page's read that finds the hub overloaded pauses the background reads,
	// the trace reads of a prewarm included...
	if _, err := s.q.Query(context.Background(), "up", now); err == nil {
		t.Fatal("the overloaded hub answered")
	}
	if _, err := s.q.Query(background, "up", now); !errors.Is(err, errBackgroundPaused) {
		t.Fatalf("a background read during a pause: %v, want errBackgroundPaused", err)
	}
	if _, err := s.lt.TempoSearch(WithPrewarm(context.Background()), "{}", now.Add(-time.Hour), now, 20); !errors.Is(err, errBackgroundPaused) {
		t.Fatalf("a prewarm's trace read during a pause: %v, want errBackgroundPaused", err)
	}
	if got := o.calls.Load(); got != 1 {
		t.Fatalf("the hub got %d queries, want only the page's", got)
	}
	// ...never a read someone waits for, one that is not kept warm included.
	_, _ = s.q.QueryRange(context.Background(), "up", now.Add(-time.Hour), now, time.Minute)
	_, _ = s.lt.TempoSearch(withoutWarming(context.Background()), "{}", now.Add(-time.Hour), now, 20)
	if got := o.calls.Load(); got != 3 {
		t.Fatalf("the hub got %d queries, want 3: a page's reads are never paused", got)
	}
	// The pause ends backgroundPause after the last sign of overload.
	clock = clock.Add(backgroundPause + time.Second)
	if _, err := s.q.Query(background, "up", now); errors.Is(err, errBackgroundPaused) {
		t.Fatal("background reads still paused after the pause")
	}
	if got := o.calls.Load(); got != 4 {
		t.Fatalf("the hub got %d queries, want 4", got)
	}
}

func TestOnlySignsOfOverloadPause(t *testing.T) {
	for _, c := range []struct {
		err    error
		pauses bool
	}{
		{fmt.Errorf("%w: status 503 unavailable: metrics cluster unavailable: too many ingesters unavailable", ErrUnavailable), true},
		{fmt.Errorf("%w: status 422 execution: metrics capacity exhausted: query points", ErrUnavailable), true},
		{fmt.Errorf("%w: status 502", ErrUnavailable), true},
		{fmt.Errorf("%w: Post \"https://hub/query/prometheus/api/v1/query\": context deadline exceeded", ErrUnavailable), true},
		{context.DeadlineExceeded, true},
		{fmt.Errorf("%w: status 422 execution: range selector exceeds 30 days", ErrUnavailable), false},
		{fmt.Errorf("%w: status 400 bad_data: parse error", ErrUnavailable), false},
		{fmt.Errorf("%w: Post \"https://hub/query/prometheus/api/v1/query\": context canceled", ErrUnavailable), false},
		{context.Canceled, false},
		{errBackgroundPaused, false},
		{errors.New("log store busy"), false},
		{nil, false},
	} {
		if got := overloadSign(c.err) != ""; got != c.pauses {
			t.Errorf("%v: pauses %v, want %v", c.err, got, c.pauses)
		}
	}
}

// gateTraces holds every trace search until released and counts how many wait at once.
type gateTraces struct {
	fakeLogsTraces
	release   chan struct{}
	now, most atomic.Int32
}

func (g *gateTraces) TempoSearch(ctx context.Context, _ string, _, _ time.Time, _ int) ([]TraceSummary, error) {
	in := g.now.Add(1)
	defer g.now.Add(-1)
	for {
		most := g.most.Load()
		if in <= most || g.most.CompareAndSwap(most, in) {
			break
		}
	}
	select {
	case <-g.release:
	case <-ctx.Done():
		return nil, ctx.Err()
	}
	return nil, nil
}

func TestBackgroundTraceReadsShareTheBackgroundSlots(t *testing.T) {
	g := &gateTraces{release: make(chan struct{})}
	s := NewService(g)
	now := time.Now()
	var wg sync.WaitGroup
	for range 2 * backgroundQueries {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_, _ = s.lt.TempoSearch(withBackground(context.Background()), "{}", now.Add(-time.Hour), now, 20)
		}()
	}
	waitFor(t, "the background slots to fill", func() bool { return g.now.Load() == backgroundQueries })
	time.Sleep(20 * time.Millisecond)
	if most := g.most.Load(); most != backgroundQueries {
		t.Fatalf("%d background trace reads ran at once, want %d", most, backgroundQueries)
	}
	// A page's trace read is not held behind them.
	wg.Add(1)
	go func() {
		defer wg.Done()
		_, _ = s.lt.TempoSearch(context.Background(), "{}", now.Add(-time.Hour), now, 20)
	}()
	waitFor(t, "the page's trace read to reach the hub", func() bool { return g.now.Load() == backgroundQueries+1 })
	close(g.release)
	wg.Wait()
}

func TestAReadNotKeptWarmIsStillAPageRead(t *testing.T) {
	ctx := withoutWarming(context.Background())
	if keptWarm(ctx) {
		t.Fatal("a read marked withoutWarming keeps its key warm")
	}
	if isBackground(ctx) {
		t.Fatal("a read someone waits for is held as a background read")
	}
	if keptWarm(WithPrewarm(context.Background())) || keptWarm(withBackground(context.Background())) {
		t.Fatal("a background read keeps its key warm")
	}
	if !keptWarm(context.Background()) {
		t.Fatal("a page's read does not keep its key warm")
	}
}
