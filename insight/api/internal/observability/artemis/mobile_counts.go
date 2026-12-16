package artemis

import (
	"context"
	"fmt"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Phase M0: the Mobile page's numbers counted over the whole range with LogQL
// metric queries, not from the newest lines (MobileOf's sample stays for what
// needs lines: lists, stacks, a session's events). Every number honours the
// one filter (mobile_query.go).

// mobileLogRetention is how long the hub keeps logs (Loki retention_period):
// a range reaching further is counted from there, and a previous period only
// exists while it is still kept.
const mobileLogRetention = 15 * 24 * time.Hour

// mobileQueryParallel bounds the queries one page sends at once.
const mobileQueryParallel = 6

// MobileQuantiles are percentiles of a duration in milliseconds.
type MobileQuantiles struct {
	P50 *float64 `json:"p50_ms"`
	P75 *float64 `json:"p75_ms"`
	P95 *float64 `json:"p95_ms"`
}

// MobileTotals are one period's counted numbers. A distinct count is nil
// when the store has too many values to count them (DistinctCapped).
type MobileTotals struct {
	From            time.Time       `json:"from"`
	To              time.Time       `json:"to"`
	Sessions        *int            `json:"sessions"`
	Users           *int            `json:"users"`
	CrashedSessions *int            `json:"crashed_sessions"`
	ANRSessions     *int            `json:"anr_sessions"`
	CrashFree       *float64        `json:"crash_free"`
	ANRFree         *float64        `json:"anr_free"`
	Events          map[string]int  `json:"events"`
	Crashes         int             `json:"crashes"`
	Errors          int             `json:"errors"`
	ANRs            int             `json:"anrs"`
	Requests        int             `json:"requests"`
	FailedRequests  int             `json:"failed_requests"`
	ScreenViews     int             `json:"screen_views"`
	Actions         int             `json:"actions"`
	AppStartCold    MobileQuantiles `json:"app_start_cold"`
	AppStartWarm    MobileQuantiles `json:"app_start_warm"`
	RequestDuration MobileQuantiles `json:"request_duration"`
}

// MobileVersionCount is one app version over the range.
type MobileVersionCount struct {
	Version         string   `json:"version"`
	Sessions        *int     `json:"sessions"`
	CrashedSessions *int     `json:"crashed_sessions"`
	Crashes         int      `json:"crashes"`
	CrashFree       *float64 `json:"crash_free"`
}

// MobileCountSeries are the same counts per step, for charts.
type MobileCountSeries struct {
	StepSeconds int64 `json:"step_seconds"`
	// Events per kind, failed requests, and distinct sessions (all and with a
	// crash) per app version.
	Events          map[string][]Point `json:"events"`
	FailedRequests  []Point            `json:"failed_requests"`
	Sessions        map[string][]Point `json:"sessions"`
	CrashedSessions map[string][]Point `json:"crashed_sessions"`
}

// MobileCounts is what mobile-counts answers.
type MobileCounts struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Current     MobileTotals  `json:"current"`
	Previous    *MobileTotals `json:"previous"`
	// CoveredFrom is set when the range reaches past what the store keeps.
	CoveredFrom    *time.Time           `json:"covered_from,omitempty"`
	Versions       []MobileVersionCount `json:"versions"`
	Series         MobileCountSeries    `json:"series"`
	DistinctCapped bool                 `json:"distinct_capped"`
}

// logqlDuration renders a LogQL range ([7d], [90m], [45s]).
func logqlDuration(d time.Duration) string {
	switch {
	case d%(24*time.Hour) == 0:
		return strconv.FormatInt(int64(d/(24*time.Hour)), 10) + "d"
	case d%time.Hour == 0:
		return strconv.FormatInt(int64(d/time.Hour), 10) + "h"
	case d%time.Minute == 0:
		return strconv.FormatInt(int64(d/time.Minute), 10) + "m"
	}
	return strconv.FormatInt(int64(d/time.Second), 10) + "s"
}

// isSeriesLimit says Loki refused a query for having too many series: a
// distinct count over too many values, reported as "not counted", not zero.
func isSeriesLimit(err error) bool {
	msg := strings.ToLower(err.Error())
	return strings.Contains(msg, "maximum") && strings.Contains(msg, "series")
}

