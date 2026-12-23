package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strconv"
	"strings"
	"testing"
	"time"
)

// fakeLogsTraces records the LogQL and TraceQL it was asked and answers from fixtures.
type fakeLogsTraces struct {
	fakeQuerier
	logQL   []string
	traceQL []string
	spans   []time.Duration
	streams []LogStream
	windows [][2]time.Time
	trace   *OTLPTrace
	metrics []Series
	// probe answers the coverage probe (coverage.go) and is not recorded.
	probe []Series
	// traces answers every trace search.
	traces []TraceSummary
	// labels answers every label-values read.
	labels []string
	// searchHook, if set, runs before a trace search answers (outside the lock).
	searchHook func()
	// matrixErr fails every log volume read; streamsErrOver fails a lines
	// read whose window is longer than it.
	matrixErr      error
	streamsErrOver time.Duration
}

func (f *fakeLogsTraces) TempoMetrics(_ context.Context, q string, start, end time.Time, _ time.Duration) ([]Series, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if isCoverageProbe(q) {
		return f.probe, nil
	}
	f.traceQL = append(f.traceQL, q)
	f.spans = append(f.spans, end.Sub(start))
	return f.metrics, nil
}

func (f *fakeLogsTraces) LokiStreams(_ context.Context, q string, start, end time.Time, _ int) ([]LogStream, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.logQL = append(f.logQL, q)
	f.windows = append(f.windows, [2]time.Time{start, end})
	if f.streamsErrOver > 0 && end.Sub(start) > f.streamsErrOver {
		return nil, errors.New("log store busy")
	}
	return f.streams, nil
}

func (f *fakeLogsTraces) LokiMatrix(_ context.Context, q string, _, _ time.Time, _ time.Duration) ([]Series, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.logQL = append(f.logQL, q)
	return nil, f.matrixErr
}

func (f *fakeLogsTraces) LokiVector(_ context.Context, q string, _ time.Time) ([]Sample, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.logQL = append(f.logQL, q)
	return nil, nil
}

func (f *fakeLogsTraces) LokiLabelValues(_ context.Context, _, q string, _, _ time.Time) ([]string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.logQL = append(f.logQL, q)
	return f.labels, nil
}

func (f *fakeLogsTraces) TempoSpans(context.Context, string, time.Time, time.Time, int) ([]SpanHit, error) {
	return nil, nil
}

