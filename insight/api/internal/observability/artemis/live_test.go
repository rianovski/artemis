package artemis

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"net/http/httputil"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// TestLiveQueries runs every page against a real Prometheus and prints what
// came back, so a query that parses but matches nothing shows up. It skips
// unless ARTEMIS_LIVE_PROMETHEUS_URL is set, e.g. to a port-forward of
// artemis-hub/artemis-prometheus (plain http, no client certificate):
//
//	kubectl -n artemis-hub port-forward svc/artemis-prometheus 19190:19090
//	ARTEMIS_LIVE_PROMETHEUS_URL=http://127.0.0.1:19190 go test -run TestLiveQueries -v ./internal/artemis/
//
// ARTEMIS_LIVE_LOKI_URL and ARTEMIS_LIVE_TEMPO_URL (port-forwards of
// artemis-loki:13100 and artemis-tempo:13200) add the phase-3 pages; the test
// routes them the way artemis-hub/artemis-query-proxy does, tenant header included.
//
// ARTEMIS_LIVE_DUMP=<dir> also writes each page's JSON there, for a UI preview.
func TestLiveQueries(t *testing.T) {
	base := strings.TrimRight(os.Getenv("ARTEMIS_LIVE_PROMETHEUS_URL"), "/")
	if base == "" {
		t.Skip("ARTEMIS_LIVE_PROMETHEUS_URL not set")
	}
	client := &Client{base: liveRoute(t, base) + "/prometheus", http: &http.Client{Timeout: 30 * time.Second}}
	svc := NewService(client)
	ctx := context.Background()
	workspaces, err := svc.Workspaces(ctx)
	if err != nil {
		t.Fatalf("workspaces: %v", err)
	}
	show(t, "workspaces", workspaces)
	if len(workspaces) == 0 {
		t.Fatal("no workspace discovered")
	}
	w := Workspace{Cluster: os.Getenv("ARTEMIS_LIVE_CLUSTER"), Project: os.Getenv("ARTEMIS_LIVE_PROJECT")}
	if w.Cluster == "" {
		w = workspaces[0].Workspace
	}
	r, _ := ParseRange("1h")
	overview, err := svc.Overview(ctx, w, r)
	if err != nil {
		t.Fatalf("overview: %v", err)
	}
	dump(t, "overview.json", overview)
	show(t, "overview tiles", overview.Tiles)
	show(t, "overview services", overview.Services)
	t.Logf("traffic lines %d, error lines %d", len(overview.Traffic), len(overview.Errors))
	for _, row := range overview.Services {
		detail, err := svc.ServiceDetail(ctx, w, row.Name, r)
		if err != nil {
			t.Fatalf("service %s: %v", row.Name, err)
		}
		dump(t, "service-"+row.Name+".json", detail)
		show(t, "service "+row.Name+" endpoints", detail.Endpoints)
		show(t, "service "+row.Name+" upstream", detail.Upstream)
		show(t, "service "+row.Name+" downstream", detail.Downstream)
		t.Logf("service %s: request points %d, latency lines %d", row.Name, points(detail.Requests), len(detail.Latency))
	}
	workloads, err := svc.Workloads(ctx, w, r)
	if err != nil {
		t.Fatalf("workloads: %v", err)
	}
	dump(t, "workloads.json", workloads)
	if len(workloads.Pods) > 0 {
		pick := workloads.Pods[0]
		for _, p := range workloads.Pods {
			if p.Restarts > pick.Restarts {
				pick = p
			}
		}
		detail, err := svc.PodDetailOf(ctx, w, r, pick.Namespace, pick.Pod)
		if err != nil {
			t.Fatalf("pod detail: %v", err)
		}
		if len(detail.Containers) == 0 || detail.Workload == "" {
			t.Errorf("pod detail of %s/%s is empty: %+v", pick.Namespace, pick.Pod, detail)
		}
		dump(t, "pod-detail.json", detail)
	}
	if hosts, err := svc.Hosts(ctx, w, r); err == nil && len(hosts.Hosts) > 0 {
		host, err := svc.HostDetailOf(ctx, w, r, hosts.Hosts[0].Node)
		if err != nil {
			t.Fatalf("host detail: %v", err)
		}
		if host.CPUPct == nil || len(host.Filesystems) == 0 || len(host.CPUModes) == 0 {
			t.Errorf("host detail of %s is thin: cpu %v, %d filesystems, %d mode series", host.Node, host.CPUPct, len(host.Filesystems), len(host.CPUModes))
		}
		if _, err := svc.HostDetailOf(ctx, w, r, "not-a-node-of-this-workspace"); err != ErrNotFound {
			t.Errorf("a host outside the workspace answered %v", err)
		}
		dump(t, "host-detail.json", host)
	}
	serviceMap, err := svc.ServiceMap(ctx, w, r)
	if err != nil {
		t.Fatalf("service map: %v", err)
	}
	dump(t, "map.json", serviceMap)
	show(t, "map edges", serviceMap.Edges)
	synthetics, err := svc.Synthetics(ctx, w, r)
	if err != nil {
		t.Fatalf("synthetics: %v", err)
	}
	dump(t, "synthetics.json", synthetics)
	show(t, "probes", synthetics.Probes)
	databases, err := svc.Databases(ctx, w, r)
	if err != nil {
		t.Fatalf("databases: %v", err)
	}
	dump(t, "databases.json", databases)
	queries, err := svc.QueryMetricsOf(ctx, w, r)
	if err != nil {
		t.Fatalf("db-queries: %v", err)
	}
	dump(t, "db-queries.json", queries)
	flows, err := svc.NetworkFlowsOf(ctx, w, r)
	if err != nil {
		t.Fatalf("network-flows: %v", err)
	}
	dump(t, "network-flows.json", flows)
	show(t, "postgres", databases.Postgres)
	show(t, "pg databases", databases.PGDatabases)
	show(t, "statements", databases.Statements)
	show(t, "redis", databases.Redis)
	queues, err := svc.Queues(ctx, w, r)
	if err != nil {
		t.Fatalf("queues: %v", err)
	}
	dump(t, "queues.json", queues)
	show(t, "rabbitmq", queues.RabbitMQ)
	show(t, "kafka", queues.Kafka)
	show(t, "statement texts", databases.Statements[:min(3, len(databases.Statements))])
	if os.Getenv("ARTEMIS_LIVE_LOKI_URL") != "" {
		logs, err := svc.Logs(ctx, w, r, LogFilter{})
		if err != nil {
			t.Fatalf("logs: %v", err)
		}
		dump(t, "logs.json", logs)
		show(t, "log services", logs.Services)
		show(t, "log lines", logs.Lines[:min(3, len(logs.Lines))])
		t.Logf("log lines %d truncated %t volume lines %d", len(logs.Lines), logs.Truncated, len(logs.Volume))
		errorsOnly, err := svc.Logs(ctx, w, r, LogFilter{Level: "error", Text: "status"})
		if err != nil {
			t.Fatalf("filtered logs: %v", err)
		}
		t.Logf("error lines containing status: %d", len(errorsOnly.Lines))
		week, _ := ParseRange("7d")
		rum, err := svc.RUM(ctx, w, week)
		if err != nil {
			t.Fatalf("rum: %v", err)
		}
		dump(t, "rum.json", rum)
		show(t, "rum vitals", rum.Vitals)
		show(t, "rum counts", rum.Counts)
		show(t, "rum failed", rum.Failed[:min(2, len(rum.Failed))])
		show(t, "rum exceptions", rum.Exceptions[:min(2, len(rum.Exceptions))])
	}
	if os.Getenv("ARTEMIS_LIVE_TEMPO_URL") != "" {
		traces, err := svc.Traces(ctx, w, r, TraceFilter{ErrorsOnly: true})
		if err != nil {
			t.Fatalf("traces: %v", err)
		}
		dump(t, "traces.json", traces)
		t.Logf("error traces %d", len(traces.Traces))
		if len(traces.Traces) > 0 {
			detail, err := svc.TraceDetail(ctx, w, traces.Traces[0].TraceID)
			if err != nil {
				t.Fatalf("trace: %v", err)
			}
			dump(t, "trace.json", detail)
			// A trace with a browser span reads through the clock-skew adjustment.
			if id := os.Getenv("ARTEMIS_LIVE_TRACE_ID"); id != "" {
				skewed, err := svc.TraceDetail(ctx, w, id)
				if err != nil {
					t.Fatal(err)
				}
				for _, sp := range skewed.Spans {
					if sp.StartMs < 0 || sp.StartMs+sp.DurationMs > skewed.DurationMs+0.001 {
						t.Fatalf("span %s outside the trace after adjustment", sp.ID)
					}
				}
				dump(t, "trace-skew.json", skewed)
			}
			t.Logf("trace spans %d hidden %d logs %d duration %.1fms", len(detail.Spans), detail.HiddenSpans, len(detail.Logs), detail.DurationMs)
			show(t, "first spans", detail.Spans[:min(3, len(detail.Spans))])
			other := Workspace{Cluster: w.Cluster, Project: "someone-else"}
			if _, err := svc.TraceDetail(ctx, other, traces.Traces[0].TraceID); err != ErrNotFound {
				t.Fatalf("another workspace must not see the trace, got %v", err)
			}
			// Phase 10.1: the span pane's percentile and pod metrics.
			t.Logf("root percentile %v", deref32(detail.RootPercentile))
			for _, span := range detail.Spans {
				if ns, pod := span.Resource["k8s.namespace.name"], span.Resource["k8s.pod.name"]; pod != "" {
					around, _ := ParseRange("1h")
					metrics, err := svc.PodMetricsOf(ctx, w, around, ns, pod)
					if err != nil {
						t.Fatalf("pod %s/%s: %v", ns, pod, err)
					}
					dump(t, "pod.json", metrics)
					t.Logf("pod %s/%s node %s phase %s cpu lines %d", ns, pod, metrics.Node, metrics.Phase, len(metrics.CPU))
					break
				}
			}
		}
	}
	hosts, err := svc.Hosts(ctx, w, r)
	if err != nil {
		t.Fatalf("hosts: %v", err)
	}
	dump(t, "hosts.json", hosts)
	show(t, "hosts", hosts.Hosts)
	deployments, err := svc.Deployments(ctx, w, r)
	if err != nil {
		t.Fatalf("deployments: %v", err)
	}
	dump(t, "deployments.json", deployments)
	show(t, "versions", deployments.Versions)
	slos, err := svc.SLOs(ctx, w, r)
	if err != nil {
		t.Fatalf("slos: %v", err)
	}
	dump(t, "slos.json", slos)
	show(t, "slos", slos.Services)
	if os.Getenv("ARTEMIS_LIVE_TEMPO_URL") != "" {
		for _, key := range []string{"1h", "7d"} {
			rr, _ := ParseRange(key)
			errs, err := svc.Errors(ctx, w, rr)
			if err != nil {
				t.Fatalf("errors %s: %v", key, err)
			}
			if key == "1h" {
				dump(t, "errors.json", errs)
			}
			t.Logf("errors %s: total %d issues %d capped %t", key, errs.Total, len(errs.Issues), errs.Capped)
		}
		errs, _ := svc.Errors(ctx, w, r)
		show(t, "issues", errs.Issues[:min(3, len(errs.Issues))])
		if len(errs.Issues) > 0 {
			i := errs.Issues[0]
			samples, err := svc.IssueSamples(ctx, w, r, IssueRef{Service: i.Service, Operation: i.Operation, Message: i.Message, HTTPStatus: i.HTTPStatus})
			if err != nil {
				t.Fatalf("issue samples: %v", err)
			}
			dump(t, "error-samples.json", samples)
			t.Logf("issue %s samples %d", i.ID, len(samples.Traces))
		}
	}
	if os.Getenv("ARTEMIS_LIVE_PYROSCOPE_URL") != "" {
		profiling, err := svc.Profiling(ctx, w, r)
		if err != nil {
			t.Fatalf("profiling: %v", err)
		}
		dump(t, "profiling.json", profiling)
		show(t, "profiled services", profiling.Services)
		for _, name := range profiling.Services {
			if !strings.HasPrefix(name, "demo-orders") {
				continue
			}
			profile, err := svc.ProfileOf(ctx, w, r, name)
			if err != nil {
				t.Fatalf("profile: %v", err)
			}
			dump(t, "profile.json", profile)
			t.Logf("profile %s: nodes %d names %d total %d", name, len(profile.Nodes), len(profile.Names), profile.Total)
			show(t, "top functions", profile.Functions[:min(4, len(profile.Functions))])
		}
		if _, err := svc.ProfileOf(ctx, w, r, "not-a-service"); err != ErrUnknownService {
			t.Fatalf("unknown service profile: %v", err)
		}
	}
	security, err := svc.Security(ctx, w, r)
	if err != nil {
		t.Fatalf("security: %v", err)
	}
	dump(t, "security.json", security)
	show(t, "vulnerabilities", security.Vulnerabilities)
	show(t, "misconfigurations", security.Misconfigs)
	show(t, "cluster findings", security.ClusterFindings)
	show(t, "security workloads", security.Workloads[:min(4, len(security.Workloads))])
	show(t, "runtime", security.Runtime[:min(4, len(security.Runtime))])
	show(t, "runtime types", security.RuntimeByType)
	t.Logf("host events %.0f, activity lines %d", security.HostEvents, len(security.Activity))
	network, err := svc.Network(ctx, w, r)
	if err != nil {
		t.Fatalf("network: %v", err)
	}
	dump(t, "network.json", network)
	show(t, "network pods", network.Pods[:min(6, len(network.Pods))])
	show(t, "http status", network.HTTPStatus)
	t.Logf("network rx %v tx %v errors %v, chart lines %d/%d", deref(network.RxBps), deref(network.TxBps), deref(network.ErrorsPS), len(network.Receive), len(network.Transmit))
	kube, err := svc.Kubernetes(ctx, w, r)
	if err != nil {
		t.Fatalf("kubernetes: %v", err)
	}
	dump(t, "kubernetes.json", kube)
	show(t, "k8s nodes", kube.Nodes)
	show(t, "k8s controllers", kube.Controllers[:min(4, len(kube.Controllers))])
	show(t, "k8s cronjobs", kube.CronJobs[:min(3, len(kube.CronJobs))])
	show(t, "k8s pvcs", kube.PVCs[:min(3, len(kube.PVCs))])
	show(t, "k8s issues", kube.Issues[:min(4, len(kube.Issues))])
	show(t, "k8s rightsizing", kube.Rightsizing[:min(4, len(kube.Rightsizing))])
	t.Logf("k8s: controllers %d jobs %d cronjobs %d pvcs %d issues %d (oom %d crashloop %d) rightsizing %d", len(kube.Controllers), len(kube.Jobs), len(kube.CronJobs), len(kube.PVCs), len(kube.Issues), kube.OOMKilled, kube.CrashLooping, len(kube.Rightsizing))
	watchdog, err := svc.Watchdog(ctx, w)
	if err != nil {
		t.Fatalf("watchdog: %v", err)
	}
	dump(t, "watchdog.json", watchdog)
	show(t, "anomalies", watchdog)
	day, _ := ParseRange("24h")
	events, err := svc.Events(ctx, w, day)
	if err != nil {
		t.Fatalf("events: %v", err)
	}
	dump(t, "events.json", events)
	show(t, "events", events.Events[:min(5, len(events.Events))])
	t.Logf("events %d", len(events.Events))
	catalog, err := svc.MetricCatalog(ctx, w)
	if err != nil {
		t.Fatalf("metric catalog: %v", err)
	}
	scopes := map[string]int{}
	for _, m := range catalog.Metrics {
		scopes[m.Scope]++
	}
	t.Logf("metric catalog: %d metrics %v", len(catalog.Metrics), scopes)
	dump(t, "metrics-catalog.json", catalog)
	for _, spec := range []MetricQuery{
		{Metric: "container_memory_working_set_bytes", Aggregation: "sum", Function: "auto", GroupBy: []string{"namespace"}},
		{Metric: "traces_span_metrics_duration_seconds_bucket", Aggregation: "avg", Function: "p95", GroupBy: []string{"service_name"}},
		{Metric: "node_load1", Aggregation: "max", Function: "auto", GroupBy: []string{"node"}},
		{Metric: "probe_duration_seconds", Aggregation: "avg", Function: "auto", GroupBy: []string{"probe"}, Filters: []MetricFilter{{Label: "probe_module", Op: "=~", Value: "http.*"}}},
	} {
		result, err := svc.RunMetricQuery(ctx, w, r, spec)
		if err != nil {
			t.Fatalf("metric query %s: %v", spec.Metric, err)
		}
		show(t, "metric "+spec.Metric, result.Current[:min(3, len(result.Current))])
		if spec.Metric == "container_memory_working_set_bytes" {
			dump(t, "metrics-query.json", result)
			labels, _ := svc.MetricLabelsOf(ctx, w, spec.Metric)
			dump(t, "metrics-labels.json", labels)
			t.Logf("labels of %s: %v", spec.Metric, labels.Labels)
		}
	}
	if os.Getenv("ARTEMIS_LIVE_LOKI_URL") != "" {
		patterns, err := svc.LogPatternsOf(ctx, w, r, LogFilter{})
		if err != nil {
			t.Fatalf("patterns: %v", err)
		}
		dump(t, "log-patterns.json", patterns)
		t.Logf("patterns: %d from %d lines", len(patterns.Patterns), patterns.Lines)
		show(t, "top patterns", patterns.Patterns[:min(4, len(patterns.Patterns))])
		la, err := svc.LogAnalyticsOf(ctx, w, r, LogFilter{}, "service_name")
		if err != nil {
			t.Fatalf("log analytics: %v", err)
		}
		dump(t, "log-analytics.json", la)
		show(t, "log analytics totals", la.Totals)
		live, err := svc.Logs(ctx, w, Live, LogFilter{})
		if err != nil {
			t.Fatalf("live: %v", err)
		}
		t.Logf("live tail lines %d", len(live.Lines))
	}
	if os.Getenv("ARTEMIS_LIVE_TEMPO_URL") != "" {
		for _, m := range []string{"count", "errors", "p95"} {
			ta, err := svc.TraceAnalyticsOf(ctx, w, r, TraceAnalyticsQuery{GroupBy: "span.http.route", Measure: m})
			if err != nil {
				t.Fatalf("trace analytics %s: %v", m, err)
			}
			if m == "p95" {
				dump(t, "trace-analytics.json", ta)
			}
			show(t, "trace analytics "+m, ta.Totals)
		}
	}
	t.Logf("backlog lines %d, lag lines %d, pg tps lines %d, redis ops lines %d", len(queues.Backlog), len(queues.Lag), len(databases.PGTPS), len(databases.RedisOps))
	dump(t, "workspaces.json", map[string]any{"workspaces": workspaces, "ranges": []string{"15m", "1h", "6h", "24h", "7d"}, "can_manage": true})
	show(t, "pods", workloads.Pods)
	show(t, "deployments", workloads.Deployments)
	t.Logf("cpu lines %d, memory lines %d", len(workloads.CPU), len(workloads.Memory))
	if os.Getenv("ARTEMIS_LIVE_LOKI_URL") != "" {
		browserRange, _ := ParseRange("7d")
		browser, err := svc.RUMExplorerOf(ctx, w, browserRange, RumFilter{})
		if err != nil {
			t.Fatalf("rum explorer: %v", err)
		}
		dump(t, "rum-explorer.json", browser)
		t.Logf("browser sample: %d lines, %d sessions, %d pages", browser.Lines, len(browser.Sessions), len(browser.Pages))
		if len(browser.Sessions) > 0 {
			first := browser.Sessions[0]
			detail, err := svc.RUMExplorerOf(ctx, w, browserRange, RumFilter{App: first.App, Session: first.ID})
			if err != nil {
				t.Fatalf("rum session: %v", err)
			}
			dump(t, "rum-session.json", detail)
			for _, session := range detail.Sessions {
				if session.ID != first.ID || session.App != first.App {
					t.Fatal("session filter leaked a different session")
				}
			}
		}
	}
	// Phase 9: endpoint pages, Universal Service Monitoring and scorecards.
	usm, err := svc.UniversalServicesOf(ctx, w, r)
	if err != nil {
		t.Fatalf("usm: %v", err)
	}
	dump(t, "usm.json", usm)
	show(t, "usm", usm.Services)
	for _, row := range overview.Services {
		detail, err := svc.ServiceDetail(ctx, w, row.Name, r)
		if err != nil || len(detail.Endpoints) == 0 {
			continue
		}
		ep, err := svc.EndpointOf(ctx, w, row.Name, detail.Endpoints[0].Name, r)
		if err != nil {
			t.Fatalf("endpoint %s %s: %v", row.Name, detail.Endpoints[0].Name, err)
		}
		dump(t, "endpoint-"+row.Name+".json", ep)
		show(t, "endpoint "+row.Name+" calls", ep.Calls)
		t.Logf("endpoint %s %q: %d traces, %d error traces", row.Name, ep.Endpoint, len(ep.Traces), len(ep.ErrorTraces))
	}
	// Phase 10.3: explorer search, facets and the issue page against the real backends.
	if os.Getenv("ARTEMIS_LIVE_TEMPO_URL") != "" {
		for _, search := range []string{"", "service:demo-orders status:error", `-service:demo-inventory duration:>50ms`, "@http.status_code:402", "env:demo kind:server"} {
			facets, err := svc.TraceFacetsOf(ctx, w, r, search)
			if err != nil {
				t.Fatalf("trace facets %q: %v", search, err)
			}
			found, err := svc.Traces(ctx, w, r, TraceFilter{Query: search})
			if err != nil {
				t.Fatalf("trace search %q: %v", search, err)
			}
			t.Logf("trace search %q: %d traces, services facet %v", search, len(found.Traces), facets.Facets[0].Values)
			if search == "" {
				dump(t, "trace-facets.json", facets)
			}
		}
		issues, err := svc.Errors(ctx, w, r)
		if err == nil && len(issues.Issues) > 0 {
			i := issues.Issues[0]
			detail, err := svc.IssueDetailOf(ctx, w, r, IssueRef{Service: i.Service, Operation: i.Operation, Message: i.Message, HTTPStatus: i.HTTPStatus})
			if err != nil {
				t.Fatalf("issue: %v", err)
			}
			dump(t, "issue.json", detail)
			t.Logf("issue %s: count %d, %d samples, exception %q, breakdowns %v", detail.Issue.ID, detail.Issue.Count, len(detail.Samples), detail.ExceptionType, detail.Breakdowns)
		}
	}
	if os.Getenv("ARTEMIS_LIVE_LOKI_URL") != "" {
		for _, search := range []string{"", "service:demo-orders level:error", "-namespace:kube-system timeout", "@order_id:1"} {
			facets, err := svc.LogFacetsOf(ctx, w, r, search)
			// The unfiltered facets come pending first; a later read has them.
			for err == nil && len(facets.Pending) > 0 && ctx.Err() == nil {
				time.Sleep(time.Second)
				facets, err = svc.LogFacetsOf(ctx, w, r, search)
			}
			if err != nil {
				t.Fatalf("log facets %q: %v", search, err)
			}
			found, err := svc.Logs(ctx, w, r, LogFilter{Query: search})
			if err != nil {
				t.Fatalf("log search %q: %v", search, err)
			}
			t.Logf("log search %q: %d lines, levels %v", search, len(found.Lines), facets.Facets[1].Values)
			if search == "" {
				dump(t, "log-facets.json", facets)
			}
		}
	}
	// Phase 10.6: one database query's samples, waits and plan.
	if os.Getenv("ARTEMIS_LIVE_LOKI_URL") != "" && len(databases.Statements) > 0 {
		for _, st := range databases.Statements[:min(3, len(databases.Statements))] {
			q, err := svc.QueryDetailOf(ctx, w, r, st.QueryID)
			if err != nil {
				t.Fatalf("db query %s: %v", st.QueryID, err)
			}
			t.Logf("db query %s: %d samples, waits %v, plan %d bytes, text %q", st.QueryID, len(q.Samples), q.Waits, len(q.Plan), q.Text)
			if len(q.Plan) > 0 {
				dump(t, "db-query.json", q)
			}
		}
	}
	cards, err := svc.ScorecardsOf(ctx, w, map[string]CatalogEntry{})
	if err != nil {
		t.Fatalf("scorecards: %v", err)
	}
	dump(t, "scorecards.json", cards)
	show(t, "scorecards", cards.Services)
}

