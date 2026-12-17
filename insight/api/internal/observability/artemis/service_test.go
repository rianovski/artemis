package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"
)

// fakeQuerier answers by the first rule whose substring the expression holds,
// and records every expression it was asked.
type fakeQuerier struct {
	mu      sync.Mutex
	asked   []string
	instant []rule
	ranges  []rule
	err     error
}

type rule struct {
	contains string
	samples  []Sample
	series   []Series
	// err is what a matching instant query answers instead.
	err error
}

func (f *fakeQuerier) Query(_ context.Context, expr string, _ time.Time) ([]Sample, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.asked = append(f.asked, expr)
	if f.err != nil {
		return nil, f.err
	}
	for _, r := range f.instant {
		if strings.Contains(expr, r.contains) {
			return r.samples, r.err
		}
	}
	return nil, nil
}

func (f *fakeQuerier) QueryRange(_ context.Context, expr string, _, _ time.Time, _ time.Duration) ([]Series, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.asked = append(f.asked, expr)
	if f.err != nil {
		return nil, f.err
	}
	for _, r := range f.ranges {
		if strings.Contains(expr, r.contains) {
			return r.series, nil
		}
	}
	return nil, nil
}

func (f *fakeQuerier) count() int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return len(f.asked)
}

var demo = Workspace{Cluster: "shop-k3s", Project: "shop-platform"}

func svcSample(name string, v float64) Sample {
	return Sample{Labels: map[string]string{"service_name": name, "k8s_namespace_name": "artemis-demo", "deployment_environment_name": "demo"}, Value: v}
}

func TestOverviewTurnsNaNIntoNullAndScopesEveryQuery(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{svcSample("orders", 1), svcSample("idle", 1)}},
		{contains: "histogram_quantile(0.95", samples: []Sample{svcSample("orders", 0.25), svcSample("idle", math.NaN())}},
		{contains: "100 * (", samples: []Sample{svcSample("orders", 5)}},
		{contains: "kube_pod_status_phase", samples: []Sample{
			{Labels: map[string]string{"namespace": "a", "pod": "p1", "phase": "Running"}, Value: 1},
			{Labels: map[string]string{"namespace": "a", "pod": "p2", "phase": "Pending"}, Value: 1},
		}},
		{contains: "probe_success", samples: []Sample{{Labels: map[string]string{"probe": "a"}, Value: 1}, {Labels: map[string]string{"probe": "b"}, Value: 0}}},
		{contains: "sum(sum by (service_name)", samples: []Sample{{Labels: map[string]string{}, Value: 2}}},
		{contains: "sum by (service_name) (rate(traces_span_metrics_calls_total", samples: []Sample{svcSample("orders", 2)}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).Overview(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Services) != 2 || got.Services[0].Name != "idle" || got.Services[1].Name != "orders" {
		t.Fatalf("services = %+v", got.Services)
	}
	idle, orders := got.Services[0], got.Services[1]
	if idle.P95Ms != nil || idle.RPS != nil {
		t.Errorf("an idle service must show no number, got p95=%v rps=%v", idle.P95Ms, idle.RPS)
	}
	if orders.P95Ms == nil || *orders.P95Ms != 250 {
		t.Errorf("p95 is reported in milliseconds, got %v", orders.P95Ms)
	}
	if got.Tiles.PodsNotRunning != 1 || got.Tiles.Pods != 2 || got.Tiles.ProbesDown != 1 || got.Tiles.ProbesUp != 1 {
		t.Errorf("tiles = %+v", got.Tiles)
	}
	if _, err := json.Marshal(got); err != nil {
		t.Fatalf("overview must encode: %v", err)
	}
	for _, expr := range f.asked {
		apm := strings.Contains(expr, "traces_") || strings.Contains(expr, "unified_slo")
		scoped := strings.Contains(expr, `artemis_project="shop-platform"`) || strings.Contains(expr, `project="shop-platform"`)
		if !scoped {
			t.Errorf("query is not limited to the workspace: %s", expr)
		}
		if !apm && strings.Contains(expr, "kube_") && !strings.Contains(expr, "artemis_pod_tags") {
			t.Errorf("infrastructure query is not joined to the workspace's pods: %s", expr)
		}
	}
}