func (f *fakeLogsTraces) TempoSearch(_ context.Context, q string, _, _ time.Time, _ int) ([]TraceSummary, error) {
	if f.searchHook != nil {
		f.searchHook()
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	f.traceQL = append(f.traceQL, q)
	return append([]TraceSummary(nil), f.traces...), nil
}

func (f *fakeLogsTraces) TempoTrace(context.Context, string, TraceTime) (*OTLPTrace, error) {
	if f.trace == nil {
		return nil, ErrNotFound
	}
	return f.trace, nil
}

func TestEveryLogQueryStartsWithTheWorkspace(t *testing.T) {
	f := &fakeLogsTraces{}
	s := NewService(f)
	r, _ := ParseRange("1h")
	ctx := context.Background()
	if _, err := s.Logs(ctx, demo, r, LogFilter{Service: "orders", Level: "error", Text: `x"} or {project="other`, TraceID: "abcdef0123456789"}); err != nil {
		t.Fatal(err)
	}
	if _, err := s.RUM(ctx, demo, r); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Traces(ctx, demo, r, TraceFilter{Service: "orders", ErrorsOnly: true, MinMs: 500}); err != nil {
		t.Fatal(err)
	}
	for _, q := range f.logQL {
		if !strings.Contains(q, `{cluster="shop-k3s", project="shop-platform"`) {
			t.Errorf("LogQL without the workspace: %s", q)
		}
	}
	quoted := false
	for _, q := range f.logQL {
		quoted = quoted || strings.Contains(q, `|= "x\"} or {project=\"other"`)
		if strings.Contains(q, `or {project="other"`) {
			t.Errorf("search text reached LogQL unquoted: %s", q)
		}
	}
	if !quoted {
		t.Error("the search text is missing from the logs query")
	}
	// An error search reads server and client errors apart (the second
	// without another tracer's agent ports), once per slice of the range
	// (slices run at once, so in any order); each is scoped and filtered.
	server, client := 0, 0
	for _, q := range f.traceQL {
		switch {
		case strings.Contains(q, "kind != client"):
			server++
		case strings.Contains(q, "span.server.port != 8126"):
			client++
		}
	}
	if server == 0 || server != client || server+client != len(f.traceQL) {
		t.Fatalf("server %d, client %d of %d: %v", server, client, len(f.traceQL), f.traceQL)
	}
	for _, q := range f.traceQL {
		if !strings.HasPrefix(q, `{ resource.k8s.cluster.name="shop-k3s" && resource.artemis.project="shop-platform"`) ||
			!strings.Contains(q, "status=error") || !strings.Contains(q, "duration>500ms") {
			t.Fatalf("TraceQL = %v", f.traceQL)
		}
	}
}

func TestLogFilterValidation(t *testing.T) {
	for _, bad := range []LogFilter{{Level: "fatal"}, {Service: `a"b`}, {Text: strings.Repeat("x", 201)}, {Text: "a\nb"}, {TraceID: "nothex!"}} {
		if bad.Validate() == nil {
			t.Errorf("%+v passed validation", bad)
		}
	}
	if (LogFilter{Service: "demo-orders", Level: "warn", Text: "timeout", TraceID: "690026b34062494fe48abff07cd4caed"}).Validate() != nil {
		t.Error("a valid filter was refused")
	}
}

func attr(key, value string) otlpAttribute {
	a := otlpAttribute{Key: key}
	a.Value.StringValue = &value
	return a
}

func traceFixture() *OTLPTrace {
	trace := &OTLPTrace{}
	add := func(cluster, project, service string, spans ...otlpSpan) {
		rs := struct {
			Resource struct {
				Attributes []otlpAttribute `json:"attributes"`
			} `json:"resource"`
			ScopeSpans []struct {
				Spans []otlpSpan `json:"spans"`
			} `json:"scopeSpans"`
		}{}
		rs.Resource.Attributes = []otlpAttribute{attr("k8s.cluster.name", cluster), attr("artemis.project", project), attr("service.name", service)}
		rs.ScopeSpans = append(rs.ScopeSpans, struct {
			Spans []otlpSpan `json:"spans"`
		}{Spans: spans})
		trace.Trace.ResourceSpans = append(trace.Trace.ResourceSpans, rs)
	}
	span := func(id, parent, name string, start, end int64, failed bool) otlpSpan {
		s := otlpSpan{SpanID: id, ParentSpanID: parent, Name: name, Kind: "SPAN_KIND_SERVER",
			StartTimeUnixNano: itoa(start), EndTimeUnixNano: itoa(end)}
		if failed {
			s.Status.Code = "STATUS_CODE_ERROR"
		}
		return s
	}
	add("shop-k3s", "shop-platform", "orders", span("a", "", "GET /orders", 1_000_000, 51_000_000, true), span("c", "a", "SELECT", 21_000_000, 31_000_000, false))
	add("shop-k3s", "shop-platform", "inventory", span("b", "a", "GET /inventory", 11_000_000, 41_000_000, false))
	add("shop-k3s", "someone-else", "billing", span("x", "b", "POST /bill", 12_000_000, 13_000_000, false))
	return trace
}

func itoa(v int64) string { return strconv.FormatInt(v, 10) }

func TestTraceDetailShowsOnlyTheWorkspacesSpans(t *testing.T) {
	f := &fakeLogsTraces{trace: traceFixture()}
	s := NewService(f)
	got, err := s.TraceDetail(context.Background(), demo, "690026b34062494fe48abff07cd4caed")
	if err != nil {
		t.Fatal(err)
	}
	if got.HiddenSpans != 1 || len(got.Spans) != 3 {
		t.Fatalf("spans %d hidden %d", len(got.Spans), got.HiddenSpans)
	}
	order := []string{}
	for _, sp := range got.Spans {
		order = append(order, sp.ID+":"+itoa(int64(sp.Depth)))
	}
	if strings.Join(order, " ") != "a:0 b:1 c:1" {
		t.Fatalf("waterfall order = %v", order)
	}
	if !got.Spans[0].Error || got.Spans[1].StartMs != 10 || got.DurationMs != 50 {
		t.Fatalf("root = %+v, b start %v, duration %v", got.Spans[0], got.Spans[1].StartMs, got.DurationMs)
	}
	other := Workspace{Cluster: "shop-k3s", Project: "nobody"}
	if _, err := NewService(&fakeLogsTraces{trace: traceFixture()}).TraceDetail(context.Background(), other, "690026b34062494fe48abff07cd4caed"); !errors.Is(err, ErrNotFound) {
		t.Fatalf("a workspace with no span in the trace got %v", err)
	}
	if _, err := s.TraceDetail(context.Background(), demo, "../../admin"); !errors.Is(err, ErrNotFound) {
		t.Fatalf("a malformed id got %v", err)
	}
}

func TestLogfmtValue(t *testing.T) {
	line := `level="info" queryid="-2439163490342110424" querytext="UPDATE stock SET x = \"y\" WHERE sku = $1" datname=inventory_db`
	if got := logfmtValue(line, "querytext"); got != `UPDATE stock SET x = "y" WHERE sku = $1` {
		t.Fatalf("querytext = %q", got)
	}
	if got := logfmtValue(line, "queryid"); got != "-2439163490342110424" {
		t.Fatalf("queryid = %q", got)
	}
	if got := logfmtValue(line, "datname"); got != "inventory_db" {
		t.Fatalf("datname = %q", got)
	}
	if got := logfmtValue(line, "id"); got != "" {
		t.Fatalf("a key that is only a suffix of another matched: %q", got)
	}
}

func TestPagesWithoutLokiSayUnavailable(t *testing.T) {
	r, _ := ParseRange("1h")
	if _, err := NewService(&fakeQuerier{}).Logs(context.Background(), demo, r, LogFilter{}); !errors.Is(err, ErrLogsUnavailable) {
		t.Fatalf("err = %v", err)
	}
}

// stuckLoki answers every log query only when its context ends.
type stuckLoki struct{ fakeLogsTraces }

func (f *stuckLoki) LokiStreams(ctx context.Context, _ string, _, _ time.Time, _ int) ([]LogStream, error) {
	<-ctx.Done()
	return nil, ctx.Err()
}

func TestASlowLokiDoesNotHoldTheWaterfall(t *testing.T) {
	saved := traceExtrasTimeout
	traceExtrasTimeout = 50 * time.Millisecond
	defer func() { traceExtrasTimeout = saved }()
	f := &stuckLoki{fakeLogsTraces{trace: traceFixture()}}
	s := NewService(f)
	began := time.Now()
	got, err := s.TraceDetail(context.Background(), demo, "690026b34062494fe48abff07cd4caed")
	if err != nil {
		t.Fatal(err)
	}
	if took := time.Since(began); took > time.Second || len(got.Spans) != 3 || len(got.Logs) != 0 {
		t.Fatalf("took %v, spans %d, logs %d", took, len(got.Spans), len(got.Logs))
	}
	// Kept only long enough for the page that asks again for the rest
	// (partial.go): the next open reads its logs again.
	s.WithClock(func() time.Time { return time.Now().Add(cacheTTL + time.Second) })
	if _, ok := s.cached("trace|" + demo.Key() + "|690026b34062494fe48abff07cd4caed"); ok {
		t.Fatal("a trace whose logs timed out stayed cached")
	}
}

// isCoverageProbe is true for the query coverage.go asks to learn where the
// trace store's metrics begin.
func isCoverageProbe(q string) bool { return q == "{ "+traceQLWorkspace(demo)+" } | rate()" }

func TestTraceSearchNamesTheMatchedSpansRouteAndStatus(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = w.Write([]byte(`{"traces":[{"traceID":"abc","rootServiceName":"web","rootTraceName":"GET","startTimeUnixNano":"1700000000000000000","durationMs":4,
			"spanSet":{"matched":1,"spans":[{"name":"GET","attributes":[{"key":"http.route","value":{"stringValue":"/[carCategory]/[productCode]"}},{"key":"http.response.status_code","value":{"intValue":"503"}}]}]}},
			{"traceID":"def","rootServiceName":"web","rootTraceName":"POST","startTimeUnixNano":"1700000000000000000","durationMs":6,"spanSet":{"matched":1}}]}`))
	}))
	defer server.Close()
	c := &Client{base: server.URL + "/prometheus", http: server.Client()}
	got, err := c.TempoSearch(context.Background(), "{}", time.Now().Add(-time.Hour), time.Now(), 5)
	if err != nil || len(got) != 2 {
		t.Fatalf("got %+v, %v", got, err)
	}
	if got[0].Route != "/[carCategory]/[productCode]" || got[0].Status != "503" || got[0].SpanName != "GET" {
		t.Fatalf("first = %+v", got[0])
	}
	if got[1].Route != "" || got[1].Status != "" || got[0].tracerCall {
		t.Fatalf("a trace without selected spans has no route: %+v", got[1])
	}
}

