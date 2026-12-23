package artemis

import (
	"context"
	"fmt"
	"regexp"
	"sort"
	"time"
)

// Phase 9: Universal Service Monitoring. Pixie sees HTTP on the wire for
// every pod, traced or not; grouped by workload (the pod's owner, a
// ReplicaSet reduced to its Deployment) it gives requests, errors and latency
// for services that send no traces at all.

// UniversalService is one workload's HTTP traffic as Pixie saw it.
type UniversalService struct {
	Namespace string   `json:"namespace"`
	Workload  string   `json:"workload"`
	Kind      string   `json:"kind"`
	Pods      int      `json:"pods"`
	RPS       *float64 `json:"rps"`
	ErrorPct  *float64 `json:"error_pct"`
	MeanMs    *float64 `json:"mean_ms"`
	// Traced is true when a service of the same name sends traces, so its
	// APM page has more.
	Traced bool `json:"traced"`
}

// UniversalServices is the Universal Service Monitoring page.
type UniversalServices struct {
	Workspace   Workspace          `json:"workspace"`
	Range       string             `json:"range"`
	GeneratedAt time.Time          `json:"generated_at"`
	Services    []UniversalService `json:"services"`
	Untraced    int                `json:"untraced"`
	Requests    []NamedSeries      `json:"requests"`
	// Pending names the parts still being read ("requests").
	Pending []string `json:"pending,omitempty"`
	// Unavailable names the parts that could not be read ("requests").
	Unavailable []string `json:"unavailable,omitempty"`
}

// replicaSetHash is the pod-template hash a Deployment adds to its ReplicaSets.
var replicaSetHash = regexp.MustCompile(`-[a-z0-9]{6,10}$`)

func workloadOf(kind, owner string) (string, string) {
	if kind == "ReplicaSet" && replicaSetHash.MatchString(owner) {
		return "Deployment", replicaSetHash.ReplaceAllString(owner, "")
	}
	return kind, owner
}

// usmTableWindow is how far back the USM table averages.
const usmTableWindow = 5 * time.Minute

// usmChartSpan is how much of a range of days the chart reads at once.
const usmChartSpan = 48 * time.Hour

func (s *Service) UniversalServicesOf(ctx context.Context, w Workspace, r Range) (*UniversalServices, error) {
	key := "usm|" + w.Key() + "|" + r.Key
	// Shared and kept warm (shared.go): a 5 s cache made each beat of the
	// page a cold 2-9 s read on DemoShop (2026-12-10).
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.universalServicesRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*UniversalServices), nil
}

