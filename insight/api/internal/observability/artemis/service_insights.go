package artemis

import (
	"context"
	"crypto/sha1"
	"encoding/hex"
	"fmt"
	"log/slog"
	"math"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Phase 15.1: the service page leads with what is wrong. One answer holding
// the findings (deterministic rules over what the page already reads plus a
// few small reads), the HTTP status classes, and the Apdex. Every source is
// read in parallel; one that fails is listed in Unavailable and the rest still
// answer. Nothing here shows an address or a raw error message.

// Thresholds of the findings. Each rule is documented where it is applied.
const (
	// insightMinRPS: an endpoint or dependency below this rate (one request per
	// 20 seconds) is too quiet for a five-minute figure to mean anything.
	insightMinRPS = 0.05
	// Slower endpoint: p95 at least 1.5x the same five minutes one range
	// earlier and at least 100 ms more; critical at 3x and a p95 of 1 s.
	insightSlowRatio, insightSlowDeltaMs        = 1.5, 100.0
	insightSlowCriticalRatio, insightSlowCritMs = 3.0, 1000.0
	// Failing endpoint: warning from 1 % errors, critical from 5 % and 2
	// points above the range before.
	insightErrWarn, insightErrCritical, insightErrRise = 1.0, 5.0, 2.0
	// Service error rate step: at least 50 requests in the range, a rate of 1 %
	// or more, twice the range before and 1 point more; critical at 10 % and
	// 5 points more.
	insightStepMinRequests                             = 50.0
	insightStepWarn, insightStepRatio, insightStepRise = 1.0, 2.0, 1.0
	insightStepCritical, insightStepCriticalRise       = 10.0, 5.0
	// Dependency: 5 % failing or a p95 of 1 s, and worse than the first half of
	// the range (errors +1 point, p95 +10 %) when the range tells; critical at
	// 20 % or 5 s.
	insightDepErr, insightDepP95Ms               = 5.0, 1000.0
	insightDepErrCritical, insightDepP95Critical = 20.0, 5000.0
	// New errors: an issue absent from the range before, with at least 2 spans
	// still arriving in the last quarter of the range; critical from 100.
	insightNewErrorMin, insightNewErrorCritical = 2, 100
	// A version first seen less than this before a finding is its suspect.
	insightVersionWindow = 30 * time.Minute
	// How many findings of one kind and in all.
	insightMaxPerKind, insightMaxFindings = 3, 12
	// Apdex: satisfied under 500 ms, tolerating under four times that.
	apdexSatisfiedMs, apdexToleratingMs = 500, 2000
)

// FindingTarget says what a finding opens. Type is endpoint, trace, dependency,
// pod, service, error or version.
type FindingTarget struct {
	Type      string `json:"type"`
	ID        string `json:"id,omitempty"`
	Name      string `json:"name,omitempty"`
	Namespace string `json:"namespace,omitempty"`
	// Search is a trace search (the Traces tab's syntax) that lists the requests behind it.
	Search string `json:"search,omitempty"`
}

// Finding is one thing worth looking at.
type Finding struct {
	ID       string `json:"id"`
	Severity string `json:"severity"` // critical, warning, info
	Kind     string `json:"kind"`
	Title    string `json:"title"`
	Detail   string `json:"detail"`
	Evidence string `json:"evidence"`
	// Target is what the finding is about; Trace is a sample request behind it
	// when one was found.
	Target    FindingTarget  `json:"target"`
	Trace     *FindingTarget `json:"trace,omitempty"`
	StartedAt *time.Time     `json:"started_at,omitempty"`

	score float64
	slow  float64 // the endpoint's p95 in ms, for the sample trace search
}

// StatusEndpoint is an operation answering with a 4xx or 5xx.
type StatusEndpoint struct {
	Endpoint string `json:"endpoint"`
	// DisplayName is Endpoint for people (see EndpointRow.DisplayName).
	DisplayName string  `json:"display_name"`
	Code        string  `json:"code"`
	Class       string  `json:"class"`
	RPS         float64 `json:"rps"`
	Requests    float64 `json:"requests"`
}

// StatusCodes are the requests per second by HTTP status class.
type StatusCodes struct {
	Series []NamedSeries `json:"series"`
	// Capped is true when the figures cover the newest 7 days of a longer range.
	Capped bool `json:"capped"`
	// CoveredFrom is set when the trace store answered only for the later part
	// of the range (its metrics begin when the hub started keeping them): the
	// series start there instead of showing zeros it never measured.
	CoveredFrom *time.Time `json:"covered_from,omitempty"`
}

// coveredFrom is the first step at which any series has a value; a store
// that keeps recent data only answers zeros before it. Nil when the first
// step already has data, or when nothing has.
func coveredFrom(sets ...[]Series) (int64, bool) {
	first, earliest := int64(math.MaxInt64), int64(math.MaxInt64)
	for _, series := range sets {
		for _, se := range series {
			for _, p := range se.Points {
				if p.T < earliest {
					earliest = p.T
				}
				if p.V > 0 && !math.IsNaN(p.V) && !math.IsInf(p.V, 0) && p.T < first {
					first = p.T
				}
			}
		}
	}
	if first == math.MaxInt64 || first <= earliest {
		return 0, false
	}
	return first, true
}

// trimBefore drops the points before t.
func trimBefore(series []Series, t int64) []Series {
	out := make([]Series, 0, len(series))
	for _, se := range series {
		kept := se
		kept.Points = nil
		for _, p := range se.Points {
			if p.T >= t {
				kept.Points = append(kept.Points, p)
			}
		}
		out = append(out, kept)
	}
	return out
}

// Apdex is the satisfaction score of the range, T = 500 ms.
type Apdex struct {
	Score      *float64 `json:"score"`
	Satisfied  float64  `json:"satisfied"`
	Tolerating float64  `json:"tolerating"`
	Total      float64  `json:"total"`
	TMs        int      `json:"t_ms"`
	// Previous is the score of the range before; Series is the score over time.
	Previous *float64 `json:"previous"`
	Series   []Point  `json:"series"`
}

// ServiceInsights is the top of the service page.
type ServiceInsights struct {
	Workspace   Workspace `json:"workspace"`
	Range       string    `json:"range"`
	GeneratedAt time.Time `json:"generated_at"`
	Service     string    `json:"service"`
	Findings    []Finding `json:"findings"`
	// Checked names what was read; Unavailable what could not be.
	Checked            []string         `json:"checked"`
	Unavailable        []string         `json:"unavailable"`
	StatusCodes        *StatusCodes     `json:"status_codes"`
	TopStatusEndpoints []StatusEndpoint `json:"top_status_endpoints"`
	Apdex              *Apdex           `json:"apdex"`
	// Pending names the sources still being read: a finding from one of them
	// may still come.
	Pending []string `json:"pending,omitempty"`
}

func findingID(kind string, parts ...string) string {
	sum := sha1.Sum([]byte(kind + "\x00" + strings.Join(parts, "\x00")))
	return kind + "-" + hex.EncodeToString(sum[:5])
}

func fmtMs(ms float64) string {
	if ms >= 1000 {
		return strconv.FormatFloat(math.Round(ms/100)/10, 'f', -1, 64) + " s"
	}
	return strconv.FormatFloat(math.Round(ms), 'f', -1, 64) + " ms"
}

func fmtPct(p float64) string { return strconv.FormatFloat(math.Round(p*10)/10, 'f', -1, 64) + " %" }

func fmtRate(r float64) string {
	if r >= 10 {
		return strconv.FormatFloat(math.Round(r), 'f', -1, 64) + " req/s"
	}
	return strconv.FormatFloat(math.Round(r*100)/100, 'f', -1, 64) + " req/s"
}

func val(v *float64) (float64, bool) {
	if v == nil || math.IsNaN(*v) || math.IsInf(*v, 0) {
		return 0, false
	}
	return *v, true
}

// endpointFindings applies rules a and b to the operations of the last five
// minutes against the same five minutes one range earlier. Long polls leave
// the latency rule (they wait on purpose) and probes were already taken out.
func endpointFindings(rows []EndpointRow) []Finding {
	out := []Finding{}
	for _, row := range rows {
		if row.Probe || row.HealthCheck {
			continue
		}
		rps, ok := val(row.RPS)
		if !ok || rps < insightMinRPS {
			continue
		}
		target := FindingTarget{Type: "endpoint", Name: row.Name}
		if p95, ok := val(row.P95Ms); ok && !row.LongPoll {
			if prev, ok := val(row.PrevP95Ms); ok && prev > 0 && p95 >= prev*insightSlowRatio && p95-prev >= insightSlowDeltaMs {
				f := Finding{ID: findingID("endpoint-slower", row.Name), Severity: "warning", Kind: "endpoint_slower", Target: target,
					Title:    displayOf(row) + " got slower",
					Detail:   "The 95th percentile of this operation rose compared with the same five minutes one range earlier.",
					Evidence: fmt.Sprintf("p95 %s, was %s · %s", fmtMs(p95), fmtMs(prev), fmtRate(rps)),
					score:    p95 / prev, slow: p95}
				f.Target.Search = `resource:` + quote(row.Name)
				if p95/prev >= insightSlowCriticalRatio && p95 >= insightSlowCritMs {
					f.Severity = "critical"
					f.score += 100
				}
				out = append(out, f)
			}
		}
		if errPct, ok := val(row.ErrorPct); ok && errPct >= insightErrWarn {
			prev, _ := val(row.PrevErrorPct)
			f := Finding{ID: findingID("endpoint-failing", row.Name), Severity: "warning", Kind: "endpoint_failing", Target: target,
				Title:    displayOf(row) + " is failing",
				Detail:   "A share of this operation's requests ended in an error.",
				Evidence: fmt.Sprintf("%s failing, was %s · %s", fmtPct(errPct), fmtPct(prev), fmtRate(rps)),
				score:    errPct}
			f.Target.Search = `resource:` + quote(row.Name) + ` status:error`
			if errPct >= insightErrCritical && errPct >= prev+insightErrRise {
				f.Severity = "critical"
				f.score += 100
			}
			out = append(out, f)
		}
	}
	return out
}

// displayOf is the name a finding shows for an operation.
func displayOf(row EndpointRow) string {
	if row.DisplayName != "" {
		return row.DisplayName
	}
	return row.Name
}

// stepData are the service's error totals over the range and the range before.
type stepData struct {
	errors, requests, prevErrors, prevRequests float64
}

func (d stepData) pct() (cur, prev float64, ok bool) {
	if d.requests <= 0 {
		return 0, 0, false
	}
	cur = 100 * d.errors / d.requests
	if d.prevRequests > 0 {
		prev = 100 * d.prevErrors / d.prevRequests
	}
	return cur, prev, true
}

// stepFinding is rule c: the service's error rate over the range against the
// range before it. A service with no traffic a range ago counts as 0 %.
func stepFinding(service string, d stepData) []Finding {
	cur, prev, ok := d.pct()
	if !ok || d.requests < insightStepMinRequests || cur < insightStepWarn || cur < prev*insightStepRatio || cur < prev+insightStepRise {
		return nil
	}
	f := Finding{ID: findingID("error-rate", service), Severity: "warning", Kind: "error_rate_step", Target: FindingTarget{Type: "service", Name: service},
		Title:    "Error rate rose",
		Detail:   "The share of failing requests is higher than in the range before this one.",
		Evidence: fmt.Sprintf("%s failing, was %s · %s requests", fmtPct(cur), fmtPct(prev), strconv.FormatFloat(math.Round(d.requests), 'f', -1, 64)),
		score:    cur - prev}
	if cur >= insightStepCritical && cur >= prev+insightStepCriticalRise {
		f.Severity = "critical"
		f.score += 100
	}
	return []Finding{f}
}

// issueFindings is rule d: error issues of this service that did not exist in
// the range before (or, when that cannot be read, first appeared after the
// start of this one, and not merely since the data began) and are still arriving.
func issueFindings(service string, group bool, issues []Issue, prev map[string]bool, prevKnown bool, start, end time.Time) []Finding {
	out := []Finding{}
	quarter := end.Add(-end.Sub(start) / 4)
	for _, issue := range issues {
		if !(issue.Service == service || group && ServiceGroup(issue.Service) == service) {
			continue
		}
		if issue.Count < insightNewErrorMin || issue.LastSeen.Before(quarter) {
			continue
		}
		if prevKnown {
			if prev[issue.ID] {
				continue
			}
		} else if issue.SinceCoverage || issue.FirstSeen.Before(start.Add(end.Sub(start)/10)) {
			// Without a measured range before, an issue seen from the first
			// moment of measuring (or of this range) only says data began.
			continue
		}
		seen := issue.FirstSeen
		evidence := fmt.Sprintf("%d errors", issue.Count)
		if issue.HTTPStatus != "" {
			evidence += " · HTTP " + issue.HTTPStatus
		}
		f := Finding{ID: findingID("new-error", issue.ID), Severity: "warning", Kind: "new_error", StartedAt: &seen,
			Target:   FindingTarget{Type: "error", ID: issue.ID, Name: issue.Operation},
			Title:    "New errors in " + issue.Operation,
			Detail:   "This error did not occur in the range before this one and is still happening.",
			Evidence: evidence + " · first seen " + seen.UTC().Format("15:04 UTC"),
			score:    float64(issue.Count)}
		if issue.Count >= insightNewErrorCritical {
			f.Severity = "critical"
			f.score += 100
		}
		out = append(out, f)
	}
	return out
}

// firstHalfMean is the mean of the first half of a trend, the baseline a
// dependency is compared with; false when the trend is too short to tell.
func firstHalfMean(points []Point) (float64, bool) {
	if len(points) < 4 {
		return 0, false
	}
	sum, n := 0.0, 0
	for _, p := range points[:len(points)/2] {
		if !math.IsNaN(p.V) && !math.IsInf(p.V, 0) {
			sum += p.V
			n++
		}
	}
	if n == 0 {
		return 0, false
	}
	return sum / float64(n), true
}

// dependencyFindings is rule e over the resolved downstream rows.
func dependencyFindings(rows []DependencyRow) []Finding {
	out := []Finding{}
	for _, row := range rows {
		if row.Kind == PeerLocal || row.Kind == PeerKubernetes || row.Kind == PeerTelemetry {
			continue
		}
		rps, ok := val(row.RPS)
		if !ok || rps < insightMinRPS {
			continue
		}
		target := FindingTarget{Type: "dependency", ID: row.ID, Name: row.Service}
		if errPct, ok := val(row.ErrorPct); ok && errPct >= insightDepErr {
			prev, known := firstHalfMean(row.ErrTrend)
			if !known || errPct >= prev+1 {
				f := Finding{ID: findingID("dependency-failing", row.ID), Severity: "warning", Kind: "dependency_failing", Target: target,
					Title:    row.Service + " is failing",
					Detail:   "Calls to this dependency are failing.",
					Evidence: fmt.Sprintf("%s of calls failing%s · %s", fmtPct(errPct), baseline(prev, known, fmtPct), fmtRate(rps)),
					score:    errPct}
				if errPct >= insightDepErrCritical {
					f.Severity = "critical"
					f.score += 100
				}
				out = append(out, f)
			}
		}
		if p95, ok := val(row.P95Ms); ok && p95 >= insightDepP95Ms {
			prev, known := firstHalfMean(row.P95Trend)
			if !known || p95 >= prev*1.1 {
				f := Finding{ID: findingID("dependency-slow", row.ID), Severity: "warning", Kind: "dependency_slow", Target: target,
					Title:    row.Service + " is slow",
					Detail:   "Calls to this dependency take long, which adds to this service's own latency.",
					Evidence: fmt.Sprintf("p95 %s%s · %s", fmtMs(p95), baseline(prev, known, fmtMs), fmtRate(rps)),
					score:    p95 / 1000}
				if p95 >= insightDepP95Critical {
					f.Severity = "critical"
					f.score += 100
				}
				out = append(out, f)
			}
		}
	}
	return out
}

func baseline(prev float64, known bool, format func(float64) string) string {
	if !known {
		return ""
	}
	return ", was " + format(prev)
}

// sloFinding is rule f: the budget the service's objective allows. A fast
// burn or a spent budget is critical; under a quarter left is information.
func sloFinding(service string, row *SLORow) []Finding {
	if row == nil || row.Status == "ok" || row.Status == "no-data" || row.Status == "" {
		return nil
	}
	f := Finding{ID: findingID("slo", service), Kind: "slo_burn", Target: FindingTarget{Type: "service", Name: service}, score: 50}
	budget := ""
	if b, ok := val(row.AvailabilityBudget); ok {
		budget = budgetText("availability", b)
	} else if b, ok := val(row.LatencyBudget); ok {
		budget = budgetText("latency", b)
	}
	burn := ""
	if b, ok := val(row.Burn1h); ok && b >= 1 {
		burn = fmt.Sprintf("1 h burn %s", strconv.FormatFloat(math.Round(b*10)/10, 'f', -1, 64)+"x")
	} else if b, ok := val(row.SlowBurn1h); ok && b >= 1 {
		burn = fmt.Sprintf("1 h slow burn %s", strconv.FormatFloat(math.Round(b*10)/10, 'f', -1, 64)+"x")
	}
	f.Evidence = strings.Trim(strings.Join(nonEmpty(budget, burn), " · "), " ")
	switch row.Status {
	case "breached":
		f.Severity, f.Title = "critical", "Objective breached"
		f.Detail = fmt.Sprintf("The %s error budget of this service's objective is spent; the last hour alone can still look healthy.", windowText(row.Target.WindowDays))
	case "burning":
		f.Severity, f.Title = "critical", "Budget burning fast"
		f.Detail = "The error budget is being spent fast enough to run out within days."
	default:
		f.Severity, f.Title = "info", "Little budget left"
		f.Detail = "Less than a quarter of the objective's error budget is left."
		f.score = 0
	}
	return []Finding{f}
}

// windowText names the objective's window, so a spent budget is not read against the 1 h figures beside it.
func windowText(days int) string {
	if days <= 0 {
		return "window's"
	}
	return fmt.Sprintf("%d-day", days)
}

func nonEmpty(items ...string) []string {
	out := []string{}
	for _, item := range items {
		if item != "" {
			out = append(out, item)
		}
	}
	return out
}

// podSignal is a pod of the service that restarted or had a process killed
// for memory inside the range.
type podSignal struct {
	Namespace, Pod string
	Restarts, OOM  float64
}

// podFindings is rule g, one finding per pod, the worst first.
func podFindings(pods []podSignal) []Finding {
	out := []Finding{}
	for _, p := range pods {
		restarts, oom := math.Round(p.Restarts), math.Round(p.OOM)
		if restarts <= 0 && oom <= 0 {
			continue
		}
		f := Finding{ID: findingID("pod", p.Namespace, p.Pod), Kind: "pod_restarts", Target: FindingTarget{Type: "pod", Name: p.Pod, Namespace: p.Namespace}}
		parts := []string{}
		if restarts > 0 {
			parts = append(parts, fmt.Sprintf("%s restarts", trimFloat(restarts)))
		}
		if oom > 0 {
			parts = append(parts, fmt.Sprintf("%s memory kills", trimFloat(oom)))
		}
		f.Evidence = strings.Join(parts, " · ")
		f.Severity, f.score = "info", restarts+oom*3
		switch {
		case oom > 0:
			f.Kind, f.Severity, f.Title = "pod_oom", "warning", "Pod "+p.Pod+" ran out of memory"
			f.Detail = "A process in this pod was killed for exceeding its memory limit."
		case restarts >= 3:
			f.Severity, f.Title = "warning", "Pod "+p.Pod+" keeps restarting"
			f.Detail = "A container of this pod restarted several times in this range."
		default:
			f.Title = "Pod " + p.Pod + " restarted"
			f.Detail = "A container of this pod restarted in this range."
		}
		out = append(out, f)
	}
	return out
}

// versionFindings is rule h: when something above is wrong and a version of
// the service appeared shortly before it started, that version is a suspect.
// A finding with a start time is matched within 30 minutes before it; one
// from the last five minutes (no start) within an hour before the range ends.
func versionFindings(service string, versions []VersionRow, found []Finding, end time.Time) []Finding {
	suspect := func(started time.Time, window time.Duration) *VersionRow {
		var best *VersionRow
		for i := range versions {
			v := &versions[i]
			if v.Service != service || !v.Deployed || v.Version == "" || v.FirstSeen.After(started) || started.Sub(v.FirstSeen) > window {
				continue
			}
			if best == nil || v.FirstSeen.After(best.FirstSeen) {
				best = v
			}
		}
		return best
	}
	for _, f := range found {
		if f.Severity == "info" {
			continue
		}
		started, window := end, time.Hour
		if f.StartedAt != nil {
			started, window = *f.StartedAt, insightVersionWindow
		}
		if v := suspect(started, window); v != nil {
			first := v.FirstSeen
			return []Finding{{ID: findingID("version", v.Version), Severity: "info", Kind: "version_change", StartedAt: &first,
				Target:   FindingTarget{Type: "version", Name: v.Version},
				Title:    "Version " + v.Version + " rolled out before this",
				Detail:   "A new version of this service started serving shortly before the problems above, so it is the first thing to check.",
				Evidence: "first seen " + v.FirstSeen.UTC().Format("15:04 UTC")}}
		}
	}
	return nil
}

// faultyDeploymentFindings is rule i: a deployment that made the service
// worse (error rate or p95 against the half hour before it), critical.
func faultyDeploymentFindings(rows []ServiceDeployment) []Finding {
	out := []Finding{}
	for _, d := range rows {
		if !d.Faulty {
			continue
		}
		first := d.FirstSeen
		out = append(out, Finding{ID: findingID("faulty_deployment", d.Version), Severity: "critical", Kind: "faulty_deployment", StartedAt: &first,
			Target:   FindingTarget{Type: "version", Name: d.Version},
			Title:    "Version " + d.Version + " made the service worse",
			Detail:   "Since this version started running, the service fails or answers more slowly than it did just before. Check what changed in it, and roll it back if the problem is serious.",
			Evidence: d.evidenceText(), score: 100})
	}
	return out
}

func hasFindingFor(found []Finding, version string) bool {
	for _, f := range found {
		if f.Target.Name == version {
			return true
		}
	}
	return false
}

// rankFindings orders by severity, then by how far past its threshold each
// went, and keeps at most insightMaxPerKind of a kind and insightMaxFindings.
func rankFindings(all []Finding) []Finding {
	rank := map[string]int{"critical": 0, "warning": 1, "info": 2}
	sort.SliceStable(all, func(i, j int) bool {
		if rank[all[i].Severity] != rank[all[j].Severity] {
			return rank[all[i].Severity] < rank[all[j].Severity]
		}
		if all[i].score != all[j].score {
			return all[i].score > all[j].score
		}
		return all[i].ID < all[j].ID
	})
	perKind := map[string]int{}
	out := []Finding{}
	for _, f := range all {
		if perKind[f.Kind] >= insightMaxPerKind || len(out) >= insightMaxFindings {
			continue
		}
		perKind[f.Kind]++
		out = append(out, f)
	}
	return out
}

// errPctOver is a service's error and request totals over the range, optionally
// one range earlier. Probes are left out, as the service's own error rate does.
func insightTotals(w Workspace, sel []string, r Range, prev bool, noise *noiseSet) (errs, reqs string) {
	offset := ""
	if prev {
		offset = " offset " + promDuration(r.Duration)
	}
	sel = withMatchers(sel, errorExclusionsFor(noise))
	errs = fmt.Sprintf("sum(%s)", callIncrease(callsMetric, apmSelector(w, withMatchers(sel, []string{errorSpans})...), "", r.Duration, offset))
	reqs = fmt.Sprintf("sum(%s)", callIncrease(callsMetric, apmSelector(w, sel...), "", r.Duration, offset))
	return errs, reqs
}

func scalar(samples []Sample) float64 {
	for _, s := range samples {
		if !math.IsNaN(s.Value) && !math.IsInf(s.Value, 0) {
			return s.Value
		}
	}
	return 0
}

// apdexExpr counts requests at most le seconds, or all of them when le is "".
func apdexExpr(w Workspace, sel []string, window time.Duration, offset, le string, rate bool, noise *noiseSet) string {
	metric, matchers := strings.TrimSuffix(durationMetric, "_bucket")+"_count", withMatchers(sel, latencyExclusionsFor(noise))
	if le != "" {
		// Only a request that did not fail can be satisfied or tolerating:
		// an error is frustrated however fast it was (the Apdex rule).
		metric, matchers = durationMetric, append(matchers, "le="+quote(le), okSpans)
	}
	selector := apmSelector(w, matchers...)
	expr := "sum(" + spanRate(metric, selector, "", window) + ")"
	if !rate {
		increase, _ := spanIncreaseAt(metric, selector, "", window, offset)
		expr = "sum(" + increase + ")"
	}
	if le != "" {
		// Every request failed: none satisfied, which is 0, not no answer.
		expr = "(" + expr + " or vector(0))"
	}
	return expr
}

func apdexScore(satisfied, within4T, total float64) (float64, bool) {
	if total <= 0 {
		return 0, false
	}
	return (satisfied + (within4T-satisfied)/2) / total, true
}

// statusClass maps an HTTP status code to 2xx..5xx; "" for anything else.
func statusClass(code string) string {
	if len(code) == 3 && code[0] >= '2' && code[0] <= '5' && strings.Trim(code, "0123456789") == "" {
		return string(code[0]) + "xx"
	}
	return ""
}

const statusCodeKey = "span.http.response.status_code"
const statusCodeOldKey = "span.http.status_code"

func statusCodeOf(labels map[string]string) string {
	if c := spanLabel(labels, statusCodeKey); c != "" {
		return c
	}
	return spanLabel(labels, statusCodeOldKey)
}

func meanRate(points []Point) float64 {
	if len(points) == 0 {
		return 0
	}
	sum := 0.0
	for _, p := range points {
		sum += p.V
	}
	return sum / float64(len(points))
}

// statusSeries sums the per-code series into one line per class.
func statusSeries(series []Series) []NamedSeries {
	byClass := map[string]map[int64]float64{}
	for _, se := range series {
		class := statusClass(statusCodeOf(se.Labels))
		if class == "" {
			continue
		}
		if byClass[class] == nil {
			byClass[class] = map[int64]float64{}
		}
		for _, p := range se.Points {
			if !math.IsNaN(p.V) && !math.IsInf(p.V, 0) {
				byClass[class][p.T] += p.V
			}
		}
	}
	out := []NamedSeries{}
	for _, class := range []string{"2xx", "3xx", "4xx", "5xx"} {
		points := byClass[class]
		if len(points) == 0 {
			continue
		}
		line := NamedSeries{Name: class, Points: make([]Point, 0, len(points))}
		total := 0.0
		for t, v := range points {
			line.Points = append(line.Points, Point{T: t, V: v})
			total += v
		}
		if total <= 0 {
			continue
		}
		sort.Slice(line.Points, func(i, j int) bool { return line.Points[i].T < line.Points[j].T })
		out = append(out, line)
	}
	return out
}

// topStatusEndpoints lists the operations answering 4xx and 5xx most. Long
// polls and probes are left out, as everywhere else.
func topStatusEndpoints(series []Series, span time.Duration, noise *noiseSet) []StatusEndpoint {
	out := []StatusEndpoint{}
	for _, se := range series {
		name, code := spanLabel(se.Labels, "name"), statusCodeOf(se.Labels)
		class := statusClass(code)
		if name == "" || (class != "4xx" && class != "5xx") || noise.skips(name) {
			continue
		}
		rate := meanRate(se.Points)
		if rate <= 0 {
			continue
		}
		out = append(out, StatusEndpoint{Endpoint: name, DisplayName: serverDisplayName(name), Code: code, Class: class, RPS: rate, Requests: math.Round(rate * span.Seconds())})
	}
	sort.Slice(out, func(i, j int) bool {
		if (out[i].Class == "5xx") != (out[j].Class == "5xx") {
			return out[i].Class == "5xx"
		}
		if out[i].RPS != out[j].RPS {
			return out[i].RPS > out[j].RPS
		}
		return out[i].Endpoint+out[i].Code < out[j].Endpoint+out[j].Code
	})
	if len(out) > 10 {
		out = out[:10]
	}
	return out
}

type insightInputs struct {
	mu          sync.Mutex
	detail      *ServiceDetail
	step        stepData
	slo         *SLORow
	issues      []Issue
	prevIssues  map[string]bool
	prevKnown   bool
	pods        []podSignal
	versions    []VersionRow
	statusRows  []Series
	topRows     []Series
	apdex       *Apdex
	statusSpan  time.Duration
	statusCap   bool
	statusCov   *time.Time
	unavailable []string
	checked     []string
	pending     []string
	unknown     bool
}

func (in *insightInputs) done(name, label string, err error) {
	in.mu.Lock()
	defer in.mu.Unlock()
	for i, waiting := range in.pending {
		if waiting == label {
			in.pending = append(in.pending[:i:i], in.pending[i+1:]...)
			break
		}
	}
	if err == nil {
		in.checked = append(in.checked, label)
		return
	}
	in.unavailable = append(in.unavailable, name)
	if err == ErrUnknownService {
		in.unknown = true
	}
}

// ServiceInsightsOf answers the top of the service page. An unknown service is
// ErrUnknownService; an error is returned only when no source could be read.
func (s *Service) ServiceInsightsOf(ctx context.Context, w Workspace, name string, r Range, f ServiceFilter, targets map[string]SLOTarget) (*ServiceInsights, error) {
	if !ValidLabel(name) || !f.Valid() {
		return nil, ErrUnknownService
	}
	key := "service-insights|" + w.Key() + "|" + name + "|" + r.Key + "|" + f.Env + "|" + f.Version + "|" + targetsKey(targets)
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.serviceInsightsRead(ctx, w, name, r, f, targets, key) })
	if err != nil {
		return nil, err
	}
	return value.(*ServiceInsights), nil
}

