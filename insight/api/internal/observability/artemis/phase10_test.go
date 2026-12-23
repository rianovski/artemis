package artemis

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"regexp"
	"strings"
	"testing"
	"time"
)

func TestAbsoluteRanges(t *testing.T) {
	now := time.Date(2026, 10, 23, 12, 0, 0, 0, time.UTC)
	at := func(d time.Duration) int64 { return now.Add(-d).Unix() }
	key := func(from, to int64) string { return "abs:" + itoa(from) + "-" + itoa(to) }
	r, ok := parseRangeAt(key(at(3*time.Hour), at(time.Hour)), now)
	if !ok || r.Duration != 2*time.Hour || !r.End.Equal(now.Add(-time.Hour)) || r.Step != time.Minute || r.Window != 5*time.Minute {
		t.Fatalf("2h range = %+v, %v", r, ok)
	}
	if r, ok := parseRangeAt(key(at(20*24*time.Hour), at(0)), now); !ok || r.Step != 3*time.Hour || r.Window != 6*time.Hour {
		t.Fatalf("20d range = %+v, %v", r, ok)
	}
	if r, ok := parseRangeAt(key(at(120*24*time.Hour), at(0)), now); !ok || r.Step != 24*time.Hour {
		t.Fatalf("120d range = %+v, %v", r, ok)
	}
	for name, bad := range map[string]string{
		"reversed":    key(at(time.Hour), at(2*time.Hour)),
		"too short":   key(at(time.Hour), at(time.Hour)-30),
		"too long":    key(at(366*24*time.Hour), at(0)),
		"too old":     key(at(400*24*time.Hour), at(399*24*time.Hour)),
		"future":      key(at(time.Hour), now.Add(time.Hour).Unix()),
		"not numbers": "abs:a-b",
		"no dash":     "abs:12345",
	} {
		if _, ok := parseRangeAt(bad, now); ok {
			t.Errorf("%s accepted", name)
		}
	}
	if r, ok := parseRangeAt("6h", now); !ok || !r.End.IsZero() {
		t.Fatalf("preset = %+v", r)
	}
}

func TestAbsoluteRangeQueriesEndAtItsEnd(t *testing.T) {
	now := time.Date(2026, 10, 23, 12, 0, 0, 0, time.UTC)
	f := &fakeLogsTraces{}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, ok := parseRangeAt("abs:"+itoa(now.Add(-26*time.Hour).Unix())+"-"+itoa(now.Add(-24*time.Hour).Unix()), now)
	if !ok {
		t.Fatal("range refused")
	}
	// A grouping the span metrics do not carry, so it reads the trace store.
	if _, err := s.TraceAnalyticsOf(context.Background(), demo, r, TraceAnalyticsQuery{GroupBy: "span.http.route", Measure: "count"}); err != nil {
		t.Fatal(err)
	}
	if len(f.spans) != 1 || f.spans[0] != 2*time.Hour {
		t.Fatalf("spans = %v", f.spans)
	}
	if !strings.HasPrefix(r.Key, "abs:") {
		t.Fatalf("cache key = %q", r.Key)
	}
}

func TestSelfTimesSubtractChildrenOnce(t *testing.T) {
	spans := []SpanRow{
		{ID: "root", StartMs: 0, DurationMs: 100},
		{ID: "a", ParentID: "root", StartMs: 10, DurationMs: 40},
		{ID: "b", ParentID: "root", StartMs: 30, DurationMs: 40}, // overlaps a: 10..70 covered once
		{ID: "c", ParentID: "a", StartMs: 20, DurationMs: 50},    // runs past its parent: clipped to 50
	}
	selfTimes(spans)
	if spans[0].SelfMs != 40 || spans[1].SelfMs != 10 || spans[2].SelfMs != 40 || spans[3].SelfMs != 50 {
		t.Fatalf("self = %v %v %v %v", spans[0].SelfMs, spans[1].SelfMs, spans[2].SelfMs, spans[3].SelfMs)
	}
}

func TestPercentileOfHistogram(t *testing.T) {
	buckets := []Sample{
		{Labels: map[string]string{"le": "0.1"}, Value: 50},
		{Labels: map[string]string{"le": "0.5"}, Value: 90},
		{Labels: map[string]string{"le": "+Inf"}, Value: 100},
	}
	for seconds, want := range map[float64]int{0.05: 25, 0.1: 50, 0.3: 70, 2: 90} {
		if got := percentileOf(buckets, seconds); got == nil || *got != want {
			t.Errorf("%v s = %v, want %d", seconds, got, want)
		}
	}
	if percentileOf(nil, 1) != nil {
		t.Error("empty histogram has no percentile")
	}
}

