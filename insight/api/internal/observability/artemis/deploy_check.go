package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"sync"
	"time"
)

// Observability phase 15.5: deployments of one service and the faulty
// deployment check.
//
// A deployment is a version first seen inside the range (versions_images.go).
// It is judged by what the service did in the half hour after it against the
// half hour before: the error rate and the p95 of the requests worth judging
// (probes, health checks and long polls left out, as everywhere on the page).
// Span metrics carry no version, so a version's own figures are the figures of
// the time it ran.

const (
	// faultWindow is how long before and after a deployment is compared.
	faultWindow = 30 * time.Minute
	// faultMinElapsed is how little of the after window is enough to judge.
	faultMinElapsed = 10 * time.Minute
	// faultMinRPS is the traffic a window needs for its figures to mean anything.
	faultMinRPS = 0.05
	// Error rate: up by this many points and to at least this many times.
	faultErrorRise, faultErrorFactor = 2.0, 2.0
	// p95: up by this factor and this many milliseconds.
	faultP95Factor, faultP95Rise = 1.5, 100.0

	// How many deployments are judged, and how many versions get figures.
	maxJudgedPerService   = 4
	maxFiguresPerService  = 6
	maxJudgedPerWorkspace = 20
	// deployQueryLimit bounds the queries in flight for one page.
	deployQueryLimit = 8
)

// DeploymentEvidence is the before and after a deployment was judged on.
type DeploymentEvidence struct {
	WindowMinutes  int      `json:"window_minutes"`
	BeforeRPS      *float64 `json:"before_rps"`
	AfterRPS       *float64 `json:"after_rps"`
	BeforeErrorPct *float64 `json:"before_error_pct"`
	AfterErrorPct  *float64 `json:"after_error_pct"`
	BeforeP95Ms    *float64 `json:"before_p95_ms"`
	AfterP95Ms     *float64 `json:"after_p95_ms"`
	// Reasons say what got worse, in words.
	Reasons []string `json:"reasons"`
}

// ServiceDeployment is one version of a service in the range.
type ServiceDeployment struct {
	Service   string    `json:"service"`
	Version   string    `json:"version"`
	Source    string    `json:"source"`
	At        time.Time `json:"at"`
	FirstSeen time.Time `json:"first_seen"`
	LastSeen  time.Time `json:"last_seen"`
	// Deployed is true when the version appeared inside the range.
	Deployed bool `json:"deployed"`
	Pods     *int `json:"pods"`
	// The figures of the time the version ran: from its first sighting until
	// the next version's (or the end of the range).
	Requests *float64 `json:"requests"`
	ErrorPct *float64 `json:"error_pct"`
	P95Ms    *float64 `json:"p95_ms"`
	// Checked is true when the half hours before and after were compared.
	Checked  bool                `json:"checked"`
	Faulty   bool                `json:"faulty"`
	Evidence *DeploymentEvidence `json:"evidence"`
}

// windowStat is a service's figures over one window.
type windowStat struct {
	rps, errorPct, p95Ms *float64
}

func firstValue(samples []Sample) *float64 {
	for _, sample := range samples {
		return number(sample.Value)
	}
	return nil
}

// stat reads requests/s, error % and p95 (ms) over the window ending at end.
func (s *Service) stat(ctx context.Context, w Workspace, end time.Time, window time.Duration, sel, latEx, errEx []string) (windowStat, error) {
	exprs := [3]string{
		requestMean(w, "artemis_project", window, sel...),
		errorPercentMean(w, "artemis_project", window, withMatchers(sel, errEx)...),
		latencyQuantile(w, 0.95, "artemis_project", window, withMatchers(sel, latEx)...),
	}
	var (
		out  [3][]Sample
		errs [3]error
		wg   sync.WaitGroup
	)
	for i := range exprs {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			out[i], errs[i] = s.q.Query(ctx, exprs[i], end)
		}(i)
	}
	wg.Wait()
	for _, err := range errs {
		if err != nil {
			return windowStat{}, err
		}
	}
	return windowStat{rps: firstValue(out[0]), errorPct: firstValue(out[1]), p95Ms: scaled(firstValue(out[2]), 1000)}, nil
}

// figuresWindow is the window the figures of a version that ran for span are
// read over: whole hours for one that ran for days, which the hourly points
// hold. 22 days to the second read every raw point of them, 11 s
// (2026-12-23). The first of those hours may begin before the version did.
func figuresWindow(span time.Duration) time.Duration {
	if span < hourlyFrom {
		return span
	}
	return span.Truncate(time.Hour)
}