func (s *Service) serviceInsightsRead(ctx context.Context, w Workspace, name string, r Range, f ServiceFilter, targets map[string]SLOTarget, key string) (*ServiceInsights, error) {
	group := s.isJobGroup(ctx, w, r, name)
	sel := append([]string{serviceLabelFor(name, group)}, f.matchers()...)
	noise := s.serviceNoise(ctx, w, name, group, r, sel)
	end := s.endOf(r)
	start := end.Add(-r.Duration)
	in := &insightInputs{}
	var wg sync.WaitGroup
	// The page shows each check as it lands: it used to wait for the slowest,
	// 10-35 s on a busy service (2026-12-23).
	started := make(chan struct{})
	run := func(source, label string, fn func() error) {
		wg.Add(1)
		in.mu.Lock()
		in.pending = append(in.pending, label)
		in.mu.Unlock()
		go func() {
			defer wg.Done()
			began := time.Now()
			err := fn()
			// The page waits for its slowest check: name the slow ones.
			if took := time.Since(began); took > 5*time.Second {
				slog.Default().InfoContext(ctx, "observability: insights: slow check", slog.String("service", name), slog.String("range", r.Key),
					slog.String("check", source), slog.Duration("took", took), slog.Bool("failed", err != nil))
			}
			in.done(source, label, err)
			<-started
			in.mu.Lock()
			defer in.mu.Unlock()
			if len(in.pending) > 0 && len(in.checked) > 0 && !in.unknown {
				publishPart(ctx, s.insightsFrom(w, name, group, r, noise, start, end, in))
			}
		}()
	}

	run("endpoints", "endpoints and dependencies", func() error {
		detail, err := s.ServiceDetailFor(ctx, w, name, r, f)
		if err == nil {
			in.mu.Lock()
			in.detail = detail
			in.mu.Unlock()
		}
		return err
	})
	run("error_rate", "error rate", func() error {
		b := s.newBatch(ctx, r)
		curErr, curReq := insightTotals(w, sel, r, false, noise)
		prevErr, prevReq := insightTotals(w, sel, r, true, noise)
		b.instant("err", curErr)
		b.instant("req", curReq)
		b.instant("err_prev", prevErr)
		b.instant("req_prev", prevReq)
		if err := b.wait(); err != nil {
			return err
		}
		in.mu.Lock()
		in.step = stepData{errors: scalar(b.samples["err"]), requests: scalar(b.samples["req"]), prevErrors: scalar(b.samples["err_prev"]), prevRequests: scalar(b.samples["req_prev"])}
		in.mu.Unlock()
		return nil
	})
	run("objective", "objective", func() error {
		page, err := s.SLOsWith(ctx, w, r, targets)
		if err != nil {
			return err
		}
		for i := range page.Services {
			if page.Services[i].Service == name {
				row := page.Services[i]
				in.mu.Lock()
				in.slo = &row
				in.mu.Unlock()
			}
		}
		return nil
	})
	run("errors", "new errors", func() error {
		known, prev := false, map[string]bool{}
		// Side by side: one after the other they were 6 s over a day (2026-12-23).
		var earlierRead sync.WaitGroup
		if r.Duration <= tempoMetricsMax {
			before := Range{Key: fmt.Sprintf("abs:%d-%d", start.Add(-r.Duration).Unix(), start.Unix()), Duration: r.Duration, Step: r.Step, Window: r.Window, End: start}
			earlierRead.Add(1)
			go func() {
				defer earlierRead.Done()
				// The range before counts only when the trace store measured all of
				// it: an error absent from a stretch nobody measured is not new.
				if earlier, perr := s.Errors(ctx, w, before); perr == nil && earlier.CoveredFrom == nil && earlier.measured {
					known = true
					for _, issue := range earlier.Issues {
						prev[issue.ID] = true
					}
				}
			}()
		}
		page, err := s.Errors(ctx, w, r)
		earlierRead.Wait()
		if err != nil {
			return err
		}
		in.mu.Lock()
		in.issues, in.prevIssues, in.prevKnown = page.Issues, prev, known
		in.mu.Unlock()
		return nil
	})
	run("pods", "pods", func() error {
		tagMatch := "service=" + quote(name)
		if group {
			tagMatch = "service=~" + quote(jobRunPattern(name))
		}
		scope := fmt.Sprintf("group by (cluster, namespace, pod) (artemis_pod_tags{cluster=%s,project=%s,%s})", quote(w.Cluster), quote(w.Project), tagMatch)
		b := s.newBatch(ctx, r)
		b.instant("restarts", fmt.Sprintf("(sum by (cluster, namespace, pod) (%s)) * on (cluster, namespace, pod) group_left() %s > 0",
			restartsOver(w, r.Duration), scope))
		b.instant("oom", fmt.Sprintf("(sum by (cluster, namespace, pod) (%s)) * on (cluster, namespace, pod) group_left() %s > 0",
			oomKills(w, r.Duration, b.days()), scope))
		if err := b.wait(); err != nil {
			return err
		}
		pods := map[string]*podSignal{}
		add := func(samples []Sample, oom bool) {
			for _, sample := range samples {
				k := podKey(sample.Labels)
				p := pods[k]
				if p == nil {
					p = &podSignal{Namespace: sample.Labels["namespace"], Pod: sample.Labels["pod"]}
					pods[k] = p
				}
				if oom {
					p.OOM += sample.Value
				} else {
					p.Restarts += sample.Value
				}
			}
		}
		add(b.samples["restarts"], false)
		add(b.samples["oom"], true)
		list := []podSignal{}
		for _, p := range pods {
			list = append(list, *p)
		}
		in.mu.Lock()
		in.pods = list
		in.mu.Unlock()
		return nil
	})
	run("versions", "versions", func() error {
		page, err := s.Deployments(ctx, w, r)
		if err != nil {
			return err
		}
		in.mu.Lock()
		in.versions = page.Versions
		in.mu.Unlock()
		return nil
	})
	run("status_codes", "status codes", func() error {
		if s.lt == nil {
			return ErrLogsUnavailable
		}
		span := r.Duration
		in.mu.Lock()
		in.statusCap = span > tempoMetricsMax
		in.mu.Unlock()
		if span > tempoMetricsMax {
			span = tempoMetricsMax
		}
		from := end.Add(-span)
		// The page shows the other checks meanwhile: at 10 s a week of a busy
		// service was given up on (2026-12-23).
		ctx, cancel := context.WithTimeout(ctx, 25*time.Second)
		defer cancel()
		base := "{ " + traceQLWorkspace(w) + " && " + traceServiceCond(name, group) + " && kind=server"
		exclude := traceQLExclusionFor(noise)
		classes, err := s.lt.TempoMetrics(ctx, base+exclude+" } | rate() by ("+statusCodeKey+", "+statusCodeOldKey+")", from, end, stepFor(span))
		if err != nil {
			return err
		}
		top, topErr := s.lt.TempoMetrics(ctx, base+" && "+statusCodeKey+" >= 400"+exclude+" } | rate() by (name, "+statusCodeKey+")", from, end, stepFor(span))
		if topErr != nil {
			top = nil
		}
		// The trace store may hold no metrics for the early part of a long range.
		cov := coverageNote(s.tempoCoverage(ctx, w, from, end), from, stepFor(span))
		if cov != nil {
			classes, top = trimBefore(classes, cov.Unix()), trimBefore(top, cov.Unix())
		}
		in.mu.Lock()
		in.statusRows, in.topRows, in.statusSpan, in.statusCov = classes, top, span, cov
		in.mu.Unlock()
		return nil
	})
	run("apdex", "Apdex", func() error {
		b := s.newBatch(ctx, r)
		offset := " offset " + promDuration(r.Duration)
		satisfied, tolerating := leValue(apdexSatisfiedMs), leValue(apdexToleratingMs)
		for _, p := range []struct{ suffix, off string }{{"", ""}, {"_prev", offset}} {
			b.instant("sat"+p.suffix, apdexExpr(w, sel, r.Duration, p.off, satisfied, false, noise))
			b.instant("tol"+p.suffix, apdexExpr(w, sel, r.Duration, p.off, tolerating, false, noise))
			b.instant("all"+p.suffix, apdexExpr(w, sel, r.Duration, p.off, "", false, noise))
		}
		b.rangeQuery("series", fmt.Sprintf("(%s + %s) / 2 / %s", apdexExpr(w, sel, r.Window, "", satisfied, true, noise), apdexExpr(w, sel, r.Window, "", tolerating, true, noise), apdexExpr(w, sel, r.Window, "", "", true, noise)))
		if err := b.wait(); err != nil {
			return err
		}
		a := &Apdex{TMs: apdexSatisfiedMs, Satisfied: scalar(b.samples["sat"]), Total: scalar(b.samples["all"]), Series: []Point{}}
		within := scalar(b.samples["tol"])
		a.Tolerating = math.Max(0, within-a.Satisfied)
		if score, ok := apdexScore(a.Satisfied, within, a.Total); ok {
			a.Score = number(math.Round(score*1000) / 1000)
		}
		if score, ok := apdexScore(scalar(b.samples["sat_prev"]), scalar(b.samples["tol_prev"]), scalar(b.samples["all_prev"])); ok {
			a.Previous = number(math.Round(score*1000) / 1000)
		}
		for _, line := range b.series["series"] {
			for _, p := range line.Points {
				if !math.IsNaN(p.V) && !math.IsInf(p.V, 0) {
					a.Series = append(a.Series, Point{T: p.T, V: math.Min(1, math.Max(0, p.V))})
				}
			}
		}
		sort.Slice(a.Series, func(i, j int) bool { return a.Series[i].T < a.Series[j].T })
		in.mu.Lock()
		in.apdex = a
		in.mu.Unlock()
		return nil
	})
	close(started)
	wg.Wait()

	if in.unknown {
		return nil, ErrUnknownService
	}
	if len(in.checked) == 0 {
		return nil, fmt.Errorf("artemis: service insights: no source could be read")
	}
	out := s.insightsFrom(w, name, group, r, noise, start, end, in)
	// Every check is in: the page shows them while the requests behind the
	// findings are looked up, which took up to 6 s more (2026-12-23).
	shown := *out
	shown.Findings = append([]Finding{}, out.Findings...)
	publishPart(ctx, &shown)
	s.attachSampleTraces(ctx, w, name, group, r, out.Findings)
	return out, nil
}

