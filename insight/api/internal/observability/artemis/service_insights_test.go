package artemis

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"
)

func fp(v float64) *float64 { return &v }

func findingKinds(fs []Finding) map[string]Finding {
	out := map[string]Finding{}
	for _, f := range fs {
		out[f.Kind+"|"+f.Target.Name+f.Target.ID] = f
	}
	return out
}

func TestEndpointFindings(t *testing.T) {
	rows := []EndpointRow{
		{Name: "GET /slower", RPS: fp(2), P95Ms: fp(900), PrevP95Ms: fp(400)},                   // 2.25x, +500 ms: warning
		{Name: "GET /much-slower", RPS: fp(2), P95Ms: fp(3500), PrevP95Ms: fp(1000)},            // 3.5x and over 1 s: critical
		{Name: "GET /small-step", RPS: fp(2), P95Ms: fp(60), PrevP95Ms: fp(20)},                 // +40 ms only: ignored
		{Name: "GET /quiet", RPS: fp(0.01), P95Ms: fp(9000), PrevP95Ms: fp(100)},                // too few requests
		{Name: "POST /Poll", RPS: fp(5), P95Ms: fp(9000), PrevP95Ms: fp(100), LongPoll: true},   // long poll: not latency
		{Name: "GET /.env", RPS: fp(5), P95Ms: fp(9000), PrevP95Ms: fp(100), Probe: true},       // probe
		{Name: "GET /failing", RPS: fp(1), ErrorPct: fp(12), PrevErrorPct: fp(1)},               // critical
		{Name: "GET /steady-failing", RPS: fp(1), ErrorPct: fp(8), PrevErrorPct: fp(7.5)},       // warning: no rise
		{Name: "GET /flaky", RPS: fp(1), ErrorPct: fp(1.5), PrevErrorPct: fp(0)},                // warning
		{Name: "GET /fine", RPS: fp(1), ErrorPct: fp(0.4), PrevErrorPct: fp(0)},                 // under 1 %
		{Name: "POST /Poll", RPS: fp(5), ErrorPct: fp(50), PrevErrorPct: fp(0), LongPoll: true}, // a long poll's errors still count
	}
	got := findingKinds(endpointFindings(rows))
	want := map[string]string{
		"endpoint_slower|GET /slower": "warning", "endpoint_slower|GET /much-slower": "critical",
		"endpoint_failing|GET /failing": "critical", "endpoint_failing|GET /steady-failing": "warning", "endpoint_failing|GET /flaky": "warning",
		"endpoint_failing|POST /Poll": "critical",
	}
	for k, sev := range want {
		if got[k].Severity != sev {
			t.Errorf("%s = %q, want %q", k, got[k].Severity, sev)
		}
	}
	if len(got) != len(want) {
		t.Errorf("findings = %d, want %d: %v", len(got), len(want), got)
	}
	if f := got["endpoint_slower|GET /slower"]; !strings.Contains(f.Evidence, "900 ms") || !strings.Contains(f.Evidence, "was 400 ms") {
		t.Errorf("evidence = %q", f.Evidence)
	}
}

func TestStepFinding(t *testing.T) {
	if f := stepFinding("orders", stepData{errors: 30, requests: 1000, prevErrors: 2, prevRequests: 1000}); len(f) != 1 || f[0].Severity != "warning" {
		t.Errorf("3 %% vs 0.2 %% = %+v", f)
	}
	if f := stepFinding("orders", stepData{errors: 200, requests: 1000, prevErrors: 2, prevRequests: 1000}); len(f) != 1 || f[0].Severity != "critical" {
		t.Errorf("20 %% = %+v", f)
	}
	for name, d := range map[string]stepData{
		"steady":      {errors: 30, requests: 1000, prevErrors: 28, prevRequests: 1000},
		"low":         {errors: 5, requests: 1000, prevErrors: 0, prevRequests: 1000},
		"few":         {errors: 10, requests: 20, prevRequests: 20},
		"no requests": {},
	} {
		if f := stepFinding("orders", d); len(f) != 0 {
			t.Errorf("%s: %+v", name, f)
		}
	}
	if f := stepFinding("orders", stepData{errors: 20, requests: 500}); len(f) != 1 {
		t.Errorf("no traffic before counts as 0 %%: %+v", f)
	}
}

