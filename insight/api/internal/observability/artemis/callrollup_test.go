package artemis

import (
	"strings"
	"testing"
	"time"
)

func TestRequestsReadTheRollupThatHoldsThem(t *testing.T) {
	sel := []string{serviceLabel("checkout")}
	raw := requestRate(demo, "service_name", 30*time.Minute, sel...)
	if !strings.Contains(raw, "rate("+callsMetric) {
		t.Fatalf("rollup read while switched off: %s", raw)
	}
	withRollup(t)
	if got := requestRate(demo, "service_name", 30*time.Minute, sel...); !strings.Contains(got, "((avg_over_time("+callsRollup+"{") {
		t.Fatalf("requests = %s", got)
	}
	got := errorPercent(demo, "service_name", 30*time.Minute, append(sel, errorExclusions()...)...)
	if strings.Contains(got, callsMetric) || strings.Contains(got, "span_name") || strings.Count(got, callsNoProbeRollup) != 3 {
		t.Fatalf("errors without probes = %s", got)
	}
	for name, expr := range map[string]string{
		"per endpoint":  requestRate(demo, "span_name", 30*time.Minute, sel...),
		"one endpoint":  requestRate(demo, "service_name", 30*time.Minute, `span_name="GET /"`),
		"health checks": requestRate(demo, "service_name", 30*time.Minute, append(errorExclusions(), `span_name!~"GET /health"`)...),
		"short window":  requestRate(demo, "service_name", 5*time.Minute, sel...),
	} {
		if !strings.Contains(expr, "rate("+callsMetric) {
			t.Errorf("%s: %s", name, expr)
		}
	}
	if got := dependencyP95(demo, "checkout", 30*time.Minute, true); !strings.Contains(got, "sum_over_time("+graphBucketRollup) {
		t.Fatalf("dependency p95 = %s", got)
	}
	if got := downstreamRate(demo, "checkout", 30*time.Minute, true); !strings.Contains(got, "avg_over_time("+graphCallsRollup) || !strings.Contains(got, `failed="true"`) {
		t.Fatalf("failed calls = %s", got)
	}
}

// What a read before the rollups by the minute began asks instead is what was
// asked before there were any.
func TestRollupsFallBackToTheRawCounters(t *testing.T) {
	jobs := serviceLabelFor("nightly", true) // a matcher with braces in its value
	build := func() map[string]string {
		probes := append([]string{jobs}, errorExclusions()...)
		return map[string]string{
			"requests":  requestRate(demo, "service_name", 30*time.Minute, jobs),
			"errors":    errorPercent(demo, "service_name", 30*time.Minute, probes...),
			"p95":       dependencyP95(demo, "checkout", 30*time.Minute, false),
			"callers":   upstreamRate(demo, "checkout", 30*time.Minute, true),
			"slo":       sloErrorRatio(demo, 24*time.Hour),
			"week":      requestRate(demo, "service_name", 2*time.Hour, jobs),
			"week p95":  dependencyP95(demo, "checkout", 2*time.Hour, false),
			"increases": "sum(" + callIncrease(callsMetric, apmSelector(demo, jobs), "", 24*time.Hour, " offset 24h") + ")",
		}
	}
	raw := build()
	withRollup(t)
	// The probe matcher comes last when it is put back, an increase keeps a
	// pair of parentheses, and a rate over hours is the increase by the second.
	plain := func(expr string) string {
		return strings.NewReplacer("(", "", ")", "", " / 7200", "", "rate(", "increase").Replace(strings.Join(sortedMatchers(expr), ""))
	}
	for name, expr := range build() {
		if expr == raw[name] {
			t.Errorf("%s: no rollup read: %s", name, expr)
		}
		if got := rollupsFor(expr, testRollupsSince.Add(72*time.Hour)); got != expr {
			t.Errorf("%s: held whole, yet read as %s", name, got)
		}
		got := rollupsFor(expr, testRollupsSince)
		if strings.Contains(got, "artemis:service_") || plain(got) != plain(raw[name]) {
			t.Errorf("%s:\n got %s\nwant %s", name, got, raw[name])
		}
	}
}