// insightsFrom is the answer from the sources read so far. The caller holds
// in.mu, or every source has been read.
func (s *Service) insightsFrom(w Workspace, name string, group bool, r Range, noise *noiseSet, start, end time.Time, in *insightInputs) *ServiceInsights {
	sort.Strings(in.unavailable)
	out := &ServiceInsights{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Service: name, Findings: []Finding{},
		Checked: append([]string{}, in.checked...), Unavailable: append([]string{}, in.unavailable...), Pending: append([]string(nil), in.pending...), TopStatusEndpoints: []StatusEndpoint{}}
	sort.Strings(out.Checked)

	all := []Finding{}
	if in.detail != nil {
		all = append(all, endpointFindings(in.detail.Endpoints)...)
		all = append(all, dependencyFindings(in.detail.Downstream)...)
	}
	all = append(all, stepFinding(name, in.step)...)
	all = append(all, issueFindings(name, group, in.issues, in.prevIssues, in.prevKnown, start, end)...)
	all = append(all, sloFinding(name, in.slo)...)
	all = append(all, podFindings(in.pods)...)
	faulty := []Finding{}
	if in.detail != nil {
		faulty = faultyDeploymentFindings(in.detail.Deployments)
	}
	all = append(all, faulty...)
	// Asked for once: it starts joining the endpoints that have no breakdown.
	if in.detail != nil && len(in.pending) == 0 {
		all = append(all, s.repeatedCallFindings(w, name, in.detail.Endpoints, r)...)
	}
	for _, f := range versionFindings(name, in.versions, all, end) {
		// A version already named faulty is not also "the first thing to check".
		if !hasFindingFor(faulty, f.Target.Name) {
			all = append(all, f)
		}
	}
	out.Findings = rankFindings(all)

	if in.statusRows != nil || in.topRows != nil || hasString(out.Checked, "status codes") {
		rows, top, span := in.statusRows, in.topRows, in.statusSpan
		codes := &StatusCodes{Capped: in.statusCap}
		if from, ok := coveredFrom(rows, top); ok {
			rows, top = trimBefore(rows, from), trimBefore(top, from)
			at := time.Unix(from, 0).UTC()
			codes.CoveredFrom = &at
			if covered := out.GeneratedAt.Sub(at); covered > 0 && covered < span {
				span = covered
			}
		}
		if c := in.statusCov; c != nil && (codes.CoveredFrom == nil || c.After(*codes.CoveredFrom)) {
			codes.CoveredFrom = c
			if covered := out.GeneratedAt.Sub(*c); covered > 0 && covered < span {
				span = covered
			}
		}
		codes.Series = statusSeries(rows)
		out.StatusCodes = codes
		out.TopStatusEndpoints = topStatusEndpoints(top, span, noise)
	}
	out.Apdex = in.apdex
	return out
}

