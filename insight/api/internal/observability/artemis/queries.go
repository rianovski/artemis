package artemis

import (
	"fmt"
	"math"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Workspace is one Artemis cluster/project pair: what an agent install reports
// as, and the unit a team is granted. A new project shows up here once its
// agent sends data; nothing is registered by hand.
type Workspace struct {
	Cluster string `json:"cluster"`
	Project string `json:"project"`
}

func (w Workspace) Key() string { return w.Cluster + "/" + w.Project }

// labelValue is what a cluster, project, service or endpoint name may look
// like before it goes into a selector. Values are quoted as well; this only
// keeps obviously foreign input out.
var labelValue = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._:/@ -]{0,252}$`)

// ValidLabel reports whether value may be used as a label value.
func ValidLabel(value string) bool { return labelValue.MatchString(value) }

func quote(value string) string { return strconv.Quote(value) }

// Range is a time window the pages offer, with the step a chart uses and the
// window rate() averages over.
type Range struct {
	Key      string        `json:"key"`
	Duration time.Duration `json:"-"`
	Step     time.Duration `json:"-"`
	Window   time.Duration `json:"-"`
	// End is a fixed end for an absolute range ("abs:<from>-<to>", picked
	// or zoomed into on a chart); zero means the range ends now.
	End time.Time `json:"-"`
}

// Ranges are the windows the module offers, shortest first. The step keeps a
// chart near 30-170 points so a long range stays light on the single hub.
var Ranges = []Range{
	{Key: "15m", Duration: 15 * time.Minute, Step: 30 * time.Second, Window: 5 * time.Minute},
	{Key: "1h", Duration: time.Hour, Step: time.Minute, Window: 5 * time.Minute},
	{Key: "6h", Duration: 6 * time.Hour, Step: 5 * time.Minute, Window: 10 * time.Minute},
	{Key: "24h", Duration: 24 * time.Hour, Step: 15 * time.Minute, Window: 30 * time.Minute},
	{Key: "7d", Duration: 7 * 24 * time.Hour, Step: time.Hour, Window: 2 * time.Hour},
	{Key: "15d", Duration: 15 * 24 * time.Hour, Step: 3 * time.Hour, Window: 6 * time.Hour},
	{Key: "30d", Duration: 30 * 24 * time.Hour, Step: 6 * time.Hour, Window: 12 * time.Hour},
	// Past the metrics store's 30 days: charts show the 30 days it keeps, and
	// totals over the whole range are taken over those 30 days (client.go,
	// metricSelectorMax).
	{Key: "90d", Duration: 90 * 24 * time.Hour, Step: 24 * time.Hour, Window: 48 * time.Hour},
	{Key: "180d", Duration: 180 * 24 * time.Hour, Step: 48 * time.Hour, Window: 96 * time.Hour},
	{Key: "1y", Duration: 365 * 24 * time.Hour, Step: 96 * time.Hour, Window: 192 * time.Hour},
}

// Absolute ranges: at least a minute, at most a year long, none of it older
// than the long-term store keeps (13 months), ending no later than now.
const (
	minAbsoluteRange = time.Minute
	maxAbsoluteRange = 365 * 24 * time.Hour
	maxLookback      = 395 * 24 * time.Hour
)

// absoluteSteps keep an absolute range's chart near 60-180 points.
var absoluteSteps = []time.Duration{15 * time.Second, 30 * time.Second, time.Minute, 2 * time.Minute, 5 * time.Minute, 10 * time.Minute,
	15 * time.Minute, 30 * time.Minute, time.Hour, 2 * time.Hour, 3 * time.Hour, 6 * time.Hour, 12 * time.Hour, 24 * time.Hour,
	48 * time.Hour, 96 * time.Hour}

// absoluteRange parses "abs:<from>-<to>" (unix seconds) against now.
func absoluteRange(key string, now time.Time) (Range, bool) {
	from, to, ok := strings.Cut(strings.TrimPrefix(key, "abs:"), "-")
	if !ok {
		return Range{}, false
	}
	start, err1 := strconv.ParseInt(from, 10, 64)
	end, err2 := strconv.ParseInt(to, 10, 64)
	if err1 != nil || err2 != nil {
		return Range{}, false
	}
	r := Range{Key: fmt.Sprintf("abs:%d-%d", start, end), Duration: time.Duration(end-start) * time.Second, End: time.Unix(end, 0).UTC()}
	if r.Duration < minAbsoluteRange || r.Duration > maxAbsoluteRange || r.End.After(now.Add(time.Minute)) || now.Sub(time.Unix(start, 0)) > maxLookback {
		return Range{}, false
	}
	r.Step = absoluteSteps[len(absoluteSteps)-1]
	for _, step := range absoluteSteps {
		if r.Duration/step <= 180 {
			r.Step = step
			break
		}
	}
	r.Window = 2 * r.Step
	if r.Window < 5*time.Minute {
		r.Window = 5 * time.Minute
	}
	return r, true
}

// ParseRange returns the named range, or 1h for an empty key. An absolute
// range is "abs:<from>-<to>" in unix seconds.
func ParseRange(key string) (Range, bool) {
	return parseRangeAt(key, time.Now())
}

func parseRangeAt(key string, now time.Time) (Range, bool) {
	if strings.HasPrefix(key, "abs:") {
		return absoluteRange(key, now)
	}
	if key == "" {
		key = "1h"
	}
	for _, r := range Ranges {
		if r.Key == key {
			return r, true
		}
	}
	return Range{}, false
}

func promDuration(d time.Duration) string {
	if d%time.Hour == 0 {
		return fmt.Sprintf("%dh", d/time.Hour)
	}
	if d%time.Minute == 0 {
		return fmt.Sprintf("%dm", d/time.Minute)
	}
	return fmt.Sprintf("%ds", d/time.Second)
}

// --- APM (span metrics from traces) ---

const (
	callsMetric    = "traces_span_metrics_calls_total"
	durationMetric = "traces_span_metrics_duration_seconds_bucket"
	// entrySpans are the spans that answer a request: what Datadog counts as a
	// service's hits.
	entrySpans = `span_kind=~"SPAN_KIND_SERVER|SPAN_KIND_CONSUMER"`
	errorSpans = `status_code="STATUS_CODE_ERROR"`
	okSpans    = `status_code!="STATUS_CODE_ERROR"`
)

func apmSelector(w Workspace, extra ...string) string {
	parts := append([]string{"k8s_cluster_name=" + quote(w.Cluster), "artemis_project=" + quote(w.Project), entrySpans}, extra...)
	return "{" + strings.Join(parts, ",") + "}"
}

func serviceLabel(service string) string { return "service_name=" + quote(service) }

// bucketIncrease is increase() of histogram buckets over window, to be summed
// by the labels in by. Past 6 hours
// it is the counters now minus window ago (new series count from 0, resets
// clamp to 0): the hub keeps span metrics at a few seconds' resolution, and
// increase() over 24 hours of ~48k bucket series selected over a billion
// samples, which VictoriaMetrics refuses (Deployments 24h failed, Scorecards
// waited for it). Two points per series give the same quantiles.
func bucketIncrease(series, by string, window time.Duration) string {
	if i := strings.Index(series, "{"); i > 0 {
		if expr, rolled := spanIncrease(series[:i], series[i:], by, window); rolled {
			return expr
		}
	}
	if window <= 6*time.Hour {
		return fmt.Sprintf("increase(%s[%s])", series, promDuration(window))
	}
	return fmt.Sprintf("(clamp_min(%s - %s offset %s, 0) or %s)", series, series, promDuration(window), series)
}

// agentCounterIncrease is increase() of an agent's counter over window with the
// agent's version label merged: each upgrade starts a new series (label
// otel_scope_version) that carries the whole count, and increase() counted
// it from zero — 48 deadlocks in 6 hours on demo-shop-dev where there were none.
//
// The subquery is read every minute, or coarser for a long window: the metrics
// store evaluates at most 11000 points of one subquery ("subquery exceeds 11000
// evaluations"), and a 15-day or longer Database page failed whole on it.
func agentCounterIncrease(series string, window time.Duration) string {
	if window > metricSelectorMax {
		window = metricSelectorMax
	}
	return fmt.Sprintf("increase((max without (otel_scope_version, otel_scope_name) (%s))[%s:%s])", series, promDuration(window), promDuration(subqueryStep(window, time.Minute)))
}

// subqueryMaxPoints keeps a subquery under the metrics store's 11000
// evaluations, with room for the store's rounding.
const subqueryMaxPoints = 10000

// subqueryStep is the step of a subquery over window: least, or the next whole
// minute that keeps it within subqueryMaxPoints.
func subqueryStep(window, least time.Duration) time.Duration {
	step := least
	if need := window / subqueryMaxPoints; need > step {
		step = need.Truncate(time.Minute)
		if step < need {
			step += time.Minute
		}
	}
	return step
}

func rateExpr(metric, selector string, window time.Duration) string {
	return fmt.Sprintf("rate(%s%s[%s])", metric, selector, promDuration(window))
}

// requestRate is requests per second grouped by the labels in by.
func requestRate(w Workspace, by string, window time.Duration, extra ...string) string {
	return fmt.Sprintf("sum by (%s) (%s)", by, callRate(callsMetric, apmSelector(w, extra...), by, window))
}

// errorPercent is 100 * errors / requests, grouped by the labels in by.
func errorPercent(w Workspace, by string, window time.Duration, extra ...string) string {
	errorsOnly := append(append([]string{}, extra...), errorSpans)
	return fmt.Sprintf("100 * (%s or %s * 0) / %s",
		requestRate(w, by, window, errorsOnly...), requestRate(w, by, window, extra...), requestRate(w, by, window, extra...))
}

// requestMean is requestRate as the requests of the window over its length.
// The store divides rate() by the time each series lived, so a pod of one day
// counted for all 22 of a version: 291 million requests for 74 (2026-12-23).
func requestMean(w Workspace, by string, window time.Duration, extra ...string) string {
	return fmt.Sprintf("sum by (%s) (%s)", by, callMean(callsMetric, apmSelector(w, extra...), by, window))
}

// errorPercentMean is errorPercent of the window's requests (requestMean).
func errorPercentMean(w Workspace, by string, window time.Duration, extra ...string) string {
	errorsOnly := append(append([]string{}, extra...), errorSpans)
	return fmt.Sprintf("100 * (%s or %s * 0) / %s",
		requestMean(w, by, window, errorsOnly...), requestMean(w, by, window, extra...), requestMean(w, by, window, extra...))
}

// latencyQuantile is the q-quantile of request duration in seconds.
func latencyQuantile(w Workspace, q float64, by string, window time.Duration, extra ...string) string {
	sel := apmSelector(w, extra...)
	return fmt.Sprintf("histogram_quantile(%g, sum by (%s, le) (%s))", q, by, spanRate(durationMetric, sel, by, window))
}

// servicesSeen lists every service that answered a request during the range:
// over days from the hourly points, and the last two hours from the counters.
func servicesSeen(w Workspace, r Range) string {
	const by = "service_name, k8s_namespace_name, deployment_environment_name"
	if hours, sel, ok := callRollupFor(callsMetric, apmSelector(w), by, r.Duration, hourlyFrom); ok && hours.hours && hasDays(r, 0) {
		return fmt.Sprintf("group by (%s) (last_over_time(%s%s[%s]) or last_over_time(%s%s[2h]))",
			by, hours.name, sel, promDuration(r.Duration), callsMetric, apmSelector(w))
	}
	return fmt.Sprintf("group by (service_name, k8s_namespace_name, deployment_environment_name) (last_over_time(%s%s[%s]))",
		callsMetric, apmSelector(w), promDuration(r.Duration))
}

// servicesDeployed lists the service the agent named for each pod running
// in the workspace now, so a service with no request yet (idle, or only
// calling others) is still listed. Job pods are left out: each run is a new
// name and none of them serves requests.
func servicesDeployed(w Workspace) string {
	return fmt.Sprintf(`group by (service, namespace, env) (artemis_pod_tags{cluster=%s,project=%s,service!=""} unless on (cluster, namespace, pod) artemis_pod_owner{cluster=%s,owner_kind="Job"})`,
		quote(w.Cluster), quote(w.Project), quote(w.Cluster))
}

// outboundRate is each service's calls out per second, averaged over the
// range: spans it sends as a client or producer.
func outboundRate(w Workspace, r Range) string {
	sel := fmt.Sprintf(`{k8s_cluster_name=%s,artemis_project=%s,span_kind=~"SPAN_KIND_CLIENT|SPAN_KIND_PRODUCER"}`, quote(w.Cluster), quote(w.Project))
	return fmt.Sprintf("sum by (service_name) (%s)", callMean(callsMetric, sel, "service_name", r.Duration))
}

func sloRatio(w Workspace, record string) string {
	return fmt.Sprintf("max by (service_name) (%s{k8s_cluster_name=%s,artemis_project=%s})", record, quote(w.Cluster), quote(w.Project))
}

// --- Service map (service graph from traces) ---

const graphRequests = "traces_service_graph_request_total"

func downstreamRate(w Workspace, service string, window time.Duration, failedOnly bool) string {
	sel := fmt.Sprintf(`{client=%s,client_k8s_cluster_name=%s,client_artemis_project=%s%s}`,
		quote(service), quote(w.Cluster), quote(w.Project), failedSelector(failedOnly))
	return fmt.Sprintf("sum by (server, connection_type) (%s)", callRate(graphRequests, sel, "server, connection_type", window))
}

func upstreamRate(w Workspace, service string, window time.Duration, failedOnly bool) string {
	sel := fmt.Sprintf(`{server=%s,server_k8s_cluster_name=%s,server_artemis_project=%s%s}`,
		quote(service), quote(w.Cluster), quote(w.Project), failedSelector(failedOnly))
	return fmt.Sprintf("sum by (client, connection_type) (%s)", callRate(graphRequests, sel, "client, connection_type", window))
}

func failedSelector(failedOnly bool) string {
	if failedOnly {
		return `,failed="true"`
	}
	return ""
}

// --- Workloads (Kubernetes and containers) ---

// podScope is 1 for every pod the workspace's agent tagged. Infrastructure
// metrics carry no project label, so they are joined to it: a namespace two
// projects share still shows each project only its own pods.
func podScope(w Workspace) string {
	return fmt.Sprintf("group by (cluster, namespace, pod) (artemis_pod_tags{cluster=%s,project=%s})", quote(w.Cluster), quote(w.Project))
}

func namespaceScope(w Workspace) string {
	return fmt.Sprintf("group by (cluster, namespace) (artemis_pod_tags{cluster=%s,project=%s})", quote(w.Cluster), quote(w.Project))
}

// namespaceScopes is namespaceScope of any workspace.
var namespaceScopes = regexp.MustCompile(`group by \(cluster, namespace\) \((artemis_pod_tags\{[^{}]*\})\)`)

// namespacesOnce reads the namespaces a chart of days is of at its two ends:
// worked out at each point they read every pod of the range, 5.5 s over a
// month for 11 namespaces (2026-12-23).
func namespacesOnce(expr string) string {
	return namespaceScopes.ReplaceAllString(expr, "group by (cluster, namespace) ($1 @ end() or $1 @ start())")
}

func inPods(w Workspace, expr string) string {
	return fmt.Sprintf("(%s) * on (cluster, namespace, pod) group_left() %s", expr, podScope(w))
}

func inNamespaces(w Workspace, expr string) string {
	return fmt.Sprintf("(%s) * on (cluster, namespace) group_left() %s", expr, namespaceScope(w))
}

func containerSelector(w Workspace) string {
	return fmt.Sprintf(`{cluster=%s,component="cadvisor",container!="",container!="POD"}`, quote(w.Cluster))
}

func podCPU(w Workspace, window time.Duration) string {
	return inPods(w, fmt.Sprintf("sum by (cluster, namespace, pod) (%s)",
		rateExpr("container_cpu_usage_seconds_total", containerSelector(w), window)))
}

func podMemory(w Workspace) string {
	return inPods(w, fmt.Sprintf("sum by (cluster, namespace, pod) (container_memory_working_set_bytes%s)", containerSelector(w)))
}

// podCPUChart and podMemoryChart are podCPU and podMemory for the points of a
// chart, a week of them from the hourly points.
func (b *batch) podCPUChart(w Workspace) string {
	if !b.daysBy(b.r.Window) {
		return podCPU(w, b.r.Window)
	}
	return inPods(w, fmt.Sprintf("sum by (cluster, namespace, pod) (avg_over_time(%s%s[%s]))", dayCPU, nodeSelector(w), promDuration(b.r.Window)))
}

func (b *batch) podMemoryChart(w Workspace) string {
	if !b.daysBy(b.r.Step) {
		return podMemory(w)
	}
	return inPods(w, fmt.Sprintf("sum by (cluster, namespace, pod) (avg_over_time(%s%s[%s]))", dayMemory, nodeSelector(w), promDuration(b.r.Step)))
}

// oomKills is each container's memory kills in the window, with the hour not
// in the hourly points yet when those are read (days).
func oomKills(w Workspace, window time.Duration, days bool) string {
	raw := "container_oom_events_total" + nodeSelector(w, `container!=""`, `container!="POD"`)
	if !days {
		return fmt.Sprintf("increase(%s[%s])", raw, promDuration(window))
	}
	return fmt.Sprintf(`label_replace(sum_over_time(%s%s[%s]), "part", "hours", "", "") or increase(%s[1h])`, dayOOM, nodeSelector(w), promDuration(window), raw)
}

func podLimit(w Workspace, resource string) string {
	return inPods(w, fmt.Sprintf(`sum by (cluster, namespace, pod) (kube_pod_container_resource_limits{cluster=%s,resource=%s})`,
		quote(w.Cluster), quote(resource)))
}

func podPhase(w Workspace) string {
	return inPods(w, fmt.Sprintf("max by (cluster, namespace, pod, phase) (kube_pod_status_phase{cluster=%s} == 1)", quote(w.Cluster)))
}

func podRestarts(w Workspace, r Range) string {
	return inPods(w, fmt.Sprintf("sum by (cluster, namespace, pod) (%s)", restartsOver(w, r.Duration)))
}

// restartsOver is how often each container was restarted in the window, for one
// point in time (a chart reads every sample anyway: use increase there). The
// count is Kubernetes' own and only grows while the pod lives, so over an hour
// or more it is the count now less the count then, for pods that still run:
// increase() over a week read every sample of every container for it, 8-20 s
// (2026-12-23). A pod created since then counts from 0; one with no count then
// for another reason (a gap in the metrics) is left out, not given its whole
// life's restarts.
func restartsOver(w Workspace, window time.Duration) string {
	const by = "max by (cluster, namespace, pod, container)"
	count := fmt.Sprintf("kube_pod_container_status_restarts_total{cluster=%s}", quote(w.Cluster))
	if window < time.Hour {
		return fmt.Sprintf("increase(%s[%s])", count, promDuration(window))
	}
	young := fmt.Sprintf("(%s (%s) * 0 and on (cluster, namespace, pod) kube_pod_created{cluster=%s} > time() - %d)", by, count, quote(w.Cluster), int(window.Seconds()))
	return fmt.Sprintf("clamp_min(%s (%s) - (%s (%s offset %s) or %s), 0)", by, count, by, count, promDuration(window), young)
}

func deploymentGauge(w Workspace, metric string) string {
	return inNamespaces(w, fmt.Sprintf("max by (cluster, namespace, deployment) (%s{cluster=%s})", metric, quote(w.Cluster)))
}

func topPods(expr string, n int) string { return fmt.Sprintf("topk(%d, %s)", n, expr) }

// cronJobRunPod matches a pod of a CronJob's run: the job, the scheduled
// minute since the epoch, then the pod's own five characters.
var cronJobRunPod = regexp.MustCompile(`-\d{8,}-[a-z0-9]{5}$`)

// foldJobRuns adds up the pods of each CronJob's runs into one series named
// "<job> (runs)", so a busy schedule is one line on a chart instead of a new
// short line every run that crowds out the long-running pods.
func foldJobRuns(series []Series) []Series {
	out := make([]Series, 0, len(series))
	byJob := map[string]int{}
	for _, s := range series {
		pod := s.Labels["pod"]
		if !cronJobRunPod.MatchString(pod) {
			out = append(out, s)
			continue
		}
		name := cronJobRunPod.ReplaceAllString(pod, "") + " (runs)"
		key := s.Labels["namespace"] + "/" + name
		i, ok := byJob[key]
		if !ok {
			labels := map[string]string{}
			for k, v := range s.Labels {
				labels[k] = v
			}
			labels["pod"] = name
			out = append(out, Series{Labels: labels})
			i = len(out) - 1
			byJob[key] = i
		}
		out[i].Points = addPoints(out[i].Points, s.Points, 1)
	}
	return out
}

// topSeries keeps the n series with the highest mean over the whole range.
// A range query must not use topPods: topk is evaluated at every step, so a
// pod that drops out of the top n for a while keeps only scattered points
// and the chart draws dots instead of lines.
func topSeries(series []Series, n int) []Series {
	if len(series) <= n {
		return series
	}
	mean := func(s Series) float64 {
		sum, count := 0.0, 0
		for _, p := range s.Points {
			if !math.IsNaN(p.V) && !math.IsInf(p.V, 0) {
				sum += p.V
				count++
			}
		}
		if count == 0 {
			return 0
		}
		return sum / float64(count)
	}
	out := append([]Series(nil), series...)
	sort.SliceStable(out, func(i, j int) bool { return mean(out[i]) > mean(out[j]) })
	return out[:n]
}

// --- Synthetics ---

func probes(w Workspace) string {
	return fmt.Sprintf("max by (probe) (probe_success{cluster=%s,project=%s})", quote(w.Cluster), quote(w.Project))
}

// --- Discovery ---

// podsPerNamespace counts tagged pods per cluster/project/namespace.
const podsPerNamespace = `count by (cluster, project, namespace) (group by (cluster, project, namespace, pod) (artemis_pod_tags{project!=""}))`

func servicesPerWorkspace(window time.Duration) string {
	return fmt.Sprintf(`count by (k8s_cluster_name, artemis_project) (group by (k8s_cluster_name, artemis_project, service_name) (last_over_time(%s{artemis_project!=""}[%s])))`,
		callsMetric, promDuration(window))
}

// hostsPerWorkspace counts the hosts each workspace runs on: nodes with its
// pods, and machines whose agent labels their metrics with it (a VM).
// A Windows Server reports windows_exporter's names, not node_exporter's (phase 18).
const hostsPerWorkspace = `count by (cluster, project) (group by (cluster, project, node) (artemis_pod_tags{project!=""}) or group by (cluster, project, node) (node_boot_time_seconds{project!=""}) or group by (cluster, project, node) (windows_system_system_up_time{project!=""}))`