func TestIssueFindings(t *testing.T) {
	end := time.Date(2026, 11, 10, 12, 0, 0, 0, time.UTC)
	start := end.Add(-time.Hour)
	issue := func(id, svc string, count int, first, last time.Time) Issue {
		return Issue{ID: id, Service: svc, Operation: "GET /x", HTTPStatus: "500", Count: count, FirstSeen: first, LastSeen: last}
	}
	issues := []Issue{
		issue("new", "orders", 5, start.Add(30*time.Minute), end.Add(-time.Minute)),
		issue("old", "orders", 50, start.Add(time.Minute), end),
		issue("stopped", "orders", 9, start.Add(20*time.Minute), start.Add(25*time.Minute)),
		issue("other", "billing", 9, start.Add(20*time.Minute), end),
		issue("once", "orders", 1, start.Add(20*time.Minute), end),
		issue("big", "orders", 150, start.Add(40*time.Minute), end),
	}
	got := issueFindings("orders", false, issues, map[string]bool{"old": true}, true, start, end)
	if len(got) != 2 {
		t.Fatalf("findings = %+v", got)
	}
	by := findingKinds(got)
	if by["new_error|GET /xnew"].Severity != "warning" || by["new_error|GET /xbig"].Severity != "critical" || by["new_error|GET /xnew"].StartedAt == nil {
		t.Errorf("findings = %+v", got)
	}
	// Without the range before, an issue seen from the start is not new.
	got = issueFindings("orders", false, issues, nil, false, start, end)
	if len(got) != 2 || findingKinds(got)["new_error|GET /xold"].ID != "" {
		t.Errorf("heuristic = %+v", got)
	}
	// A CronJob group owns its runs' issues.
	runs := []Issue{issue("run", "report-29897220", 4, start.Add(30*time.Minute), end)}
	if got := issueFindings("report", true, runs, nil, true, start, end); len(got) != 1 {
		t.Errorf("group = %+v", got)
	}
	if got := issueFindings("report", false, runs, nil, true, start, end); len(got) != 0 {
		t.Errorf("not a group = %+v", got)
	}
}

func TestDependencyFindings(t *testing.T) {
	flat := func(v float64) []Point { return []Point{{T: 1, V: v}, {T: 2, V: v}, {T: 3, V: v}, {T: 4, V: v}} }
	rows := []DependencyRow{
		{ID: "pg", Service: "PostgreSQL · cms", Kind: "database", RPS: fp(30), ErrorPct: fp(2), P95Ms: fp(1800), P95Trend: flat(300)},
		{ID: "api", Service: "payments", Kind: "service", RPS: fp(3), ErrorPct: fp(25), ErrTrend: flat(1)},
		{ID: "steady", Service: "legacy", Kind: "service", RPS: fp(3), ErrorPct: fp(25), ErrTrend: flat(25)},
		{ID: "notrend", Service: "mail", Kind: "external", RPS: fp(1), ErrorPct: fp(6)},
		{ID: "quiet", Service: "quiet", Kind: "service", RPS: fp(0.001), ErrorPct: fp(90)},
		{ID: "kube", Service: "Kubernetes API", Kind: "kubernetes", RPS: fp(5), ErrorPct: fp(90)},
	}
	by := findingKinds(dependencyFindings(rows))
	if len(by) != 3 {
		t.Fatalf("findings = %v", by)
	}
	if by["dependency_slow|PostgreSQL · cmspg"].Severity != "warning" || by["dependency_failing|paymentsapi"].Severity != "critical" ||
		by["dependency_failing|mailnotrend"].Severity != "warning" {
		t.Errorf("findings = %v", by)
	}
}

