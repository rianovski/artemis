package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"strings"
	"sync"
	"time"
)

// Phase 6: Watchdog and the event stream.
//
// Watchdog compares each service's current requests, error rate and p95 with
// its own last 24 hours (mean and standard deviation of 5-minute points) and
// reports what is far outside it. The event stream puts what changed on one
// timeline: new versions, container restarts and kills, synthetic checks
// going down and up, and Watchdog's anomalies.

// Anomaly is one signal far from its baseline.
type Anomaly struct {
	Service  string   `json:"service"`
	Signal   string   `json:"signal"` // requests, errors, latency
	Current  float64  `json:"current"`
	Baseline float64  `json:"baseline"`
	Z        float64  `json:"z"`
	Change   float64  `json:"change_pct"`
	LastWeek *float64 `json:"last_week"`
}

// Watchdog is the anomaly page.
type Watchdog struct {
	Workspace   Workspace `json:"workspace"`
	GeneratedAt time.Time `json:"generated_at"`
	Anomalies   []Anomaly `json:"anomalies"`
	// Watch are the signals furthest from their pattern that are not flagged
	// yet, so a quiet page still shows what is drifting.
	Watch   []Anomaly `json:"watch"`
	Checked int       `json:"checked"`
}

const (
	anomalyZ = 3.0
	// watchZ and maxWatch bound the "close to flagging" list.
	watchZ        = 1.5
	maxWatch      = 8
	anomalyChange = 20.0 // percent
)

// watchdogSignals are the per-service expressions Watchdog checks, and the
// smallest absolute move that counts (so a quiet service's noise does not).
func watchdogSignals(w Workspace) []struct {
	name, expr string
	floor      float64
} {
	window := 5 * time.Minute
	return []struct {
		name, expr string
		floor      float64
	}{
		{"requests", requestRate(w, "service_name", window), 0.05},
		{"errors", errorPercent(w, "service_name", window, errorExclusions()...), 1},
		{"latency", fmt.Sprintf("1000 * %s", latencyQuantile(w, 0.95, "service_name", window, latencyExclusions()...)), 50},
	}
}

// dayBaseline joins the two 12-hour halves into the day's mean and standard
// deviation per service: a half with no data leaves the other.
func dayBaseline(samples map[string][]Sample, name string) (mean, sd map[string]float64) {
	m0, m1 := byLabel(samples[name+"_m0"], "service_name"), byLabel(samples[name+"_m1"], "service_name")
	q0, q1 := byLabel(samples[name+"_q0"], "service_name"), byLabel(samples[name+"_q1"], "service_name")
	mean, sd = map[string]float64{}, map[string]float64{}
	for svc := range union(m0, m1) {
		var ms, qs []float64
		if v, ok := m0[svc]; ok && !math.IsNaN(v) {
			ms, qs = append(ms, v), append(qs, q0[svc])
		}
		if v, ok := m1[svc]; ok && !math.IsNaN(v) {
			ms, qs = append(ms, v), append(qs, q1[svc])
		}
		if len(ms) == 0 {
			continue
		}
		var m, q float64
		for i := range ms {
			m += ms[i] / float64(len(ms))
			q += qs[i] / float64(len(ms))
		}
		mean[svc] = m
		sd[svc] = math.Sqrt(math.Max(0, q-m*m))
	}
	return mean, sd
}

func union(a, b map[string]float64) map[string]bool {
	out := map[string]bool{}
	for k := range a {
		out[k] = true
	}
	for k := range b {
		out[k] = true
	}
	return out
}

// Watchdog is read through shared (shared.go): served at once while fresh or
// stale, read once per key, kept warm while people look at it.
func (s *Service) Watchdog(ctx context.Context, w Workspace) (*Watchdog, error) {
	key := "watchdog|" + w.Key()
	value, err := s.shared(ctx, key, watchdogRange, func(ctx context.Context) (any, error) { return s.watchdogRead(ctx, w) })
	if err != nil {
		return nil, err
	}
	return value.(*Watchdog), nil
}

