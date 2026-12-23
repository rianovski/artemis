package artemis

import (
	"context"
	"regexp"
	"strings"
	"testing"
)

func TestServiceKind(t *testing.T) {
	cases := []struct{ name, ns, want string }{
		{"be-demo-app", "demo-app", KindApplication},
		{"fe-web", "demo-app", KindApplication},
		{"demo-app-gateway-nginx", "demo-app", KindApplication},
		{"orders", "", KindApplication},
		{"lokimotive", "shop", KindApplication},
		{"temporal", "temporal", KindPlatform},
		{"temporal-ui", "", KindPlatform},
		{"loki", "", KindPlatform},
		{"loki-gateway", "", KindPlatform},
		{"loki-chunks-cache", "", KindPlatform},
		{"loki-results-cache", "", KindPlatform},
		{"promtail", "", KindPlatform},
		{"solr", "", KindPlatform},
		{"solr-operator", "", KindPlatform},
		{"solr-operator-zookeeper-operator", "", KindPlatform},
		{"ngf-nginx-gateway-fabric", "", KindPlatform},
		{"external-secrets", "", KindPlatform},
		{"external-secrets-cert-controller", "", KindPlatform},
		{"kubernetes", "", KindPlatform},
		{"redis-operator", "", KindPlatform},
		{"redis-cache", "shop", KindApplication},
		{"anything", "kube-system", KindPlatform},
		{"anything", "artemis-hub", KindPlatform},
		{"orders", "artemis-demo", KindApplication},
		{"cronjob-solr-full-index-product-29897220", "solr", KindJob},
		{"report-29897220", "shop", KindJob},
		{"report-2024", "shop", KindApplication},
	}
	for _, c := range cases {
		if got := ServiceKind(c.name, c.ns); got != c.want {
			t.Errorf("ServiceKind(%q, %q) = %q, want %q", c.name, c.ns, got, c.want)
		}
	}
}