func TestErrorTracesLeaveOutAnotherTracersAgentCalls(t *testing.T) {
	at := time.Now().Add(-time.Minute)
	agent := TraceSummary{TraceID: "a", RootName: "POST", tracerCall: true, Start: at}
	real := TraceSummary{TraceID: "b", RootName: "GET", Route: "/checkout", Status: "503", Start: at}
	f := &fakeLogsTraces{traces: []TraceSummary{agent, real}}
	s := NewService(f)
	r, _ := ParseRange("1h")
	got, err := s.Traces(context.Background(), demo, r, TraceFilter{ErrorsOnly: true})
	if err != nil || len(got.Traces) != 1 || got.Traces[0].TraceID != "b" || got.TracerNoise != 1 {
		t.Fatalf("got %+v, %v", got, err)
	}
	if !strings.Contains(f.traceQL[0], "span.server.port") {
		t.Fatalf("the search must select the peer: %s", f.traceQL[0])
	}
}

func TestNoTraceFoundIsAnEmptyListNotNull(t *testing.T) {
	s := NewService(&fakeLogsTraces{})
	r, _ := ParseRange("1h")
	for _, errorsOnly := range []bool{false, true} {
		got, err := s.Traces(context.Background(), demo, r, TraceFilter{Service: "orders", ErrorsOnly: errorsOnly})
		if err != nil {
			t.Fatal(err)
		}
		body, _ := json.Marshal(got)
		if !strings.Contains(string(body), `"traces":[]`) {
			t.Fatalf("errorsOnly=%t: %s", errorsOnly, body)
		}
	}
}

