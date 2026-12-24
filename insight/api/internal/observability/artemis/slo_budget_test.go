package artemis

import (
	"context"
	"errors"
	"math"
	"strings"
	"testing"
	"time"
)

// budgetHub has one busy step with failures and one quiet step.
type budgetHub struct {
	fakeQuerier
	from, to time.Time
	step     time.Duration
}

func (h *budgetHub) QueryRange(_ context.Context, expr string, from, to time.Time, step time.Duration) ([]Series, error) {
	if !strings.Contains(expr, `service_name="shop"`) {
		return nil, errors.New("reads more than the service: " + expr)
	}
	h.from, h.to, h.step = from, to, step
	at := func(first, second float64) []Series {
		return []Series{{Points: []Point{{T: 200, V: second}, {T: 100, V: first}, {T: 300, V: 0}}}}
	}
	switch {
	case strings.Contains(expr, "clamp("):
		return at(0.25, math.NaN()), nil
	case strings.Contains(expr, "STATUS_CODE_ERROR"):
		return at(12, 0), nil
	}
	return at(1000, 400), nil
}

func TestSLOBudgetOf(t *testing.T) {
	hub := &budgetHub{}
	s := NewService(hub)
	w := Workspace{Cluster: "c", Project: "p"}
	got, err := s.SLOBudgetOf(context.Background(), w, "shop", nil)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Steps) != 2 || got.Steps[0] != (SLOBudgetStep{T: 100, Requests: 1000, Bad: 12, Slow: 250}) || got.Steps[1] != (SLOBudgetStep{T: 200, Requests: 400}) {
		t.Errorf("steps = %+v", got.Steps)
	}
	if hub.step != 4*time.Hour || hub.to.Sub(hub.from) != 7*24*time.Hour-4*time.Hour || got.Target.WindowDays != 7 {
		t.Errorf("read %s to %s by %s", hub.from, hub.to, hub.step)
	}
	if _, err := s.SLOBudgetOf(context.Background(), w, `a"b`, nil); !errors.Is(err, ErrUnknownService) {
		t.Errorf("a bad name = %v", err)
	}
	for days, want := range map[int]time.Duration{1: time.Hour, 7: 4 * time.Hour, 14: 8 * time.Hour, 28: 16 * time.Hour} {
		if step := sloBudgetStep(days); step != want {
			t.Errorf("%d days by %s", days, step)
		}
	}
}
