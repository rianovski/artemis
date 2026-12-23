package artemis

import (
	"fmt"
	"strings"
	"time"
)

// The hub's per-minute rollups of requests and dependencies (ruler groups
// artemis-apm-rollup-calls and -graph, 2026-12-23): what each minute added for
// a service, or pair of services, without endpoint or HTTP status, so the
// points of a window sum to the raw counters' increase. The raw
// counters are kept every few seconds with a series for each of those, and
// each of the ~20 charts and totals of a service page over a day took 1-5 s.
type callRollup struct {
	name, raw string
	labels    map[string]bool
	// left is the matcher the rollup already applied; a query must have it.
	left string
	// below is the first window read from the raw counters again: from an hour
	// on, the hub asks only the samples at a window's edges. Zero: none.
	below time.Duration
	// hours: a point an hour (ruler group artemis-apm-rollup-calls-1h, each
	// (H-62m, H-2m]), for the points of a chart of days and for totals over
	// days (hourlyRateFrom, hourlyFrom).
	hours bool
}

const (
	callsRollup        = "artemis:service_calls:increase1m"
	callsNoProbeRollup = "artemis:service_calls_noprobe:increase1m"
	graphCallsRollup   = "artemis:service_graph_calls:increase1m"
	graphBucketRollup  = "artemis:service_graph_bucket:increase1m"

	callsHours        = "artemis:service_calls:increase1h"
	callsNoProbeHours = "artemis:service_calls_noprobe:increase1h"
	graphCallsHours   = "artemis:service_graph_calls:increase1h"
	graphBucketHours  = "artemis:service_graph_seconds_bucket:increase1h"
	// By endpoint too, for tables of endpoints and services with noise left
	// out by name: requests, and the seconds they took.
	spanCallsHours = "artemis:endpoint_calls:increase1h"
	spanTimeHours  = "artemis:endpoint_duration_sum:increase1h"
)

// callRollupFrom is the shortest window read from these rollups: a shorter
// one is quick on the raw counters and shows the last minute sooner.
const callRollupFrom = 10 * time.Minute

var (
	callLabels = map[string]bool{
		"k8s_cluster_name": true, "artemis_project": true, "deployment_environment_name": true, "k8s_namespace_name": true,
		"service_name": true, "service_version": true, "span_kind": true, "status_code": true,
	}
	spanCallLabels = map[string]bool{
		"k8s_cluster_name": true, "artemis_project": true, "deployment_environment_name": true, "k8s_namespace_name": true,
		"service_name": true, "service_version": true, "span_kind": true, "status_code": true, "span_name": true,
	}
	graphLabels = map[string]bool{
		"client": true, "server": true, "client_k8s_cluster_name": true, "client_artemis_project": true,
		"server_k8s_cluster_name": true, "server_artemis_project": true,
		"connection_type": true, "failed": true,
	}
	graphBucketLabels = map[string]bool{
		"client": true, "server": true, "client_k8s_cluster_name": true, "client_artemis_project": true,
		"server_k8s_cluster_name": true, "server_artemis_project": true, "le": true,
	}
	callRollups = []callRollup{
		{name: callsNoProbeHours, raw: callsMetric, labels: callLabels, left: errorExclusions()[0], hours: true},
		{name: callsHours, raw: callsMetric, labels: callLabels, hours: true},
		{name: spanCallsHours, raw: callsMetric, labels: spanCallLabels, hours: true},
		{name: spanTimeHours, raw: durationSumMetric, labels: spanCallLabels, hours: true},
		{name: graphCallsHours, raw: graphRequests, labels: graphLabels, hours: true},
		{name: graphBucketHours, raw: graphLatency, labels: graphBucketLabels, hours: true},
		{name: callsNoProbeRollup, raw: callsMetric, labels: callLabels, left: errorExclusions()[0], below: 48 * time.Hour},
		{name: callsRollup, raw: callsMetric, labels: callLabels, below: 48 * time.Hour},
		{name: graphCallsRollup, raw: graphRequests, labels: graphLabels, below: time.Hour},
		{name: graphBucketRollup, raw: graphLatency, labels: graphBucketLabels, below: time.Hour},
	}
)

