package artemis

import (
	"context"
	"fmt"
	"log/slog"
	"regexp"
	"sort"
	"strings"
	"time"
)

// The Detections chart of Security › Signals adds up two counts. An agent's
// detection is a line in the log store and is counted there. A detection
// rule's leaves no line, so IngestSiem keeps when it fired, in
// observability_siem_rule_detections. Until 2026-12-23 the chart had the
// agents' alone: an open high signal with 388 detections was not on it.

// SiemTrend is the Detections chart, one series per severity.
type SiemTrend struct {
	Series []NamedSeries
	// Missing names the counts that could not be read: "agents", "rules".
	Missing []string
	// RulesUncounted: rules found something that was never counted by time, so
	// it is not on the chart. RulesFrom is when counting began, nil before.
	RulesUncounted bool
	RulesFrom      *time.Time
}

// SiemRuleDetections counts what detection rules found; SQLAdapter is the
// real one.
type SiemRuleDetections interface {
	// SiemRuleTrend counts the detections in (after, until] of the signals
	// SiemSignalList lists, per severity and step.
	SiemRuleTrend(ctx context.Context, cluster string, namespaces []string, after, until time.Time, step time.Duration) (SiemRuleCounts, error)
}

// SiemRuleCounts is what detection rules found in a window.
type SiemRuleCounts struct {
	Series []NamedSeries
	// Since is when the first detection of any signal was counted, nil before.
	Since *time.Time
	// Uncounted: a signal last seen after the window began has more detections
	// than were counted by time.
	Uncounted bool
}

// siemGrid is where the chart has points: the multiples of step from first to
// last (unix seconds), as the log store answers. A point counts the step
// before it; the last one is drawn at end while its step still fills.
type siemGrid struct {
	first, last, step int64
	end               time.Time
}

// siemGrid covers the range, but no more than the log store keeps: before
// that the chart would have the rules' detections alone.
func (s *Service) siemGrid(r Range) siemGrid {
	end := s.endOf(r)
	start := end.Add(-r.Duration)
	if oldest := s.now().Add(-eventRetention); start.Before(oldest) {
		start = oldest
	}
	step := stepFor(r.Duration)
	g := siemGrid{step: int64(step / time.Second), end: end}
	g.first, g.last = g.pointOf(start.Unix()+1), g.pointOf(end.Unix())
	if step < partialBucketStep {
		// LokiMatrix leaves out a short step that lines may still arrive for.
		g.last = end.Add(-lokiIngestDelay).Unix() / g.step * g.step
	}
	return g
}

// pointOf is the point that counts the second t.
func (g siemGrid) pointOf(t int64) int64 { return (t + g.step - 1) / g.step * g.step }

// points is how many there are, 0 for a range the log store no longer has.
func (g siemGrid) points() int { return max(0, int((g.last-g.first)/g.step)+1) }

// after is where the first point's step begins.
func (g siemGrid) after() time.Time { return time.Unix(g.first-g.step, 0).UTC() }

// add counts the series' points in totals, by name.
func (g siemGrid) add(totals map[string][]float64, series []NamedSeries) {
	for _, one := range series {
		for _, p := range one.Points {
			at := g.pointOf(p.T)
			if p.V <= 0 || at < g.first || at > g.last {
				continue
			}
			if totals[one.Name] == nil {
				totals[one.Name] = make([]float64, g.points())
			}
			totals[one.Name][(at-g.first)/g.step] += p.V
		}
	}
}

// series are the totals, the most severe first. Each has every point, 0 where
// nothing was detected: the chart joins the points it gets, so two detections
// hours apart would read as detections all the time between them.
func (g siemGrid) series(totals map[string][]float64) []NamedSeries {
	out := make([]NamedSeries, 0, len(totals))
	for name, counts := range totals {
		points := make([]Point, len(counts))
		for i, v := range counts {
			points[i] = Point{T: min(g.first+int64(i)*g.step, g.end.Unix()), V: v}
		}
		out = append(out, NamedSeries{Name: name, Points: points})
	}
	rank := func(name string) int {
		for i, severity := range severities {
			if name == severity {
				return i
			}
		}
		return len(severities)
	}
	sort.Slice(out, func(i, j int) bool {
		if a, b := rank(out[i].Name), rank(out[j].Name); a != b {
			return a < b
		}
		return out[i].Name < out[j].Name
	})
	return out
}

// SiemTrend counts the workspace's detections over the range by severity. A
// count that cannot be read is named in Missing, it is not an error. Without
// rules only the agents' are read, for the page's next load (the prewarm).
func (s *Service) SiemTrend(ctx context.Context, w Workspace, r Range, namespaces []string, rules SiemRuleDetections) SiemTrend {
	out := SiemTrend{Series: []NamedSeries{}, Missing: []string{}}
	if s.siemGrid(r).points() == 0 {
		return out
	}
	unread := func(what string, err error) {
		out.Missing = append(out.Missing, what)
		slog.Default().WarnContext(ctx, "observability: optional read skipped", slog.String("read", "siem detections: "+what), slog.String("cause", err.Error()))
	}
	agents, err := s.siemAgentTrend(ctx, w, r, namespaces)
	if err != nil {
		unread("agents", err)
		agents = &siemAgentCounts{grid: s.siemGrid(r)}
	}
	// An answer read a while ago is drawn as it was, up to when it was read:
	// what the agents found since is not known, and is not 0.
	grid, totals := agents.grid, map[string][]float64{}
	grid.add(totals, agents.series)
	if rules != nil {
		found, err := rules.SiemRuleTrend(ctx, w.Cluster, namespaces, grid.after(), grid.end, time.Duration(grid.step)*time.Second)
		if err != nil {
			unread("rules", err)
		}
		if found.Uncounted && (found.Since == nil || found.Since.After(grid.after())) {
			out.RulesUncounted, out.RulesFrom = true, found.Since
		}
		grid.add(totals, found.Series)
	}
	out.Series = grid.series(totals)
	return out
}

// siemAgentCounts is one read of the agents' detections, and its grid.
type siemAgentCounts struct {
	grid   siemGrid
	series []NamedSeries
}

func (s *Service) siemAgentTrend(ctx context.Context, w Workspace, r Range, namespaces []string) (*siemAgentCounts, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	quoted := make([]string, len(namespaces), len(namespaces)+1)
	for i, ns := range namespaces {
		quoted[i] = regexp.QuoteMeta(ns)
	}
	// The cluster's hosts have no namespace; the list shows their signals too.
	quoted = append(quoted, "")
	step := stepFor(r.Duration)
	query := fmt.Sprintf(`sum by (severity) (count_over_time({source=%s,cluster=%s,namespace=~%s} | logfmt | __error__="" [%s]))`,
		quote(siemSource), quote(w.Cluster), quote(strings.Join(quoted, "|")), promDuration(step))
	// Shared, not kept warm (a log-store read): read every load, it took up
	// to its 8 s deadline on DemoShop (2026-12-11).
	key := "siem-trend|" + w.Key() + "|" + r.Key + "|" + strings.Join(namespaces, ",")
	value, err := s.sharedLogStore(ctx, key, r, func(ctx context.Context) (any, error) {
		ctx, cancel := context.WithTimeout(ctx, 8*time.Second)
		defer cancel()
		grid := s.siemGrid(r)
		series, err := s.lt.LokiMatrix(ctx, query, grid.after(), grid.end, step)
		if err != nil {
			return nil, err
		}
		return &siemAgentCounts{grid: grid, series: named(series, "severity", 1)}, nil
	})
	if err != nil {
		return nil, err
	}
	return value.(*siemAgentCounts), nil
}
