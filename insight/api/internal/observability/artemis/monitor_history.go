package artemis

import (
	"context"
	"errors"
	"math"
	"sort"
)

// monitorHistoryLines is how many groups a monitor's chart draws.
const monitorHistoryLines = 8

// MonitorHistory is what a monitor would have read over a range, to see its
// value against its thresholds. Drawable is false for a template that is
// worked out from more than one query and so has no history to read.
type MonitorHistory struct {
	Range       string        `json:"range"`
	StepSeconds int64         `json:"step_seconds"`
	Drawable    bool          `json:"drawable"`
	Groups      int           `json:"groups"`
	Series      []NamedSeries `json:"series"`
}

// MonitorHistoryOf reads the values behind a monitor, saved or still being
// written: only its template, service and pattern count. It keeps the groups
// that came highest, since those are the ones a threshold is about.
func (s *Service) MonitorHistoryOf(ctx context.Context, w Workspace, r Range, m Monitor) (*MonitorHistory, error) {
	t, ok := monitorTemplate(m.Template)
	if !ok || IsAzureMonitorTemplate(t.Key) != (w.Cluster == ProjectAzure) {
		return nil, ErrInvalidMonitor
	}
	m.Name, m.Warn, m.Critical, m.ForMinutes = "history", nil, 1, 0
	if err := m.Validate(); err != nil {
		return nil, err
	}
	out := &MonitorHistory{Range: r.Key, StepSeconds: int64(r.Step.Seconds()), Series: []NamedSeries{}}
	if t.eval != nil {
		return out, nil
	}
	out.Drawable = true
	end := s.endOf(r)
	var (
		series []Series
		err    error
	)
	if t.logs {
		if s.lt == nil {
			return nil, errors.New("artemis: logs cannot be read")
		}
		series, err = s.lt.LokiMatrix(ctx, t.expr(w, m), end.Add(-r.Duration), end, r.Step)
	} else {
		series, err = s.q.QueryRange(ctx, t.expr(w, m), end.Add(-r.Duration), end, r.Step)
	}
	if err != nil {
		return nil, err
	}
	peaks := map[string]float64{}
	for _, line := range series {
		group := monitorGroup(t.groupLabels, line.Labels)
		points := make([]Point, 0, len(line.Points))
		peak := math.Inf(-1)
		for _, p := range line.Points {
			// 0/0 with no traffic is not a reading, as when the monitor runs.
			if math.IsNaN(p.V) || math.IsInf(p.V, 0) {
				continue
			}
			points = append(points, p)
			peak = math.Max(peak, p.V)
		}
		if group == "" || len(points) == 0 {
			continue
		}
		peaks[group] = peak
		out.Series = append(out.Series, NamedSeries{Name: group, Points: points})
	}
	sort.SliceStable(out.Series, func(i, j int) bool {
		a, b := out.Series[i].Name, out.Series[j].Name
		if peaks[a] != peaks[b] {
			return peaks[a] > peaks[b]
		}
		return a < b
	})
	out.Groups = len(out.Series)
	if len(out.Series) > monitorHistoryLines {
		out.Series = out.Series[:monitorHistoryLines]
	}
	return out, nil
}
