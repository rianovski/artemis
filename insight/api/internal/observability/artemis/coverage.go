package artemis

import (
	"context"
	"fmt"
	"math"
	"time"
)

// What the trace store knows. TraceQL metrics answer only for data received
// after the hub began keeping blocks for them, and a query over an earlier
// range returns nothing for that part. Nothing there means "not measured",
// never zero: a response that draws a timeline or adds up a total for such a
// range reports covered_from, the first moment the store has data, and drops
// the points before it.

// coverageEntry is what one workspace's probes found out.
type coverageEntry struct {
	// begins is when the data starts, once a probe found it later than the
	// start it asked for, and probedFrom that start. It only answers ranges
	// that start no earlier than probedFrom: a quiet spell (no traffic, an
	// ingest gap) looks the same as a store that begins there, and a probe
	// that looked further back may find older data.
	begins, probedFrom time.Time
	// fullFrom is the earliest start a probe found covered from its first step.
	fullFrom time.Time
}

// coverageProbeBudget bounds a probe: a slow store must not slow the page.
const coverageProbeBudget = 8 * time.Second

// capStep is the step for a range cut down to the trace store's limit: about
// 150 points, in whole 5-minute steps.
func capStep(span time.Duration) time.Duration {
	step := (span / 150).Round(time.Minute)
	if rem := step % (5 * time.Minute); rem != 0 {
		step += 5*time.Minute - rem
	}
	if step < 5*time.Minute {
		step = 5 * time.Minute
	}
	return step
}

// capSpan is the part of r the trace store's metrics can answer, with the step
// to ask it at, and whether it is shorter than the range.
func capSpan(r Range) (span, step time.Duration, capped bool) {
	if r.Duration > tempoMetricsMax {
		return tempoMetricsMax, capStep(tempoMetricsMax), true
	}
	return r.Duration, r.Step, false
}

// firstData is the first step at which any series has a value above zero.
func firstData(series []Series) (int64, bool) {
	first := int64(math.MaxInt64)
	for _, se := range series {
		for _, p := range se.Points {
			if p.V > 0 && !math.IsNaN(p.V) && !math.IsInf(p.V, 0) && p.T < first {
				first = p.T
			}
		}
	}
	return first, first != math.MaxInt64
}

// coverage answers when the data behind key begins (nil when it covers the
// whole of start..end), and whether anything was measured in the range at all:
// a probe that finds no request cannot tell a quiet workspace from a store
// that kept nothing, so it reports measured=false and callers must not treat
// "nothing there" as "nothing happened". probe reads a dense series (every
// request of the workspace) at the step it is given.
func (s *Service) coverage(key string, start, end time.Time, probe func(step time.Duration) ([]Series, error)) (from *time.Time, measured bool) {
	start = eventStart(start, end)
	if !end.After(start) {
		return nil, false
	}
	span := end.Sub(start)
	step := span / 120
	if step < time.Minute {
		step = time.Minute
	}
	tolerance := 2 * step
	s.covMu.Lock()
	entry := s.cov[key]
	s.covMu.Unlock()
	if !entry.begins.IsZero() && entry.begins.After(start.Add(tolerance)) && !start.Before(entry.probedFrom.Add(-tolerance)) {
		at := entry.begins
		return &at, end.After(at)
	}
	if !entry.fullFrom.IsZero() && !start.Before(entry.fullFrom) {
		return nil, true
	}
	series, err := probe(step)
	if err != nil {
		return nil, false
	}
	first, ok := firstData(series)
	if !ok {
		return nil, false
	}
	at := time.Unix(first, 0).UTC()
	s.covMu.Lock()
	defer s.covMu.Unlock()
	if s.cov == nil {
		s.cov = map[string]coverageEntry{}
	}
	entry = s.cov[key]
	if at.After(start.Add(tolerance)) {
		if entry.begins.IsZero() || start.Before(entry.probedFrom) {
			entry.begins, entry.probedFrom = at, start
			s.cov[key] = entry
		}
		return &at, end.After(at)
	}
	// Data from the start of this range: an earlier "begins" was a quiet
	// spell inside it, not where the store begins.
	if !entry.begins.IsZero() && start.Before(entry.begins) {
		entry.begins, entry.probedFrom = time.Time{}, time.Time{}
	}
	if entry.fullFrom.IsZero() || start.Before(entry.fullFrom) {
		entry.fullFrom = start
	}
	s.cov[key] = entry
	return nil, true
}

// tempoCoverage is when the trace store's TraceQL metrics begin for the
// workspace, nil when they cover start..end.
func (s *Service) tempoCoverage(ctx context.Context, w Workspace, start, end time.Time) *time.Time {
	from, _ := s.tempoMeasured(ctx, w, start, end)
	return from
}

// tempoMeasured is tempoCoverage and whether the store holds anything for the range.
func (s *Service) tempoMeasured(ctx context.Context, w Workspace, start, end time.Time) (*time.Time, bool) {
	if s.lt == nil {
		return nil, false
	}
	return s.coverage("tempo|"+w.Key(), start, end, func(step time.Duration) ([]Series, error) {
		ctx, cancel := context.WithTimeout(ctx, coverageProbeBudget)
		defer cancel()
		return s.lt.TempoMetrics(ctx, "{ "+traceQLWorkspace(w)+" } | rate()", eventStart(start, end), end, step)
	})
}

// spanMetricsCoverage is the same for the span metrics Prometheus keeps.
func (s *Service) spanMetricsCoverage(ctx context.Context, w Workspace, start, end time.Time) *time.Time {
	from, _ := s.spanMetricsMeasured(ctx, w, start, end)
	return from
}

func (s *Service) spanMetricsMeasured(ctx context.Context, w Workspace, start, end time.Time) (*time.Time, bool) {
	return s.coverage("spanmetrics|"+w.Key(), start, end, func(step time.Duration) ([]Series, error) {
		ctx, cancel := context.WithTimeout(ctx, coverageProbeBudget)
		defer cancel()
		expr := fmt.Sprintf("sum(increase(%s%s[%s]))", callsMetric, apmSelector(w), promDuration(step))
		return s.q.QueryRange(ctx, expr, start, end, step)
	})
}

// coverageNote is a coverage start for a response: nil when the data covers
// the range from its first step (within one step), else the instant to say.
func coverageNote(cov *time.Time, start time.Time, step time.Duration) *time.Time {
	if cov == nil || !cov.After(start.Add(step)) {
		return nil
	}
	at := cov.UTC()
	return &at
}

// seenSince is true when first lies in the first step of the measured data,
// so "first seen" only says the data began there.
func seenSince(first time.Time, cov *time.Time, step time.Duration) bool {
	return cov != nil && !first.IsZero() && !first.After(cov.Add(step))
}