// liveRoute serves /prometheus, /loki and /tempo from the port-forwards.
func liveRoute(t *testing.T, prometheus string) string {
	backends := map[string][2]string{
		"/prometheus": {prometheus, ""},
		"/loki":       {os.Getenv("ARTEMIS_LIVE_LOKI_URL"), "fake"},
		"/tempo":      {os.Getenv("ARTEMIS_LIVE_TEMPO_URL"), "single-tenant"},
		"/pyroscope":  {os.Getenv("ARTEMIS_LIVE_PYROSCOPE_URL"), "anonymous"},
	}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		for prefix, backend := range backends {
			if !strings.HasPrefix(r.URL.Path, prefix+"/") || backend[0] == "" {
				continue
			}
			target, _ := url.Parse(backend[0])
			proxy := httputil.NewSingleHostReverseProxy(target)
			r.URL.Path = strings.TrimPrefix(r.URL.Path, prefix)
			if backend[1] != "" {
				r.Header.Set("X-Scope-OrgID", backend[1])
			}
			proxy.ServeHTTP(w, r)
			return
		}
		http.NotFound(w, r)
	}))
	t.Cleanup(server.Close)
	return server.URL
}

func dump(t *testing.T, name string, value any) {
	dir := os.Getenv("ARTEMIS_LIVE_DUMP")
	if dir == "" {
		return
	}
	encoded, err := json.Marshal(value)
	if err != nil {
		t.Fatalf("%s: %v", name, err)
	}
	if err := os.WriteFile(filepath.Join(dir, name), encoded, 0o644); err != nil {
		t.Fatal(err)
	}
}