func TestSLOAndPodFindings(t *testing.T) {
	if f := sloFinding("orders", &SLORow{Status: "burning", Burn1h: fp(16), AvailabilityBudget: fp(0.4)}); len(f) != 1 || f[0].Severity != "critical" ||
		!strings.Contains(f[0].Evidence, "burn 16x") || !strings.Contains(f[0].Evidence, "40 %") {
		t.Errorf("burning = %+v", f)
	}
	if f := sloFinding("orders", &SLORow{Status: "breached"}); len(f) != 1 || f[0].Severity != "critical" {
		t.Errorf("breached = %+v", f)
	}
	if f := sloFinding("orders", &SLORow{Status: "warning"}); len(f) != 1 || f[0].Severity != "info" {
		t.Errorf("warning = %+v", f)
	}
	if sloFinding("orders", &SLORow{Status: "ok"}) != nil || sloFinding("orders", nil) != nil {
		t.Error("ok or missing objective has no finding")
	}
	by := findingKinds(podFindings([]podSignal{{"app", "a-1", 1, 0}, {"app", "a-2", 5, 0}, {"app", "a-3", 0, 2}, {"app", "a-4", 0, 0}}))
	if len(by) != 3 || by["pod_restarts|a-1"].Severity != "info" || by["pod_restarts|a-2"].Severity != "warning" || by["pod_oom|a-3"].Severity != "warning" {
		t.Errorf("pods = %v", by)
	}
}

func TestVersionFindings(t *testing.T) {
	end := time.Date(2026, 11, 10, 12, 0, 0, 0, time.UTC)
	versions := []VersionRow{
		{Service: "orders", Version: "1.4.0", FirstSeen: end.Add(-20 * time.Minute), Deployed: true},
		{Service: "orders", Version: "1.3.0", FirstSeen: end.Add(-5 * time.Hour), Deployed: true},
		{Service: "billing", Version: "9", FirstSeen: end.Add(-10 * time.Minute), Deployed: true},
	}
	warn := []Finding{{Severity: "warning", Kind: "endpoint_failing"}}
	if f := versionFindings("orders", versions, warn, end); len(f) != 1 || f[0].Target.Name != "1.4.0" || f[0].Severity != "info" {
		t.Errorf("suspect = %+v", f)
	}
	started := end.Add(-3 * time.Hour)
	if f := versionFindings("orders", versions, []Finding{{Severity: "warning", StartedAt: &started}}, end); len(f) != 0 {
		t.Errorf("finding started before the version existed = %+v", f)
	}
	late := end.Add(-10 * time.Minute)
	if f := versionFindings("orders", versions, []Finding{{Severity: "warning", StartedAt: &late}}, end); len(f) != 1 {
		t.Errorf("finding after the version = %+v", f)
	}
	if f := versionFindings("orders", versions, []Finding{{Severity: "info"}}, end); len(f) != 0 {
		t.Errorf("info alone = %+v", f)
	}
}

func TestRankFindingsOrdersAndCaps(t *testing.T) {
	all := []Finding{{ID: "b", Severity: "info", Kind: "k1"}, {ID: "a", Severity: "critical", Kind: "k2", score: 1}, {ID: "c", Severity: "warning", Kind: "k3", score: 5},
		{ID: "d", Severity: "warning", Kind: "k3", score: 9}, {ID: "e", Severity: "warning", Kind: "k3", score: 1}, {ID: "f", Severity: "warning", Kind: "k3", score: 0}}
	got := rankFindings(all)
	ids := []string{}
	for _, f := range got {
		ids = append(ids, f.ID)
	}
	if strings.Join(ids, "") != "adceb" {
		t.Errorf("order = %v", ids)
	}
}

