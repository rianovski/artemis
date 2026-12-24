package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"time"
)

// Where a service's error budget went: its SLO window cut into steps, each
// with its requests and the ones that broke an objective. The SLO page says
// how much is left; this says when it was spent.

// SLOBudgetStep is one step, ending at T (unix seconds).
type SLOBudgetStep struct {
	T        int64   `json:"t"`
	Requests float64 `json:"requests"`
	Bad      float64 `json:"bad"`
	// Slow is an estimate: the step's slow share times its requests, since
	// long polls count in the requests but not in the latency objective.
	Slow float64 `json:"slow"`
}

// SLOBudget is one service's window.
type SLOBudget struct {
	Service     string          `json:"service"`
	Target      SLOTarget       `json:"target"`
	StepSeconds int64           `json:"step_seconds"`
	Steps       []SLOBudgetStep `json:"steps"`
}

// sloBudgetStep cuts a window into about 40 steps, a day into hours.
func sloBudgetStep(windowDays int) time.Duration {
	if windowDays <= 1 {
		return time.Hour
	}
	return time.Duration(math.Ceil(float64(windowDays)*24/42)) * time.Hour
}

// SLOBudgetOf reads the window of a service's target (the defaults when it
// has none of its own). A service without requests has no steps.
func (s *Service) SLOBudgetOf(ctx context.Context, w Workspace, service string, targets map[string]SLOTarget) (*SLOBudget, error) {
	if !ValidLabel(service) {
		return nil, ErrUnknownService
	}
	t, ok := targets[service]
	if !ok {
		t = DefaultSLOTarget
	}
	t.Service = service
	step, window := sloBudgetStep(t.WindowDays), time.Duration(t.WindowDays)*24*time.Hour
	key := fmt.Sprintf("slo-budget|%s|%s|%d|%d", w.Key(), service, t.WindowDays, t.ThresholdMs)
	value, err := s.shared(ctx, key, Range{Key: fmt.Sprintf("%dd", t.WindowDays), Duration: window, Step: step, Window: step}, func(ctx context.Context) (any, error) {
		return s.sloBudgetRead(ctx, w, service, t.ThresholdMs, window, step)
	})
	if err != nil {
		return nil, err
	}
	return &SLOBudget{Service: service, Target: t, StepSeconds: int64(step / time.Second), Steps: value.([]SLOBudgetStep)}, nil
}

func (s *Service) sloBudgetRead(ctx context.Context, w Workspace, service string, thresholdMs int, window, step time.Duration) ([]SLOBudgetStep, error) {
	only := "service_name=" + quote(service)
	end := s.now()
	var requests, bad, slow map[int64]float64
	read := func(into *map[int64]float64, expr string) func(context.Context) error {
		return func(ctx context.Context) error {
			// The first point ends one step into the window, so the steps cover it once.
			series, err := s.q.QueryRange(ctx, expr, end.Add(step-window), end, step)
			if err != nil {
				return err
			}
			points := map[int64]float64{}
			for _, line := range series {
				for _, p := range line.Points {
					if !math.IsNaN(p.V) && !math.IsInf(p.V, 0) {
						points[p.T] += p.V
					}
				}
			}
			*into = points
			return nil
		}
	}
	if err := mobileJobs(ctx, []func(context.Context) error{
		read(&requests, sloRequests(w, step, only)),
		read(&bad, sloRequests(w, step, only, errorSpans)),
		read(&slow, sloSlowRatio(w, step, thresholdMs, only)),
	}); err != nil {
		return nil, err
	}
	out := []SLOBudgetStep{}
	for at, n := range requests {
		if n > 0 {
			out = append(out, SLOBudgetStep{T: at, Requests: n, Bad: min(n, bad[at]), Slow: min(1, slow[at]) * n})
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].T < out[j].T })
	return out, nil
}
