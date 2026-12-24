package artemis

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"math"
	"sort"
	"strings"
	"time"
)

// Phase 13.4: SLOs set per service and computed here, from the agent's span
// metrics, instead of the hub's fixed recording rules. A request is good when
// its server span did not end in an error; it is fast when it finished under
// the threshold, read from the duration histogram, so a threshold must be one
// of the histogram's bucket edges. Targets are stored per workspace and
// service; a service without a row has the defaults the hub used.

// SLOTarget is one service's objectives.
type SLOTarget struct {
	Service      string    `json:"service"`
	Availability float64   `json:"availability_target"`
	Latency      float64   `json:"latency_target"`
	ThresholdMs  int       `json:"latency_threshold_ms"`
	WindowDays   int       `json:"window_days"`
	Custom       bool      `json:"custom"`
	UpdatedBy    string    `json:"updated_by,omitempty"`
	UpdatedAt    time.Time `json:"updated_at,omitempty"`
}

// DefaultSLOTarget is what a service without its own row is measured by.
var DefaultSLOTarget = SLOTarget{Availability: availabilityTarget, Latency: latencyTarget, ThresholdMs: latencyThresholdMs, WindowDays: 7}

// SLOThresholdsMs are the span duration histogram's bucket edges, the only
// latency thresholds that can be read exactly.
var SLOThresholdsMs = []int{5, 10, 25, 50, 100, 250, 500, 1000, 2000, 5000, 10000}

// SLOWindowsDays are the windows offered. Raw metrics are kept 30 days.
var SLOWindowsDays = []int{1, 7, 14, 28}

// ErrInvalidSLOTarget is a target outside the allowed values.
var ErrInvalidSLOTarget = errors.New("artemis: invalid SLO target")

// Validate checks a target before it is stored.
func (t SLOTarget) Validate() error {
	if !ValidLabel(t.Service) {
		return fmt.Errorf("%w: service", ErrInvalidSLOTarget)
	}
	if t.Availability < 0.9 || t.Availability > 0.99999 || t.Latency < 0.5 || t.Latency > 0.9999 {
		return fmt.Errorf("%w: availability must be 90–99.999%% and latency 50–99.99%%", ErrInvalidSLOTarget)
	}
	if !containsInt(SLOThresholdsMs, t.ThresholdMs) || !containsInt(SLOWindowsDays, t.WindowDays) {
		return fmt.Errorf("%w: threshold or window not offered", ErrInvalidSLOTarget)
	}
	return nil
}

func containsInt(list []int, v int) bool {
	for _, x := range list {
		if x == v {
			return true
		}
	}
	return false
}

// leValue is the histogram's le label for a threshold in milliseconds, as the
// span metrics spell it ("0.5", "1.0", "10.0").
func leValue(ms int) string {
	s := float64(ms) / 1000
	if s == math.Trunc(s) {
		return fmt.Sprintf("%.1f", s)
	}
	return strings.TrimRight(fmt.Sprintf("%.3f", s), "0")
}