func TestServiceDetailFilterNarrowsEveryQuery(t *testing.T) {
	f := &fakeQuerier{instant: []rule{{contains: "group by (service_name", samples: []Sample{{Labels: map[string]string{"service_name": "orders"}}}}}}
	s := NewService(f)
	r, _ := ParseRange("1h")
	if _, err := s.ServiceDetailFor(context.Background(), demo, "orders", r, ServiceFilter{Env: "prod", Version: "1.2.0"}); err != nil {
		t.Fatal(err)
	}
	narrowed := 0
	for _, q := range f.asked {
		if strings.Contains(q, `service_name="orders"`) && strings.Contains(q, "traces_span_metrics") {
			if !strings.Contains(q, `deployment_environment_name="prod"`) || !strings.Contains(q, `service_version="1.2.0"`) {
				t.Fatalf("service query without the filter: %s", q)
			}
			narrowed++
		}
	}
	if narrowed == 0 {
		t.Fatal("no service query ran")
	}
	if _, err := s.ServiceDetailFor(context.Background(), demo, "orders", r, ServiceFilter{Env: `x"}`}); err != ErrUnknownService {
		t.Fatalf("bad env = %v", err)
	}
}

func TestSearchSyntaxBecomesSafeTraceQL(t *testing.T) {
	q, err := ParseSearch(`service:orders service:payments -status:error @http.status_code:500 duration:>250ms env:"prod east" "connection reset"`)
	if err != nil {
		t.Fatal(err)
	}
	got, err := TraceConditions(q)
	if err != nil {
		t.Fatal(err)
	}
	want := []string{`(resource.service.name="orders" || resource.service.name="payments")`, `status!=error`, `(span.http.response.status_code=500 || span.http.status_code=500)`, `duration>250ms`,
		`resource.deployment.environment.name="prod east"`, `name=~"(?i).*connection reset.*"`}
	if strings.Join(got, " && ") != strings.Join(want, " && ") {
		t.Fatalf("conditions =\n%v\nwant\n%v", got, want)
	}
	// Quotes and braces stay inside a quoted value; enums and durations are checked.
	q, _ = ParseSearch(`service:"a\" } || { true"`)
	got, err = TraceConditions(q)
	if err != nil {
		t.Fatal(err)
	}
	outside := regexp.MustCompile(`"(?:[^"\\]|\\.)*"`).ReplaceAllString(strings.Join(got, " && "), `""`)
	if strings.ContainsAny(outside, "{}|") {
		t.Fatalf("search text escaped its quotes: %v", got)
	}
	for _, bad := range []string{"status:maybe", "kind:sideways", "duration:fast", "-duration:>1s"} {
		q, _ := ParseSearch(bad)
		if _, err := TraceConditions(q); err == nil {
			t.Errorf("%s accepted", bad)
		}
	}
	for _, bad := range []string{strings.Repeat("x", 1001), "a\nb", "k:" + strings.Repeat("v", 201)} {
		if _, err := ParseSearch(bad); err == nil {
			t.Errorf("%q accepted", bad)
		}
	}
}

func TestSearchSyntaxBecomesSafeLogQL(t *testing.T) {
	q, _ := ParseSearch(`service:orders -namespace:kube-system level:error @order_id:42 timeout`)
	matchers, pipeline, err := LogQueryParts(q)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Join(matchers, ",") != `service_name=~"orders",namespace!~"kube-system"` {
		t.Fatalf("matchers = %v", matchers)
	}
	if !strings.Contains(pipeline, `| detected_level=~"(?i)(error).*"`) || !strings.Contains(pipeline, `|= "timeout"`) || !strings.Contains(pipeline, `order_id`) {
		t.Fatalf("pipeline = %s", pipeline)
	}
	selector := logSelector(demo, LogFilter{Query: "service:orders timeout"})
	if !strings.HasPrefix(selector, `{cluster="shop-k3s", project="shop-platform", `) || !strings.Contains(selector, `service_name=~"orders"}`) {
		t.Fatalf("selector = %s", selector)
	}
	if (LogFilter{Query: "trace_id:nope"}).Validate() == nil {
		t.Fatal("a bad trace id must be refused")
	}
}