func (s *Service) watchdogRead(ctx context.Context, w Workspace) (*Watchdog, error) {
	b := s.newBatch(ctx, Range{Step: cacheTTL})
	signals := watchdogSignals(w)
	for _, sig := range signals {
		b.instant(sig.name, sig.expr)
		// The day's baseline in two 12-hour halves (mean and mean of squares
		// each): one subquery over a day of histogram buckets selected past
		// VictoriaMetrics' billion-sample limit and Watchdog failed.
		for half, offset := range []string{"", " offset 12h"} {
			b.instant(fmt.Sprintf("%s_m%d", sig.name, half), fmt.Sprintf("avg_over_time((%s)[12h:5m]%s)", sig.expr, offset))
			b.instant(fmt.Sprintf("%s_q%d", sig.name, half), fmt.Sprintf("avg_over_time(((%s) ^ 2)[12h:5m]%s)", sig.expr, offset))
		}
		b.instant(sig.name+"_week", fmt.Sprintf("avg_over_time((%s)[30m:5m] offset 1w)", sig.expr))
	}
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &Watchdog{Workspace: w, GeneratedAt: b.at.UTC(), Anomalies: []Anomaly{}, Watch: []Anomaly{}}
	for _, sig := range signals {
		mean, sd := dayBaseline(b.samples, sig.name)
		week := byLabel(b.samples[sig.name+"_week"], "service_name")
		for _, sample := range b.samples[sig.name] {
			name := sample.Labels["service_name"]
			cur, avg, dev := sample.Value, mean[name], sd[name]
			if name == "" || math.IsNaN(cur) || math.IsNaN(avg) {
				continue
			}
			out.Checked++
			if math.IsNaN(dev) || dev <= 0 || math.Abs(cur-avg) < sig.floor {
				continue
			}
			z := (cur - avg) / dev
			change := 0.0
			if avg != 0 {
				change = 100 * (cur - avg) / math.Abs(avg)
			}
			a := Anomaly{Service: name, Signal: sig.name, Current: cur, Baseline: avg, Z: z, Change: change, LastWeek: lookup(week, name)}
			if math.Abs(z) < anomalyZ || (avg != 0 && math.Abs(change) < anomalyChange) {
				if math.Abs(z) >= watchZ {
					out.Watch = append(out.Watch, a)
				}
				continue
			}
			out.Anomalies = append(out.Anomalies, a)
		}
	}
	sort.Slice(out.Anomalies, func(i, j int) bool { return math.Abs(out.Anomalies[i].Z) > math.Abs(out.Anomalies[j].Z) })
	sort.Slice(out.Watch, func(i, j int) bool { return math.Abs(out.Watch[i].Z) > math.Abs(out.Watch[j].Z) })
	if len(out.Watch) > maxWatch {
		out.Watch = out.Watch[:maxWatch]
	}
	return out, nil
}

// Event is one entry of the event stream.
type Event struct {
	Time     time.Time `json:"time"`
	Kind     string    `json:"kind"` // deploy, restart, terminated, synthetic_down, synthetic_up, anomaly, k8s
	Severity string    `json:"severity"`
	Title    string    `json:"title"`
	Detail   string    `json:"detail"`
	Service  string    `json:"service"`
	// Namespace and Pod place container events, for the explorer's facets
	// (phase 11.5).
	Namespace string `json:"namespace,omitempty"`
	Pod       string `json:"pod,omitempty"`
	// Reason is Kubernetes' reason (BackOff, OOMKilled, FailedScheduling…)
	// and ObjectKind the object a Kubernetes event is about, so the page can
	// explain the event without parsing its title (phase 13.6).
	Reason     string `json:"reason,omitempty"`
	ObjectKind string `json:"object_kind,omitempty"`
}

