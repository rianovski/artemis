package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Phase 9: service scorecards. Each service of the catalog is checked against
// rules Datadog's Scorecards ship with: production readiness (owner,
// runbook, repository, tier, SLO met), observability (logs, logs linked to
// traces, version reported, profiling) and security (no critical CVE in its
// workload). A check whose source cannot be read is unknown, not failed.

// ScoreCheck is one rule for one service. Pass is nil when unknown.
type ScoreCheck struct {
	ID     string `json:"id"`
	Group  string `json:"group"`
	Pass   *bool  `json:"pass"`
	Detail string `json:"detail"`
}

// ServiceScore is one service's checks.
type ServiceScore struct {
	Service string       `json:"service"`
	Passed  int          `json:"passed"`
	Known   int          `json:"known"`
	Checks  []ScoreCheck `json:"checks"`
}

// Scorecards is the scorecard page.
type Scorecards struct {
	Workspace   Workspace      `json:"workspace"`
	GeneratedAt time.Time      `json:"generated_at"`
	Rules       []ScoreRule    `json:"rules"`
	Services    []ServiceScore `json:"services"`
}

// ScoreRule names a check for the page.
type ScoreRule struct {
	ID    string `json:"id"`
	Group string `json:"group"`
}

// ScoreRules are the checks, in the order the page shows them.
var ScoreRules = []ScoreRule{
	{"owner", "production"}, {"runbook", "production"}, {"repository", "production"}, {"tier", "production"}, {"slo", "production"},
	{"logs", "observability"}, {"log_traces", "observability"}, {"version", "observability"}, {"profiling", "observability"},
	{"no_critical_cve", "security"},
}

// scorecardRange is the window activity checks look back over.
var scorecardRange = Range{Key: "24h", Duration: 24 * time.Hour, Step: 15 * time.Minute, Window: 30 * time.Minute}

func yes(v bool) *bool { return &v }