// mobileJobs runs fns with at most mobileQueryParallel at once; the first
// error wins.
func mobileJobs(ctx context.Context, fns []func(context.Context) error) error {
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	sem := make(chan struct{}, mobileQueryParallel)
	var (
		wg    sync.WaitGroup
		once  sync.Once
		first error
	)
	for _, fn := range fns {
		wg.Add(1)
		go func(fn func(context.Context) error) {
			defer wg.Done()
			select {
			case sem <- struct{}{}:
			case <-ctx.Done():
				return
			}
			defer func() { <-sem }()
			if err := fn(ctx); err != nil {
				once.Do(func() { first = err; cancel() })
			}
		}(fn)
	}
	wg.Wait()
	return first
}

// mobileQueries builds the counting LogQL for one selector and filter.
type mobileQueries struct {
	sel string
	q   MobileSearch
}

func (m mobileQueries) lines(extra string, fields ...string) string {
	return m.sel + extra + m.q.pipeline(fields...)
}

// count is events per kind; failed is requests answered 4xx/5xx or never
// answered (error_type set: DNS, timeout, offline).
func (m mobileQueries) count(win string) string {
	return `sum by (kind) (count_over_time(` + m.lines("") + ` [` + win + `]))`
}

func (m mobileQueries) failed(win string) string {
	return `sum(count_over_time(` + m.lines(` | kind="request"`, "status", "error_type") + mobileFailedCall + ` [` + win + `]))`
}

// mobileFailedCall keeps request lines that failed: HTTP 4xx/5xx, or no
// answer at all. Matched as text so a line without a status is not an error.
const mobileFailedCall = ` | status=~"[45][0-9][0-9]" or error_type!=""`

// distinct counts sessions (or users) with at least one matching line, kind
// narrowing it (crashed sessions), by is an extra grouping (app version).
func (m mobileQueries) distinct(field, kind, by, win string) string {
	extra := ""
	if kind != "" {
		extra = ` | kind=` + quote(kind)
	}
	fields := []string{field}
	inner := field
	outer := `count(`
	if by != "" {
		fields = append(fields, by)
		inner = by + ", " + field
		outer = `count by (` + by + `) (`
	}
	return outer + `sum by (` + inner + `) (count_over_time(` + m.lines(extra, fields...) + ` | ` + field + `!="" [` + win + `])))`
}

func (m mobileQueries) quantile(q float64, kind, field, by, win string) string {
	fields := []string{field}
	if by != "kind" {
		fields = append(fields, by)
	}
	return fmt.Sprintf(`quantile_over_time(%g, %s | unwrap %s | __error__="" [%s]) by (%s)`,
		q, m.lines(` | kind=`+quote(kind), fields...), field, win, by)
}