// Events is the event stream page.
type Events struct {
	Workspace   Workspace `json:"workspace"`
	Range       string    `json:"range"`
	GeneratedAt time.Time `json:"generated_at"`
	Events      []Event   `json:"events"`
}

// maxEvents keeps the stream readable.
const maxEvents = 300

// Events is read through shared (shared.go): served at once while fresh or
// stale, read once per key, kept warm while people look at it.
func (s *Service) Events(ctx context.Context, w Workspace, r Range) (*Events, error) {
	key := "events|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.eventsRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Events), nil
}

// eventsBatch reads what the cluster says of its pods and objects over r;
// hours reads Kubernetes' events from their hourly points.
func (s *Service) eventsBatch(ctx context.Context, w Workspace, r Range, hours bool) *batch {
	c := quote(w.Cluster)
	b := s.newBatch(ctx, r)
	restarts := fmt.Sprintf("increase(kube_pod_container_status_restarts_total{cluster=%s}[%s])", c, promDuration(r.Step))
	if b.daysBy(r.Step) {
		restarts = fmt.Sprintf("sum_over_time(%s{cluster=%s}[%s])", dayRestarts, c, promDuration(r.Step))
		b.instant("restarts_now", inPods(w, fmt.Sprintf("sum by (cluster, namespace, pod, container) (increase(kube_pod_container_status_restarts_total{cluster=%s}[%s])) > 0", c, promDuration(hourPassed(b.at)))))
	}
	// Not restartsOver: a chart reads the range's samples whichever way it
	// counts, and its difference would read them three times.
	b.rangeQuery("restarts", inPods(w, fmt.Sprintf("sum by (cluster, namespace, pod, container) (%s)", restarts)))
	b.instant("terminated", inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod, container, reason) (kube_pod_container_status_last_terminated_timestamp{cluster=%s} * on (cluster, namespace, pod, container) group_left(reason) (kube_pod_container_status_last_terminated_reason{cluster=%s,reason!="Completed"} == 1))`, c, c)))
	b.rangeQuery("probes", fmt.Sprintf("min by (probe, probe_target) (probe_success%s)", integrationSelector(w)))
	for name, expr := range kubeEventQueries(w, r, hours) {
		b.instant(name, expr)
	}
	return b
}

func (s *Service) eventsRead(ctx context.Context, w Workspace, r Range) (*Events, error) {
	// A range of days reads its newest day first: that fills the list of a
	// busy cluster, whose week is 59 thousand events and 7 s (2026-12-23).
	newest, days := r, hasDays(r, 0)
	if days {
		if day, ok := ParseRange("24h"); ok && day.Duration < r.Duration {
			newest.Duration, newest.Step, newest.Window = day.Duration, day.Step, day.Window
		}
	}
	b := s.eventsBatch(ctx, w, newest, days)
	// Beside the batch, not after it, and given in parts: the pods' and the
	// cluster's events are in within a second, the anomalies' day took 5.8 s
	// (2026-12-23). Deployments, Watchdog or the days before may be missing.
	var (
		mu       sync.Mutex
		deploys  *Deployments
		watchdog *Watchdog
		read     bool
		left     = 3
	)
	land := func(fill func()) {
		mu.Lock()
		defer mu.Unlock()
		fill()
		if left--; read && left > 0 {
			publishPart(ctx, eventsFrom(w, b, deploys, watchdog))
		}
	}
	err := parallel(
		func() error {
			if err := b.wait(); err != nil {
				return err
			}
			if newest.Duration < r.Duration && len(eventsFrom(w, b, nil, nil).Events) < maxEvents {
				mu.Lock()
				publishPart(ctx, eventsFrom(w, b, deploys, watchdog))
				mu.Unlock()
				all := s.eventsBatch(ctx, w, r, days)
				if err := all.wait(); err != nil {
					return err
				}
				land(func() { b, read = all, true })
				return nil
			}
			land(func() { read = true })
			return nil
		},
		func() error {
			found, _ := s.Deployments(ctx, w, r)
			land(func() { deploys = found })
			return nil
		},
		func() error {
			found, _ := s.Watchdog(ctx, w)
			land(func() { watchdog = found })
			return nil
		},
	)
	if err != nil {
		return nil, err
	}
	return eventsFrom(w, b, deploys, watchdog), nil
}

// eventsFrom is the stream of what the batch read, with the deployments and
// anomalies there are.
func eventsFrom(w Workspace, b *batch, deploys *Deployments, watchdog *Watchdog) *Events {
	out := &Events{Workspace: w, Range: b.r.Key, GeneratedAt: b.at.UTC(), Events: []Event{}}
	add := func(e Event) { out.Events = append(out.Events, e) }
	restarted := func(l map[string]string, at time.Time, times float64) {
		if n := int(math.Round(times)); n > 0 {
			add(Event{Time: at.UTC(), Kind: "restart", Severity: "warn", Title: fmt.Sprintf("%s restart %d×", l["pod"], n),
				Detail: fmt.Sprintf("container %s · %s", l["container"], l["namespace"]), Namespace: l["namespace"], Pod: l["pod"]})
		}
	}
	for _, series := range b.series["restarts"] {
		for _, p := range series.Points {
			restarted(series.Labels, time.Unix(p.T, 0), p.V)
		}
	}
	for _, sample := range b.samples["restarts_now"] {
		restarted(sample.Labels, b.at, sample.Value)
	}
	rangeStart := float64(b.at.Add(-b.r.Duration).Unix())
	for _, sample := range b.samples["terminated"] {
		if sample.Value < rangeStart {
			continue
		}
		l := sample.Labels
		severity := "warn"
		if l["reason"] == "OOMKilled" {
			severity = "bad"
		}
		add(Event{Time: time.Unix(int64(sample.Value), 0).UTC(), Kind: "terminated", Severity: severity, Title: fmt.Sprintf("%s %s", l["pod"], l["reason"]),
			Detail: fmt.Sprintf("container %s · %s", l["container"], l["namespace"]), Namespace: l["namespace"], Pod: l["pod"], Reason: l["reason"], ObjectKind: "Pod"})
	}
	for _, series := range b.series["probes"] {
		probe := series.Labels["probe"]
		prev := math.NaN()
		for _, p := range series.Points {
			up := p.V >= 1
			if !math.IsNaN(prev) && (prev >= 1) != up {
				if up {
					add(Event{Time: time.Unix(p.T, 0).UTC(), Kind: "synthetic_up", Severity: "ok", Title: probe + " recovered", Detail: "synthetic check passing again"})
				} else {
					add(Event{Time: time.Unix(p.T, 0).UTC(), Kind: "synthetic_down", Severity: "bad", Title: probe + " failed", Detail: "synthetic check failing"})
				}
			}
			prev = p.V
		}
	}
	for _, e := range kubeEvents(b.samples, rangeStart) {
		add(e)
	}
	if deploys != nil {
		for _, v := range deploys.Versions {
			if v.Deployed {
				detail := "new version seen in traces"
				if v.Source == SourceImage {
					detail = "new image started running"
				}
				add(Event{Time: v.FirstSeen, Kind: "deploy", Severity: "info", Title: fmt.Sprintf("%s %s started serving", v.Service, v.Version),
					Detail: detail, Service: v.Service})
			}
		}
	}
	if watchdog != nil {
		for _, a := range watchdog.Anomalies {
			add(Event{Time: watchdog.GeneratedAt, Kind: "anomaly", Severity: "warn", Title: fmt.Sprintf("%s: unusual %s", a.Service, a.Signal), Reason: a.Signal,
				Detail: fmt.Sprintf("%+.0f%% against the 24-hour average", a.Change), Service: a.Service})
		}
	}
	sort.SliceStable(out.Events, func(i, j int) bool { return out.Events[i].Time.After(out.Events[j].Time) })
	if len(out.Events) > maxEvents {
		out.Events = out.Events[:maxEvents]
	}
	return out
}

// Kubernetes Event objects come from k8s-events-exporter
// (deploy/artemis/k8s-events-exporter) as one series per event, its value the
// last time it happened. A Pod's events are scoped to the workspace's pods,
// any other object's to its namespaces. The exporter has already removed
// addresses, host names and node names from the messages.

var kubeEventLabels = "cluster, namespace, pod, object_kind, object_name, reason, type, message"

// kubeEventQueries reads the hourly points where they hold the range (days).
func kubeEventQueries(w Workspace, r Range, days bool) map[string]string {
	hourly := map[string]string{"unified_k8s_event_last_seen_seconds": dayEventSeen, "unified_k8s_event_count": dayEventCount}
	query := func(metric string, pods bool) string {
		sel := nodeSelector(w, `object_kind="Pod"`)
		if !pods {
			sel = nodeSelector(w, `object_kind!="Pod"`)
		}
		expr := fmt.Sprintf("max_over_time(%s%s[%s])", metric, sel, promDuration(r.Duration))
		if days {
			expr = overDays("max_over_time", hourly[metric]+sel, "max_over_time", metric+sel, r.Duration)
		}
		expr = fmt.Sprintf(`label_replace(%s, "namespace", "$1", "src_namespace", "(.*)")`, expr)
		if pods {
			expr = fmt.Sprintf(`label_replace(%s, "pod", "$1", "object_name", "(.*)")`, expr)
			return inPods(w, fmt.Sprintf("max by (%s) (%s)", kubeEventLabels, expr))
		}
		return inNamespaces(w, fmt.Sprintf("max by (%s) (%s)", kubeEventLabels, expr))
	}
	return map[string]string{
		"k8s_pod_seen": query("unified_k8s_event_last_seen_seconds", true), "k8s_pod_count": query("unified_k8s_event_count", true),
		"k8s_obj_seen": query("unified_k8s_event_last_seen_seconds", false), "k8s_obj_count": query("unified_k8s_event_count", false),
	}
}

func kubeEventKey(l map[string]string) string {
	return l["namespace"] + "\x00" + l["object_kind"] + "\x00" + l["object_name"] + "\x00" + l["reason"] + "\x00" + l["message"]
}

// kubeEventSeverity: Normal is info; a Warning is bad when something failed
// or was evicted or killed, otherwise warn.
func kubeEventSeverity(eventType, reason string) string {
	if eventType != "Warning" {
		return "info"
	}
	for _, bad := range []string{"Failed", "Evict", "OOM", "Kill", "Unhealthy", "NotReady"} {
		if strings.Contains(reason, bad) {
			return "bad"
		}
	}
	return "warn"
}

func kubeEvents(samples map[string][]Sample, rangeStart float64) []Event {
	var out []Event
	for _, side := range []string{"k8s_pod", "k8s_obj"} {
		counts := map[string]float64{}
		for _, sample := range samples[side+"_count"] {
			counts[kubeEventKey(sample.Labels)] = sample.Value
		}
		for _, sample := range samples[side+"_seen"] {
			if math.IsNaN(sample.Value) || sample.Value < rangeStart {
				continue
			}
			l := sample.Labels
			detail := l["message"]
			if n := int(math.Round(counts[kubeEventKey(l)])); n > 1 {
				detail = fmt.Sprintf("%s (%d×)", detail, n)
			}
			e := Event{Time: time.Unix(int64(sample.Value), 0).UTC(), Kind: "k8s", Severity: kubeEventSeverity(l["type"], l["reason"]),
				Title: fmt.Sprintf("%s %s %s", l["object_kind"], l["object_name"], l["reason"]), Detail: detail, Namespace: l["namespace"],
				Reason: l["reason"], ObjectKind: l["object_kind"]}
			if l["object_kind"] == "Pod" {
				e.Pod = l["object_name"]
			}
			out = append(out, e)
		}
	}
	return out
}