func TestOverviewListsDeployedServicesWithoutTraffic(t *testing.T) {
	pod := func(service, namespace string) Sample {
		return Sample{Labels: map[string]string{"service": service, "namespace": namespace, "env": "default"}, Value: 1}
	}
	f := &fakeQuerier{instant: []rule{
		{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{svcSample("orders", 1)}},
		{contains: "group by (service, namespace, env) (artemis_pod_tags", samples: []Sample{pod("orders", "artemis-demo"), pod("be-cms", "shop"), pod("", "default")}},
		{contains: `span_kind=~"SPAN_KIND_CLIENT|SPAN_KIND_PRODUCER"}[1h]`, samples: []Sample{svcSample("be-cms", 0.75)}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).Overview(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Services) != 2 || got.Tiles.Services != 2 {
		t.Fatalf("services = %+v", got.Services)
	}
	idle, orders := got.Services[0], got.Services[1]
	if idle.Name != "be-cms" || idle.Traced || idle.Namespace != "shop" || idle.Environment != "default" || idle.RPS != nil {
		t.Errorf("a deployed service with no request must be listed untraced, got %+v", idle)
	}
	// It serves nothing but calls others: its own calls out are counted.
	if idle.OutboundRPS == nil || *idle.OutboundRPS != 0.75 || orders.OutboundRPS != nil {
		t.Errorf("outbound = %v / %v", idle.OutboundRPS, orders.OutboundRPS)
	}
	if orders.Name != "orders" || !orders.Traced || orders.Namespace != "artemis-demo" {
		t.Errorf("a traced service keeps its span labels, got %+v", orders)
	}
	for _, expr := range f.asked {
		if strings.Contains(expr, "artemis_pod_tags{") && strings.Contains(expr, "group by (service, namespace, env)") &&
			!strings.Contains(expr, `owner_kind="Job"`) {
			t.Errorf("job pods must be left out: %s", expr)
		}
	}
}

func TestLabelValuesAreQuoted(t *testing.T) {
	w := Workspace{Cluster: `c"}) or vector(1) #`, Project: "p"}
	expr := requestRate(w, "service_name", 5*time.Minute)
	if !strings.Contains(expr, `k8s_cluster_name="c\"}) or vector(1) #"`) {
		t.Fatalf("cluster not quoted: %s", expr)
	}
	if ValidLabel(w.Cluster) {
		t.Fatal("a value with quotes and braces must not pass ValidLabel")
	}
	for _, ok := range []string{"shop-k3s", "GET /orders/<int:order_id>"[:11], "demo_db", "a.b:c"} {
		if !ValidLabel(ok) {
			t.Errorf("ValidLabel(%q) = false", ok)
		}
	}
}

func TestServiceDetailRefusesAServiceTheWorkspaceDoesNotHave(t *testing.T) {
	f := &fakeQuerier{instant: []rule{{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{svcSample("orders", 1)}}}}
	r, _ := ParseRange("1h")
	s := NewService(f)
	if _, err := s.ServiceDetail(context.Background(), demo, "payments", r); !errors.Is(err, ErrUnknownService) {
		t.Fatalf("err = %v, want ErrUnknownService", err)
	}
	if _, err := s.ServiceDetail(context.Background(), demo, `orders"}`, r); !errors.Is(err, ErrUnknownService) {
		t.Fatalf("err = %v, want ErrUnknownService", err)
	}
	if _, err := s.ServiceDetail(context.Background(), demo, "orders", r); err != nil {
		t.Fatalf("known service: %v", err)
	}
}

func TestDependencyKinds(t *testing.T) {
	all := []Sample{
		{Labels: map[string]string{"server": "inventory", "connection_type": ""}, Value: 2},
		{Labels: map[string]string{"server": "inventory_db", "connection_type": "database"}, Value: 1},
		{Labels: map[string]string{"server": "events", "connection_type": "messaging_system"}, Value: 1},
	}
	failed := []Sample{{Labels: map[string]string{"server": "inventory"}, Value: 0.5}}
	rows := dependencies(all, failed, "server")
	kinds := map[string]string{}
	for _, row := range rows {
		kinds[row.Service] = row.Kind
	}
	if kinds["inventory"] != "service" || kinds["inventory_db"] != "database" || kinds["events"] != "queue" {
		t.Fatalf("kinds = %v", kinds)
	}
	if rows[1].Service != "inventory" || rows[1].ErrorPct == nil || *rows[1].ErrorPct != 25 {
		t.Fatalf("inventory error %% = %+v", rows[1])
	}
}

func TestAnswersAreCachedPerWorkspaceAndRange(t *testing.T) {
	f := &fakeQuerier{}
	now := time.Date(2026, 10, 23, 7, 0, 5, 0, time.UTC)
	s := NewService(f).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	if _, err := s.Workloads(context.Background(), demo, r); err != nil {
		t.Fatal(err)
	}
	first := f.count()
	if _, err := s.Workloads(context.Background(), demo, r); err != nil {
		t.Fatal(err)
	}
	if f.count() != first {
		t.Fatalf("second read within the TTL queried again (%d → %d)", first, f.count())
	}
	// Past the TTL the last answer is still served at once, and a new read starts beside it.
	now = now.Add(traceFreshFor(r) + time.Second)
	if _, err := s.Workloads(context.Background(), demo, r); err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 200 && f.count() == first; i++ {
		time.Sleep(5 * time.Millisecond)
	}
	if f.count() == first {
		t.Fatal("no new read started after the TTL")
	}
}

func TestAFailedQueryFailsThePage(t *testing.T) {
	f := &fakeQuerier{err: ErrUnavailable}
	r, _ := ParseRange("15m")
	if _, err := NewService(f).Overview(context.Background(), demo, r); !errors.Is(err, ErrUnavailable) {
		t.Fatalf("err = %v", err)
	}
}

func TestParseRange(t *testing.T) {
	if r, ok := ParseRange(""); !ok || r.Key != "1h" {
		t.Fatalf("default range = %+v", r)
	}
	if _, ok := ParseRange("2y"); ok {
		t.Fatal("2y is not offered")
	}
	for _, r := range Ranges {
		if points := int(r.Duration / r.Step); points > 200 {
			t.Errorf("%s draws %d points", r.Key, points)
		}
	}
}

func TestClientDecodesAndReportsErrors(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_ = r.ParseForm()
		switch {
		case r.URL.Path == "/api/v1/query" && r.Form.Get("query") == "bad":
			w.WriteHeader(http.StatusBadRequest)
			_, _ = w.Write([]byte(`{"status":"error","errorType":"bad_data","error":"parse error"}`))
		case r.URL.Path == "/api/v1/query":
			_, _ = w.Write([]byte(`{"status":"success","data":{"resultType":"vector","result":[{"metric":{"a":"b"},"value":[1700000000.5,"NaN"]}]}}`))
		case r.URL.Path == "/api/v1/query_range":
			_, _ = w.Write([]byte(`{"status":"success","data":{"resultType":"matrix","result":[{"metric":{},"values":[[1700000000,"1"],[1700000060,"2.5"]]}]}}`))
		}
	}))
	defer server.Close()
	c := &Client{base: server.URL, http: server.Client()}
	samples, err := c.Query(context.Background(), "up", time.Now())
	if err != nil || len(samples) != 1 || samples[0].Labels["a"] != "b" || !math.IsNaN(samples[0].Value) {
		t.Fatalf("samples = %+v, err = %v", samples, err)
	}
	series, err := c.QueryRange(context.Background(), "up", time.Now().Add(-time.Hour), time.Now(), time.Minute)
	if err != nil || len(series) != 1 || len(series[0].Points) != 2 || series[0].Points[1].V != 2.5 {
		t.Fatalf("series = %+v, err = %v", series, err)
	}
	if _, err := c.Query(context.Background(), "bad", time.Now()); !errors.Is(err, ErrUnavailable) {
		t.Fatalf("err = %v, want ErrUnavailable", err)
	}
}