func (s *Service) ScorecardsOf(ctx context.Context, w Workspace, entries map[string]CatalogEntry) (*Scorecards, error) {
	key := "scorecards|" + w.Key()
	var (
		overview  *Overview
		versions  *Deployments
		profiling *Profiling
		security  *Security
		logs      map[string]float64
		linked    map[string]float64
	)
	// The day's sources are read through shared (shared.go): a page opened
	// again shows at once. Not kept warm: its log counts are a dozen
	// log-store reads over the day, re-read every 45 s for 2 hours after one
	// view (2026-12-11); a day's scorecard is served stale for hours instead.
	cached, err := s.sharedFor(withoutWarming(ctx), key, scorecardRange, slowStaleFor, func(ctx context.Context) (any, error) {
		var (
			overview  *Overview
			versions  *Deployments
			profiling *Profiling
			security  *Security
			logs      map[string]float64
			linked    map[string]float64
			err       error
		)
		// Together, not the overview first: the page waited 3 s for each
		// (2026-12-23). Every other source is optional: its checks become
		// unknown.
		_ = parallel(
			func() error { overview, err = s.Overview(ctx, w, scorecardRange); return nil },
			func() error { versions, _ = s.Deployments(ctx, w, scorecardRange); return nil },
			func() error {
				if s.pf != nil {
					profiling, _ = s.Profiling(ctx, w, scorecardRange)
				}
				return nil
			},
			func() error { security, _ = s.Security(ctx, w, scorecardRange); return nil },
			func() error { logs, linked = s.scorecardLogs(ctx, w); return nil },
		)
		if err != nil {
			return nil, err
		}
		return [6]any{overview, versions, profiling, security, logs, linked}, nil
	})
	if err != nil {
		return nil, err
	}
	parts := cached.([6]any)
	overview, _ = parts[0].(*Overview)
	versions, _ = parts[1].(*Deployments)
	profiling, _ = parts[2].(*Profiling)
	security, _ = parts[3].(*Security)
	logs, _ = parts[4].(map[string]float64)
	linked, _ = parts[5].(map[string]float64)

	names := map[string]ServiceRow{}
	for _, svc := range overview.Services {
		names[svc.Name] = svc
	}
	for name := range entries {
		if _, ok := names[name]; !ok {
			names[name] = ServiceRow{Name: name}
		}
	}
	reported := map[string]string{}
	if versions != nil {
		for _, v := range versions.Versions {
			// The check is about telemetry naming its version; an image digest is not that.
			if v.Version != "" && v.Source != SourceImage {
				reported[v.Service] = v.Version
			}
		}
	}
	profiled := map[string]bool{}
	if profiling != nil {
		for _, name := range profiling.Services {
			profiled[name] = true
		}
	}
	critical := map[string]int{}
	if security != nil {
		for _, f := range security.Workloads {
			critical[f.Workload] += f.Vulnerabilities.Critical
		}
	}

	out := &Scorecards{Workspace: w, GeneratedAt: s.now().UTC(), Rules: ScoreRules, Services: []ServiceScore{}}
	for name, svc := range names {
		e := entries[name]
		score := ServiceScore{Service: name, Checks: []ScoreCheck{}}
		add := func(id string, pass *bool, detail string) {
			group := ""
			for _, rule := range ScoreRules {
				if rule.ID == id {
					group = rule.Group
				}
			}
			score.Checks = append(score.Checks, ScoreCheck{ID: id, Group: group, Pass: pass, Detail: detail})
			if pass != nil {
				score.Known++
				if *pass {
					score.Passed++
				}
			}
		}
		add("owner", yes(e.TeamID != ""), e.TeamID)
		add("runbook", yes(e.RunbookURL != ""), "")
		add("repository", yes(e.RepositoryURL != ""), "")
		add("tier", yes(e.Tier != ""), e.Tier)
		if svc.SLOErrorRatio1h == nil {
			add("slo", nil, "")
		} else {
			add("slo", yes(*svc.SLOErrorRatio1h <= 0.005), fmt.Sprintf("%.2f%% errors in 1 hour", *svc.SLOErrorRatio1h*100))
		}
		if logs == nil {
			add("logs", nil, "")
		} else {
			add("logs", yes(logs[name] > 0), groupedCount(logs[name])+" lines in 24 hours")
		}
		if linked == nil {
			add("log_traces", nil, "")
		} else {
			add("log_traces", yes(linked[name] > 0), groupedCount(linked[name])+" lines with a trace id")
		}
		if versions == nil {
			add("version", nil, "")
		} else {
			add("version", yes(reported[name] != ""), reported[name])
		}
		if profiling == nil {
			add("profiling", nil, "")
		} else {
			add("profiling", yes(profiled[name]), "")
		}
		if security == nil {
			add("no_critical_cve", nil, "")
		} else if n, ok := critical[name]; ok {
			add("no_critical_cve", yes(n == 0), fmt.Sprintf("%d critical", n))
		} else {
			add("no_critical_cve", nil, "workload not found")
		}
		out.Services = append(out.Services, score)
	}
	sort.Slice(out.Services, func(i, j int) bool {
		a, b := out.Services[i], out.Services[j]
		if a.Passed*b.Known != b.Passed*a.Known {
			return a.Passed*b.Known < b.Passed*a.Known
		}
		return a.Service < b.Service
	})
	return out, nil
}

// scorecardLogsTTL is how long the 24-hour log counts are reused. Each scans
// a day of the workspace's logs (up to a minute in Loki), and a count over a
// day barely moves in a quarter of an hour.
const scorecardLogsTTL = 15 * time.Minute

// scorecardLogsWait is how long a page waits for counts nobody has read yet;
// past it the checks show unknown and the count finishes in the background.
var scorecardLogsWait = 5 * time.Second

// scorecardLogWindows splits the day into windows Loki counts in parallel: a
// single 24-hour count of a busy workspace outlasts the 30s client and the
// proxies' 60s limits.
const scorecardLogWindows = 4