func TestStatusAndApdexHelpers(t *testing.T) {
	series := []Series{
		{Labels: map[string]string{statusCodeKey: "200", statusCodeOldKey: "nil"}, Points: []Point{{T: 1, V: 3}, {T: 2, V: 3}}},
		{Labels: map[string]string{statusCodeKey: "201", statusCodeOldKey: "nil"}, Points: []Point{{T: 1, V: 1}, {T: 2, V: 1}}},
		{Labels: map[string]string{statusCodeKey: "nil", statusCodeOldKey: "404"}, Points: []Point{{T: 1, V: 0.5}}},
		{Labels: map[string]string{statusCodeKey: "nil", statusCodeOldKey: "nil"}, Points: []Point{{T: 1, V: 9}}},
	}
	lines := statusSeries(series)
	if len(lines) != 2 || lines[0].Name != "2xx" || lines[0].Points[0].V != 4 || lines[1].Name != "4xx" {
		t.Errorf("series = %+v", lines)
	}
	top := topStatusEndpoints([]Series{
		{Labels: map[string]string{"name": "GET /a", statusCodeKey: "404"}, Points: []Point{{T: 1, V: 2}, {T: 2, V: 2}}},
		{Labels: map[string]string{"name": "GET /b", statusCodeKey: "500"}, Points: []Point{{T: 1, V: 0.5}}},
		{Labels: map[string]string{"name": "GET /.env", statusCodeKey: "404"}, Points: []Point{{T: 1, V: 9}}},
		{Labels: map[string]string{"name": "GET /c", statusCodeKey: "200"}, Points: []Point{{T: 1, V: 9}}},
	}, 100*time.Second, nil)
	if len(top) != 2 || top[0].Endpoint != "GET /b" || top[1].Endpoint != "GET /a" || top[1].Requests != 200 {
		t.Errorf("top = %+v", top)
	}
	if s, ok := apdexScore(80, 90, 100); !ok || s != 0.85 {
		t.Errorf("apdex = %v %v", s, ok)
	}
	if _, ok := apdexScore(0, 0, 0); ok {
		t.Error("no requests has no score")
	}
}

// insightsLT answers TraceQL metrics by what the query groups by and finds a
// sample trace for a search.
type insightsLT struct {
	fakeLogsTraces
	classes, top []Series
	found        []TraceSummary
	failTop      bool
	searches     []string
}

func (f *insightsLT) TempoMetrics(_ context.Context, q string, start, end time.Time, _ time.Duration) ([]Series, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if isCoverageProbe(q) {
		return f.probe, nil
	}
	f.traceQL = append(f.traceQL, q)
	f.spans = append(f.spans, end.Sub(start))
	switch {
	case strings.Contains(q, "status_code >= 400"):
		if f.failTop {
			return nil, errors.New("down")
		}
		return f.top, nil
	case strings.Contains(q, "rate() by (span.http.response.status_code"):
		return f.classes, nil
	}
	return nil, nil
}

func (f *insightsLT) TempoSearch(_ context.Context, q string, _, _ time.Time, _ int) ([]TraceSummary, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.searches = append(f.searches, q)
	return f.found, nil
}

func insightsQuerier() *fakeQuerier {
	return &fakeQuerier{instant: []rule{
		{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{svcSample("orders", 1)}},
		{contains: `span_name) (rate(`, samples: nil},
		{contains: "increase(traces_span_metrics_calls_total", samples: []Sample{{Labels: map[string]string{}, Value: 200}}},
		{contains: "kube_pod_container_status_restarts_total", samples: []Sample{{Labels: map[string]string{"namespace": "app", "pod": "orders-1"}, Value: 4}}},
		{contains: `le="0.5"`, samples: []Sample{{Labels: map[string]string{}, Value: 80}}},
		{contains: `le="2.0"`, samples: []Sample{{Labels: map[string]string{}, Value: 90}}},
		{contains: "traces_span_metrics_duration_seconds_count", samples: []Sample{{Labels: map[string]string{}, Value: 100}}},
	}}
}

