package artemis

import (
	"context"
	"fmt"
	"sort"
	"time"
)

// Phase 4: deployment tracking (the service versions the spans carry) and
// SLOs (the hub's recording rules: availability 99.5% and 95% of requests
// within 500 ms, over 7 days).

// VersionRow is one version of a service in the range.
type VersionRow struct {
	Service   string    `json:"service"`
	Version   string    `json:"version"`
	FirstSeen time.Time `json:"first_seen"`
	LastSeen  time.Time `json:"last_seen"`
	// Deployed is true when the version appeared inside the range rather than
	// already running at its start.
	Deployed bool     `json:"deployed"`
	Requests *float64 `json:"requests"`
	ErrorPct *float64 `json:"error_pct"`
	P95Ms    *float64 `json:"p95_ms"`
	// Source is "span" when the version came from service.version on spans,
	// "image" when it came from the image the pods run (phase 15.5).
	Source string `json:"source"`
	// Pods is how many pods run it now, known only when one version runs.
	Pods *int `json:"pods"`
}

// Deployments is the deployment tracking page.
type Deployments struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Versions    []VersionRow  `json:"versions"`
	Traffic     []NamedSeries `json:"traffic"`
}

func versionKey(labels map[string]string) string {
	return labels["service_name"] + "\x00" + labels["service_version"]
}

// Deployments is read through shared (shared.go).
func (s *Service) Deployments(ctx context.Context, w Workspace, r Range) (*Deployments, error) {
	key := "deployments|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.deploymentsRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Deployments), nil
}

func (s *Service) deploymentsRead(ctx context.Context, w Workspace, r Range) (*Deployments, error) {
	by := "service_name, service_version"
	window := promDuration(r.Duration)
	increase := func(extra ...string) string {
		return fmt.Sprintf("sum by (%s) (%s)", by, callIncrease(callsMetric, apmSelector(w, extra...), by, r.Duration, ""))
	}
	b := s.newBatch(ctx, r)
	b.instant("requests", increase())
	b.instant("errors", increase(errorSpans))
	// Without the long polls and probes every other p95 leaves out.
	b.instant("p95", fmt.Sprintf("histogram_quantile(0.95, sum by (%s, le) (%s))", by, bucketIncrease(durationMetric+apmSelector(w, latencyExclusions()...), by+", le", r.Duration)))
	b.rangeQuery("traffic", requestRate(w, by, r.Window))
	// Which version each namespace serves now: its pods count for that version.
	// Versions whose counters existed in the week before the range (span
	// metrics drop an idle version's series, so an hour misses some): an
	// idle version's first request in range is not its deploy (cms 2.2.0.8,
	// running since 13 Nov, read "new 17 Nov 09:45" at 24h).
	// last_over_time: the metric store groups it where the series are.
	b.instant("before", fmt.Sprintf("group by (%s) (last_over_time(%s%s[7d] offset %s))", by, callsMetric, apmSelector(w), window))
	b.instant("serving", fmt.Sprintf("sum by (%s, k8s_namespace_name) (increase(%s%s[%s])) > 0", by, callsMetric, apmSelector(w), promDuration(currentWithin)))
	if err := b.wait(); err != nil {
		return nil, err
	}
	index := func(name string) map[string]float64 {
		m := map[string]float64{}
		for _, sample := range b.samples[name] {
			m[versionKey(sample.Labels)] = sample.Value
		}
		return m
	}
	requests, errs, p95, before := index("requests"), index("errors"), index("p95"), index("before")
	out := &Deployments{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Versions: []VersionRow{}, Traffic: []NamedSeries{}}
	rangeStart := b.at.Add(-r.Duration).Unix()
	for _, series := range b.series["traffic"] {
		row := VersionRow{Service: series.Labels["service_name"], Version: series.Labels["service_version"], Source: SourceSpan}
		if row.Version == "" {
			row.Version = "(no version)"
		}
		var first, last int64
		for _, p := range series.Points {
			if p.V <= 0 {
				continue
			}
			if first == 0 {
				first = p.T
			}
			last = p.T
		}
		if first == 0 {
			continue
		}
		row.FirstSeen, row.LastSeen = time.Unix(first, 0).UTC(), time.Unix(last, 0).UTC()
		// The first point sits one step after the range start; a version
		// seen there was already running.
		k := versionKey(series.Labels)
		_, existed := before[k]
		row.Deployed = first > rangeStart+int64(r.Step/time.Second) && !existed
		row.Requests = lookup(requests, k)
		if total := requests[k]; total > 0 {
			row.ErrorPct = number(100 * errs[k] / total)
		}
		row.P95Ms = scaled(lookup(p95, k), 1000)
		out.Versions = append(out.Versions, row)
		line := named([]Series{series}, "", 1)[0]
		line.Name = row.Service + " " + row.Version
		out.Traffic = append(out.Traffic, line)
	}
	// Spans carry no version when no SDK is installed: the image the pods run
	// is the version then. A failed read leaves the span versions alone.
	if images, err := s.ImageVersions(ctx, w, r); err == nil {
		spanPods(out.Versions, b.samples["serving"], images.PodsIn)
		out.Versions = mergeImageVersions(out.Versions, images.Versions)
		out.Traffic = nameImageTraffic(out.Traffic, images.Versions)
	}
	sort.Slice(out.Versions, func(i, j int) bool {
		a, b := out.Versions[i], out.Versions[j]
		if a.Service != b.Service {
			return a.Service < b.Service
		}
		return a.FirstSeen.Before(b.FirstSeen)
	})
	sort.Slice(out.Traffic, func(i, j int) bool { return out.Traffic[i].Name < out.Traffic[j].Name })
	return out, nil
}