// linkedLogFilter finds lines carrying a trace id. Spelled as two literals,
// not trace_?id: Loki then matches substrings, measured twice as fast.
const linkedLogFilter = `|~ "(?i)(trace_id|traceid)"`

type scorecardLogCounts struct {
	at     time.Time
	logs   map[string]float64
	linked map[string]float64
}

// scorecardLogs returns lines per service and lines carrying a trace id, over
// 24 hours. A nil map is a count Loki could not answer (yet). Counts older
// than scorecardLogsTTL are still served while one refresh runs in the
// background, and a first count is waited for at most scorecardLogsWait.
func (s *Service) scorecardLogs(ctx context.Context, w Workspace) (map[string]float64, map[string]float64) {
	if s.lt == nil {
		return nil, nil
	}
	key := w.Key()
	s.logsMu.Lock()
	counts, ok := s.logCounts[key]
	refresh := (!ok || s.now().Sub(counts.at) > scorecardLogsTTL) && !s.logRefreshing[key]
	if refresh {
		s.logRefreshing[key] = true
	}
	s.logsMu.Unlock()
	if !refresh {
		return counts.logs, counts.linked
	}
	done := make(chan scorecardLogCounts, 1)
	go func() {
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Minute)
		defer cancel()
		done <- s.countScorecardLogs(ctx, w)
	}()
	if ok {
		return counts.logs, counts.linked
	}
	select {
	case counts = <-done:
		return counts.logs, counts.linked
	case <-time.After(scorecardLogsWait):
		return nil, nil
	case <-ctx.Done():
		return nil, nil
	}
}

func (s *Service) countScorecardLogs(ctx context.Context, w Workspace) scorecardLogCounts {
	selector := logSelector(w, LogFilter{})
	end := s.now()
	counts := scorecardLogCounts{at: end}
	window := 24 * time.Hour / scorecardLogWindows
	// count sums the windows; one unanswered window leaves the count nil.
	count := func(pipeline string, into *map[string]float64) func() error {
		return func() error {
			query := fmt.Sprintf("sum by (service_name) (count_over_time(%s%s [%s]))", selector, pipeline, promDuration(window))
			parts := make([]func() error, scorecardLogWindows)
			found := make([][]Sample, scorecardLogWindows)
			for i := range parts {
				i := i
				parts[i] = func() error {
					var err error
					found[i], err = s.lt.LokiVector(ctx, query, end.Add(-time.Duration(i)*window))
					return err
				}
			}
			if parallel(parts...) != nil {
				return nil
			}
			total := map[string]float64{}
			for _, samples := range found {
				for name, n := range byLabel(samples, "service_name") {
					total[name] += n
				}
			}
			*into = total
			return nil
		}
	}
	_ = parallel(count("", &counts.logs), count(" "+linkedLogFilter, &counts.linked))
	key := w.Key()
	s.logsMu.Lock()
	defer s.logsMu.Unlock()
	delete(s.logRefreshing, key)
	// A failed refresh keeps the last counts that were read rather than
	// turning both checks unknown.
	if prev, ok := s.logCounts[key]; ok && (counts.logs == nil || counts.linked == nil) {
		if counts.logs == nil {
			counts.logs = prev.logs
		}
		if counts.linked == nil {
			counts.linked = prev.linked
		}
	}
	if counts.logs != nil || counts.linked != nil {
		s.logCounts[key] = counts
	}
	return counts
}

// groupedCount writes a count with thousands separators: 7,233,593.
func groupedCount(v float64) string {
	digits := strconv.FormatInt(int64(math.Round(v)), 10)
	neg := strings.HasPrefix(digits, "-")
	digits = strings.TrimPrefix(digits, "-")
	var b strings.Builder
	for i, c := range digits {
		if i > 0 && (len(digits)-i)%3 == 0 {
			b.WriteByte(',')
		}
		b.WriteRune(c)
	}
	if neg {
		return "-" + b.String()
	}
	return b.String()
}