func (s *Service) universalServicesRead(ctx context.Context, w Workspace, r Range) (*UniversalServices, error) {
	by := "cluster, namespace, pod"
	pixieSel := fmt.Sprintf(`{cluster=%s,pod!=""}`, quote(w.Cluster))
	b := s.newBatch(ctx, r)
	// The table averages the last 5 minutes of 30-second windows: one window
	// alone moves in steps of 1/30 s (one request = 0.033/s) and jumps between
	// reads, so a quiet workload showed 0.20 or 0.40/s at random.
	avg := func(metric string) string {
		return fmt.Sprintf("avg_over_time(%s%s[%s])", metric, pixieSel, promDuration(usmTableWindow))
	}
	b.instant("http", pixieInPods(w, fmt.Sprintf("sum by (%s, http_status) (%s)", by, avg("unified_pixie_http_requests_30s"))))
	b.instant("latency", pixieInPods(w, fmt.Sprintf("sum by (%s) (%s * ignoring(__name__) %s)",
		by, avg("unified_pixie_http_latency_mean_seconds_30s"), avg("unified_pixie_http_requests_30s"))))
	b.instant("owner", inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod, owner_kind, owner_name) (artemis_pod_owner{cluster=%s})`, quote(w.Cluster))))
	b.instant("traced", servicesSeen(w, r))
	// The chart reads the range, 6 s over a week; the table reads five minutes
	// and is shown meanwhile. Over days each point covers its own step, and
	// two days are read at a time: the store refuses a month at once.
	chart, window := s.newBatch(ctx, r), r.Window
	if chart.days() {
		window = r.Step
	}
	chart.rangeQueryPieces("requests", pixieInPods(w, fmt.Sprintf("sum by (%s) (avg_over_time(unified_pixie_http_requests_30s%s[%s]))", by, pixieSel, promDuration(window))), usmChartSpan)
	if err := b.wait(); err != nil {
		return nil, err
	}
	owners := map[string][2]string{}
	for _, sample := range b.samples["owner"] {
		kind, name := workloadOf(sample.Labels["owner_kind"], sample.Labels["owner_name"])
		owners[podKey(sample.Labels)] = [2]string{kind, name}
	}
	workload := func(labels map[string]string) (string, string, string) {
		if o, ok := owners[podKey(labels)]; ok && o[1] != "" {
			return labels["namespace"], o[0], o[1]
		}
		return labels["namespace"], "Pod", labels["pod"]
	}
	traced := map[string]bool{}
	for _, sample := range b.samples["traced"] {
		traced[sample.Labels["service_name"]] = true
	}
	type acc struct {
		row              UniversalService
		pods             map[string]bool
		total, failed, w float64
	}
	rows := map[string]*acc{}
	get := func(labels map[string]string) *acc {
		ns, kind, name := workload(labels)
		k := ns + "/" + name
		a := rows[k]
		if a == nil {
			a = &acc{row: UniversalService{Namespace: ns, Workload: name, Kind: kind, Traced: traced[name]}, pods: map[string]bool{}}
			rows[k] = a
		}
		a.pods[labels["pod"]] = true
		return a
	}
	for _, sample := range b.samples["http"] {
		a := get(sample.Labels)
		a.total += sample.Value
		if status := sample.Labels["http_status"]; len(status) == 3 && status[0] >= '5' {
			a.failed += sample.Value
		}
	}
	for _, sample := range b.samples["latency"] {
		get(sample.Labels).w += sample.Value
	}
	out := &UniversalServices{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Services: []UniversalService{}}
	for _, a := range rows {
		a.row.Pods = len(a.pods)
		a.row.RPS = number(a.total / pixieWindow)
		if a.total > 0 {
			a.row.ErrorPct = number(100 * a.failed / a.total)
			a.row.MeanMs = number(1000 * a.w / a.total)
		}
		if !a.row.Traced {
			out.Untraced++
		}
		out.Services = append(out.Services, a.row)
	}
	sort.Slice(out.Services, func(i, j int) bool {
		if out.Services[i].Traced != out.Services[j].Traced {
			return !out.Services[i].Traced
		}
		return *out.Services[i].RPS > *out.Services[j].RPS
	})
	soFar := *out
	soFar.Requests, soFar.Pending = []NamedSeries{}, []string{"requests"}
	publishPart(ctx, &soFar)
	if err := chart.wait(); err != nil {
		if ctx.Err() != nil {
			return nil, ctx.Err()
		}
		// The table stands without its chart.
		out.Requests, out.Unavailable = []NamedSeries{}, []string{"requests"}
		leftOut(ctx)
		return out, nil
	}
	// The chart sums pods into their workload.
	perWorkload := map[string]*Series{}
	for _, series := range chart.series["requests"] {
		_, _, name := workload(series.Labels)
		line := perWorkload[name]
		if line == nil {
			line = &Series{Labels: map[string]string{"workload": name}}
			perWorkload[name] = line
		}
		line.Points = addPoints(line.Points, series.Points, 1/pixieWindow)
	}
	combined := make([]Series, 0, len(perWorkload))
	for _, line := range perWorkload {
		combined = append(combined, *line)
	}
	out.Requests = named(combined, "workload", 1)
	sort.Slice(out.Requests, func(i, j int) bool { return out.Requests[i].Name < out.Requests[j].Name })
	if len(out.Requests) > chartPods {
		out.Requests = out.Requests[:chartPods]
	}
	return out, nil
}

// addPoints adds b (times factor) into a, matching points by time.
func addPoints(a, b []Point, factor float64) []Point {
	index := map[int64]int{}
	for i, p := range a {
		index[p.T] = i
	}
	for _, p := range b {
		if i, ok := index[p.T]; ok {
			a[i].V += p.V * factor
			continue
		}
		index[p.T] = len(a)
		a = append(a, Point{T: p.T, V: p.V * factor})
	}
	sort.Slice(a, func(i, j int) bool { return a[i].T < a[j].T })
	return a
}