// callRollupFor is the rollup and its selector that hold metric selector
// summed by the labels in by over window; hoursFrom is the first window read
// by the hour.
func callRollupFor(metric, selector, by string, window, hoursFrom time.Duration) (found callRollup, sel string, ok bool) {
	if !spanRollup.Load() || serviceRollups.Load() == 0 || window < callRollupFrom || !strings.HasPrefix(selector, "{") || !strings.HasSuffix(selector, "}") {
		return found, "", false
	}
	matchers := splitMatchers(selector[1 : len(selector)-1])
next:
	for _, rollup := range callRollups {
		if rollup.raw != metric || !keepsLabels(rollup.labels, by) {
			continue
		}
		if rollup.hours && (window < hoursFrom || window%time.Hour != 0 || !heldFrom(time.Now().Add(-window))) || !rollup.hours && window >= rollup.below {
			continue
		}
		kept, left := []string{}, rollup.left == ""
		for _, m := range matchers {
			switch {
			case rollup.left != "" && m == rollup.left:
				left = true
			case rollup.labels[matcherLabel(m)]:
				kept = append(kept, m)
			default:
				continue next
			}
		}
		if left {
			return rollup, "{" + strings.Join(kept, ",") + "}", true
		}
	}
	return found, "", false
}

// callRate is rate(metric selector [window]) to be summed by the labels in
// by, for a figure of the last minutes or the points of a chart: over days
// those are read by the hour. The mean over a range is callMean.
func callRate(metric, selector, by string, window time.Duration) string {
	if rollup, sel, ok := callRollupFor(metric, selector, by, window, hourlyRateFrom); ok {
		if rollup.hours {
			return fmt.Sprintf("(sum_over_time(%s%s[%s]) / %d)", rollup.name, sel, promDuration(window), int(window.Seconds()))
		}
		// The last minute or two are not in yet: a sum would dip there.
		return fmt.Sprintf("(avg_over_time(%s%s[%s]) / 60)", rollup.name, sel, promDuration(window))
	}
	return rateExpr(metric, selector, window)
}

// callMean is the per-second mean of metric selector over window, a range.
func callMean(metric, selector, by string, window time.Duration) string {
	return fmt.Sprintf("(%s / %d)", callIncrease(metric, selector, by, window, ""), int(window.Seconds()))
}

// callBuckets is increase(metric selector [window]) of a histogram's buckets,
// for the points of a chart as callRate.
func callBuckets(metric, selector, by string, window time.Duration) string {
	if rollup, sel, ok := callRollupFor(metric, selector, by, window, hourlyRateFrom); ok {
		return fmt.Sprintf("sum_over_time(%s%s[%s])", rollup.name, sel, promDuration(window))
	}
	return fmt.Sprintf("increase(%s%s[%s])", metric, selector, promDuration(window))
}

// callIncrease is increase(metric selector [window] offset) to be summed by
// the labels in by; offset is empty or " offset <duration>".
func callIncrease(metric, selector, by string, window time.Duration, offset string) string {
	if rollup, sel, ok := callRollupFor(metric, selector, by, window, hourlyFrom); ok {
		return fmt.Sprintf("sum_over_time(%s%s[%s]%s)", rollup.name, sel, promDuration(window), offset)
	}
	return fmt.Sprintf("increase(%s%s[%s]%s)", metric, selector, promDuration(window), offset)
}

// rawCalls turns what callRate and callIncrease read from a rollup back into
// the raw counters' form.
func rawCalls(expr string) string {
	for _, rollup := range callRollups {
		for _, form := range []struct{ open, raw, tail string }{{"(avg_over_time(", "(rate(", " / 60)"}, {"sum_over_time(", "increase(", ""}} {
			open := form.open + rollup.name + "{"
			for {
				at := strings.Index(expr, open)
				if at < 0 {
					break
				}
				from := at + len(open)
				size := selectorEnd(expr[from:])
				if size < 0 {
					break
				}
				inner := expr[from : from+size]
				if rollup.left != "" {
					inner = strings.TrimPrefix(inner+","+rollup.left, ",")
				}
				rest := expr[from+size:]
				if end := strings.Index(rest, ")"+form.tail); form.tail != "" && end >= 0 {
					rest = rest[:end+1] + rest[end+1+len(" / 60"):]
				}
				expr = expr[:at] + form.raw + rollup.raw + "{" + inner + rest
			}
		}
	}
	return expr
}

// selectorEnd is where the brace that ends a selector is in s, which begins
// inside it: one within a quoted value does not end it.
func selectorEnd(s string) int {
	quoted, escaped := false, false
	for i := 0; i < len(s); i++ {
		switch {
		case escaped:
			escaped = false
		case s[i] == '\\' && quoted:
			escaped = true
		case s[i] == '"':
			quoted = !quoted
		case s[i] == '}' && !quoted:
			return i
		}
	}
	return -1
}