func TestServiceInsightsReadsEverythingAndSurvivesAFailure(t *testing.T) {
	lt := &insightsLT{fakeLogsTraces: fakeLogsTraces{fakeQuerier: *insightsQuerier()},
		classes: []Series{{Labels: map[string]string{statusCodeKey: "200", statusCodeOldKey: "nil"}, Points: []Point{{T: 1, V: 2}}}},
		top:     []Series{{Labels: map[string]string{"name": "GET /a", statusCodeKey: "404"}, Points: []Point{{T: 1, V: 1}}}},
		found:   []TraceSummary{{TraceID: "abc"}}}
	s := NewService(lt)
	r, _ := ParseRange("1h")
	got, err := s.ServiceInsightsOf(context.Background(), demo, "orders", r, ServiceFilter{}, nil)
	if err != nil {
		t.Fatal(err)
	}
	if got.Apdex == nil || got.Apdex.Score == nil || *got.Apdex.Score != 0.85 || got.Apdex.TMs != 500 || got.Apdex.Total != 100 || got.Apdex.Tolerating != 10 {
		t.Errorf("apdex = %+v", got.Apdex)
	}
	if got.StatusCodes == nil || len(got.StatusCodes.Series) != 1 || got.StatusCodes.Capped || len(got.TopStatusEndpoints) != 1 {
		t.Errorf("status = %+v %+v", got.StatusCodes, got.TopStatusEndpoints)
	}
	// Restarting pod with four restarts is a finding with the pod as target.
	found := false
	for _, f := range got.Findings {
		if f.Kind == "pod_restarts" && f.Target.Name == "orders-1" && f.Target.Namespace == "app" {
			found = true
		}
	}
	if !found {
		t.Errorf("findings = %+v", got.Findings)
	}
	for _, q := range append(append([]string{}, lt.traceQL...), lt.asked...) {
		if strings.Contains(q, "traces_span_metrics") || strings.Contains(q, "status_code") {
			if !strings.Contains(q, "shop-k3s") {
				t.Errorf("unscoped: %s", q)
			}
		}
	}
	// The status query leaves out long polls and probes on the server.
	for _, q := range lt.traceQL {
		// (The error-issue query groups by the status too; it is not the status query.)
		if strings.Contains(q, "http.response.status_code") && !strings.Contains(q, "statusMessage") && !strings.Contains(q, "name !~") {
			t.Errorf("no exclusions: %s", q)
		}
	}

	// A failing top-endpoints read keeps the classes; a failing source is listed.
	lt2 := &insightsLT{fakeLogsTraces: fakeLogsTraces{fakeQuerier: *insightsQuerier()}, failTop: true,
		classes: lt.classes}
	lt2.fakeQuerier.instant = append([]rule{{contains: "traces_errors_calls_total", samples: nil}}, lt2.fakeQuerier.instant...)
	got, err = NewService(lt2).ServiceInsightsOf(context.Background(), demo, "orders", r, ServiceFilter{}, nil)
	if err != nil || got.StatusCodes == nil || len(got.TopStatusEndpoints) != 0 {
		t.Fatalf("partial = %+v %v", got, err)
	}
}

func TestServiceInsightsCapsStatusAtTheTraceStoreLimit(t *testing.T) {
	lt := &insightsLT{fakeLogsTraces: fakeLogsTraces{fakeQuerier: *insightsQuerier()}}
	r, _ := ParseRange("15d")
	got, err := NewService(lt).ServiceInsightsOf(context.Background(), demo, "orders", r, ServiceFilter{}, nil)
	if err != nil {
		t.Fatal(err)
	}
	if got.StatusCodes == nil || !got.StatusCodes.Capped {
		t.Errorf("status = %+v", got.StatusCodes)
	}
	for _, span := range lt.spans {
		if span > tempoMetricsMax {
			t.Errorf("span %v", span)
		}
	}
}

func TestServiceInsightsErrors(t *testing.T) {
	r, _ := ParseRange("1h")
	s := NewService(&fakeQuerier{})
	if _, err := s.ServiceInsightsOf(context.Background(), demo, `x"y`, r, ServiceFilter{}, nil); !errors.Is(err, ErrUnknownService) {
		t.Errorf("invalid name = %v", err)
	}
	if _, err := s.ServiceInsightsOf(context.Background(), demo, "ghost", r, ServiceFilter{}, nil); !errors.Is(err, ErrUnknownService) {
		t.Errorf("unknown service = %v", err)
	}
	down := NewService(&fakeQuerier{err: errors.New("down")})
	if _, err := down.ServiceInsightsOf(context.Background(), demo, "orders", r, ServiceFilter{}, nil); err == nil || errors.Is(err, ErrUnknownService) {
		t.Errorf("nothing readable = %v", err)
	}
}