// MobileCountsOf counts a workspace's mobile events over the range, and the
// period before it while the store still keeps it.
func (s *Service) MobileCountsOf(ctx context.Context, w Workspace, r Range, f RumFilter) (*MobileCounts, error) {
	if err := f.Validate(); err != nil {
		return nil, err
	}
	search, err := ParseMobileSearch(f.Search)
	if err != nil {
		return nil, err
	}
	search = search.withSession(f.Session)
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	key := fmt.Sprintf("mobile-counts|%s|%s|%q|%q|%q", w.Key(), r.Key, f.App, f.Session, f.Search)
	if value, ok := s.cached(key); ok {
		return value.(*MobileCounts), nil
	}
	end := s.endOf(r)
	if f.Session == "" {
		search = s.MobileSessionScope(ctx, w, f.App, search, s.mobileScopeFrom(end, 2*r.Duration), end)
	}
	span := r.Duration
	out := &MobileCounts{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Versions: []MobileVersionCount{}}
	if span > mobileLogRetention {
		span = mobileLogRetention
		from := end.Add(-span).UTC()
		out.CoveredFrom = &from
	}
	m := mobileQueries{sel: mobileSelector(w, f.App), q: search}
	var mu sync.Mutex
	capped := func() { mu.Lock(); out.DistinctCapped = true; mu.Unlock() }

	jobs := []func(context.Context) error{}
	period := func(t *MobileTotals, at time.Time) {
		win := logqlDuration(span)
		t.From, t.To, t.Events = at.Add(-span).UTC(), at.UTC(), map[string]int{}
		jobs = append(jobs,
			func(ctx context.Context) error {
				rows, err := s.lt.LokiVector(ctx, m.count(win), at)
				if err != nil {
					return err
				}
				mu.Lock()
				defer mu.Unlock()
				for _, row := range rows {
					if kind := row.Labels["kind"]; MobileKinds[kind] {
						t.Events[kind] = int(row.Value)
					}
				}
				return nil
			},
			func(ctx context.Context) error {
				rows, err := s.lt.LokiVector(ctx, m.failed(win), at)
				if err != nil {
					return err
				}
				mu.Lock()
				t.FailedRequests = int(sumSamples(rows))
				mu.Unlock()
				return nil
			},
		)
		for _, d := range []struct {
			field, kind string
			into        **int
		}{{"session_id", "", &t.Sessions}, {"user_id", "", &t.Users}, {"session_id", "crash", &t.CrashedSessions}, {"session_id", "anr", &t.ANRSessions}} {
			d := d
			jobs = append(jobs, func(ctx context.Context) error {
				rows, err := s.lt.LokiVector(ctx, m.distinct(d.field, d.kind, "", win), at)
				if err != nil {
					if isSeriesLimit(err) {
						capped()
						return nil
					}
					return err
				}
				n := int(sumSamples(rows))
				mu.Lock()
				*d.into = &n
				mu.Unlock()
				return nil
			})
		}
		for _, q := range []struct {
			p     float64
			pick  func(*MobileQuantiles) **float64
			kind  string
			field string
			by    string
			into  func(label string) *MobileQuantiles
		}{
			{.5, func(x *MobileQuantiles) **float64 { return &x.P50 }, "app_start", "duration_ms", "start_type", t.startOf},
			{.75, func(x *MobileQuantiles) **float64 { return &x.P75 }, "app_start", "duration_ms", "start_type", t.startOf},
			{.95, func(x *MobileQuantiles) **float64 { return &x.P95 }, "app_start", "duration_ms", "start_type", t.startOf},
			{.5, func(x *MobileQuantiles) **float64 { return &x.P50 }, "request", "duration_ms", "kind", t.requestOf},
			{.75, func(x *MobileQuantiles) **float64 { return &x.P75 }, "request", "duration_ms", "kind", t.requestOf},
			{.95, func(x *MobileQuantiles) **float64 { return &x.P95 }, "request", "duration_ms", "kind", t.requestOf},
		} {
			q := q
			jobs = append(jobs, func(ctx context.Context) error {
				rows, err := s.lt.LokiVector(ctx, m.quantile(q.p, q.kind, q.field, q.by, win), at)
				if err != nil {
					return err
				}
				mu.Lock()
				defer mu.Unlock()
				for _, row := range rows {
					if target := q.into(row.Labels[q.by]); target != nil {
						v := row.Value
						*q.pick(target) = &v
					}
				}
				return nil
			})
		}
	}
	period(&out.Current, end)
	if prevEnd := end.Add(-span); s.now().Sub(prevEnd.Add(-span)) <= mobileLogRetention {
		out.Previous = &MobileTotals{}
		period(out.Previous, prevEnd)
	}

	// Per version, over the range.
	win := logqlDuration(span)
	versions := map[string]*MobileVersionCount{}
	version := func(name string) *MobileVersionCount {
		v := versions[name]
		if v == nil {
			v = &MobileVersionCount{Version: name}
			versions[name] = v
		}
		return v
	}
	// A version with no crash has no row in the crash query, so a successful
	// read means zero crashed sessions for it, not an unknown count.
	crashesRead := false
	for _, d := range []struct {
		kind string
		set  func(*MobileVersionCount, int)
	}{
		{"", func(v *MobileVersionCount, n int) { v.Sessions = &n }},
		{"crash", func(v *MobileVersionCount, n int) { v.CrashedSessions = &n }},
	} {
		d := d
		jobs = append(jobs, func(ctx context.Context) error {
			rows, err := s.lt.LokiVector(ctx, m.distinct("session_id", d.kind, "app_version", win), end)
			if err != nil {
				if isSeriesLimit(err) {
					capped()
					return nil
				}
				return err
			}
			mu.Lock()
			defer mu.Unlock()
			if d.kind == "crash" {
				crashesRead = true
			}
			for _, row := range rows {
				d.set(version(row.Labels["app_version"]), int(row.Value))
			}
			return nil
		})
	}
	jobs = append(jobs, func(ctx context.Context) error {
		query := `sum by (app_version) (count_over_time(` + m.lines(` | kind="crash"`, "app_version") + ` [` + win + `]))`
		rows, err := s.lt.LokiVector(ctx, query, end)
		if err != nil {
			return err
		}
		mu.Lock()
		defer mu.Unlock()
		for _, row := range rows {
			version(row.Labels["app_version"]).Crashes = int(row.Value)
		}
		return nil
	})

	// The same per step, for charts.
	step := r.Step
	if step <= 0 || out.CoveredFrom != nil {
		step = capStep(span)
	}
	start := end.Add(-span)
	stepWin := logqlDuration(step)
	out.Series = MobileCountSeries{StepSeconds: int64(step / time.Second), Events: map[string][]Point{}, FailedRequests: []Point{},
		Sessions: map[string][]Point{}, CrashedSessions: map[string][]Point{}}
	jobs = append(jobs,
		func(ctx context.Context) error {
			series, err := s.lt.LokiMatrix(ctx, m.count(stepWin), start, end, step)
			if err != nil {
				return err
			}
			mu.Lock()
			defer mu.Unlock()
			for _, one := range series {
				if kind := one.Labels["kind"]; MobileKinds[kind] {
					out.Series.Events[kind] = one.Points
				}
			}
			return nil
		},
		func(ctx context.Context) error {
			series, err := s.lt.LokiMatrix(ctx, m.failed(stepWin), start, end, step)
			if err != nil {
				return err
			}
			mu.Lock()
			defer mu.Unlock()
			for _, one := range series {
				out.Series.FailedRequests = one.Points
			}
			return nil
		},
	)
	for _, d := range []struct {
		kind string
		into map[string][]Point
	}{{"", out.Series.Sessions}, {"crash", out.Series.CrashedSessions}} {
		d := d
		jobs = append(jobs, func(ctx context.Context) error {
			series, err := s.lt.LokiMatrix(ctx, m.distinct("session_id", d.kind, "app_version", stepWin), start, end, step)
			if err != nil {
				if isSeriesLimit(err) {
					capped()
					return nil
				}
				return err
			}
			mu.Lock()
			defer mu.Unlock()
			for _, one := range series {
				d.into[one.Labels["app_version"]] = one.Points
			}
			return nil
		})
	}

	if err := mobileJobs(ctx, jobs); err != nil {
		return nil, err
	}
	out.Current.finish()
	if out.Previous != nil {
		out.Previous.finish()
	}
	for _, v := range versions {
		if crashesRead && v.Sessions != nil && v.CrashedSessions == nil {
			zero := 0
			v.CrashedSessions = &zero
		}
		if v.Sessions != nil && v.CrashedSessions != nil {
			v.CrashFree = crashFreeOf(*v.Sessions, *v.CrashedSessions)
		}
		out.Versions = append(out.Versions, *v)
	}
	sort.Slice(out.Versions, func(i, j int) bool {
		a, b := out.Versions[i], out.Versions[j]
		as, bs := 0, 0
		if a.Sessions != nil {
			as = *a.Sessions
		}
		if b.Sessions != nil {
			bs = *b.Sessions
		}
		if as != bs {
			return as > bs
		}
		return a.Version > b.Version
	})
	s.remember(key, out)
	return out, nil
}

func (t *MobileTotals) startOf(label string) *MobileQuantiles {
	switch label {
	case "cold":
		return &t.AppStartCold
	case "warm":
		return &t.AppStartWarm
	}
	return nil
}

func (t *MobileTotals) requestOf(string) *MobileQuantiles { return &t.RequestDuration }

// finish fills the named counts and the crash- and ANR-free shares.
func (t *MobileTotals) finish() {
	t.Crashes, t.Errors, t.ANRs = t.Events["crash"], t.Events["error"], t.Events["anr"]
	t.Requests, t.ScreenViews, t.Actions = t.Events["request"], t.Events["screen"], t.Events["action"]
	if t.Sessions != nil && t.CrashedSessions != nil {
		t.CrashFree = crashFreeOf(*t.Sessions, *t.CrashedSessions)
	}
	if t.Sessions != nil && t.ANRSessions != nil {
		t.ANRFree = crashFreeOf(*t.Sessions, *t.ANRSessions)
	}
}

func sumSamples(rows []Sample) float64 {
	total := 0.0
	for _, row := range rows {
		total += row.Value
	}
	return total
}