func TestNewClientNeedsHTTPSAndACertificate(t *testing.T) {
	if _, err := NewClient("", "", ""); !errors.Is(err, ErrNotConfigured) {
		t.Fatalf("err = %v", err)
	}
	if _, err := NewClient("http://example", "x", "y"); !errors.Is(err, ErrNotConfigured) {
		t.Fatalf("err = %v", err)
	}
	if _, err := NewClient("https://example", "not a pem", "not a pem"); !errors.Is(err, ErrNotConfigured) {
		t.Fatalf("err = %v", err)
	}
}

func TestIntegrationPagesStayInTheWorkspace(t *testing.T) {
	f := &fakeQuerier{}
	r, _ := ParseRange("1h")
	s := NewService(f)
	ctx := context.Background()
	if _, err := s.Synthetics(ctx, demo, r); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Databases(ctx, demo, r); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Queues(ctx, demo, r); err != nil {
		t.Fatal(err)
	}
	if _, err := s.ServiceMap(ctx, demo, r); err != nil {
		t.Fatal(err)
	}
	for _, expr := range f.asked {
		if !strings.Contains(expr, `project="shop-platform"`) && !strings.Contains(expr, `artemis_project="shop-platform"`) {
			t.Errorf("query is not limited to the workspace: %s", expr)
		}
		if strings.Contains(expr, "traces_service_graph") && strings.Contains(expr, " or ") {
			// Both halves of an edge union must carry the workspace.
			for _, half := range strings.Split(expr, " or ") {
				if !strings.Contains(half, `artemis_project="shop-platform"`) {
					t.Errorf("edge half is not limited to the workspace: %s", half)
				}
			}
		}
	}
}