func TestTraceSearchNamesTheFirstSpanWhenTheRootCameFromOutside(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = w.Write([]byte(`{"traces":[{"traceID":"abc","rootServiceName":"<root span not yet received>","startTimeUnixNano":"1700000000000000000","durationMs":324,
			"spanSet":{"matched":1,"spans":[{"name":"GET /api/promo","attributes":[{"key":"service.name","value":{"stringValue":"fe-promo"}}]}]}},
			{"traceID":"def","rootServiceName":"<root span not yet received>","startTimeUnixNano":"1700000000000000000","durationMs":6,"spanSet":{"matched":1}}]}`))
	}))
	defer server.Close()
	c := &Client{base: server.URL + "/prometheus", http: server.Client()}
	got, err := c.TempoSearch(context.Background(), "{}", time.Now().Add(-time.Hour), time.Now(), 5)
	if err != nil || len(got) != 2 {
		t.Fatalf("got %+v, %v", got, err)
	}
	if !got[0].RootMissing || got[0].RootService != "fe-promo" || got[0].RootName != "GET /api/promo" {
		t.Fatalf("first = %+v", got[0])
	}
	if !got[1].RootMissing || got[1].RootService != "" {
		t.Fatalf("without a matched span the placeholder must not show as a service: %+v", got[1])
	}
}

// A service that writes its trace id into a JSON line (chat app's
// Gateway) has no trace_id label; the trace still finds the line, once,
// and a line that only mentions the id for another trace is left out.
func TestTraceFindsLogsThatCarryTheIDInTheLine(t *testing.T) {
	const id = "690026b34062494fe48abff07cd4caed"
	at := time.Now()
	f := &fakeLogsTraces{trace: traceFixture(), streams: []LogStream{{
		Labels: map[string]string{"service_name": "chat-gateway", "pod": "gw-1", "detected_level": "info"},
		Lines: []LogEntry{
			{Time: at, Line: `{"level":"INFO","msg":"Gateway request completed","status":404,"trace_id":"` + id + `"}`},
			{Time: at.Add(time.Millisecond), Line: `{"msg":"retrying ` + id + `","trace_id":"0000000000000000000000000000beef"}`},
		},
	}}}
	got, err := NewService(f).TraceDetail(context.Background(), demo, id)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Logs) != 1 || got.Logs[0].TraceID != id {
		t.Fatalf("logs = %+v", got.Logs)
	}
	text := false
	for _, q := range f.logQL {
		text = text || strings.HasSuffix(q, ` |= "`+id+`"`)
	}
	if !text {
		t.Fatalf("no line search for the id in %q", f.logQL)
	}
}

func TestTraceIDInLine(t *testing.T) {
	for line, want := range map[string]string{
		`{"msg":"x","trace_id":"abc"}`:    "abc",
		`{"msg":"x","traceId":"def"}`:     "def",
		`level=info trace_id=123 msg="x"`: "123",
		`level=info msg="no id here"`:     "",
		`{"msg":"broken`:                  "",
	} {
		if got := traceIDInLine(line); got != want {
			t.Errorf("%q: got %q, want %q", line, got, want)
		}
	}
}