func TestDashboardValidationCoversNewWidgets(t *testing.T) {
	q := MetricQuery{Metric: "x_total", Aggregation: "sum", Function: "auto"}
	good := Dashboard{Name: "x", Variables: []DashboardVariable{{Name: "env", Label: "deployment_environment_name"}},
		Widgets: []Widget{{Type: "table", Query: q, W: 6, H: 3}, {Type: "note", Text: "hi"}, {Type: "trace_list", Search: "status:error"}}}
	if err := good.Validate(); err != nil {
		t.Fatal(err)
	}
	for name, bad := range map[string]Dashboard{
		"off the grid":   {Name: "x", Widgets: []Widget{{Type: "note", X: 10, W: 4}}},
		"bad search":     {Name: "x", Widgets: []Widget{{Type: "log_stream", Search: "a\nb"}}},
		"bad variable":   {Name: "x", Variables: []DashboardVariable{{Name: "Env!", Label: "env"}}},
		"bad label":      {Name: "x", Variables: []DashboardVariable{{Name: "env", Label: "env-name"}}},
		"twice":          {Name: "x", Variables: []DashboardVariable{{Name: "env", Label: "a"}, {Name: "env", Label: "b"}}},
		"unknown widget": {Name: "x", Widgets: []Widget{{Type: "pie"}}},
	} {
		if bad.Validate() == nil {
			t.Errorf("%s accepted", name)
		}
	}
}

func TestQueryDetailReadsSamplesWaitsAndPlanWithoutClients(t *testing.T) {
	now := time.Date(2026, 10, 23, 12, 0, 0, 0, time.UTC)
	plan := base64.StdEncoding.EncodeToString([]byte(`{"metadata":{"databaseEngine":"PostgreSQL"},"plan":{"operation":"Seq Scan","details":{"alias":"stock"}}}`))
	f := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"source": "dbo"}, Lines: []LogEntry{
		{Time: now, Line: `datname="inventory_db" user="demo" client="10.42.10.109:36478" state="active" query_time="613µs" queryid="-24" wait_event_name="Timeout:PgSleep" wait_time="108.663ms" trace_id="0af7651916cd43dd8448eb211c80319c" span_id="b7ad6b7169203331"`},
		{Time: now.Add(-time.Minute), Line: `schema="inventory_db" digest="-24" explain_plan_output="` + plan + `"`},
	}}}}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	got, err := s.QueryDetailOf(context.Background(), demo, r, "-24")
	if err != nil {
		t.Fatal(err)
	}
	encoded, _ := json.Marshal(got)
	if strings.Contains(string(encoded), "10.42.10.109") {
		t.Fatal("a client address reached the answer")
	}
	if got.Samples[0].DurationMs == nil || *got.Samples[0].DurationMs < 0.6 || *got.Samples[0].DurationMs > 0.62 || got.Samples[0].Database != "inventory_db" {
		t.Fatalf("sample = %+v", got.Samples[0])
	}
	if got.Samples[0].TraceID != "0af7651916cd43dd8448eb211c80319c" || got.Samples[0].SpanID != "b7ad6b7169203331" {
		t.Fatalf("sample trace = %+v", got.Samples[0])
	}
	if len(got.Waits) != 1 || got.Waits[0].Name != "Timeout:PgSleep" || !strings.Contains(string(got.Plan), "Seq Scan") {
		t.Fatalf("waits %+v plan %s", got.Waits, got.Plan)
	}
	for _, q := range f.logQL {
		if !strings.HasPrefix(q, `{cluster="shop-k3s", project="shop-platform", source="dbo"}`) {
			t.Fatalf("unscoped LogQL: %s", q)
		}
	}
	if _, err := s.QueryDetailOf(context.Background(), demo, r, `1"} or {`); err != ErrInvalidQuery {
		t.Fatalf("bad id = %v", err)
	}
}

