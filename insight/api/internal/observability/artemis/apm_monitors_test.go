package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

func apmTemplate(t *testing.T, key string) MonitorTemplate {
	t.Helper()
	tpl, ok := monitorTemplate(key)
	if !ok {
		t.Fatalf("%s is not a template", key)
	}
	return tpl
}

// The endpoint-level monitors leave out long polls and probes, the same
// static lists the service-level latency uses.
func TestEndpointMonitorsLeaveOutLongPollsAndProbes(t *testing.T) {
	for _, key := range []string{"endpoint_error_rate", "http_5xx_new", "service_apdex"} {
		expr := apmTemplate(t, key).expr(demo, Monitor{})
		for _, want := range []string{`span_name!~"` + longPollSpanRegex + `"`, `span_name!~"` + probeSpanRegex + `"`, `"shop-k3s"`, `"shop-platform"`} {
			if !strings.Contains(expr, want) {
				t.Errorf("%s misses %s: %s", key, want, expr)
			}
		}
	}
}

func TestEndpointErrorRateGroupsByEndpointAndNeedsTraffic(t *testing.T) {
	tpl := apmTemplate(t, "endpoint_error_rate")
	expr := tpl.expr(demo, Monitor{Service: "orders"})
	if !strings.Contains(expr, "sum by (service_name, span_name)") || !strings.Contains(expr, `service_name="orders"`) || !strings.Contains(expr, ">= 0.05") {
		t.Errorf("expr = %s", expr)
	}
	if tpl.DefaultWarn == nil || *tpl.DefaultWarn != 5 || tpl.DefaultCritical != 20 {
		t.Errorf("thresholds = %+v", tpl)
	}
	// Both labels make the group, so two endpoints never merge.
	if g := monitorGroup(tpl.groupLabels, map[string]string{"service_name": "orders", "span_name": "GET /a"}); g != "orders/GET /a" {
		t.Errorf("group = %q", g)
	}
}

func TestNewFailingEndpointComparesWithTheDayBefore(t *testing.T) {
	expr := apmTemplate(t, "http_5xx_new").expr(demo, Monitor{})
	for _, want := range []string{`status_code="STATUS_CODE_ERROR"`, "[24h] offset 5m", "unless on (service_name, span_name)", "[5m]"} {
		if !strings.Contains(expr, want) {
			t.Errorf("misses %s: %s", want, expr)
		}
	}
}

func TestApdexShortfallUsesTheLatencyBucketEdges(t *testing.T) {
	tpl := apmTemplate(t, "service_apdex")
	expr := tpl.expr(demo, Monitor{})
	for _, want := range []string{`le="` + leValue(500) + `"`, `le="` + leValue(2000) + `"`, "[15m]", ">= 0.1", "clamp_min("} {
		if !strings.Contains(expr, want) {
			t.Errorf("misses %s: %s", want, expr)
		}
	}
	if !containsInt(SLOThresholdsMs, apdexTargetMs) || !containsInt(SLOThresholdsMs, apdexToleratedMs) {
		t.Error("Apdex thresholds must be histogram bucket edges")
	}
	// A shortfall of 15 and 30 is an Apdex of 0.85 and 0.7.
	if *tpl.DefaultWarn != 15 || tpl.DefaultCritical != 30 {
		t.Errorf("thresholds = %+v", tpl)
	}
}

// The failing peer is never part of the group: peers can be addresses.
func TestDependencyFailingGroupsByTheCallerOnly(t *testing.T) {
	tpl := apmTemplate(t, "dependency_failing")
	expr := tpl.expr(demo, Monitor{Service: "orders"})
	for _, want := range []string{"max by (client)", `client_k8s_cluster_name="shop-k3s"`, `client_artemis_project="shop-platform"`, `client="orders"`, `failed="true"`, ">= 0.05"} {
		if !strings.Contains(expr, want) {
			t.Errorf("misses %s: %s", want, expr)
		}
	}
	if len(tpl.groupLabels) != 1 || tpl.groupLabels[0] != "client" {
		t.Errorf("groupLabels = %v", tpl.groupLabels)
	}
	if err := (Monitor{Name: "x", Template: "dependency_failing", Critical: 20, Service: `a"}`}).Validate(); err == nil {
		t.Error("a service that is not a label passed")
	}
}

func TestFaultyDeploymentMonitorReadsDeploymentChecks(t *testing.T) {
	tpl := apmTemplate(t, "faulty_deployment")
	if tpl.eval == nil || tpl.expr != nil {
		t.Fatal("faulty_deployment is judged in Go")
	}
	release := imgNow.Add(-2 * time.Hour)
	s := serviceWithRelease(release, windowStat{ptr(3), ptr(0.5), ptr(120)}, windowStat{ptr(3), ptr(9), ptr(900)})
	readings, err := s.EvaluateMonitor(context.Background(), demo, Monitor{Template: "faulty_deployment"})
	if err != nil {
		t.Fatal(err)
	}
	if len(readings) != 1 || readings[0].Group != "orders" || readings[0].Value != 1 {
		t.Fatalf("readings = %+v", readings)
	}
	if m := (Monitor{Template: "faulty_deployment", Critical: 1}); m.classify(1) != MonitorCritical {
		t.Error("one faulty deployment is critical")
	}
	other, err := s.EvaluateMonitor(context.Background(), demo, Monitor{Template: "faulty_deployment", Service: "billing"})
	if err != nil || len(other) != 0 {
		t.Errorf("a monitor for another service reads %v, %v", other, err)
	}
	healthy := serviceWithRelease(release, windowStat{ptr(3), ptr(0.5), ptr(120)}, windowStat{ptr(3), ptr(0.5), ptr(120)})
	if r, err := healthy.EvaluateMonitor(context.Background(), demo, Monitor{Template: "faulty_deployment"}); err != nil || len(r) != 0 {
		t.Errorf("a healthy release reads %v, %v", r, err)
	}
}

func TestEndpointMonitorsReachHomeOnTheirService(t *testing.T) {
	in := healthInputs()
	in.MonitorsRead = true
	in.Monitors = []Monitor{{Name: "Endpoints", Template: "endpoint_error_rate", Critical: 20, Enabled: true,
		Groups: []MonitorState{{Group: "orders/GET /a", Status: MonitorCritical, Since: imgNow, Value: f64(40)}}}}
	issue := issueFor(t, BuildHealth(in), "service", "orders")
	if issue.Signals[0].Reason != "endpoint_error_rate" {
		t.Errorf("issue = %+v", issue)
	}
}