// sortedMatchers is expr with each selector's matchers in order.
func sortedMatchers(expr string) []string {
	var out []string
	for {
		at := strings.Index(expr, "{")
		if at < 0 {
			return append(out, expr)
		}
		size := selectorEnd(expr[at+1:])
		matchers := splitMatchers(expr[at+1 : at+1+size])
		for i := range matchers {
			for j := i + 1; j < len(matchers); j++ {
				if matchers[j] < matchers[i] {
					matchers[i], matchers[j] = matchers[j], matchers[i]
				}
			}
		}
		out = append(out, expr[:at+1], strings.Join(matchers, ","))
		expr = expr[at+1+size:]
	}
}

// The points of a week's chart and a week's totals read the hours; a day's
// totals read the minutes, which end at most two minutes ago.
func TestLongWindowsReadTheHours(t *testing.T) {
	withRollup(t)
	sel := apmSelector(demo, serviceLabel("checkout"))
	for want, got := range map[string]string{
		"(sum_over_time(" + callsHours + "{":       requestRate(demo, "service_name", 2*time.Hour, serviceLabel("checkout")),
		"sum_over_time(" + graphBucketHours + "{":  dependencyP95(demo, "checkout", 6*time.Hour, true),
		"(sum_over_time(" + graphCallsHours + "{":  downstreamRate(demo, "checkout", 2*time.Hour, true),
		"sum_over_time(" + callsHours + "{":        callIncrease(callsMetric, sel, "service_name", 168*time.Hour, ""),
		"sum_over_time(" + callsNoProbeHours + "{": sloErrorRatio(demo, 168*time.Hour),
		"sum_over_time(" + callsRollup + "{":       callIncrease(callsMetric, sel, "service_name", 24*time.Hour, ""),
		"(avg_over_time(" + callsRollup + "{":      requestRate(demo, "service_name", 90*time.Minute, serviceLabel("checkout")),
	} {
		if !strings.Contains(got, want) {
			t.Errorf("want %s in %s", want, got)
		}
	}
	if got := callIncrease(graphRequests, `{client="a"}`, "server", 24*time.Hour, ""); !strings.HasPrefix(got, "increase("+graphRequests) {
		t.Errorf("a day of calls = %s", got)
	}
}

// The endpoints' totals and the Apdex of a week read the hours, those of an
// hour what they read before.
func TestTotalsOfDaysReadTheHourlyRollups(t *testing.T) {
	withRollup(t)
	const week = 7 * 24 * time.Hour
	named := `span_name!~"GET /live|GET /ready"`
	for name, c := range map[string]struct{ week, hour, from string }{
		"requests per endpoint": {
			"sum by (span_name) (" + callIncrease(callsMetric, apmSelector(demo, entrySpans), "span_name", week, "") + ")",
			callIncrease(callsMetric, apmSelector(demo, entrySpans), "span_name", time.Hour, ""), spanCallsHours},
		"time per endpoint": {
			callIncrease(durationSumMetric, apmSelector(demo, entrySpans), "span_name", week, ""),
			callIncrease(durationSumMetric, apmSelector(demo, entrySpans), "span_name", time.Hour, ""), spanTimeHours},
		"requests without named endpoints": {
			callIncrease(callsMetric, apmSelector(demo, named), "", week, " offset 7d"),
			callIncrease(callsMetric, apmSelector(demo, named), "", time.Hour, ""), spanCallsHours},
		"satisfied": {
			apdexExpr(demo, nil, week, "", "0.5", false, nil), apdexExpr(demo, nil, time.Hour, "", "0.5", false, nil), hourlyRollup},
		"all requests a week earlier": {
			apdexExpr(demo, nil, week, " offset 7d", "", false, nil), apdexExpr(demo, nil, time.Hour, "", "", false, nil), serviceHours},
	} {
		if !strings.Contains(c.week, "sum_over_time("+c.from+"{") || strings.Contains(c.week, "traces_") {
			t.Errorf("%s: a week = %s", name, c.week)
		}
		if strings.Contains(c.week, "offset") != strings.Contains(name, "earlier") && name != "requests without named endpoints" {
			t.Errorf("%s: offset lost: %s", name, c.week)
		}
		if strings.Contains(c.hour, ":increase1h") {
			t.Errorf("%s: an hour = %s", name, c.hour)
		}
	}
}