// SLOTargets returns the workspace's stored targets by service.
func (a *SQLAdapter) SLOTargets(ctx context.Context, w Workspace) (map[string]SLOTarget, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT service, availability_target, latency_target, latency_threshold_ms, window_days, updated_by, updated_at
		FROM observability.observability_slos WHERE cluster = $1 AND project = $2`, w.Cluster, w.Project)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]SLOTarget{}
	for rows.Next() {
		t := SLOTarget{Custom: true}
		if err := rows.Scan(&t.Service, &t.Availability, &t.Latency, &t.ThresholdMs, &t.WindowDays, &t.UpdatedBy, &t.UpdatedAt); err != nil {
			return nil, err
		}
		out[t.Service] = t
	}
	return out, rows.Err()
}

// SaveSLOTarget stores a service's targets.
func (a *SQLAdapter) SaveSLOTarget(ctx context.Context, w Workspace, t SLOTarget, actor string) error {
	if err := t.Validate(); err != nil {
		return err
	}
	a.ensureSchema(ctx)
	_, err := a.db.ExecContext(ctx, `INSERT INTO observability.observability_slos
		(cluster, project, service, availability_target, latency_target, latency_threshold_ms, window_days, updated_by, updated_at)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW())
		ON CONFLICT (cluster, project, service) DO UPDATE SET availability_target = EXCLUDED.availability_target,
			latency_target = EXCLUDED.latency_target, latency_threshold_ms = EXCLUDED.latency_threshold_ms,
			window_days = EXCLUDED.window_days, updated_by = EXCLUDED.updated_by, updated_at = NOW()`,
		w.Cluster, w.Project, t.Service, t.Availability, t.Latency, t.ThresholdMs, t.WindowDays, actor)
	return err
}

// DeleteSLOTarget returns a service to the defaults.
func (a *SQLAdapter) DeleteSLOTarget(ctx context.Context, w Workspace, service string) error {
	if !ValidLabel(service) {
		return ErrInvalidSLOTarget
	}
	a.ensureSchema(ctx)
	_, err := a.db.ExecContext(ctx, `DELETE FROM observability.observability_slos WHERE cluster = $1 AND project = $2 AND service = $3`, w.Cluster, w.Project, service)
	return err
}

// sloServerSelector is the hub rules' population: the workspace's server spans.
func sloServerSelector(w Workspace, extra ...string) string {
	parts := append([]string{"k8s_cluster_name=" + quote(w.Cluster), "artemis_project=" + quote(w.Project), `span_kind="SPAN_KIND_SERVER"`}, extra...)
	return "{" + strings.Join(parts, ",") + "}"
}

// The SLOs leave out what the service pages leave out, so the two never
// disagree: scanner probes from both objectives, long polls (which wait for
// work on purpose, e.g. Temporal's task-queue polls) from latency as well.
func sloRequests(w Workspace, window time.Duration, extra ...string) string {
	return fmt.Sprintf("sum by (service_name) (%s)", callIncrease(callsMetric, sloServerSelector(w, append(errorExclusions(), extra...)...), "service_name", window, ""))
}

// sloErrorRatio is failed / all server calls. A service that never failed has
// no error series at all, so "or 0 * all" gives it a 0 instead of no answer
// (which the page would show as "—" next to "0 of N failed").
func sloErrorRatio(w Workspace, window time.Duration) string {
	return sloErrorRatioFrom(w, window, hourlyFrom)
}

// sloErrorRatioFrom is sloErrorRatio reading windows from hoursFrom on by the
// hour: a chart of days needs no finer points.
func sloErrorRatioFrom(w Workspace, window, hoursFrom time.Duration) string {
	calls := func(extra ...string) string {
		sel := sloServerSelector(w, append(errorExclusions(), extra...)...)
		if rollup, kept, ok := callRollupFor(callsMetric, sel, "service_name", window, hoursFrom); ok && rollup.hours {
			return fmt.Sprintf("sum by (service_name) (sum_over_time(%s%s[%s]))", rollup.name, kept, promDuration(window))
		}
		return fmt.Sprintf("sum by (service_name) (%s)", callIncrease(callsMetric, sel, "service_name", window, ""))
	}
	all, failed := calls(), calls(errorSpans)
	return fmt.Sprintf("(%s or 0 * %s) / %s", failed, all, all)
}

func sloSlowRatio(w Workspace, window time.Duration, thresholdMs int, only ...string) string {
	count := strings.TrimSuffix(durationMetric, "_bucket") + "_count"
	perSpan := func(metric string, extra ...string) string {
		// The count and the buckets both come from the rollup or both from the
		// raw histogram: they share every matcher but le.
		increase, _ := spanIncrease(metric, sloServerSelector(w, append(append(latencyExclusions(), only...), extra...)...), "service_name, span_name", window)
		return fmt.Sprintf("sum by (service_name, span_name) (%s)", increase)
	}
	all := perSpan(count)
	// Long polls by shape, as the service page finds them (service_noise.go):
	// an operation whose requests mostly wait past 10 s waits on purpose
	// (Temporal's GetTaskQueueUserData, an unnamed POST that blocks), so
	// it leaves the latency objective even when its name says nothing.
	shape := fmt.Sprintf("((%s - %s) / (%s >= %d) >= %g)", all, perSpan(durationMetric, "le="+quote(leValue(int(longPollEdgeSeconds*1000)))), all, minNoiseRequests, longPollShare)
	// The bucket and the count are separate series read by separate increase()
	// calls: a counter reset in one of them put "fast" above "all" (latency
	// 101.84%, budget 137%). The ratio is clamped to 0–1.
	return fmt.Sprintf("clamp(1 - sum by (service_name) (%s unless on (service_name, span_name) %s) / sum by (service_name) (%s unless on (service_name, span_name) %s), 0, 1)",
		perSpan(durationMetric, "le="+quote(leValue(thresholdMs))), shape, all, shape)
}

// SLOsWith computes the SLO page with per-service targets (nil = defaults only).
// SLOsWith is read through shared (shared.go).
func (s *Service) SLOsWith(ctx context.Context, w Workspace, r Range, targets map[string]SLOTarget) (*SLOs, error) {
	key := "slos|" + w.Key() + "|" + r.Key + "|" + targetsKey(targets)
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.sLOsWithRead(ctx, w, r, targets) })
	if err != nil {
		return nil, err
	}
	return value.(*SLOs), nil
}

func (s *Service) sLOsWithRead(ctx context.Context, w Workspace, r Range, targets map[string]SLOTarget) (*SLOs, error) {
	type pair struct{ days, ms int }
	pairs := map[pair]bool{{DefaultSLOTarget.WindowDays, DefaultSLOTarget.ThresholdMs}: true}
	thresholds := map[int]bool{DefaultSLOTarget.ThresholdMs: true}
	for _, t := range targets {
		if len(pairs) < 8 {
			pairs[pair{t.WindowDays, t.ThresholdMs}] = true
			thresholds[t.ThresholdMs] = true
		}
	}
	windows := map[int]bool{}
	for p := range pairs {
		windows[p.days] = true
	}
	b := s.newBatch(ctx, r)
	day := 24 * time.Hour
	for d := range windows {
		b.instant(fmt.Sprintf("err:%d", d), sloErrorRatio(w, time.Duration(d)*day))
		b.instant(fmt.Sprintf("req:%d", d), sloRequests(w, time.Duration(d)*day))
		b.instant(fmt.Sprintf("bad:%d", d), sloRequests(w, time.Duration(d)*day, errorSpans))
	}
	for p := range pairs {
		b.instant(fmt.Sprintf("slow:%d:%d", p.days, p.ms), sloSlowRatio(w, time.Duration(p.days)*day, p.ms))
	}
	for ms := range thresholds {
		b.instant(fmt.Sprintf("slow1h:%d", ms), sloSlowRatio(w, time.Hour, ms))
		b.instant(fmt.Sprintf("slow6h:%d", ms), sloSlowRatio(w, 6*time.Hour, ms))
	}
	b.instant("err1h", sloErrorRatio(w, time.Hour))
	b.instant("err6h", sloErrorRatio(w, 6*time.Hour))
	burnFrom := hourlyFrom
	if b.days() {
		burnFrom = time.Hour
	}
	b.rangeQuery("burn", sloErrorRatioFrom(w, time.Hour, burnFrom))
	if err := b.wait(); err != nil {
		return nil, err
	}
	by := func(name string) map[string]float64 { return byLabel(b.samples[name], "service_name") }
	out := &SLOs{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), AvailabilityTarget: availabilityTarget, LatencyTarget: latencyTarget,
		LatencyThresholdMs: latencyThresholdMs, Services: []SLORow{}, Thresholds: SLOThresholdsMs, Windows: SLOWindowsDays, Burn: []NamedSeries{}}
	names := map[string]bool{}
	for d := range windows {
		for name := range by(fmt.Sprintf("req:%d", d)) {
			if name != "" {
				names[name] = true
			}
		}
	}
	for name := range targets {
		names[name] = true
	}
	budgetOf := map[string]float64{}
	for name := range names {
		t, ok := targets[name]
		if !ok {
			t = DefaultSLOTarget
		}
		t.Service = name
		if _, used := pairs[pair{t.WindowDays, t.ThresholdMs}]; !used {
			t.WindowDays, t.ThresholdMs = DefaultSLOTarget.WindowDays, DefaultSLOTarget.ThresholdMs
		}
		errBudget, slowBudget := 1-t.Availability, 1-t.Latency
		budgetOf[name] = errBudget
		row := SLORow{Service: name, Target: t, Kind: ServiceKind(name, "")}
		if v := lookup(by(fmt.Sprintf("err:%d", t.WindowDays)), name); v != nil {
			row.Availability = number(1 - *v)
			row.AvailabilityBudget = number(1 - *v/errBudget)
		}
		if v := lookup(by(fmt.Sprintf("slow:%d:%d", t.WindowDays, t.ThresholdMs)), name); v != nil {
			row.Latency = number(1 - *v)
			row.LatencyBudget = number(1 - *v/slowBudget)
		}
		row.Requests = lookup(by(fmt.Sprintf("req:%d", t.WindowDays)), name)
		// A service seen only in a longer window than its own (a 30-day target
		// elsewhere kept it in the read) has nothing to judge: listing it gave a
		// row of dashes and pushed the count far past the Service Directory's.
		if _, explicit := targets[name]; !explicit && row.Requests == nil {
			continue
		}
		row.BadRequests = lookup(by(fmt.Sprintf("bad:%d", t.WindowDays)), name)
		if row.Requests != nil {
			row.AllowedBad = number(*row.Requests * errBudget)
			if row.BadRequests == nil {
				row.BadRequests = number(0)
			}
		}
		if v := lookup(by("err1h"), name); v != nil {
			row.Burn1h = number(*v / errBudget)
		}
		if v := lookup(by("err6h"), name); v != nil {
			row.Burn6h = number(*v / errBudget)
		}
		if v := lookup(by(fmt.Sprintf("slow1h:%d", t.ThresholdMs)), name); v != nil {
			row.SlowBurn1h = number(*v / slowBudget)
		}
		if v := lookup(by(fmt.Sprintf("slow6h:%d", t.ThresholdMs)), name); v != nil {
			row.SlowBurn6h = number(*v / slowBudget)
		}
		row.ExhaustHours = exhaustHours(row.AvailabilityBudget, steadyBurn(row.Burn6h, row.Burn1h), t.WindowDays)
		row.LatencyExhaustHours = exhaustHours(row.LatencyBudget, steadyBurn(row.SlowBurn6h, row.SlowBurn1h), t.WindowDays)
		row.Status = sloStatus(row)
		out.Services = append(out.Services, row)
	}
	sort.Slice(out.Services, func(i, j int) bool {
		a, b := sloRank[out.Services[i].Status], sloRank[out.Services[j].Status]
		if a != b {
			return a < b
		}
		return out.Services[i].Service < out.Services[j].Service
	})
	for _, series := range named(b.series["burn"], "service_name", 1) {
		budget := budgetOf[series.Name]
		if budget <= 0 {
			budget = 1 - availabilityTarget
		}
		for i := range series.Points {
			series.Points[i].V /= budget
		}
		out.Burn = append(out.Burn, series)
	}
	return out, nil
}

// steadyBurn is the burn a projection uses: the 6-hour rate, which one busy or
// quiet hour does not swing (shop-proxy read 187 then 378 days between two
// refreshes on the 1-hour rate); the hour's when there is no 6-hour rate.
func steadyBurn(sixHours, oneHour *float64) *float64 {
	if sixHours != nil {
		return sixHours
	}
	return oneHour
}

// exhaustHours is when the budget runs out at the given burn rate: at
// burn 1 a whole budget lasts the whole window.
func exhaustHours(budgetLeft, burn *float64, windowDays int) *float64 {
	if budgetLeft == nil || burn == nil || *burn <= 0 || *budgetLeft <= 0 {
		return nil
	}
	return number(*budgetLeft * float64(windowDays*24) / *burn)
}

var sloRank = map[string]int{"breached": 0, "burning": 1, "warning": 2, "ok": 3, "no-data": 4}

// sloStatus: breached when a budget is spent; burning when the last hour
// burns at Google SRE's fast-burn page level (14.4×, a 30-day budget in 2
// days) or both windows exceed 6×; warning under a quarter of budget left.
func sloStatus(row SLORow) string {
	if row.Availability == nil && row.Latency == nil {
		return "no-data"
	}
	for _, b := range []*float64{row.AvailabilityBudget, row.LatencyBudget} {
		if b != nil && *b <= 0 {
			return "breached"
		}
	}
	fast := func(h1, h6 *float64) bool {
		return h1 != nil && (*h1 >= 14.4 || (h6 != nil && *h1 >= 6 && *h6 >= 6))
	}
	if fast(row.Burn1h, row.Burn6h) || fast(row.SlowBurn1h, row.SlowBurn6h) {
		return "burning"
	}
	for _, b := range []*float64{row.AvailabilityBudget, row.LatencyBudget} {
		if b != nil && *b < 0.25 {
			return "warning"
		}
	}
	return "ok"
}

func targetsKey(targets map[string]SLOTarget) string {
	if len(targets) == 0 {
		return "default"
	}
	names := make([]string, 0, len(targets))
	for name := range targets {
		names = append(names, name)
	}
	sort.Strings(names)
	h := sha256.New()
	for _, name := range names {
		t := targets[name]
		fmt.Fprintf(h, "%s|%g|%g|%d|%d;", name, t.Availability, t.Latency, t.ThresholdMs, t.WindowDays)
	}
	return hex.EncodeToString(h.Sum(nil))[:16]
}