func TestServiceInsightsGroupsCronJobRuns(t *testing.T) {
	lt := &insightsLT{fakeLogsTraces: fakeLogsTraces{fakeQuerier: fakeQuerier{instant: []rule{
		{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{svcSample("report-29897220", 1), svcSample("report-29897221", 1)}},
	}}}}
	r, _ := ParseRange("1h")
	if _, err := NewService(lt).ServiceInsightsOf(context.Background(), demo, "report", r, ServiceFilter{}, nil); err != nil {
		t.Fatal(err)
	}
	var sawProm, sawTrace bool
	for _, q := range lt.asked {
		sawProm = sawProm || strings.Contains(q, jobRunPattern("report")) && strings.Contains(q, "traces_span_metrics")
	}
	for _, q := range lt.traceQL {
		sawTrace = sawTrace || strings.Contains(q, "resource.service.name =~")
	}
	if !sawProm || !sawTrace {
		t.Errorf("group matchers: prom=%v trace=%v", sawProm, sawTrace)
	}
}

func TestSampleTracesAreBestEffort(t *testing.T) {
	lt := &insightsLT{found: []TraceSummary{{TraceID: "t1"}}}
	s := NewService(lt)
	r, _ := ParseRange("1h")
	findings := []Finding{
		{Kind: "endpoint_failing", Target: FindingTarget{Type: "endpoint", Name: "GET /a"}},
		{Kind: "endpoint_slower", Target: FindingTarget{Type: "endpoint", Name: "GET /b"}, slow: 812.3},
		{Kind: "pod_oom", Target: FindingTarget{Type: "pod", Name: "p"}},
	}
	s.attachSampleTraces(context.Background(), demo, "orders", false, r, findings)
	if findings[0].Trace == nil || findings[0].Trace.ID != "t1" || findings[1].Trace == nil || findings[2].Trace != nil {
		t.Fatalf("traces = %+v", findings)
	}
	joined := strings.Join(lt.searches, "\n")
	if !strings.Contains(joined, "status=error") || !strings.Contains(joined, "duration > 813ms") {
		t.Errorf("searches = %s", joined)
	}
}

func TestStatusCodesStartWhereTheStoreHasData(t *testing.T) {
	series := []Series{{Labels: map[string]string{}, Points: []Point{{T: 100, V: 0}, {T: 200, V: 0}, {T: 300, V: 2}, {T: 400, V: 0}}}}
	from, ok := coveredFrom(series)
	if !ok || from != 300 {
		t.Fatalf("coveredFrom = %d, %v; want 300, true", from, ok)
	}
	trimmed := trimBefore(series, from)
	if len(trimmed[0].Points) != 2 || trimmed[0].Points[0].T != 300 {
		t.Fatalf("trimmed = %+v", trimmed[0].Points)
	}
	if _, ok := coveredFrom([]Series{{Points: []Point{{T: 100, V: 1}, {T: 200, V: 0}}}}); ok {
		t.Fatal("a series with data from the first step is fully covered")
	}
	if _, ok := coveredFrom([]Series{{Points: []Point{{T: 100, V: 0}}}}); ok {
		t.Fatal("no data at all is not a coverage start")
	}
}

func TestApdexCountsAFailedRequestAsFrustrated(t *testing.T) {
	sel := []string{serviceLabel("gw")}
	sat := apdexExpr(demo, sel, time.Hour, "", "0.5", false, nil)
	if !strings.Contains(sat, okSpans) || !strings.HasSuffix(sat, " or vector(0))") {
		t.Fatalf("satisfied must leave failed requests out and count 0 when none is left: %s", sat)
	}
	if all := apdexExpr(demo, sel, time.Hour, "", "", false, nil); strings.Contains(all, okSpans) {
		t.Fatalf("the total counts every request: %s", all)
	}
	if m := apdexShortfall(demo, Monitor{}); strings.Count(m, okSpans) != 2 {
		t.Fatalf("the Apdex monitor must follow the same rule: %s", m)
	}
}

// slowInsights holds the status code reads until let go.
type slowInsights struct {
	*insightsLT
	gate chan struct{}
}

func (q *slowInsights) TempoMetrics(ctx context.Context, query string, from, to time.Time, step time.Duration) ([]Series, error) {
	if strings.Contains(query, "rate() by ("+statusCodeKey) {
		select {
		case <-q.gate:
		case <-ctx.Done():
			return nil, ctx.Err()
		}
	}
	return q.insightsLT.TempoMetrics(ctx, query, from, to, step)
}