// A browser whose clock runs 15 s ahead stamps its request after the server
// spans it caused; the server's subtree moves inside it, centred.
func TestTraceDetailCorrectsClockSkewBetweenServices(t *testing.T) {
	trace := traceFixture()
	trace.Trace.ResourceSpans = trace.Trace.ResourceSpans[:0]
	add := func(service string, spans ...otlpSpan) {
		rs := struct {
			Resource struct {
				Attributes []otlpAttribute `json:"attributes"`
			} `json:"resource"`
			ScopeSpans []struct {
				Spans []otlpSpan `json:"spans"`
			} `json:"scopeSpans"`
		}{}
		rs.Resource.Attributes = []otlpAttribute{attr("k8s.cluster.name", demo.Cluster), attr("artemis.project", demo.Project), attr("service.name", service)}
		rs.ScopeSpans = append(rs.ScopeSpans, struct {
			Spans []otlpSpan `json:"spans"`
		}{Spans: spans})
		trace.Trace.ResourceSpans = append(trace.Trace.ResourceSpans, rs)
	}
	ms := int64(time.Millisecond)
	span := func(id, parent string, start, end int64) otlpSpan {
		return otlpSpan{SpanID: id, ParentSpanID: parent, Name: id, Kind: "SPAN_KIND_SERVER", StartTimeUnixNano: itoa(start * ms), EndTimeUnixNano: itoa(end * ms)}
	}
	base := int64(1_000_000)
	add("web", span("browser", "", base+15_000, base+15_100))
	add("orders", span("server", "browser", base, base+80), span("db", "server", base+10, base+20))
	got, err := NewService(&fakeLogsTraces{trace: trace}).TraceDetail(context.Background(), demo, "690026b34062494fe48abff07cd4caed")
	if err != nil {
		t.Fatal(err)
	}
	starts := map[string]float64{}
	for _, sp := range got.Spans {
		starts[sp.ID] = sp.StartMs
	}
	if got.DurationMs != 100 || starts["browser"] != 0 || starts["server"] != 10 || starts["db"] != 20 {
		t.Fatalf("duration %v, starts %v", got.DurationMs, starts)
	}
	if got.ClockSkewMs != 15_010 || got.Spans[0].SkewMs != 0 {
		t.Fatalf("skew %v, root skew %v", got.ClockSkewMs, got.Spans[0].SkewMs)
	}
}

func TestLegacyViewStateBecomesTheExplorerState(t *testing.T) {
	cases := map[string][2]string{
		"log-patterns":    {`{"service":"demo orders","level":"error","q":"say \"hi\""}`, `{"search":"service:\"demo orders\" level:error \"say hi\"","viz":"patterns"}`},
		"log-analytics":   {`{"group_by":"pod","search":"-namespace:kube-system"}`, `{"group_by":"pod","search":"-namespace:kube-system","viz":"timeseries"}`},
		"trace-analytics": {`{"group_by":"name"}`, `{"group_by":"name","viz":"timeseries"}`},
	}
	for page, c := range cases {
		got := string(legacyViewState(page, json.RawMessage(c[0])))
		if got != c[1] {
			t.Errorf("%s: %s", page, got)
		}
		if _, err := ParseSearch(gjsonSearch(got)); err != nil {
			t.Errorf("%s: search does not parse: %v", page, err)
		}
	}
	already := `{"viz":"list","search":"x"}`
	if got := string(legacyViewState("log-patterns", json.RawMessage(already))); got != already {
		t.Errorf("an explorer state was rewritten: %s", got)
	}
}

func gjsonSearch(state string) string {
	var v struct {
		Search string `json:"search"`
	}
	_ = json.Unmarshal([]byte(state), &v)
	return v.Search
}

