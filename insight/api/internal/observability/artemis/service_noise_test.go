package artemis

import (
	"context"
	"math"
	"strings"
	"testing"
	"time"
)

type noiseLT struct {
	fakeLogsTraces
	server, client, quant []Series
}

func (f *noiseLT) TempoMetrics(_ context.Context, q string, start, end time.Time, _ time.Duration) ([]Series, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.traceQL = append(f.traceQL, q)
	switch {
	case strings.Contains(q, "kind=server } | rate() by (name, span.client.address"):
		return f.server, nil
	case strings.Contains(q, "kind=client") && strings.Contains(q, "quantile_over_time"):
		return f.quant, nil
	case strings.Contains(q, "kind=client") && strings.Contains(q, "rate() by (name, span.server.address"):
		return f.client, nil
	}
	return nil, nil
}

func flat(v float64) []Point { return []Point{{T: 1, V: v}, {T: 2, V: v}} }

func TestBareOperationNames(t *testing.T) {
	for in, want := range map[string]string{"POST": "POST (path not captured)", "get": "GET (path not captured)", "request": "Request (path not captured)", "GET /": "GET /", "POST /api": "POST /api", "": ""} {
		if got := serverDisplayName(in); got != want {
			t.Errorf("serverDisplayName(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestShapeIsLongPoll(t *testing.T) {
	edges := func(over10, total float64) []bucketEdge {
		return []bucketEdge{{0.005, 0}, {1, 0}, {10, total - over10}, {inf(), total}}
	}
	if !shapeIsLongPoll(edges(50, 50)) {
		t.Error("everything above 10 s is a long poll")
	}
	if !shapeIsLongPoll(edges(40, 50)) {
		t.Error("80 % above 10 s is a long poll")
	}
	if shapeIsLongPoll(edges(30, 50)) {
		t.Error("60 % above 10 s is not")
	}
	if shapeIsLongPoll(edges(3, 3)) {
		t.Error("three requests decide nothing")
	}
	// A layout with finer edges: median 25 s, p95 28 s.
	fine := []bucketEdge{{1, 0}, {20, 0}, {25, 50}, {30, 100}, {inf(), 100}}
	if !shapeIsLongPoll(fine) {
		t.Error("median over 20 s close to p95 is a long poll")
	}
	spread := []bucketEdge{{1, 0}, {20, 40}, {30, 50}, {60, 90}, {inf(), 100}}
	if shapeIsLongPoll(spread) {
		t.Error("a wide spread is not a long poll")
	}
}

func inf() float64 { return math.Inf(1) }

func TestShapePollNamesSkipsNamedOnes(t *testing.T) {
	s := func(name, le string, v float64) Sample {
		return Sample{Labels: map[string]string{"span_name": name, "le": le}, Value: v}
	}
	got := shapePollNames([]Sample{
		s("POST", "5.0", 0), s("POST", "10.0", 1), s("POST", "+Inf", 40),
		s("GET /fast", "5.0", 40), s("GET /fast", "10.0", 40), s("GET /fast", "+Inf", 40),
		s("PollWorkflowTaskQueue", "10.0", 0), s("PollWorkflowTaskQueue", "+Inf", 40),
	})
	if !got["POST"] || got["GET /fast"] || got["PollWorkflowTaskQueue"] {
		t.Errorf("polls = %v", got)
	}
}

func TestHealthCheckNames(t *testing.T) {
	nodes := map[string]bool{"10.0.0.1": true, "node-a": true}
	se := func(name, client, ua string, v float64) Series {
		return Series{Labels: map[string]string{"name": name, "span.client.address": client, "span.network.peer.address": client, "span.user_agent.original": ua}, Points: flat(v)}
	}
	got := healthCheckNames([]Series{
		se("GET /", "10.0.0.1", "nil", 1),
		se("GET /", "NODE-A", "nil", 1),
		se("GET /", "172.1.1.1", "nil", 0.1), // 1 of 11 is not the node: 91 % from nodes
		se("GET /api", "10.0.0.1", "nil", 1),
		se("GET /api", "172.1.1.1", "nil", 4), // mostly users
		se("GET /healthz", "172.2.2.2", "kube-probe/1.29", 1),
		se("GET /rare", "10.0.0.1", "nil", 0.01),
	}, nodes, nil, time.Minute)
	if !got["GET /"] || got["GET /api"] || !got["GET /healthz"] {
		t.Errorf("health checks = %v", got)
	}
	if got["GET /rare"] {
		t.Errorf("too few requests: %v", got)
	}
}

func TestLoadBalancerProbesOnTheRootPathAreHealthChecks(t *testing.T) {
	pods := map[string]bool{"10.28.145.10": true}
	se := func(name, client string, v float64) Series {
		return Series{Labels: map[string]string{"name": name, "span.client.address": client, "span.network.peer.address": client}, Points: flat(v)}
	}
	got := healthCheckNames([]Series{
		se("GET /", "10.28.144.141", 1), // the load balancer's own address
		se("GET /", "10.28.144.222", 1),
		se("GET /orders", "10.28.144.141", 1), // not the root path
		se("GET /ready", "10.28.145.10", 1),   // a health path, whoever calls it
	}, map[string]bool{}, pods, time.Minute)
	if !got["GET /"] || got["GET /orders"] || !got["GET /ready"] {
		t.Errorf("health checks = %v", got)
	}
	// A pod calling the root path is an application request.
	if got := healthCheckNames([]Series{se("GET /", "10.28.145.10", 1)}, map[string]bool{}, pods, time.Minute); got["GET /"] {
		t.Errorf("a pod's request counted as a health check: %v", got)
	}
	// Without pod addresses the root-path rule stays off.
	if got := healthCheckNames([]Series{se("GET /", "10.28.144.141", 1)}, map[string]bool{}, nil, time.Minute); got["GET /"] {
		t.Errorf("rule ran without pod addresses: %v", got)
	}
}

func TestExclusionsCarryTheEscapedNames(t *testing.T) {
	n := &noiseSet{healthChecks: map[string]bool{"GET /": true, "GET /a.b?x": true}, shapePolls: map[string]bool{"POST": true}}
	lat := strings.Join(latencyExclusionsFor(n), " ")
	if !strings.Contains(lat, `span_name!~"GET /|GET /a\\.b\\?x|POST"`) {
		t.Errorf("latency = %s", lat)
	}
	errs := strings.Join(errorExclusionsFor(n), " ")
	if !strings.Contains(errs, `span_name!~"GET /|GET /a\\.b\\?x"`) || strings.Contains(errs, "POST\"") {
		t.Errorf("errors leave out health checks only: %s", errs)
	}
	if got := latencyExclusionsFor(nil); len(got) != len(latencyExclusions()) {
		t.Errorf("nil set = %v", got)
	}
	if !strings.Contains(traceQLExclusionFor(n), `name !~ "GET /|`) {
		t.Errorf("traceql = %s", traceQLExclusionFor(n))
	}
	if !n.skips("POST") || !n.skips("GET /") || n.skips("GET /x") {
		t.Error("skips")
	}
}

func noiseQuerier() *fakeQuerier {
	s := func(name, le string, v float64) Sample {
		return Sample{Labels: map[string]string{"span_name": name, "le": le}, Value: v}
	}
	ep := func(name string, v float64) Sample {
		return Sample{Labels: map[string]string{"span_name": name}, Value: v}
	}
	return &fakeQuerier{instant: []rule{
		{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{svcSample("gateway", 1), svcSample("temporal", 1)}},
		{contains: `max by (node, internal_ip) (kube_node_info`, samples: []Sample{{Labels: map[string]string{"node": "node-a", "internal_ip": "10.0.0.1"}}}},
		{contains: "histogram_quantile(0.95, sum by (span_name, le)", samples: nil},
		{contains: "sum by (span_name, le) (increase(", samples: []Sample{
			s("POST", "10.0", 0), s("POST", "+Inf", 60), s("GET /x", "10.0", 80), s("GET /x", "+Inf", 80)}},
		{contains: "increase(traces_span_metrics_calls_total", samples: []Sample{ep("GET /", 5000), ep("POST", 60), ep("GET /x", 80), ep("GET /.env", 30)}},
		{contains: "sum by (span_name) (rate(traces_span_metrics_calls_total", samples: []Sample{ep("GET /", 1), ep("GET /x", 1)}},
	}}
}

func TestServiceDetailFoldsHealthChecksAndLongPollsByShape(t *testing.T) {
	server := []Series{
		{Labels: map[string]string{"name": "GET /", "span.client.address": "10.0.0.1", "span.network.peer.address": "10.0.0.1"}, Points: flat(1)},
		{Labels: map[string]string{"name": "GET /x", "span.client.address": "172.1.1.1", "span.network.peer.address": "172.1.1.1"}, Points: flat(1)},
	}
	client := []Series{{Labels: map[string]string{"name": "POST", "span.server.address": "temporal", "span.server.port": "7233", "span.network.peer.address": "nil"}, Points: flat(0.02)}}
	quant := []Series{
		{Labels: map[string]string{"name": "POST", "span.server.address": "temporal", "p": "0.2"}, Points: flat(48)},
		{Labels: map[string]string{"name": "POST", "span.server.address": "temporal", "p": "0.5"}, Points: flat(48.5)},
		{Labels: map[string]string{"name": "POST", "span.server.address": "temporal", "p": "0.95"}, Points: flat(59)},
	}
	lt := &noiseLT{fakeLogsTraces: fakeLogsTraces{fakeQuerier: *noiseQuerier()}, server: server, client: client, quant: quant}
	s := NewService(lt)
	r, _ := ParseRange("1h")
	got, err := s.ServiceDetailFor(context.Background(), demo, "gateway", r, ServiceFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if got.HealthChecks == nil || got.HealthChecks.Count != 1 || got.HealthChecks.Requests != 5000 {
		t.Fatalf("health checks = %+v", got.HealthChecks)
	}
	if got.Probes == nil || got.Probes.Count != 1 {
		t.Errorf("probes = %+v", got.Probes)
	}
	names := map[string]EndpointRow{}
	for _, e := range got.Endpoints {
		names[e.Name] = e
	}
	if _, ok := names["GET /"]; ok {
		t.Error("the health check must leave the endpoint table")
	}
	post := names["POST"]
	if !post.LongPoll || post.LongPollReason != "shape" || post.DisplayName != "POST (path not captured)" {
		t.Errorf("POST = %+v", post)
	}
	if x := names["GET /x"]; x.LongPoll || x.DisplayName != "GET /x" {
		t.Errorf("GET /x = %+v", x)
	}
	if len(got.Outgoing) != 1 || got.Outgoing[0].DisplayName != "POST → temporal (gRPC)" || !got.Outgoing[0].LongPoll || got.Outgoing[0].LongPollReason != "shape" {
		t.Errorf("outgoing = %+v", got.Outgoing)
	}
	// The service-level latency and error queries leave both out.
	var saw bool
	for _, q := range lt.asked {
		if strings.Contains(q, `service_name="gateway"`) && strings.Contains(q, "histogram_quantile(0.95, sum by (service_name, le)") {
			saw = true
			if !strings.Contains(q, `span_name!~"GET /|POST"`) {
				t.Errorf("latency query lacks the dynamic names: %s", q)
			}
		}
		if strings.Contains(q, `service_name="gateway"`) && strings.Contains(q, "100 * (sum by (service_name)") && !strings.Contains(q, `span_name!~"GET /"`) {
			t.Errorf("error query lacks the health check: %s", q)
		}
	}
	if !saw {
		t.Error("no service latency query seen")
	}
	// No address is ever in the page.
	b := strings.ToLower(strings.Join(append(append([]string{}, got.HealthChecks.Top...), got.Outgoing[0].Peer, got.Outgoing[0].DisplayName), " "))
	if strings.Contains(b, "10.0.0.1") || strings.Contains(b, "node-a") {
		t.Errorf("leaked: %s", b)
	}
	// A second read is served from the cache: no new node query.
	before := len(lt.asked)
	if _, err := s.ServiceDetailFor(context.Background(), demo, "gateway", r, ServiceFilter{}); err != nil {
		t.Fatal(err)
	}
	if len(lt.asked) != before {
		t.Errorf("second read asked %d more", len(lt.asked)-before)
	}
}

func TestNoiseIsEmptyWhenTracesCannotBeRead(t *testing.T) {
	s := NewService(noiseQuerier())
	r, _ := ParseRange("1h")
	got, err := s.ServiceDetailFor(context.Background(), demo, "gateway", r, ServiceFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if got.HealthChecks != nil || len(got.Outgoing) != 0 {
		t.Errorf("health=%+v outgoing=%+v", got.HealthChecks, got.Outgoing)
	}
}

func TestInsightsLeaveNoiseOut(t *testing.T) {
	n := &noiseSet{healthChecks: map[string]bool{"GET /": true}, shapePolls: map[string]bool{"POST": true}}
	r, _ := ParseRange("1h")
	errs, reqs := insightTotals(demo, []string{serviceLabel("gw")}, r, false, n)
	if !strings.Contains(errs, `span_name!~"GET /"`) || !strings.Contains(reqs, `span_name!~"GET /"`) || strings.Contains(reqs, `GET /|POST`) {
		t.Errorf("totals: %s / %s", errs, reqs)
	}
	if got := apdexExpr(demo, []string{serviceLabel("gw")}, time.Hour, "", "0.5", false, n); !strings.Contains(got, `span_name!~"GET /|POST"`) {
		t.Errorf("apdex: %s", got)
	}
	top := topStatusEndpoints([]Series{
		{Labels: map[string]string{"name": "GET /", statusCodeKey: "404"}, Points: flat(1)},
		{Labels: map[string]string{"name": "POST", statusCodeKey: "500"}, Points: flat(1)},
		{Labels: map[string]string{"name": "GET /y", statusCodeKey: "404"}, Points: flat(1)},
	}, time.Minute, n)
	if len(top) != 1 || top[0].Endpoint != "GET /y" {
		t.Errorf("top = %+v", top)
	}
	named := topStatusEndpoints([]Series{{Labels: map[string]string{"name": "DELETE", statusCodeKey: "500"}, Points: flat(1)}}, time.Minute, nil)
	if len(named) != 1 || named[0].DisplayName != "DELETE (path not captured)" {
		t.Errorf("display = %+v", named)
	}
	rows := []EndpointRow{{Name: "POST", DisplayName: "POST (path not captured)", RPS: fp(3), ErrorPct: fp(20), PrevErrorPct: fp(0)}, {Name: "GET /", HealthCheck: true, RPS: fp(3), ErrorPct: fp(50)}}
	f := endpointFindings(rows)
	if len(f) != 1 || f[0].Title != "POST (path not captured) is failing" || f[0].Target.Name != "POST" {
		t.Errorf("findings = %+v", f)
	}
}