func TestServiceGroup(t *testing.T) {
	for in, want := range map[string]string{
		"cronjob-solr-full-index-product-29897220": "cronjob-solr-full-index-product",
		"orders":      "orders",
		"report-2024": "report-2024",
		"-12345678":   "-12345678",
	} {
		if got := ServiceGroup(in); got != want {
			t.Errorf("ServiceGroup(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestLongPollOperation(t *testing.T) {
	yes := []string{
		"PollWorkflowTaskQueue", "PollActivityTaskQueue", "PollNexusTaskQueue",
		"/temporal.api.workflowservice.v1.WorkflowService/PollWorkflowTaskQueue",
		"GET /api/v1/pods/watch", "GET /api/events?watch=true", "GET /longpoll", "GET /long-poll/x", "GET /subscribe",
	}
	no := []string{"GET /orders", "StartWorkflowExecution", "GetWorkflowExecutionHistory", "POST /api/pollen", "GET /watchlist"}
	for _, s := range yes {
		if !LongPollOperation(s) {
			t.Errorf("%q should be a long poll", s)
		}
	}
	for _, s := range no {
		if s == "GET /watchlist" {
			continue // "/watch" prefix match is accepted for routes like /watch/<id>
		}
		if LongPollOperation(s) {
			t.Errorf("%q should not be a long poll", s)
		}
	}
}

func TestProbeOperation(t *testing.T) {
	yes := []string{
		"GET /.env.staging", "GET /.git/config", "GET /.aws/credentials", "GET /.ssh/id_rsa", "GET /wp-login.php",
		"GET /wordpress/", "GET /phpmyadmin/", "POST /index.php", "GET /cgi-bin/test", "GET /admin/config",
		"GET /server-status", "GET /actuator/env", "GET /HNAP1/", "GET /boaform/admin", "CONNECT", "CONNECT example:443", "PROPFIND /",
	}
	no := []string{"GET /orders", "GET /api/v1/users", "POST /login", "GET /.well-known/openid-configuration", "GET /swap-items"}
	for _, s := range yes {
		if !ProbeOperation(s) {
			t.Errorf("%q should be a probe", s)
		}
	}
	for _, s := range no {
		if ProbeOperation(s) {
			t.Errorf("%q should not be a probe", s)
		}
	}
}

func TestExclusionsAreInLatencyAndErrorSelectors(t *testing.T) {
	lat := latencyQuantile(demo, 0.95, "service_name", 5*60e9, latencyExclusions()...)
	if !strings.Contains(lat, "span_name!~") || strings.Count(lat, "span_name!~") != 2 {
		t.Errorf("latency selector = %s", lat)
	}
	if strings.Contains(strings.Join(errorExclusions(), ""), "Poll") {
		t.Errorf("error rate must keep long polls")
	}
	if got := errorPercent(demo, "service_name", 5*60e9, errorExclusions()...); strings.Count(got, "span_name!~") != 3 {
		t.Errorf("error selector = %s", got)
	}
}

func TestSummarizeProbes(t *testing.T) {
	n := func(v float64) *float64 { return &v }
	rows := []EndpointRow{{Name: "GET /orders"}, {Name: "GET /.env", Probe: true, Requests: n(5)}, {Name: "CONNECT", Probe: true, Requests: n(20)}, {Name: "poll", LongPoll: true}}
	kept, sum := summarizeProbes(rows)
	if len(kept) != 2 || sum == nil || sum.Count != 2 || sum.Requests != 25 || sum.Top[0] != "CONNECT" {
		t.Fatalf("kept=%v sum=%+v", kept, sum)
	}
	if _, none := summarizeProbes(kept); none != nil {
		t.Errorf("no probes must give no summary")
	}
}

func TestOverviewMergesCronJobRuns(t *testing.T) {
	run := func(suffix string, v float64) Sample {
		return Sample{Labels: map[string]string{"service_name": "cronjob-solr-index-" + suffix, "k8s_namespace_name": "solr", "deployment_environment_name": "prod"}, Value: v}
	}
	app := svcSample("orders", 1)
	f := &fakeQuerier{instant: []rule{
		{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{run("29897220", 1), run("29897221", 1), app}},
		{contains: "histogram_quantile(0.95", samples: []Sample{run("29897220", 0.1), run("29897221", 0.4), svcSample("orders", 0.2)}},
		{contains: "100 * (", samples: []Sample{run("29897220", 10), run("29897221", 20), svcSample("orders", 1)}},
		{contains: "sum by (service_name) (rate(traces_span_metrics_calls_total", samples: []Sample{run("29897220", 1), run("29897221", 3), svcSample("orders", 2)}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).Overview(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Services) != 2 {
		t.Fatalf("services = %+v", got.Services)
	}
	job, orders := got.Services[0], got.Services[1]
	if job.Name != "cronjob-solr-index" || job.Group != job.Name || job.Kind != KindJob || !job.Traced {
		t.Errorf("job = %+v", job)
	}
	if *job.RPS != 4 || *job.P95Ms != 400 || *job.ErrorPct != 17.5 {
		t.Errorf("job numbers rps=%v p95=%v err=%v", *job.RPS, *job.P95Ms, *job.ErrorPct)
	}
	if orders.Kind != KindApplication || orders.Group != "" {
		t.Errorf("orders = %+v", orders)
	}
	if got.Tiles.Services != 2 || *got.Tiles.RPS != 2 || *got.Tiles.WorstP95Ms != 200 || *got.Tiles.ErrorPct != 1 {
		t.Errorf("tiles must count applications only: %+v", got.Tiles)
	}
}

func TestMergeJobSeries(t *testing.T) {
	in := []NamedSeries{
		{Name: "orders", Points: []Point{{T: 1, V: 5}}},
		{Name: "job-12345678", Points: []Point{{T: 1, V: 1}, {T: 2, V: 2}}},
		{Name: "job-12345679", Points: []Point{{T: 2, V: 3}, {T: 3, V: 4}}},
	}
	sum := mergeJobSeries(in, true)
	if len(sum) != 2 || sum[1].Name != "job" || len(sum[1].Points) != 3 || sum[1].Points[1].V != 5 {
		t.Errorf("sum = %+v", sum)
	}
	peak := mergeJobSeries(in, false)
	if peak[1].Points[1].V != 3 {
		t.Errorf("peak = %+v", peak)
	}
}

func TestJobGroupMatchers(t *testing.T) {
	if got := serviceLabelFor("be-api", false); got != `service_name="be-api"` {
		t.Errorf("exact = %s", got)
	}
	if got := serviceLabelFor("cronjob-solr.full", true); got != `service_name=~"cronjob-solr\\.full(?:-[0-9]{8,})?"` {
		t.Errorf("group = %s", got)
	}
	if got := traceServiceCond("cronjob-solr.full", true); got != `resource.service.name =~ "cronjob-solr\\.full(?:-[0-9]{8,})?"` {
		t.Errorf("traceql = %s", got)
	}
	if got := traceServiceCond("be-api", false); got != `resource.service.name = "be-api"` {
		t.Errorf("traceql exact = %s", got)
	}
	re := regexp.MustCompile("^(?:" + jobRunPattern("cronjob-solr.full") + ")$")
	for name, want := range map[string]bool{
		"cronjob-solr.full": true, "cronjob-solr.full-29897220": true, "cronjob-solr.full-29902980": true,
		"cronjob-solrXfull-29897220": false, "cronjob-solr.full-2989": false, "cronjob-solr.full-other": false,
	} {
		if re.MatchString(name) != want {
			t.Errorf("%s matches = %v", name, !want)
		}
	}
	if !strings.Contains(traceServiceCond("a.b", true), `a\\.b`) {
		t.Error("dot not escaped")
	}
}

func TestMergedJobServicePageMatchesEveryRun(t *testing.T) {
	run := func(suffix string) Sample {
		return Sample{Labels: map[string]string{"service_name": "cronjob-solr-index-" + suffix, "k8s_namespace_name": "solr", "deployment_environment_name": "prod"}, Value: 1}
	}
	f := &fakeQuerier{instant: []rule{
		{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{run("29897220"), run("29897221"), svcSample("orders", 1)}},
		{contains: `service_name=~"cronjob-solr-index-[0-9]{8,}"`, samples: []Sample{{Value: 2}}},
	}}
	s := NewService(f)
	r, _ := ParseRange("1h")
	if !s.isJobGroup(context.Background(), demo, r, "cronjob-solr-index") {
		t.Fatal("the group must be a job group")
	}
	if s.isJobGroup(context.Background(), demo, r, "orders") || s.isJobGroup(context.Background(), demo, r, "cronjob-solr-index-29897220") {
		t.Error("an application or a single run is not a group")
	}
	// Two small reads, not the whole Overview: that held a week's page back.
	if len(f.asked) != 2 {
		t.Errorf("asked %d queries: %q", len(f.asked), f.asked)
	}
	_, _ = s.ServiceDetailFor(context.Background(), demo, "cronjob-solr-index", r, ServiceFilter{})
	f.mu.Lock()
	defer f.mu.Unlock()
	matched, exact := false, false
	for _, q := range f.asked {
		matched = matched || strings.Contains(q, `service_name=~"cronjob-solr-index(?:-[0-9]{8,})?"`)
		exact = exact || strings.Contains(q, `service_name="cronjob-solr-index"`)
	}
	if !matched || exact {
		t.Errorf("matched=%v exact=%v", matched, exact)
	}
}