// Phase 11.3: a profile type is offered only when the workspace sends it,
// and the compare view gets each function's change against the range before.
func TestProfileTypesAreOfferedOnlyWhenSent(t *testing.T) {
	f := &fakeProfiler{services: []string{"orders"}, types: []string{"memory:alloc_space:bytes:space:bytes", "something:else"},
		flame: &Flamebearer{Names: []string{"total", "work"}, Total: 4, Levels: [][]int64{{0, 4, 0, 0}, {0, 4, 4, 1}}}}
	r, _ := ParseRange("1h")
	s := NewService(f)
	overview, err := s.Profiling(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	keys := []string{}
	for _, t := range overview.Types {
		keys = append(keys, t.Key)
	}
	if strings.Join(keys, ",") != "cpu,alloc_space" {
		t.Fatalf("types = %v", keys)
	}
	got, err := s.ProfileOfType(context.Background(), demo, r, "orders", "alloc_space")
	if err != nil || got.Type.Key != "alloc_space" || got.CPU != nil {
		t.Fatalf("alloc profile = %+v, %v", got, err)
	}
	if _, err := s.ProfileOfType(context.Background(), demo, r, "orders", "wall"); err != ErrInvalidQuery {
		t.Fatalf("a type the workspace does not send: %v", err)
	}
	if _, err := s.ProfileOfType(context.Background(), demo, r, "orders", "process_cpu:cpu:nanoseconds:cpu:nanoseconds"); err != ErrInvalidQuery {
		t.Fatalf("a raw profile id: %v", err)
	}
	if len(got.Diff) != 0 {
		t.Fatalf("an unchanged profile has a diff: %v", got.Diff)
	}
}

// Phase 11.7: flows keep pairs with a workspace pod at either end, oriented
// from the end that opened the connection, each pair counted once.
func TestNetworkFlowsAreScopedAndOriented(t *testing.T) {
	sample := func(src, remotePod, remoteService, role string, v float64) Sample {
		return Sample{Labels: map[string]string{"src_pod": src, "remote_pod": remotePod, "remote_service": remoteService, "role": role}, Value: v}
	}
	f := &fakeQuerier{instant: []rule{
		{contains: "max(unified_pixie_flows_query_success", samples: []Sample{{Value: 1}}},
		// orders (workspace) calls inventory's service; inventory serves orders.
		{contains: `unified_pixie_conn_bytes_sent_30s{cluster="shop-k3s"}[5m]), "namespace", "$1", "src_namespace"`, samples: []Sample{sample("shop/orders-1", "", "shop/inventory", "client", 300), sample("shop/inventory-1", "shop/orders-1", "shop/orders", "server", 60), sample("shop/orders-1", "", "external", "client", 30)}},
		{contains: `unified_pixie_conn_bytes_sent_30s{cluster="shop-k3s"}[5m]), "namespace", "$1", "remote_namespace"`, samples: []Sample{sample("shop/inventory-1", "shop/orders-1", "shop/orders", "server", 60)}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).NetworkFlowsOf(context.Background(), demo, r)
	if err != nil || !got.Available || len(got.Flows) != 3 {
		t.Fatalf("flows = %+v, %v", got, err)
	}
	first := got.Flows[0]
	if first.Source != "shop/orders-1" || first.Destination != "shop/inventory" || first.DestinationKind != "service" || *first.SentBps != 10 || first.ObservedAt != "source" {
		t.Fatalf("client flow = %+v", first)
	}
	var served NetworkFlow
	for _, fl := range got.Flows {
		if fl.ObservedAt == "destination" {
			served = fl
		}
	}
	if served.Source != "shop/orders-1" || served.Destination != "shop/inventory-1" || served.RecvBps == nil || *served.RecvBps != 2 {
		t.Fatalf("server-side flow = %+v", served)
	}
	for _, q := range f.asked {
		if strings.Contains(q, "unified_pixie_conn") && !strings.Contains(q, `artemis_pod_tags{cluster="shop-k3s",project="shop-platform"}`) {
			t.Errorf("flow query without the workspace: %s", q)
		}
	}
}

// A span whose traceparent the database saw maps to its query exactly; a
// sample of another span of the same trace, or a malformed id, does not.
func TestTracedQueryUsesTheSampleOfTheSameSpan(t *testing.T) {
	now := time.Date(2026, 11, 16, 12, 0, 0, 0, time.UTC)
	f := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"source": "dbo"}, Lines: []LogEntry{
		{Time: now, Line: `datname="shop" queryid="77" trace_id="0af7651916cd43dd8448eb211c80319c" span_id="1111111111111111"`},
		{Time: now, Line: `datname="shop" queryid="42" trace_id="0af7651916cd43dd8448eb211c80319c" span_id="b7ad6b7169203331"`},
	}}}}
	s := NewService(f).WithClock(func() time.Time { return now })
	got := s.tracedQuery(context.Background(), demo, now, "0AF7651916CD43DD8448EB211C80319C", "b7ad6b7169203331")
	if got == nil || !got.Traced || !got.Exact || len(got.Queries) != 1 || got.Queries[0].QueryID != "42" || got.Queries[0].Database != "shop" {
		t.Fatalf("traced = %+v", got)
	}
	if s.tracedQuery(context.Background(), demo, now, "0af7651916cd43dd8448eb211c80319c", "2222222222222222") != nil {
		t.Fatal("another span of the trace matched")
	}
	if s.tracedQuery(context.Background(), demo, now, `x"} or {`, "b7ad6b7169203331") != nil {
		t.Fatal("a malformed trace id was queried")
	}
	if w := f.windows[0]; !w[0].Equal(now.Add(-tracedQueryAround)) || !w[1].Equal(now.Add(tracedQueryAround)) {
		t.Fatalf("read %v, not the minutes around the span", w)
	}
	for _, q := range f.logQL {
		if strings.Contains(q, `or {`) {
			t.Fatalf("unsafe LogQL: %s", q)
		}
	}
}
