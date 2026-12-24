package artemis

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"
)

// busyLogs writes a heartbeat every second and, over the last quarter of the
// range, nine errors with each.
type busyLogs struct {
	fakeLogsTraces
	end      time.Time
	noCounts bool
}

func (f *busyLogs) at(t time.Time) int {
	if t.After(f.end.Add(-15 * time.Minute)) {
		return 10
	}
	return 1
}

func (f *busyLogs) LokiStreams(_ context.Context, _ string, start, end time.Time, limit int) ([]LogStream, error) {
	var lines []LogEntry
	for t := end.Add(-time.Second); !t.Before(start) && len(lines) < limit; t = t.Add(-time.Second) {
		for i := range f.at(t) {
			line := "charge 81 failed"
			if i == 0 {
				line = "heartbeat 7"
			}
			lines = append(lines, LogEntry{Time: t, Line: line})
		}
	}
	return []LogStream{{Labels: map[string]string{"service_name": "payments"}, Lines: lines[:min(len(lines), limit)]}}, nil
}

func (f *busyLogs) LokiVector(_ context.Context, q string, at time.Time) ([]Sample, error) {
	if f.noCounts {
		return nil, errors.New("status 429")
	}
	if !strings.HasPrefix(q, "sum(count_over_time(") || !strings.HasSuffix(q, " [150s]))") {
		return nil, errors.New("unexpected " + q)
	}
	n := 0
	for s := at.Add(-150 * time.Second); s.Before(at); s = s.Add(time.Second) {
		n += f.at(s)
	}
	return []Sample{{Value: float64(n)}}, nil
}

func TestPatternsOfABusyAppCoverTheRange(t *testing.T) {
	end := time.Now().Truncate(time.Second)
	r, _ := ParseRange("1h")
	r.End = end
	got, err := NewService(&busyLogs{end: end}).LogPatternsOf(context.Background(), demo, r, LogFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if got.Truncated || got.Sampled == 0 || got.Sampled > patternBuckets*patternSliceLines || !got.CoveredFrom.Equal(end.Add(-time.Hour)) {
		t.Fatalf("truncated %v, sampled %d, from %s", got.Truncated, got.Sampled, got.CoveredFrom)
	}
	// 45 minutes of one line a second and 15 of ten.
	if got.Lines < 11_600 || got.Lines > 11_800 {
		t.Errorf("lines = %d", got.Lines)
	}
	by := map[string]LogPattern{}
	for _, p := range got.Patterns {
		by[p.Pattern] = p
	}
	beat, failed := by["heartbeat <n>"], by["charge <n> failed"]
	if beat.Count < 3300 || beat.Count > 3900 || failed.Count < 7700 || failed.Count > 8400 {
		t.Errorf("heartbeat %d, failed %d", beat.Count, failed.Count)
	}
	if beat.Timeline[2] != 150 || failed.Timeline[10] != 0 || failed.Timeline[20] < 1300 {
		t.Errorf("timelines %v, %v", beat.Timeline, failed.Timeline)
	}
}

func TestPatternsFallBackToTheNewestLines(t *testing.T) {
	end := time.Now().Truncate(time.Second)
	r, _ := ParseRange("1h")
	r.End = end
	got, err := NewService(&busyLogs{end: end, noCounts: true}).LogPatternsOf(context.Background(), demo, r, LogFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if !got.Truncated || got.Lines != maxPatternLines || !got.CoveredFrom.After(end.Add(-5*time.Minute)) || got.Patterns[0].Timeline[0] == 0 {
		t.Errorf("truncated %v, %d lines from %s, %v", got.Truncated, got.Lines, got.CoveredFrom, got.Patterns[0].Timeline)
	}
}