func TestTheDefaultLogListIsServedStaleWhileANewerReadRuns(t *testing.T) {
	f := &fakeLogsTraces{}
	s := NewService(f)
	now := time.Date(2026, 12, 10, 4, 0, 0, 0, time.UTC)
	s.now = func() time.Time { return now }
	r, _ := ParseRange("1h")
	streams := func() int {
		f.mu.Lock()
		defer f.mu.Unlock()
		return len(f.windows)
	}
	if _, err := s.Logs(context.Background(), demo, r, LogFilter{}); err != nil {
		t.Fatal(err)
	}
	first := streams()
	// Past the general 5 s cache but inside the range's freshness: no new read.
	now = now.Add(6 * time.Second)
	if _, err := s.Logs(context.Background(), demo, r, LogFilter{}); err != nil {
		t.Fatal(err)
	}
	if streams() != first {
		t.Fatal("a fresh default list was read again")
	}
	// A search keeps the short cache: read each time it is not cached.
	if _, err := s.Logs(context.Background(), demo, r, LogFilter{Level: "error"}); err != nil {
		t.Fatal(err)
	}
	if streams() != first+1 {
		t.Fatalf("a filtered list must be read: %d", streams())
	}
}

func TestLogStoreReadsAreNotKeptWarm(t *testing.T) {
	s := NewService(&fakeLogsTraces{})
	r, _ := ParseRange("1h")
	if _, err := s.Logs(context.Background(), demo, r, LogFilter{}); err != nil {
		t.Fatal(err)
	}
	if _, err := s.LogFacetsOf(context.Background(), demo, r, ""); err != nil {
		t.Fatal(err)
	}
	if _, err := s.MobileOf(context.Background(), demo, r, RumFilter{}); err != nil {
		t.Fatal(err)
	}
	if _, err := s.MobileFacetsOf(context.Background(), demo, r, RumFilter{}); err != nil {
		t.Fatal(err)
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	for key := range s.warm {
		if strings.HasPrefix(key, "logs|") || strings.HasPrefix(key, "log-facets|") || strings.HasPrefix(key, "mobile") {
			t.Fatalf("%s is re-read in the background; the log store's ingesters cannot take it", key)
		}
	}
}

func TestLogLinesStandWithoutTheVolumeChart(t *testing.T) {
	line := LogStream{Labels: map[string]string{"service_name": "api"}, Lines: []LogEntry{{Time: time.Date(2026, 12, 10, 4, 0, 0, 0, time.UTC), Line: "hello"}}}
	f := &fakeLogsTraces{streams: []LogStream{line}, matrixErr: errors.New("volume timed out")}
	s := NewService(f)
	r, _ := ParseRange("1h")
	out, err := s.Logs(context.Background(), demo, r, LogFilter{})
	if err != nil {
		t.Fatalf("a failed chart failed the lines: %v", err)
	}
	if len(out.Lines) != 1 || !out.VolumePartial {
		t.Fatalf("lines %d, partial %v: want the line and the chart marked partial", len(out.Lines), out.VolumePartial)
	}
}

func TestLogLinesFallBackToTheLastMinutesOnABusyStore(t *testing.T) {
	line := LogStream{Labels: map[string]string{"service_name": "api"}, Lines: []LogEntry{{Time: time.Date(2026, 12, 10, 4, 0, 0, 0, time.UTC), Line: "hello"}}}
	f := &fakeLogsTraces{streams: []LogStream{line}, streamsErrOver: logsFallbackWindow}
	s := NewService(f)
	r, _ := ParseRange("1h")
	out, err := s.Logs(context.Background(), demo, r, LogFilter{})
	if err != nil {
		t.Fatalf("the last minutes' lines were not read: %v", err)
	}
	if len(out.Lines) != 1 {
		t.Fatalf("lines %d, want 1", len(out.Lines))
	}
}

func TestUnfilteredLogFacetsComePendingThenCounted(t *testing.T) {
	s := NewService(&fakeLogsTraces{})
	r, _ := ParseRange("1h")
	first, err := s.LogFacetsOf(context.Background(), demo, r, "")
	if err != nil {
		t.Fatal(err)
	}
	if len(first.Pending) != len(logFacetKeys) || len(first.Facets) != 0 {
		t.Fatalf("a first read should answer at once with every facet pending: %+v", first)
	}
	deadline := time.Now().Add(2 * time.Second)
	for {
		next, err := s.LogFacetsOf(context.Background(), demo, r, "")
		if err != nil {
			t.Fatal(err)
		}
		if len(next.Pending) == 0 {
			if len(next.Facets) != len(logFacetKeys) {
				t.Fatalf("facets %d, want %d", len(next.Facets), len(logFacetKeys))
			}
			return
		}
		if time.Now().After(deadline) {
			t.Fatal("the counted facets never came")
		}
		time.Sleep(10 * time.Millisecond)
	}
}