func hasString(list []string, item string) bool {
	for _, v := range list {
		if v == item {
			return true
		}
	}
	return false
}

// attachSampleTraces gives each finding about an endpoint or an error one
// request behind it: the newest failing one, else the newest slower than the
// endpoint's p95. Best effort: a failed search leaves the finding without it.
func (s *Service) attachSampleTraces(ctx context.Context, w Workspace, service string, group bool, r Range, findings []Finding) {
	if s.lt == nil {
		return
	}
	span := r.Duration
	if span > tempoMetricsMax {
		span = tempoMetricsMax
	}
	end := s.endOf(r)
	ctx, cancel := context.WithTimeout(ctx, 6*time.Second)
	defer cancel()
	var wg sync.WaitGroup
	for i := range findings {
		f := &findings[i]
		if f.Target.Type != "endpoint" && f.Target.Type != "error" || f.Target.Name == "" || f.Trace != nil {
			continue // a finding that names its own request keeps it
		}
		cond := "{ " + traceQLWorkspace(w) + " && " + traceServiceCond(service, group) + " && name = " + quote(f.Target.Name)
		switch f.Kind {
		case "endpoint_slower":
			cond += fmt.Sprintf(" && duration > %dms }", int64(math.Ceil(f.slow)))
		default:
			cond += " && status=error }"
		}
		wg.Add(1)
		go func() {
			defer wg.Done()
			found, err := s.lt.TempoSearch(ctx, cond, end.Add(-span), end, 1)
			if err != nil || len(found) == 0 || found[0].TraceID == "" {
				return
			}
			f.Trace = &FindingTarget{Type: "trace", ID: found[0].TraceID}
		}()
	}
	wg.Wait()
}

// budgetText says how much of a budget is left, or, once it is spent, how many
// times over it the window went ("-1895% left" read as nonsense).
func budgetText(kind string, left float64) string {
	if left > 0 {
		return fmt.Sprintf("%s of the %s budget left", fmtPct(100*left), kind)
	}
	used := 1 - left
	return fmt.Sprintf("the %s budget is spent (%s× what the window allows)", kind, strconv.FormatFloat(math.Round(used*10)/10, 'f', -1, 64))
}
