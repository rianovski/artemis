package artemis

import (
	"strings"
	"testing"
	"time"
)

func withRollup(t *testing.T) {
	t.Helper()
	EnableSpanRollup(true)
	EnableServiceRollups(testRollupsSince)
	t.Cleanup(func() { EnableSpanRollup(false); EnableServiceRollups(time.Time{}) })
}

// testRollupsSince is long before any range the tests read.
var testRollupsSince = time.Date(2026, 1, 1, 0, 0, 0, 0, time.UTC)

// A hub that records only the rollup by endpoint is never asked for the others.
func TestServiceRollupsAreReadOnlyOnceTheHubRecordsThem(t *testing.T) {
	week, _ := ParseRange("7d")
	exprs := func() string {
		return strings.Join([]string{
			latencyQuantile(demo, 0.95, "service_name", week.Window, latencyExclusions()...),
			latencyQuantile(demo, 0.95, "service_name", 30*time.Minute, latencyExclusions()...),
			requestRate(demo, "service_name", 30*time.Minute), sloErrorRatio(demo, week.Duration), servicesSeen(demo, week),
		}, "\n")
	}
	withRollup(t)
	if got := exprs(); !serviceRecords.MatchString(got) || !hasDays(week, 0) {
		t.Fatalf("not read: %s", got)
	}
	EnableServiceRollups(time.Time{})
	if got := exprs(); serviceRecords.MatchString(got) || !strings.Contains(got, durationRollup) || !strings.Contains(got, hourlyRollup) || hasDays(week, 0) {
		t.Fatalf("read while the hub has none: %s", got)
	}
	// Recorded for three days: two are held, a week is not.
	EnableServiceRollups(time.Now().Add(-72 * time.Hour))
	two := Range{Key: "2d", Duration: 48 * time.Hour}
	if !hasDays(two, 0) || hasDays(two, 48*time.Hour) || hasDays(week, 0) || strings.Contains(sloErrorRatio(demo, week.Duration), "increase1h") {
		t.Fatal("hourly points read from before they began")
	}
	if two.End = time.Now().Add(-48 * time.Hour); hasDays(two, 0) {
		t.Fatal("a past range read from before the points began")
	}
}

