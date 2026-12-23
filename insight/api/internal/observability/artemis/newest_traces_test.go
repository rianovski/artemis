package artemis

import (
	"context"
	"errors"
	"fmt"
	"strings"
	"testing"
	"time"
)

// storeOrder answers a search as the hub's trace store does: the first
// matches from the start of the window, not the newest.
type storeOrder struct {
	fakeLogsTraces
	every time.Duration
	since time.Time
	until time.Time
	fail  time.Time
}

func (f *storeOrder) TempoSearch(_ context.Context, _ string, start, end time.Time, limit int) ([]TraceSummary, error) {
	if !f.fail.IsZero() && !f.fail.Before(start) && f.fail.Before(end) {
		return nil, ErrUnavailable
	}
	out := []TraceSummary{}
	for at := f.since; at.Before(f.until) && len(out) < limit; at = at.Add(f.every) {
		if !at.Before(start) && at.Before(end) {
			out = append(out, TraceSummary{TraceID: fmt.Sprintf("%032x", at.Unix()), Start: at})
		}
	}
	return out, nil
}

func TestTheNewestTracesOfADayAreNotFromADayAgo(t *testing.T) {
	end := time.Date(2026, 12, 23, 6, 0, 0, 0, time.UTC)
	start := end.Add(-24 * time.Hour)
	for name, c := range map[string]struct {
		every  time.Duration
		oldest time.Duration // how far back the last of the list may be
		want   int
	}{
		"busy":  {time.Second, time.Minute, 20},
		"slow":  {time.Minute, 25 * time.Minute, 20},
		"quiet": {2 * time.Hour, 24 * time.Hour, 12},
	} {
		s := NewService(&storeOrder{every: c.every, since: start, until: end})
		got, err := s.newestTraces(context.Background(), "{}", start, end, 20)
		if err != nil || len(got) != c.want {
			t.Fatalf("%s: %d traces, %v; want %d", name, len(got), err, c.want)
		}
		seen := map[string]bool{}
		for i, trace := range got {
			if i > 0 && trace.Start.After(got[i-1].Start) {
				t.Errorf("%s: trace %d is newer than the one before it", name, i)
			}
			if seen[trace.TraceID] {
				t.Errorf("%s: %s is listed twice", name, trace.TraceID)
			}
			seen[trace.TraceID] = true
		}
		if back := end.Sub(got[len(got)-1].Start); back > c.oldest {
			t.Errorf("%s: the list reaches back %s, want at most %s", name, back, c.oldest)
		}
	}
}

func TestNewestTracesFailOnlyWhenTheListLacksAPart(t *testing.T) {
	end := time.Date(2026, 12, 23, 6, 0, 0, 0, time.UTC)
	start := end.Add(-24 * time.Hour)
	s := NewService(&storeOrder{every: time.Second, since: start, until: end, fail: end.Add(-20 * time.Hour)})
	if got, err := s.newestTraces(context.Background(), "{}", start, end, 20); err != nil || len(got) != 20 {
		t.Errorf("an old part failed: %d traces, %v; the newest 20 do not need it", len(got), err)
	}
	s = NewService(&storeOrder{every: 2 * time.Hour, since: start, until: end, fail: end.Add(-time.Second)})
	if _, err := s.newestTraces(context.Background(), "{}", start, end, 20); !errors.Is(err, ErrUnavailable) {
		t.Errorf("the newest part failed: %v, want it said", err)
	}
}

func TestAnEndpointsDistributionCountsWhatItsPercentilesCount(t *testing.T) {
	withRollup(t)
	query := func(endpoint string) string {
		filter := []string{`service_name="shop"`, "span_name=" + quote(endpoint)}
		return bucketIncrease(durationMetric+apmSelector(demo, distributionOf(filter, endpoint)...), "le", 24*time.Hour)
	}
	if q := query("GET /api/orders"); !strings.Contains(q, durationRollup) || strings.Contains(q, "offset") {
		t.Errorf("read from %s, want the rollup", q)
	}
	if q := query("GET /api/v1/watch"); strings.Contains(q, durationRollup) {
		t.Errorf("read from %s, but the rollup leaves long polls out", q)
	}
}