func deref32(v *int) any {
	if v == nil {
		return nil
	}
	return *v
}

func deref(v *float64) any {
	if v == nil {
		return nil
	}
	return *v
}

func points(lines []NamedSeries) int {
	n := 0
	for _, line := range lines {
		n += len(line.Points)
	}
	return n
}

func show(t *testing.T, name string, value any) {
	encoded, _ := json.Marshal(value)
	text := string(encoded)
	if len(text) > 1500 {
		text = text[:1500] + "…"
	}
	t.Logf("%s: %s", name, text)
}

// TestLiveConnectedRequests measures how many recent requests ConnectedTrace
// joins, per kind of opened span, on the live Tempo (ARTEMIS_LIVE_TEMPO_URL),
// leaving out platform services and health checks. It reports; it does not
// fail on a low rate, which depends on traffic and runtimes.
func TestLiveConnectedRequests(t *testing.T) {
	base := strings.TrimRight(os.Getenv("ARTEMIS_LIVE_PROMETHEUS_URL"), "/")
	if base == "" || os.Getenv("ARTEMIS_LIVE_TEMPO_URL") == "" {
		t.Skip("ARTEMIS_LIVE_PROMETHEUS_URL or ARTEMIS_LIVE_TEMPO_URL not set")
	}
	client := &Client{base: liveRoute(t, base) + "/prometheus", http: &http.Client{Timeout: 60 * time.Second}}
	svc := NewService(client)
	ctx := context.Background()
	r, _ := ParseRange("1h")
	workspaces, err := svc.Workspaces(ctx)
	if err != nil {
		t.Fatalf("workspaces: %v", err)
	}
	for _, ws := range workspaces {
		w := ws.Workspace
		if c := os.Getenv("ARTEMIS_LIVE_CLUSTER"); c != "" && c != w.Cluster {
			continue
		}
		for _, kind := range []string{"server", "client"} {
			q := "{ " + traceQLWorkspace(w) + ` && kind=` + kind + ` && span.artemis.conn.key != nil && name !~ "(?i).*health.*|GET /" }`
			list, err := client.TempoSearch(ctx, q, time.Now().Add(-40*time.Minute), time.Now().Add(-5*time.Minute), 25)
			if err != nil {
				t.Errorf("%s search: %v", w.Key(), err)
				continue
			}
			joined, added, partial := 0, 0, 0
			links := map[string]int{}
			for _, s := range list {
				d, err := svc.ConnectedTrace(ctx, w, s.TraceID, r)
				if err != nil {
					continue
				}
				if d.Stitched.Partial {
					partial++
				}
				if d.Stitched.SpansAdded > 0 {
					joined++
					added += d.Stitched.SpansAdded
				}
				for _, l := range d.Stitched.Links {
					links[l.Confidence]++
				}
			}
			t.Logf("%s opened %s spans: %d, joined %d (+%d spans), partial %d, links %v", w.Key(), kind, len(list), joined, added, partial, links)
		}
	}
}

