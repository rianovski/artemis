package artemis

import (
	"strings"
	"testing"
	"time"
)

func withRollup(t *testing.T) {
	t.Helper()
	EnableSpanRollup(true)
	t.Cleanup(func() { EnableSpanRollup(false) })
}

func TestLatencyReadsTheRollupOnlyWhenItHoldsTheAnswer(t *testing.T) {
	raw := latencyQuantile(demo, 0.95, "service_name", 5*time.Minute, latencyExclusions()...)
	if strings.Contains(raw, durationRollup) {
		t.Fatalf("rollup read while switched off: %s", raw)
	}
	withRollup(t)

	got := latencyQuantile(demo, 0.95, "service_name", 5*time.Minute, latencyExclusions()...)
	if !strings.Contains(got, "avg_over_time("+durationRollup+"{") || strings.Contains(got, "span_name!~") || strings.Contains(got, "Poll") {
		t.Fatalf("expected the rollup without the exclusion regexes: %s", got)
	}
	if !strings.Contains(got, "k8s_cluster_name="+quote(demo.Cluster)) || !strings.Contains(got, `span_kind=~"SPAN_KIND_SERVER|SPAN_KIND_CONSUMER"`) {
		t.Fatalf("workspace and kind matchers lost: %s", got)
	}

	for name, expr := range map[string]string{
		"no exclusions":         latencyQuantile(demo, 0.95, "service_name", 5*time.Minute),
		"one exclusion only":    latencyQuantile(demo, 0.95, "service_name", 5*time.Minute, latencyExclusions()[0]),
		"label the rollup lost": latencyQuantile(demo, 0.95, "service_name", 5*time.Minute, append(latencyExclusions(), `http_route="/x"`)...),
		"grouped by lost label": latencyQuantile(demo, 0.95, "instance", 5*time.Minute, latencyExclusions()...),
		"window under 2 steps":  latencyQuantile(demo, 0.95, "service_name", time.Minute, latencyExclusions()...),
	} {
		if strings.Contains(expr, durationRollup) {
			t.Errorf("%s: read the rollup: %s", name, expr)
		}
	}
}

func TestRollupKeepsHealthCheckRegexesWithCommas(t *testing.T) {
	withRollup(t)
	health := `span_name!~"(GET /health|GET /a,b)"`
	got := latencyQuantile(demo, 0.95, "span_name", 5*time.Minute, append(latencyExclusions(), health)...)
	if !strings.Contains(got, durationRollup) || !strings.Contains(got, health) {
		t.Fatalf("health-check matcher lost or rollup skipped: %s", got)
	}
}

func TestRollupIncreaseAndCount(t *testing.T) {
	withRollup(t)
	sel := sloServerSelector(demo, latencyExclusions()...)
	bucket, ok := spanIncrease(durationMetric, sel[:len(sel)-1]+`,le="0.5"}`, time.Hour)
	if !ok || !strings.HasPrefix(bucket, "(60 * sum_over_time("+durationRollup) || !strings.Contains(bucket, `le="0.5"`) {
		t.Fatalf("bucket increase = %s", bucket)
	}
	count, ok := spanIncrease(durationCountMetric, sel, time.Hour)
	if !ok || !strings.Contains(count, `le="+Inf"`) {
		t.Fatalf("count increase = %s", count)
	}
	// Past six hours the raw form subtracts an offset; the rollup sums its minutes.
	if got := bucketIncrease(durationMetric+apmSelector(demo, latencyExclusions()...), 24*time.Hour); !strings.Contains(got, "sum_over_time("+durationRollup) {
		t.Fatalf("day-long bucket increase = %s", got)
	}
	if got := bucketIncrease(durationMetric+apmSelector(demo), 24*time.Hour); strings.Contains(got, durationRollup) {
		t.Fatalf("unfiltered bucket increase read the rollup: %s", got)
	}
	// Two days or more of whole hours read the hourly rollup.
	week, ok := spanIncrease(durationMetric, sel[:len(sel)-1]+`,le="0.5"}`, 7*24*time.Hour)
	if !ok || !strings.HasPrefix(week, "sum_over_time("+hourlyRollup) || !strings.HasSuffix(week, "[168h])") || !strings.Contains(week, `le="0.5"`) {
		t.Fatalf("week increase = %s", week)
	}
	if got, _ := spanIncrease(durationMetric, sel, 24*time.Hour); strings.Contains(got, hourlyRollup) {
		t.Fatalf("a day read the hourly rollup: %s", got)
	}
	if got, _ := spanIncrease(durationMetric, sel, 49*time.Hour+30*time.Minute); strings.Contains(got, hourlyRollup) {
		t.Fatalf("a window of part hours read the hourly rollup: %s", got)
	}
}
