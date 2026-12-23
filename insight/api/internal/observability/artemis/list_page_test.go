package artemis

import (
	"context"
	"fmt"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

// busyTempo has one trace every second over the last two hours and answers a
// search with the window's oldest first, as Tempo does not order them.
type busyTempo struct {
	fakeLogsTraces
	now time.Time
}

func (b *busyTempo) TempoSearch(_ context.Context, _ string, start, end time.Time, limit int) ([]TraceSummary, error) {
	out := []TraceSummary{}
	for t := b.now.Add(-2 * time.Hour); t.Before(b.now) && len(out) < limit; t = t.Add(time.Second) {
		if !t.Before(start) && t.Before(end) {
			out = append(out, TraceSummary{TraceID: fmt.Sprintf("%032x", t.Unix()), Start: t, Spans: 3})
		}
	}
	return out, nil
}

// chattyTempo has a pool's lone query every second and a real request every
// ten, and answers with the lone ones first.
type chattyTempo struct {
	fakeLogsTraces
	now      time.Time
	noTopUp  bool
	searches atomic.Int32
}

func (c *chattyTempo) TempoSearch(_ context.Context, q string, start, end time.Time, limit int) ([]TraceSummary, error) {
	c.searches.Add(1)
	work := strings.Contains(q, workCondition+" }")
	if work && c.noTopUp {
		return nil, ErrUnavailable
	}
	out := []TraceSummary{}
	add := func(step time.Duration, id string, spans int, ms float64) {
		for t := c.now.Add(-time.Hour); t.Before(c.now) && len(out) < limit; t = t.Add(step) {
			if !t.Before(start) && t.Before(end) {
				out = append(out, TraceSummary{TraceID: fmt.Sprintf("%s%031x", id, t.Unix()), Start: t, Spans: spans, DurationMs: ms})
			}
		}
	}
	if !work {
		add(time.Second, "a", 1, 1)
	}
	add(10*time.Second, "b", 4, 40)
	return out, nil
}

func TestLoneSpansDoNotCrowdOutTheTracesThatDidWork(t *testing.T) {
	now := time.Date(2026, 12, 23, 8, 0, 0, 0, time.UTC)
	r, _ := ParseRange("1h")
	read := func(c *chattyTempo, f TraceFilter) (work int, got *Traces) {
		t.Helper()
		got, err := NewService(c).WithClock(func() time.Time { return now }).Traces(context.Background(), demo, r, f)
		if err != nil {
			t.Fatal(err)
		}
		for _, trace := range got.Traces {
			if !trace.loneSpan() {
				work++
			}
		}
		return work, got
	}
	// Every request of the hour is listed (18 in each of the 20 slices), beside the sample of lone spans.
	if work, got := read(&chattyTempo{now: now}, TraceFilter{}); work != 360 || !got.Sampled || len(got.Traces) != 360+spreadSlices*spreadPerSlice {
		t.Errorf("%d traces that did work of %d, %+v", work, len(got.Traces), got.TraceSample)
	}
	// Without the second read the slice is still listed, and is not a failed one.
	if _, got := read(&chattyTempo{now: now, noTopUp: true}, TraceFilter{}); len(got.Traces) != spreadSlices*spreadPerSlice || got.Failed != 0 {
		t.Errorf("%d traces, %+v", len(got.Traces), got.TraceSample)
	}
	// A search lists what it names, lone spans included: one read a slice.
	c := &chattyTempo{now: now}
	if read(c, TraceFilter{Query: "service:api"}); c.searches.Load() != spreadSlices {
		t.Errorf("%d searches", c.searches.Load())
	}
}

func TestTraceListSpreadsOverTheWholeRange(t *testing.T) {
	now := time.Date(2026, 12, 7, 15, 0, 0, 0, time.UTC)
	s := NewService(&busyTempo{now: now}).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	ctx := context.Background()

	first, err := s.Traces(ctx, demo, r, TraceFilter{})
	if err != nil {
		t.Fatal(err)
	}
	n := len(first.Traces)
	if n != spreadSlices*spreadPerSlice || !first.Sampled || !first.Finer || first.Slices != spreadSlices {
		t.Fatalf("first page: %d traces, %+v", n, first.TraceSample)
	}
	// Newest first, and reaching back to the range's first slice, not its last minutes only.
	if first.Traces[0].Start.Before(first.Traces[n-1].Start) {
		t.Fatal("not newest first")
	}
	if oldest := first.Traces[n-1].Start; oldest.After(now.Add(-time.Hour).Add(time.Hour/spreadSlices)) || oldest.Before(now.Add(-time.Hour)) {
		t.Fatalf("oldest listed %v: the list does not span the range", oldest)
	}

	denser, err := s.Traces(ctx, demo, r, TraceFilter{Round: maxSpreadRound + 5})
	if err != nil {
		t.Fatal(err)
	}
	if denser.Round != maxSpreadRound || denser.Finer || denser.Slices != spreadSlices<<maxSpreadRound || len(denser.Traces) < denser.Slices*spreadPerSlice*9/10 {
		t.Fatalf("densest page: %d traces, %+v", len(denser.Traces), denser.TraceSample)
	}

	// The flow map still reads only the newest maxTraces in full.
	flow, err := s.TraceFlow(ctx, demo, r, TraceFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if flow.Sampled > maxTraces {
		t.Fatalf("flow read %d traces", flow.Sampled)
	}
}

// quietTempo holds a handful of traces: every one is listed and nothing is sampled.
type quietTempo struct {
	fakeLogsTraces
	at []time.Time
}

func (q *quietTempo) TempoSearch(_ context.Context, _ string, start, end time.Time, limit int) ([]TraceSummary, error) {
	out := []TraceSummary{}
	for i, t := range q.at {
		if !t.Before(start) && t.Before(end) && len(out) < limit {
			out = append(out, TraceSummary{TraceID: fmt.Sprintf("%032x", i+1), Start: t})
		}
	}
	return out, nil
}

func TestAQuietRangeListsEveryTrace(t *testing.T) {
	now := time.Date(2026, 12, 7, 15, 0, 0, 0, time.UTC)
	q := &quietTempo{}
	for m := 1; m <= 50; m++ {
		q.at = append(q.at, now.Add(-time.Duration(m)*time.Minute))
	}
	s := NewService(q).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	got, err := s.Traces(context.Background(), demo, r, TraceFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Traces) != 50 || got.Sampled || got.Finer {
		t.Fatalf("%d traces, %+v", len(got.Traces), got.TraceSample)
	}
}

func TestPageBoundsIgnoreACursorOutsideTheRange(t *testing.T) {
	end := time.Date(2026, 12, 7, 15, 0, 0, 0, time.UTC)
	start := end.Add(-time.Hour)
	for name, c := range map[string]struct{ before, want time.Time }{
		"none":   {time.Time{}, end},
		"inside": {end.Add(-10 * time.Minute), end.Add(-10 * time.Minute)},
		"future": {end.Add(time.Minute), end},
		"before": {start.Add(-time.Minute), end},
	} {
		if _, got := pageBounds(start, end, c.before); !got.Equal(c.want) {
			t.Errorf("%s: end %v, want %v", name, got, c.want)
		}
	}
	if got := tempoEnd(end.Add(300 * time.Millisecond)); !got.Equal(end.Add(time.Second)) {
		t.Errorf("tempoEnd = %v", got)
	}
}

func TestLogPagesReadOlderLinesOnly(t *testing.T) {
	now := time.Date(2026, 12, 7, 15, 0, 0, 0, time.UTC)
	f := &fakeLogsTraces{}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	before := now.Add(-20 * time.Minute)
	if _, err := s.Logs(context.Background(), demo, r, LogFilter{Before: before}); err != nil {
		t.Fatal(err)
	}
	if len(f.windows) != 1 || !f.windows[0][1].Equal(before) || !f.windows[0][0].Equal(now.Add(-time.Hour)) {
		t.Fatalf("windows = %v", f.windows)
	}
}

// busyLoki holds more lines than the level chart reads, and refuses a query
// that reads them all as the store does.
type busyLoki struct {
	fakeLogsTraces
	lines float64
}

func (b *busyLoki) LokiVector(ctx context.Context, q string, at time.Time) ([]Sample, error) {
	b.fakeLogsTraces.LokiVector(ctx, q, at)
	return []Sample{{Labels: map[string]string{}, Value: b.lines}}, nil
}

func (b *busyLoki) LokiMatrix(ctx context.Context, q string, start, end time.Time, step time.Duration) ([]Series, error) {
	b.fakeLogsTraces.LokiMatrix(ctx, q, start, end, step)
	if strings.Contains(q, "} |") {
		return nil, fmt.Errorf("%w: status 429, undecodable body", ErrUnavailable)
	}
	return []Series{{Labels: map[string]string{}, Points: []Point{{T: end.Unix(), V: b.lines}}}}, nil
}

func TestABusyRangeChartsEveryLineWithoutReadingThem(t *testing.T) {
	now := time.Date(2026, 12, 7, 15, 0, 0, 0, time.UTC)
	r, _ := ParseRange("24h")
	ctx := context.Background()

	// Few lines: the levels are read; when the store still refuses that, every line is charted.
	few := &busyLoki{lines: 1000}
	got, err := NewService(few).WithClock(func() time.Time { return now }).Logs(ctx, demo, r, LogFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(strings.Join(few.logQL, "\n"), "sum by (detected_level)") || got.VolumeByLevel || len(got.Volume) != 1 {
		t.Fatalf("few lines: %+v %v", got.Volume, few.logQL)
	}

	b := &busyLoki{lines: 32e6}
	s := NewService(b).WithClock(func() time.Time { return now })
	got, err = s.Logs(ctx, demo, r, LogFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if got.VolumeByLevel || len(got.Volume) != 1 || got.Volume[0].Name != "total" || got.VolumeNote == "" {
		t.Fatalf("volume %+v by level %t note %q", got.Volume, got.VolumeByLevel, got.VolumeNote)
	}
	for _, q := range b.logQL {
		if strings.HasPrefix(q, "sum by (detected_level)") {
			t.Fatalf("charted levels of a busy range: %s", q)
		}
	}

	filtered, err := s.Logs(ctx, demo, r, LogFilter{Text: "timeout"})
	if err != nil {
		t.Fatal(err)
	}
	if len(filtered.Volume) != 0 || filtered.VolumeNote == "" {
		t.Fatalf("filtered volume %+v note %q", filtered.Volume, filtered.VolumeNote)
	}
}