func TestServiceMapNodesAndEdges(t *testing.T) {
	edge := func(client, server, connection string, v float64) Sample {
		return Sample{Labels: map[string]string{"client": client, "server": server, "connection_type": connection}, Value: v}
	}
	f := &fakeQuerier{instant: []rule{
		{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{svcSample("orders", 1), svcSample("inventory", 1)}},
		{contains: `failed="true"`, samples: []Sample{edge("orders", "inventory", "", 0.5)}},
		{contains: "histogram_quantile(0.95, sum by (client, server, le)", samples: []Sample{{Labels: map[string]string{"client": "orders", "server": "inventory"}, Value: 0.2}}},
		{contains: "traces_service_graph_request_total", samples: []Sample{
			edge("user", "orders", "virtual_node", 1), edge("orders", "inventory", "", 2), edge("inventory", "inventory_db", "database", 3),
		}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).ServiceMap(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	kinds := map[string]string{}
	for _, n := range got.Nodes {
		kinds[n.ID] = n.Kind
	}
	if kinds["user"] != "external" || kinds["orders"] != "service" || kinds["inventory"] != "service" || kinds["inventory_db"] != "" || countKind(kinds, "database") != 1 {
		t.Fatalf("kinds = %v", kinds)
	}
	var call *MapEdge
	for i := range got.Edges {
		if got.Edges[i].Source == "orders" && got.Edges[i].Target == "inventory" {
			call = &got.Edges[i]
		}
	}
	if call == nil || call.ErrorPct == nil || *call.ErrorPct != 25 || call.P95Ms == nil || *call.P95Ms != 200 {
		t.Fatalf("orders → inventory = %+v", call)
	}
}

func TestRabbitDeliveriesCountBothAckModes(t *testing.T) {
	f := &fakeQuerier{}
	r, _ := ParseRange("1h")
	if _, err := NewService(f).Queues(context.Background(), demo, r); err != nil {
		t.Fatal(err)
	}
	found := false
	for _, expr := range f.asked {
		found = found || (strings.Contains(expr, "rabbitmq_queue_messages_delivered_total") && strings.Contains(expr, "rabbitmq_queue_messages_delivered_ack_total"))
	}
	if !found {
		t.Fatal("deliveries must add the auto-ack and manual-ack counters")
	}
}

func countKind(kinds map[string]string, kind string) int {
	n := 0
	for _, k := range kinds {
		if k == kind {
			n++
		}
	}
	return n
}
