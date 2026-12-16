package artemis

import (
	"strings"
	"testing"
)

func TestSLOTargetRules(t *testing.T) {
	for ms, want := range map[int]string{5: "0.005", 25: "0.025", 100: "0.1", 250: "0.25", 500: "0.5", 1000: "1.0", 2000: "2.0", 10000: "10.0"} {
		if got := leValue(ms); got != want {
			t.Errorf("leValue(%d) = %q, want %q (the histogram's own spelling)", ms, got, want)
		}
	}
	good := SLOTarget{Service: "orders-api", Availability: 0.999, Latency: 0.9, ThresholdMs: 250, WindowDays: 28}
	if err := good.Validate(); err != nil {
		t.Fatalf("a valid target was refused: %v", err)
	}
	for name, bad := range map[string]SLOTarget{
		"threshold off a bucket edge": {Service: "a", Availability: 0.99, Latency: 0.9, ThresholdMs: 300, WindowDays: 7},
		"window not offered":          {Service: "a", Availability: 0.99, Latency: 0.9, ThresholdMs: 500, WindowDays: 30},
		"availability too low":        {Service: "a", Availability: 0.5, Latency: 0.9, ThresholdMs: 500, WindowDays: 7},
		"service with a quote":        {Service: `a"b`, Availability: 0.99, Latency: 0.9, ThresholdMs: 500, WindowDays: 7},
	} {
		if bad.Validate() == nil {
			t.Errorf("%s was accepted", name)
		}
	}
	if q := sloSlowRatio(Workspace{Cluster: "c", Project: "p"}, 0, 1000); !strings.Contains(q, `le="1.0"`) || !strings.Contains(q, `span_kind="SPAN_KIND_SERVER"`) {
		t.Errorf("slow ratio does not read the 1 s bucket of server spans: %s", q)
	}
}

func TestSLOStatusAndExhaustion(t *testing.T) {
	f := func(v float64) *float64 { return &v }
	if got := sloStatus(SLORow{}); got != "no-data" {
		t.Errorf("no numbers = %q", got)
	}
	if got := sloStatus(SLORow{Availability: f(0.99), AvailabilityBudget: f(-0.1)}); got != "breached" {
		t.Errorf("spent budget = %q", got)
	}
	if got := sloStatus(SLORow{Availability: f(0.999), AvailabilityBudget: f(0.8), Burn1h: f(20)}); got != "burning" {
		t.Errorf("fast burn = %q", got)
	}
	if got := sloStatus(SLORow{Availability: f(0.999), AvailabilityBudget: f(0.1)}); got != "warning" {
		t.Errorf("little budget left = %q", got)
	}
	if got := sloStatus(SLORow{Availability: f(0.9999), AvailabilityBudget: f(0.9), Burn1h: f(1)}); got != "ok" {
		t.Errorf("healthy = %q", got)
	}
	// Half a 7-day budget left, burning at 2x: 0.5 * 168 h / 2 = 42 h.
	if h := exhaustHours(f(0.5), f(2), 7); h == nil || *h != 42 {
		t.Errorf("exhaustion = %v, want 42 h", h)
	}
	if exhaustHours(f(0.5), f(0), 7) != nil || exhaustHours(f(-1), f(3), 7) != nil {
		t.Error("no burn or no budget must have no exhaustion time")
	}
	if targetsKey(nil) != "default" || targetsKey(map[string]SLOTarget{"a": {Availability: 0.99}}) == targetsKey(map[string]SLOTarget{"a": {Availability: 0.999}}) {
		t.Error("the cache key must follow the targets")
	}
}