// TestLiveDatabaseInstance prints one database instance's page (phase 17.3).
// Set the live URLs as for TestLiveQueries plus ARTEMIS_LIVE_CLUSTER,
// ARTEMIS_LIVE_PROJECT and ARTEMIS_LIVE_DB_INSTANCE.
func TestLiveDatabaseInstance(t *testing.T) {
	base := strings.TrimRight(os.Getenv("ARTEMIS_LIVE_PROMETHEUS_URL"), "/")
	instance := os.Getenv("ARTEMIS_LIVE_DB_INSTANCE")
	if base == "" || instance == "" {
		t.Skip("ARTEMIS_LIVE_PROMETHEUS_URL or ARTEMIS_LIVE_DB_INSTANCE not set")
	}
	svc := NewService(&Client{base: liveRoute(t, base) + "/prometheus", http: &http.Client{Timeout: 30 * time.Second}})
	w := Workspace{Cluster: os.Getenv("ARTEMIS_LIVE_CLUSTER"), Project: os.Getenv("ARTEMIS_LIVE_PROJECT")}
	r, _ := ParseRange("1h")
	got, err := svc.DatabaseInstanceOf(context.Background(), w, r, instance)
	if err != nil {
		t.Fatalf("db instance: %v", err)
	}
	dump(t, "db-instance.json", got)
	t.Logf("up %v ns %s max %v; %d connection groups, waits %v; %d blocking passes, %d tables, replication %+v; series state %d wait %d tps %d",
		got.Up, got.Namespace, deref(got.MaxConnections), len(got.Connections), got.Waits, got.BlockingPasses, len(got.Tables), got.Replication,
		len(got.ByState), len(got.ByWait), len(got.TPS))
	show(t, "connections", got.Connections[:min(5, len(got.Connections))])
	show(t, "tables", got.Tables[:min(3, len(got.Tables))])
	show(t, "blocking", got.Blocking[:min(2, len(got.Blocking))])
	show(t, "setup "+got.AgentVersion, got.Setup)
	metrics, err := svc.QueryMetricsOf(context.Background(), w, r)
	if err != nil || len(metrics.Queries) == 0 {
		t.Fatalf("query metrics: %v", err)
	}
	q, err := svc.QueryDetailOf(context.Background(), w, r, metrics.Queries[0].QueryID)
	if err != nil {
		t.Fatalf("db query: %v", err)
	}
	for _, m := range q.Metrics {
		t.Logf("query %s metric %s: %d points", q.QueryID, m.Name, len(m.Points))
	}
	// APM to DBM: a statement as a tracer would send it, with values.
	for _, stmt := range []string{"UPDATE pgbench_branches SET bbalance = bbalance + -2341 WHERE bid = 4;", "select * from orders where total > 990 order by created desc limit 50"} {
		m := matchQueries(metrics.Queries, stmt, "", "")
		for _, q := range m.Queries {
			t.Logf("match %q exact=%v -> %s %q", stmt, m.Exact, q.QueryID, q.Text)
		}
	}
	for _, row := range metrics.Queries[:min(15, len(metrics.Queries))] {
		q, err := svc.QueryDetailOf(context.Background(), w, r, row.QueryID)
		if err != nil {
			t.Fatalf("db query %s: %v", row.QueryID, err)
		}
		for _, p := range q.Plans {
			t.Logf("query %s plan %s: %d times, cost %v, %s .. %s", row.QueryID, p.Signature, p.Count, deref(p.Cost), p.FirstSeen.Format("15:04"), p.LastSeen.Format("15:04"))
		}
		if len(q.Plans) > 1 {
			dump(t, "db-query-plans.json", q)
		}
	}
}