func TestServiceInsightsComeCheckByCheck(t *testing.T) {
	shortPartials(t)
	q := &slowInsights{insightsLT: &insightsLT{fakeLogsTraces: fakeLogsTraces{fakeQuerier: *insightsQuerier()}}, gate: make(chan struct{})}
	s := NewService(q)
	r, _ := ParseRange("1h")
	ask := func() (*ServiceInsights, bool) {
		ctx, note := WithStaleNote(WithPartial(context.Background()))
		got, err := s.ServiceInsightsOf(ctx, demo, "orders", r, ServiceFilter{}, nil)
		if err != nil {
			t.Fatal(err)
		}
		return got, note.Pending()
	}
	part, pending := ask()
	for i := 0; i < 100 && len(part.Pending) > 1; i++ {
		part, pending = ask()
	}
	if !pending || len(part.Pending) != 1 || part.Pending[0] != "status codes" || part.StatusCodes != nil || part.Apdex == nil || len(part.Findings) == 0 {
		t.Fatalf("part = %+v, pending %t", part, pending)
	}
	close(q.gate)
	whole, err := s.ServiceInsightsOf(context.Background(), demo, "orders", r, ServiceFilter{}, nil)
	if err != nil || len(whole.Pending) != 0 || whole.StatusCodes == nil || len(whole.Findings) < len(part.Findings) {
		t.Fatalf("whole = %+v, %v", whole, err)
	}
}

// slowSearches holds every trace search until gate is closed.
type slowSearches struct {
	*insightsLT
	gate chan struct{}
}

func (q *slowSearches) TempoSearch(ctx context.Context, traceQL string, start, end time.Time, limit int) ([]TraceSummary, error) {
	select {
	case <-q.gate:
	case <-ctx.Done():
		return nil, ctx.Err()
	}
	return q.insightsLT.TempoSearch(ctx, traceQL, start, end, limit)
}

// One operation fails, so there is a finding with a request behind it.
func (q *slowSearches) TempoMetrics(ctx context.Context, query string, from, to time.Time, step time.Duration) ([]Series, error) {
	if strings.Contains(query, "count_over_time() by ("+issueService) {
		return []Series{{Labels: map[string]string{issueService: "orders", issueOperation: "GET /a", issueMessage: "boom"},
			Points: []Point{{T: to.Add(-10 * time.Minute).Unix(), V: 40}}}}, nil
	}
	return q.insightsLT.TempoMetrics(ctx, query, from, to, step)
}

func TestServiceInsightsDoNotWaitForTheRequestsBehindThem(t *testing.T) {
	shortPartials(t)
	q := &slowSearches{insightsLT: &insightsLT{fakeLogsTraces: fakeLogsTraces{fakeQuerier: *insightsQuerier()}, found: []TraceSummary{{TraceID: "t1"}}}, gate: make(chan struct{})}
	s := NewService(q)
	r, _ := ParseRange("1h")
	var part *ServiceInsights
	pending := false
	for i := 0; i < 100 && (part == nil || len(part.Pending) > 0); i++ {
		ctx, note := WithStaleNote(WithPartial(context.Background()))
		got, err := s.ServiceInsightsOf(ctx, demo, "orders", r, ServiceFilter{}, nil)
		if err != nil {
			t.Fatal(err)
		}
		part, pending = got, note.Pending()
	}
	traces := func(in *ServiceInsights) int {
		n := 0
		for _, f := range in.Findings {
			if f.Trace != nil && f.Trace.ID == "t1" {
				n++
			}
		}
		return n
	}
	if !pending || len(part.Pending) != 0 || len(part.Findings) == 0 || traces(part) != 0 {
		t.Fatalf("part = %+v, pending %t", part, pending)
	}
	close(q.gate)
	whole, err := s.ServiceInsightsOf(context.Background(), demo, "orders", r, ServiceFilter{}, nil)
	if err != nil || len(whole.Findings) != len(part.Findings) || traces(whole) == 0 || traces(part) != 0 {
		t.Fatalf("whole = %+v, %v", whole, err)
	}
}