func TestLatencyReadsTheRollupOnlyWhenItHoldsTheAnswer(t *testing.T) {
	raw := latencyQuantile(demo, 0.95, "service_name", 5*time.Minute, latencyExclusions()...)
	if strings.Contains(raw, durationRollup) {
		t.Fatalf("rollup read while switched off: %s", raw)
	}
	withRollup(t)

	got := latencyQuantile(demo, 0.95, "span_name", 5*time.Minute, latencyExclusions()...)
	if !strings.Contains(got, "(sum_over_time("+durationRollup+"{") || strings.Contains(got, "span_name!~") || strings.Contains(got, "Poll") {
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
	bucket, ok := spanIncrease(durationMetric, sel[:len(sel)-1]+`,le="0.5"}`, "service_name, span_name", time.Hour)
	if !ok || !strings.HasPrefix(bucket, "(60 * sum_over_time("+durationRollup) || !strings.Contains(bucket, `le="0.5"`) {
		t.Fatalf("bucket increase = %s", bucket)
	}
	count, ok := spanIncrease(durationCountMetric, sel, "service_name, span_name", time.Hour)
	if !ok || !strings.Contains(count, `le="+Inf"`) {
		t.Fatalf("count increase = %s", count)
	}
	// Past six hours the raw form subtracts an offset; the rollup sums its minutes.
	if got := bucketIncrease(durationMetric+apmSelector(demo, latencyExclusions()...), "span_name", 24*time.Hour); !strings.Contains(got, "sum_over_time("+durationRollup) {
		t.Fatalf("day-long bucket increase = %s", got)
	}
	if got := bucketIncrease(durationMetric+apmSelector(demo), "span_name", 24*time.Hour); strings.Contains(got, durationRollup) {
		t.Fatalf("unfiltered bucket increase read the rollup: %s", got)
	}
	// Two days or more of whole hours read the hourly rollup.
	week, ok := spanIncrease(durationMetric, sel[:len(sel)-1]+`,le="0.5"}`, "service_name, span_name", 7*24*time.Hour)
	if !ok || !strings.HasPrefix(week, "sum_over_time("+hourlyRollup) || !strings.HasSuffix(week, "[168h])") || !strings.Contains(week, `le="0.5"`) {
		t.Fatalf("week increase = %s", week)
	}
	if got, _ := spanIncrease(durationMetric, sel, "service_name, span_name", 24*time.Hour); strings.Contains(got, hourlyRollup) {
		t.Fatalf("a day read the hourly rollup: %s", got)
	}
	if got, _ := spanIncrease(durationMetric, sel, "service_name, span_name", 49*time.Hour+30*time.Minute); strings.Contains(got, hourlyRollup) {
		t.Fatalf("a window of part hours read the hourly rollup: %s", got)
	}
}

func TestServiceLatencyReadsTheServiceRollup(t *testing.T) {
	withRollup(t)
	latency := latencyExclusions()
	got := latencyQuantile(demo, 0.95, "service_name", 30*time.Minute, latency...)
	if !strings.Contains(got, "(sum_over_time("+serviceRollup+"{") {
		t.Fatalf("p95 per service = %s", got)
	}
	one := apmSelector(demo, append([]string{serviceLabel("checkout")}, latency...)...)
	if got, ok := spanIncrease(durationMetric, one, "le", 24*time.Hour); !ok || !strings.HasPrefix(got, "(60 * sum_over_time("+serviceRollup+"{") {
		t.Fatalf("a service's buckets over a day = %s", got)
	}
	health := `span_name!~"(GET /health)"`
	for name, expr := range map[string]string{
		"per endpoint":          latencyQuantile(demo, 0.95, "span_name", 30*time.Minute, latency...),
		"per version":           latencyQuantile(demo, 0.95, "service_name, service_version", 30*time.Minute, latency...),
		"without health checks": latencyQuantile(demo, 0.95, "service_name", 30*time.Minute, append(latencyExclusions(), health)...),
		"successes only":        latencyQuantile(demo, 0.95, "service_name", 30*time.Minute, append(latencyExclusions(), okSpans)...),
	} {
		if strings.Contains(expr, serviceRollup) || !strings.Contains(expr, durationRollup) {
			t.Errorf("%s: %s", name, expr)
		}
	}
}

// A read from before the service rollup began uses the one it is made from.
func TestServiceRollupIsNotReadBeforeItBegan(t *testing.T) {
	withRollup(t)
	expr := latencyQuantile(demo, 0.95, "service_name", 30*time.Minute, latencyExclusions()...)
	since := testRollupsSince
	if got := rollupsFor(expr, since.Add(30*time.Minute)); got != expr {
		t.Fatalf("held whole, yet read as %s", got)
	}
	want := strings.ReplaceAll(expr, serviceRollup, durationRollup)
	if got := rollupsFor(expr, since.Add(29*time.Minute)); got != want {
		t.Fatalf("window begins before the rollup: %s", got)
	}
	compared := strings.ReplaceAll(expr, "[30m]", "[30m] offset 24h")
	if got := rollupsFor(compared, since.Add(24*time.Hour)); strings.Contains(got, serviceRollup) {
		t.Fatalf("offset begins before the rollup: %s", got)
	}
	if got := rollupsFor(compared, since.Add(25*time.Hour)); got != compared {
		t.Fatalf("held whole with its offset, yet read as %s", got)
	}
}

// A week's chart reads the hours' counts, a day's the minutes'.
func TestLongLatencyChartsReadTheHourlyRollup(t *testing.T) {
	withRollup(t)
	week, _ := ParseRange("7d")
	day, _ := ParseRange("24h")
	if got := latencyQuantile(demo, 0.95, "service_name", week.Window, latencyExclusions()...); !strings.Contains(got, "(sum_over_time("+serviceHours+"{") || !strings.Contains(got, "[2h]) / 7200)") {
		t.Fatalf("a week = %s", got)
	}
	if got := latencyQuantile(demo, 0.95, "span_name", week.Window, latencyExclusions()...); !strings.Contains(got, "(sum_over_time("+hourlyRollup+"{") {
		t.Fatalf("a week per endpoint = %s", got)
	}
	for _, window := range []time.Duration{day.Window, 90 * time.Minute, 150 * time.Minute} {
		if got := latencyQuantile(demo, 0.95, "service_name", window, latencyExclusions()...); strings.Contains(got, ":increase1h") {
			t.Errorf("%s read the hours: %s", window, got)
		}
	}
}
