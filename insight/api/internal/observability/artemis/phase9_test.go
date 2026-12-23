package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"math"
	"strings"
	"testing"
	"time"
)

// endpointFake answers TraceQL metrics by what the query asks for.
type endpointFake struct {
	fakeLogsTraces
}

func (f *endpointFake) TempoMetrics(_ context.Context, q string, _, _ time.Time, step time.Duration) ([]Series, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if isCoverageProbe(q) {
		return f.probe, nil
	}
	f.traceQL = append(f.traceQL, q)
	points := func(v float64) []Point { return []Point{{T: 60, V: v}, {T: 120, V: v}} }
	// Buckets of spans, each up to the power of two nanoseconds it names.
	db := map[string]string{"name": "SELECT", "span.db.system": "postgresql", "__bucket": "0.008388608"}
	kafka := map[string]string{"name": "publish", "span.messaging.system": "kafka", "__bucket": "0.008388608"}
	switch {
	case strings.Contains(q, "> { kind=server }"):
		return nil, nil
	case strings.Contains(q, ">>") && strings.Contains(q, "histogram_over_time(duration)"):
		return []Series{{Labels: db, Points: points(4 * step.Seconds())}, {Labels: kafka, Points: points(0)}}, nil
	case strings.Contains(q, ">>"):
		return nil, errors.New("a join is read once, as a histogram")
	default:
		return []Series{{Points: points(2)}}, nil
	}
}

func TestEndpointBreaksTimeDownPerRequest(t *testing.T) {
	f := &endpointFake{}
	f.instant = []rule{{contains: "traces_span_metrics_calls_total", samples: []Sample{{Labels: map[string]string{"span_name": "GET /orders/<int:id>"}, Value: 2}}}}
	s := NewService(f)
	r, _ := ParseRange("1h")
	got, err := s.EndpointOf(context.Background(), demo, "orders", "GET /orders/<int:id>", r)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Calls) != 1 {
		t.Fatalf("calls = %+v (a call never made is left out)", got.Calls)
	}
	c := got.Calls[0]
	// Half way, in powers of two, through the bucket that ends at 8.39 ms.
	median := math.Exp2(22.5) / 1e6
	if c.Kind != "database" || c.System != "postgresql" || *c.CallsPerRequest != 2 || math.Abs(*c.MedianMs-median) > 1e-9 || math.Abs(*c.TimePerRequestMs-2*median) > 1e-9 {
		t.Fatalf("call = %+v (median %v, time %v)", c, *c.MedianMs, *c.TimePerRequestMs)
	}
	for _, q := range f.traceQL {
		if !strings.Contains(q, `resource.k8s.cluster.name="shop-k3s"`) || !strings.Contains(q, `resource.artemis.project="shop-platform"`) ||
			!strings.Contains(q, `name="GET /orders/<int:id>"`) {
			t.Fatalf("unscoped TraceQL: %s", q)
		}
	}
	for _, q := range f.asked {
		if strings.Contains(q, `project="shop-platform"`) && !strings.Contains(q, `service_name="orders"`) {
			continue // the overview reads that tell whether the service is a CronJob group
		}
		if !strings.Contains(q, `artemis_project="shop-platform"`) || !strings.Contains(q, `span_name="GET /orders/<int:id>"`) {
			t.Fatalf("unscoped PromQL: %s", q)
		}
	}
	if _, err := s.EndpointOf(context.Background(), demo, "orders", "GET /\n", r); err != ErrUnknownService {
		t.Fatalf("control character accepted: %v", err)
	}
	empty := NewService(&endpointFake{})
	if _, err := empty.EndpointOf(context.Background(), demo, "orders", "GET /none", r); err != ErrUnknownService {
		t.Fatalf("endpoint without traffic = %v", err)
	}
}

