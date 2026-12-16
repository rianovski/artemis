package artemis

import (
	"fmt"
	"strings"
	"sync/atomic"
	"time"
)

// The hub's per-minute rollup of the server/consumer latency histogram
// (vmalert group artemis-apm-rollup, 2026-11-19). It leaves out what
// latencyExclusions leaves out (probe traffic, long polls) and keeps only the
// labels in rollupLabels, at one point a minute.
//
// Latency queries over the raw histogram carried two case-insensitive
// span_name regexes over ~128k bucket series at ~9 s resolution: 5-6 s each,
// and with the pages, beats and monitors that repeat them about four
// vmselect cores busy, so every other read waited. The same question over the
// rollup reads ~6x fewer series at ~7x fewer points, with no regex.
//
// A query reads the rollup only when it asks exactly what the rollup holds:
// both latency exclusions among its matchers, every other matcher and every
// grouping label one the rollup keeps, and a window of at least two rule
// steps. Anything else reads the raw histogram as before.
const durationRollup = "artemis:span_duration_bucket:rate1m"

// rollupStep is the rule's evaluation interval: each point is a per-second
// rate, so a minute's increase is 60 times it.
const rollupStep = time.Minute

// The hub's hourly rollup of durationRollup (Artemis ruler group
// artemis-apm-rollup-1h, 2026-12-06, replayed back to 2026-11-28): each point
// is an hour's count, (H-62m, H-2m] for the point at hour H. The 7-day latency
// SLO summed 10 080 minutes for four buckets, ~25M points, and the hub
// refused it (query points); from this rollup it reads 168 a series.
const hourlyRollup = "artemis:span_duration_bucket:increase1h"

// hourlyFrom is the shortest whole-hour window an increase reads from
// hourlyRollup: its hours lag the window by up to an hour at each end, under
// 2% of two days.
const hourlyFrom = 48 * time.Hour

var rollupLabels = map[string]bool{
	"k8s_cluster_name": true, "artemis_project": true, "deployment_environment_name": true, "k8s_namespace_name": true,
	"service_name": true, "service_version": true, "span_kind": true, "span_name": true, "status_code": true, "le": true,
}

// spanRollup is set when the hub records the rollup (ARTEMIS_SPAN_ROLLUP=true,
// module.go): before it does, and before its history was replayed, the
// rollup would answer empty.
var spanRollup atomic.Bool

// EnableSpanRollup makes latency queries read the hub's rollup when they can.
func EnableSpanRollup(on bool) { spanRollup.Store(on) }

// rollupGroupable reports whether every label in by (comma separated) is one
// the rollup keeps.
func rollupGroupable(by string) bool {
	for _, label := range strings.Split(by, ",") {
		if label = strings.TrimSpace(label); label != "" && !rollupLabels[label] {
			return false
		}
	}
	return true
}

// splitMatchers splits the inside of a selector ("a=\"x\",b!~\"y,z\"") into
// matchers, keeping commas inside quoted values.
func splitMatchers(inner string) []string {
	var out []string
	start, quoted, escaped := 0, false, false
	for i, c := range inner {
		switch {
		case escaped:
			escaped = false
		case c == '\\' && quoted:
			escaped = true
		case c == '"':
			quoted = !quoted
		case c == ',' && !quoted:
			out = append(out, strings.TrimSpace(inner[start:i]))
			start = i + 1
		}
	}
	if rest := strings.TrimSpace(inner[start:]); rest != "" {
		out = append(out, rest)
	}
	return out
}

// matcherLabel is the label name a matcher tests.
func matcherLabel(m string) string {
	if i := strings.IndexAny(m, "=!~"); i > 0 {
		return strings.TrimSpace(m[:i])
	}
	return ""
}

// rollupSelector is the rollup's selector for a raw duration histogram
// selector ("{...}"), when the rollup holds the answer. The count metric is
// the histogram's +Inf bucket.
func rollupSelector(metric, selector string) (string, bool) {
	if !spanRollup.Load() || (metric != durationMetric && metric != durationCountMetric) {
		return "", false
	}
	if !strings.HasPrefix(selector, "{") || !strings.HasSuffix(selector, "}") {
		return "", false
	}
	exclusions := latencyExclusions()
	found := 0
	kept := []string{}
	for _, m := range splitMatchers(selector[1 : len(selector)-1]) {
		if m == exclusions[0] || m == exclusions[1] {
			found++
			continue
		}
		if !rollupLabels[matcherLabel(m)] {
			return "", false
		}
		kept = append(kept, m)
	}
	if found != len(exclusions) {
		return "", false
	}
	if metric == durationCountMetric {
		kept = append(kept, `le="+Inf"`)
	}
	return "{" + strings.Join(kept, ",") + "}", true
}

// spanRate is rate(metric selector [window]), read from the rollup when it
// holds the answer: the mean of its per-minute rates over the window.
func spanRate(metric, selector string, window time.Duration) string {
	if window >= 2*rollupStep {
		if sel, ok := rollupSelector(metric, selector); ok {
			return fmt.Sprintf("avg_over_time(%s%s[%s])", durationRollup, sel, promDuration(window))
		}
	}
	return rateExpr(metric, selector, window)
}

// spanIncrease is increase(metric selector [window]) from the rollup when it
// holds the answer (each point is a minute's per-second rate), else raw.
func spanIncrease(metric, selector string, window time.Duration) (string, bool) {
	if window >= 2*rollupStep {
		if sel, ok := rollupSelector(metric, selector); ok {
			if window >= hourlyFrom && window%time.Hour == 0 {
				return fmt.Sprintf("sum_over_time(%s%s[%s])", hourlyRollup, sel, promDuration(window)), true
			}
			return fmt.Sprintf("(%g * sum_over_time(%s%s[%s]))", rollupStep.Seconds(), durationRollup, sel, promDuration(window)), true
		}
	}
	return fmt.Sprintf("increase(%s%s[%s])", metric, selector, promDuration(window)), false
}