// judgeDeployment says whether the service got worse across a deployment.
// Without traffic on both sides it says nothing: a quiet service has no rate
// worth comparing.
func judgeDeployment(before, after windowStat, window time.Duration) (bool, *DeploymentEvidence) {
	ev := &DeploymentEvidence{WindowMinutes: int(window / time.Minute), BeforeRPS: before.rps, AfterRPS: after.rps,
		BeforeErrorPct: before.errorPct, AfterErrorPct: after.errorPct, BeforeP95Ms: before.p95Ms, AfterP95Ms: after.p95Ms, Reasons: []string{}}
	if before.rps == nil || after.rps == nil || *before.rps < faultMinRPS || *after.rps < faultMinRPS {
		return false, ev
	}
	if before.errorPct != nil && after.errorPct != nil {
		b, a := *before.errorPct, *after.errorPct
		if a-b >= faultErrorRise && a >= faultErrorFactor*b {
			ev.Reasons = append(ev.Reasons, fmt.Sprintf("error rate rose from %.1f%% to %.1f%%", b, a))
		}
	}
	if before.p95Ms != nil && after.p95Ms != nil {
		b, a := *before.p95Ms, *after.p95Ms
		if b > 0 && a >= faultP95Factor*b && a-b >= faultP95Rise {
			ev.Reasons = append(ev.Reasons, fmt.Sprintf("p95 rose from %s to %s", fmtMs(b), fmtMs(a)))
		}
	}
	return len(ev.Reasons) > 0, ev
}

// judgeWindow is the after window of a deployment: until half an hour after
// it, the next version, or now, whichever comes first. ok is false when that
// is too short to judge.
func judgeWindow(v VersionRow, next *VersionRow, now time.Time) (time.Duration, bool) {
	end := v.FirstSeen.Add(faultWindow)
	if now.Before(end) {
		end = now
	}
	if next != nil && next.FirstSeen.Before(end) {
		end = next.FirstSeen
	}
	window := end.Sub(v.FirstSeen)
	return window, window >= faultMinElapsed
}

// judgeVersion compares the service before and after one deployment. checked
// is false when the deployment is too recent, superseded, or unreadable.
func (s *Service) judgeVersion(ctx context.Context, w Workspace, v VersionRow, next *VersionRow, now time.Time, sel, latEx, errEx []string) (checked, faulty bool, ev *DeploymentEvidence) {
	window, ok := judgeWindow(v, next, now)
	if !ok {
		return false, false, nil
	}
	var before, after windowStat
	var errBefore, errAfter error
	var wg sync.WaitGroup
	wg.Add(2)
	go func() {
		defer wg.Done()
		before, errBefore = s.stat(ctx, w, v.FirstSeen, faultWindow, sel, latEx, errEx)
	}()
	go func() {
		defer wg.Done()
		after, errAfter = s.stat(ctx, w, v.FirstSeen.Add(window), window, sel, latEx, errEx)
	}()
	wg.Wait()
	if errBefore != nil || errAfter != nil {
		return false, false, nil
	}
	faulty, ev = judgeDeployment(before, after, window)
	return true, faulty, ev
}

// runLimited runs the jobs with at most deployQueryLimit at a time.
func runLimited(jobs []func()) {
	gate := make(chan struct{}, deployQueryLimit)
	var wg sync.WaitGroup
	for _, job := range jobs {
		wg.Add(1)
		gate <- struct{}{}
		go func(job func()) {
			defer wg.Done()
			defer func() { <-gate }()
			job()
		}(job)
	}
	wg.Wait()
}

