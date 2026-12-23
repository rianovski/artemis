package artemis

import (
	"fmt"
	"regexp"
	"strconv"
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

// hourlyRateFrom is the shortest window a chart's points read from
// hourlyRollup: from two hours on (the 7-day range), a point an hour is as
// fine as the chart. Per minute, a week of p95 per service was refused by the
// hub (query points) and took 6.8 s for one service, against 3.1 s and 1.3 s.
const hourlyRateFrom = 2 * time.Hour

// The hub's per-service rollup of durationRollup (ruler group
// artemis-apm-rollup-service, 2026-12-23): no endpoint, status or version. A
// day of durationRollup is ~19k series for demo-shop-dev, so a p95 per service
// took 5 s, the service page asks six of them, and seven days were refused
// (query points). This holds ~20x fewer series.
const serviceRollup = "artemis:service_duration_bucket:rate1m"

// serviceHours is the hourly rollup of serviceRollup (group
// artemis-apm-rollup-calls-1h), as hourlyRollup is of durationRollup.
const serviceHours = "artemis:service_duration_bucket:increase1h"

// serviceRollups is the oldest point (Unix seconds) of serviceRollup,
// serviceHours, callRollups and the hourly points of dayrollup.go; 0 while the
// hub does not record them. A read that starts earlier uses durationRollup and
// hourlyRollup, which have every label the service ones have, or the raw
// series (rollupsFor, hasDays).
var serviceRollups atomic.Int64

// EnableServiceRollups makes reads that start at since or later use the
// rollups of ruler groups artemis-apm-rollup-service, -calls, -graph,
// -calls-1h and artemis-days-1h. The zero time turns them off. They are read
// only with EnableSpanRollup on too.
func EnableServiceRollups(since time.Time) {
	if since.IsZero() {
		serviceRollups.Store(0)
		return
	}
	serviceRollups.Store(since.Unix())
}

// heldFrom is whether the service rollups hold every point from start on.
func heldFrom(start time.Time) bool {
	since := serviceRollups.Load()
	return spanRollup.Load() && since != 0 && !start.Before(time.Unix(since, 0))
}

var serviceRollupLabels = map[string]bool{
	"k8s_cluster_name": true, "artemis_project": true, "deployment_environment_name": true, "k8s_namespace_name": true,
	"service_name": true, "span_kind": true, "le": true,
}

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
func rollupGroupable(by string) bool { return keepsLabels(rollupLabels, by) }

func keepsLabels(kept map[string]bool, by string) bool {
	for _, label := range strings.Split(by, ",") {
		if label = strings.TrimSpace(label); label != "" && !kept[label] {
			return false
		}
	}
	return true
}

// minuteRollup is the smallest per-minute rollup that holds an answer grouped
// by the labels in by, for a selector rollupSelector made.
func minuteRollup(sel, by string) string {
	if perService(sel, by) {
		return serviceRollup
	}
	return durationRollup
}

// hoursRollup is minuteRollup for the hourly rollups.
func hoursRollup(sel, by string) string {
	if perService(sel, by) {
		return serviceHours
	}
	return hourlyRollup
}

// perService is whether the per-service rollups hold what sel asks by the
// labels in by.
func perService(sel, by string) bool {
	if serviceRollups.Load() == 0 || !keepsLabels(serviceRollupLabels, by) {
		return false
	}
	for _, m := range splitMatchers(sel[1 : len(sel)-1]) {
		if !serviceRollupLabels[matcherLabel(m)] {
			return false
		}
	}
	return true
}

var (
	offsetModifier = regexp.MustCompile(`\boffset (\d+)([smhdw])`)
	serviceRecords = regexp.MustCompile(`artemis:(?:service|endpoint)_\w+:(?:increase|rate)1[mh]\b`)
)

// rollupsFor makes expr, evaluated from start on, read what the per-service
// rollups are made from where they do not reach back far enough.
func rollupsFor(expr string, start time.Time) string {
	if !serviceRecords.MatchString(expr) {
		return expr
	}
	var offset time.Duration
	for _, m := range offsetModifier.FindAllStringSubmatch(expr, -1) {
		if n, err := strconv.ParseInt(m[1], 10, 64); err == nil {
			offset = max(offset, time.Duration(n)*selectorUnits[m[2]])
		}
	}
	if !heldFrom(start.Add(-longestSelector(expr) - offset)) {
		return rawCalls(strings.NewReplacer(serviceRollup, durationRollup, serviceHours, hourlyRollup).Replace(expr))
	}
	return expr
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

// spanRate is rate(metric selector [window]) to be summed by the labels in by,
// read from the rollup when it holds the answer: the mean of its per-minute
// rates over the window, or the hours' counts for a long one. A minute without
// a sample counts as none: avg_over_time weighed an endpoint seen for a few
// minutes as if it had gone on all along (p95 1431 ms over 3 h for 385 ms).
func spanRate(metric, selector, by string, window time.Duration) string {
	if window >= 2*rollupStep && rollupGroupable(by) {
		if sel, ok := rollupSelector(metric, selector); ok {
			if window >= hourlyRateFrom && window%time.Hour == 0 {
				return fmt.Sprintf("(sum_over_time(%s%s[%s]) / %d)", hoursRollup(sel, by), sel, promDuration(window), int(window.Seconds()))
			}
			return fmt.Sprintf("(sum_over_time(%s%s[%s]) / %d)", minuteRollup(sel, by), sel, promDuration(window), int(window/rollupStep))
		}
	}
	return rateExpr(metric, selector, window)
}

// spanIncrease is increase(metric selector [window]) to be summed by the
// labels in by, from the rollup when it holds the answer (each point is a
// minute's per-second rate), else raw.
func spanIncrease(metric, selector, by string, window time.Duration) (string, bool) {
	return spanIncreaseAt(metric, selector, by, window, "")
}

// spanIncreaseAt is spanIncrease an offset ago, "" or " offset <duration>".
func spanIncreaseAt(metric, selector, by string, window time.Duration, offset string) (string, bool) {
	if window >= 2*rollupStep && rollupGroupable(by) {
		if sel, ok := rollupSelector(metric, selector); ok {
			if window >= hourlyFrom && window%time.Hour == 0 {
				return fmt.Sprintf("sum_over_time(%s%s[%s]%s)", hoursRollup(sel, by), sel, promDuration(window), offset), true
			}
			return fmt.Sprintf("(%g * sum_over_time(%s%s[%s]%s))", rollupStep.Seconds(), minuteRollup(sel, by), sel, promDuration(window), offset), true
		}
	}
	return fmt.Sprintf("increase(%s%s[%s]%s)", metric, selector, promDuration(window), offset), false
}