func TestUniversalServicesGroupPodsIntoWorkloads(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "artemis_pod_owner", samples: []Sample{
			{Labels: map[string]string{"namespace": "shop", "pod": "web-6d4f8b7c9d-abcde", "owner_kind": "ReplicaSet", "owner_name": "web-6d4f8b7c9d"}},
			{Labels: map[string]string{"namespace": "shop", "pod": "web-6d4f8b7c9d-fghij", "owner_kind": "ReplicaSet", "owner_name": "web-6d4f8b7c9d"}},
			{Labels: map[string]string{"namespace": "shop", "pod": "db-0", "owner_kind": "StatefulSet", "owner_name": "db"}},
		}},
		{contains: "unified_pixie_http_latency_mean_seconds_30s", samples: []Sample{
			{Labels: map[string]string{"namespace": "shop", "pod": "web-6d4f8b7c9d-abcde"}, Value: 3},
		}},
		{contains: "unified_pixie_http_requests_30s", samples: []Sample{
			{Labels: map[string]string{"namespace": "shop", "pod": "web-6d4f8b7c9d-abcde", "http_status": "200"}, Value: 27},
			{Labels: map[string]string{"namespace": "shop", "pod": "web-6d4f8b7c9d-fghij", "http_status": "503"}, Value: 3},
			{Labels: map[string]string{"namespace": "shop", "pod": "db-0", "http_status": "200"}, Value: 30},
		}},
		{contains: "group by (service_name", samples: []Sample{{Labels: map[string]string{"service_name": "db"}}}},
	}}
	s := NewService(f)
	r, _ := ParseRange("1h")
	got, err := s.UniversalServicesOf(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Services) != 2 || got.Untraced != 1 {
		t.Fatalf("services = %+v", got)
	}
	web := got.Services[0]
	if web.Workload != "web" || web.Kind != "Deployment" || web.Traced || web.Pods != 2 || *web.RPS != 1 || *web.ErrorPct != 10 || *web.MeanMs != 100 {
		t.Fatalf("web = %+v", web)
	}
	if !got.Services[1].Traced {
		t.Fatalf("db = %+v", got.Services[1])
	}
	for _, q := range f.asked {
		if strings.Contains(q, "pixie") && !strings.Contains(q, "artemis_pod_tags") {
			t.Fatalf("pixie query not joined to the workspace: %s", q)
		}
	}
}

func TestScorecardsMarkUnreadableSourcesUnknown(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "group by (service_name", samples: []Sample{{Labels: map[string]string{"service_name": "orders"}}}},
	}}
	s := NewService(f)
	got, err := s.ScorecardsOf(context.Background(), demo, map[string]CatalogEntry{
		"orders":  {Service: "orders", TeamID: "lab", RunbookURL: "https://wiki.example/run"},
		"retired": {Service: "retired"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Services) != 2 {
		t.Fatalf("services = %+v", got.Services)
	}
	byName := map[string]ServiceScore{}
	for _, score := range got.Services {
		byName[score.Service] = score
	}
	checks := map[string]*bool{}
	for _, c := range byName["orders"].Checks {
		checks[c.ID] = c.Pass
	}
	if checks["owner"] == nil || !*checks["owner"] || *checks["repository"] || checks["logs"] != nil || checks["profiling"] != nil {
		t.Fatalf("orders checks = %+v", byName["orders"].Checks)
	}
	if byName["orders"].Passed != 2 || byName["retired"].Passed != 0 {
		t.Fatalf("scores = %+v", got.Services)
	}
	if got.Services[0].Service != "retired" {
		t.Fatal("lowest score first")
	}
}

func TestNotebookAndSavedViewValidation(t *testing.T) {
	query := &MetricQuery{Metric: "x_total", Aggregation: "sum", Function: "auto"}
	good := Notebook{Title: "Checkout", Cells: []NotebookCell{{Type: "text", Text: "why"}, {Type: "metric", ChartType: "line", Query: query},
		{Type: "logs", Service: "orders", Level: "error"}, {Type: "traces", Service: "orders", Errors: true}}}
	if err := good.Validate(); err != nil {
		t.Fatal(err)
	}
	for name, bad := range map[string]Notebook{
		"no title":      {Cells: good.Cells},
		"unknown cell":  {Title: "x", Cells: []NotebookCell{{Type: "shell"}}},
		"bad metric":    {Title: "x", Cells: []NotebookCell{{Type: "metric", ChartType: "line", Query: &MetricQuery{Metric: "x", Aggregation: "median", Function: "auto"}}}},
		"bad chart":     {Title: "x", Cells: []NotebookCell{{Type: "metric", ChartType: "pie", Query: query}}},
		"bad service":   {Title: "x", Cells: []NotebookCell{{Type: "traces", Service: `a"} or {`}}},
		"too many":      {Title: "x", Cells: make([]NotebookCell, maxCells+1)},
		"query missing": {Title: "x", Cells: []NotebookCell{{Type: "metric", ChartType: "line"}}},
	} {
		if bad.Validate() == nil {
			t.Errorf("%s accepted", name)
		}
	}
	view := SavedView{Page: "logs", Name: "Errors", State: json.RawMessage(`{"level":"error"}`)}
	if err := view.Validate(); err != nil {
		t.Fatal(err)
	}
	for name, bad := range map[string]SavedView{
		"page":   {Page: "secret", Name: "x", State: view.State},
		"name":   {Page: "logs", State: view.State},
		"array":  {Page: "logs", Name: "x", State: json.RawMessage(`[1]`)},
		"broken": {Page: "logs", Name: "x", State: json.RawMessage(`{"a":`)},
		"large":  {Page: "logs", Name: "x", State: json.RawMessage(`{"a":"` + strings.Repeat("x", 5000) + `"}`)},
	} {
		if bad.Validate() == nil {
			t.Errorf("%s accepted", name)
		}
	}
}