// serviceDeployments are a service's versions in the range with their figures
// and, for the latest deployments, the faulty check. sel selects the service
// (not a version), latEx and errEx are the page's exclusions. Best effort: a
// service the image metric does not know has none.
func (s *Service) serviceDeployments(ctx context.Context, w Workspace, name string, group bool, r Range, sel, latEx, errEx []string) []ServiceDeployment {
	out := []ServiceDeployment{}
	images, err := s.ImageVersions(ctx, w, r)
	if err != nil {
		return out
	}
	versions := images.versionsOf(name, group)
	if len(versions) == 0 {
		return out
	}
	now := s.endOf(r)
	rangeStart := now.Add(-r.Duration)
	rows := make([]ServiceDeployment, len(versions))
	var jobs []func()
	judged := 0
	for i := len(versions) - 1; i >= 0; i-- {
		v := versions[i]
		row := &rows[i]
		*row = ServiceDeployment{Service: name, Version: v.Version, Source: v.Source, At: v.FirstSeen, FirstSeen: v.FirstSeen, LastSeen: v.LastSeen,
			Deployed: v.Deployed, Pods: v.Pods}
		var next *VersionRow
		if i+1 < len(versions) {
			next = &versions[i+1]
		}
		// The figures of the time the version ran.
		if len(versions)-i <= maxFiguresPerService {
			start, end := v.FirstSeen, now
			if start.Before(rangeStart) {
				start = rangeStart
			}
			switch {
			case next != nil && next.FirstSeen.Before(end):
				end = next.FirstSeen
			case next == nil && v.LastSeen.Before(now.Add(-currentWithin)):
				end = v.LastSeen
			}
			if span := end.Sub(start); span >= 2*time.Minute {
				jobs = append(jobs, func() {
					got, err := s.stat(ctx, w, end, figuresWindow(span), sel, latEx, errEx)
					if err != nil {
						return
					}
					if got.rps != nil {
						row.Requests = number(math.Round(*got.rps * span.Seconds()))
					}
					row.ErrorPct, row.P95Ms = got.errorPct, got.p95Ms
				})
			}
		}
		if v.Deployed && judged < maxJudgedPerService {
			judged++
			jobs = append(jobs, func() {
				row.Checked, row.Faulty, row.Evidence = s.judgeVersion(ctx, w, v, next, now, sel, latEx, errEx)
			})
		}
	}
	runLimited(jobs)
	// Newest first, as people read a deployment list.
	for i := len(rows) - 1; i >= 0; i-- {
		out = append(out, rows[i])
	}
	return out
}

// DeploymentChecks is the workspace's latest deployments, judged.
type DeploymentChecks struct {
	// Checked is how many deployments were compared.
	Checked int `json:"checked"`
	// Faulty are the ones that got worse, newest first.
	Faulty []ServiceDeployment `json:"faulty"`
}

// DeploymentChecks judges the newest deployments of every service in the
// workspace, with the page-wide exclusions (probes, long polls); the service
// page judges its own with that service's health checks left out too.
// DeploymentChecks is read through shared (shared.go).
func (s *Service) DeploymentChecks(ctx context.Context, w Workspace, r Range) (*DeploymentChecks, error) {
	key := "deployment-checks|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.deploymentChecksRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*DeploymentChecks), nil
}

func (s *Service) deploymentChecksRead(ctx context.Context, w Workspace, r Range) (*DeploymentChecks, error) {
	images, err := s.ImageVersions(ctx, w, r)
	if err != nil {
		return nil, err
	}
	now := s.endOf(r)
	type candidate struct {
		v    VersionRow
		next *VersionRow
	}
	var candidates []candidate
	for _, versions := range images.Versions {
		for i := range versions {
			if !versions[i].Deployed {
				continue
			}
			c := candidate{v: versions[i]}
			if i+1 < len(versions) {
				c.next = &versions[i+1]
			}
			if _, ok := judgeWindow(c.v, c.next, now); ok {
				candidates = append(candidates, c)
			}
		}
	}
	sort.Slice(candidates, func(i, j int) bool {
		if !candidates[i].v.FirstSeen.Equal(candidates[j].v.FirstSeen) {
			return candidates[i].v.FirstSeen.After(candidates[j].v.FirstSeen)
		}
		return candidates[i].v.Service < candidates[j].v.Service
	})
	if len(candidates) > maxJudgedPerWorkspace {
		candidates = candidates[:maxJudgedPerWorkspace]
	}
	rows := make([]ServiceDeployment, len(candidates))
	var jobs []func()
	for i := range candidates {
		c, row := candidates[i], &rows[i]
		jobs = append(jobs, func() {
			*row = ServiceDeployment{Service: c.v.Service, Version: c.v.Version, Source: c.v.Source, At: c.v.FirstSeen, FirstSeen: c.v.FirstSeen,
				LastSeen: c.v.LastSeen, Deployed: true, Pods: c.v.Pods}
			row.Checked, row.Faulty, row.Evidence = s.judgeVersion(ctx, w, c.v, c.next, now, []string{serviceLabel(c.v.Service)}, latencyExclusions(), errorExclusions())
		})
	}
	runLimited(jobs)
	out := &DeploymentChecks{Faulty: []ServiceDeployment{}}
	for _, row := range rows {
		if row.Checked {
			out.Checked++
		}
		if row.Faulty {
			out.Faulty = append(out.Faulty, row)
		}
	}
	return out, nil
}

// evidenceText is the one-line form of a faulty deployment's evidence.
func (d ServiceDeployment) evidenceText() string {
	if d.Evidence == nil || len(d.Evidence.Reasons) == 0 {
		return ""
	}
	text := ""
	for i, reason := range d.Evidence.Reasons {
		if i > 0 {
			text += "; "
		}
		text += reason
	}
	return fmt.Sprintf("%s in the %d minutes after it started, against the %d before", text, d.Evidence.WindowMinutes, int(faultWindow/time.Minute))
}