// SLO targets, the same the hub's recording rules and burn-rate alerts use.
const (
	availabilityTarget = 0.995
	latencyTarget      = 0.95
	latencyThresholdMs = 500
)

// SLORow is one service's SLOs over its target's window (the JSON names
// keep "_7d" from when every window was seven days).
type SLORow struct {
	Service string    `json:"service"`
	Target  SLOTarget `json:"target"`
	// Kind is the service's ServiceKind; the page shows applications first.
	Kind string `json:"kind"`
	// Availability and Latency are the share of good requests over the window.
	Availability *float64 `json:"availability_7d"`
	Latency      *float64 `json:"latency_7d"`
	// Budgets are the share of the window's error budget left; below 0 is spent.
	AvailabilityBudget *float64 `json:"availability_budget_left"`
	LatencyBudget      *float64 `json:"latency_budget_left"`
	// Burn rates: how fast the budget goes compared with spending it evenly.
	Burn1h     *float64 `json:"burn_1h"`
	Burn6h     *float64 `json:"burn_6h"`
	SlowBurn1h *float64 `json:"slow_burn_1h"`
	SlowBurn6h *float64 `json:"slow_burn_6h"`
	// Requests in the window, the failed ones, and how many may fail.
	Requests    *float64 `json:"requests"`
	BadRequests *float64 `json:"bad_requests"`
	AllowedBad  *float64 `json:"allowed_bad"`
	// Hours until a budget is spent at the last hour's burn; nil when not burning.
	ExhaustHours        *float64 `json:"exhaust_hours"`
	LatencyExhaustHours *float64 `json:"latency_exhaust_hours"`
	// ok, warning, burning, breached or no-data.
	Status string `json:"status"`
}

// SLOs is the SLO page.
type SLOs struct {
	Workspace          Workspace     `json:"workspace"`
	Range              string        `json:"range"`
	GeneratedAt        time.Time     `json:"generated_at"`
	AvailabilityTarget float64       `json:"availability_target"`
	LatencyTarget      float64       `json:"latency_target"`
	LatencyThresholdMs int           `json:"latency_threshold_ms"`
	Services           []SLORow      `json:"services"`
	Burn               []NamedSeries `json:"burn"`
	// The values a target may take.
	Thresholds []int `json:"thresholds_ms"`
	Windows    []int `json:"windows_days"`
	CanEdit    bool  `json:"can_edit"`
}

// SLOs is the page with every service on the default targets.
func (s *Service) SLOs(ctx context.Context, w Workspace, r Range) (*SLOs, error) {
	return s.SLOsWith(ctx, w, r, nil)
}

// spanPods fills Pods on span versions: a namespace where a service answers
// with one version only gives that version its pods there (sit and uat run
// the same service at different versions). A namespace serving two versions
// at once (a rollout) is left out rather than guessed.
func spanPods(rows []VersionRow, serving []Sample, podsIn map[string]map[string]int) {
	versionsIn := map[string]map[string]map[string]bool{} // service → namespace → versions
	for _, sample := range serving {
		service, ns := sample.Labels["service_name"], sample.Labels["k8s_namespace_name"]
		if versionsIn[service] == nil {
			versionsIn[service] = map[string]map[string]bool{}
		}
		if versionsIn[service][ns] == nil {
			versionsIn[service][ns] = map[string]bool{}
		}
		version := sample.Labels["service_version"]
		if version == "" {
			version = "(no version)"
		}
		versionsIn[service][ns][version] = true
	}
	for i := range rows {
		if rows[i].Pods != nil {
			continue
		}
		total, found := 0, false
		for ns, versions := range versionsIn[rows[i].Service] {
			if len(versions) != 1 || !versions[rows[i].Version] {
				continue
			}
			if n, ok := podsIn[rows[i].Service][ns]; ok {
				total += n
				found = true
			}
		}
		if found {
			count := total
			rows[i].Pods = &count
		}
	}
}
