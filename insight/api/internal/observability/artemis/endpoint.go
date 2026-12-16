package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"sync"
	"time"
	"unicode"
	"unicode/utf8"
)

// Phase 9: one endpoint of a service (Datadog's resource page). Its RED
// series come from span metrics; where its time goes comes from the spans it
// starts: a TraceQL structural query ({endpoint} >> {client or producer
// span}) counts those calls and their duration per downstream.

// ValidEndpoint reports whether name may be used as an endpoint (span) name.
// Span names carry characters a label value may not, such as "<int:id>"; the
// name is always quoted, so only control characters and length are refused.
func ValidEndpoint(name string) bool {
	if name == "" || len(name) > 253 || !utf8.ValidString(name) {
		return false
	}
	for _, r := range name {
		if unicode.IsControl(r) {
			return false
		}
	}
	return true
}

// EndpointCall is one kind of call an endpoint makes, per request it serves.
type EndpointCall struct {
	Name   string `json:"name"`
	Kind   string `json:"kind"` // database, queue, service, http (a peer that sends no traces)
	System string `json:"system"`
	// CallsPerRequest is how many such calls one request makes on average.
	CallsPerRequest *float64 `json:"calls_per_request"`
	// MedianMs is the calls' median duration. (Tempo's avg_over_time drops
	// the span name from its grouping; the quantile keeps it.)
	MedianMs *float64 `json:"median_ms"`
	// TimePerRequestMs is calls per request times their median duration: the
	// share of a request's latency this call accounts for (calls made in
	// parallel count fully, so shares may add up past the request's time).
	TimePerRequestMs *float64 `json:"time_per_request_ms"`
}

// EndpointDetail is one endpoint's page.
type EndpointDetail struct {
	Workspace   Workspace      `json:"workspace"`
	Range       string         `json:"range"`
	GeneratedAt time.Time      `json:"generated_at"`
	Service     string         `json:"service"`
	Endpoint    string         `json:"endpoint"`
	RPS         *float64       `json:"rps"`
	ErrorPct    *float64       `json:"error_pct"`
	P50Ms       *float64       `json:"p50_ms"`
	P95Ms       *float64       `json:"p95_ms"`
	P99Ms       *float64       `json:"p99_ms"`
	Requests    []NamedSeries  `json:"requests"`
	Errors      []NamedSeries  `json:"error_pct_series"`
	Latency     []NamedSeries  `json:"latency"`
	Calls       []EndpointCall `json:"calls"`
	// CallsCapped is true when the breakdown covers only the newest 7 days.
	CallsCapped bool `json:"calls_capped"`
	// CoveredFrom is set when the trace store has data only from then on: the
	// calls breakdown is averaged over that part, not diluted by zeros.
	CoveredFrom *time.Time     `json:"covered_from,omitempty"`
	Traces      []TraceSummary `json:"traces"`
	ErrorTraces []TraceSummary `json:"error_traces"`
	// DisplayName is Endpoint for people when the agent could not read a path.
	DisplayName string `json:"display_name"`
	// LatencyBuckets is the distribution of durations over the range.
	LatencyBuckets []LatencyBucket `json:"latency_buckets"`
	// Compare is the range one day or week earlier (null unless asked).
	Compare *Compare `json:"compare"`
	// RecentFrom and RecentTo bound the last hour that SlowTraces,
	// FailingTraces and StatusCodes cover: sample requests and status codes
	// are read from stored traces, which are searched for a short window.
	RecentFrom    time.Time      `json:"recent_from"`
	RecentTo      time.Time      `json:"recent_to"`
	SlowTraces    []TraceSummary `json:"slow_traces"`
	FailingTraces []TraceSummary `json:"failing_traces"`
	// StatusCodes is null when the trace store could not answer.
	StatusCodes *EndpointStatus `json:"status_codes"`
}

// EndpointStatus is the HTTP status codes this endpoint answered in the last hour.
type EndpointStatus struct {
	Series      []NamedSeries        `json:"series"`
	Codes       []EndpointStatusCode `json:"codes"`
	CoveredFrom *time.Time           `json:"covered_from,omitempty"`
}

// EndpointStatusCode is one status code and how often it was answered.
type EndpointStatusCode struct {
	Code     string  `json:"code"`
	Class    string  `json:"class"`
	RPS      float64 `json:"rps"`
	Requests float64 `json:"requests"`
}

// recentWindow is how far back sample requests and status codes look.
const recentWindow = time.Hour

// endpointStatus sums the per-code series into classes and a table of codes.
func endpointStatus(rows []Series, span time.Duration, end time.Time) *EndpointStatus {
	if from, ok := coveredFrom(rows); ok {
		rows = trimBefore(rows, from)
		at := time.Unix(from, 0).UTC()
		if covered := end.Sub(at); covered > 0 && covered < span {
			span = covered
		}
		out := endpointStatusOf(rows, span)
		out.CoveredFrom = &at
		return out
	}
	return endpointStatusOf(rows, span)
}

func endpointStatusOf(rows []Series, span time.Duration) *EndpointStatus {
	byCode := map[string]float64{}
	for _, se := range rows {
		code := statusCodeOf(se.Labels)
		if statusClass(code) == "" {
			continue
		}
		byCode[code] += meanRate(se.Points)
	}
	out := &EndpointStatus{Series: statusSeries(rows), Codes: []EndpointStatusCode{}}
	for code, rate := range byCode {
		if rate <= 0 {
			continue
		}
		out.Codes = append(out.Codes, EndpointStatusCode{Code: code, Class: statusClass(code), RPS: rate, Requests: math.Round(rate * span.Seconds())})
	}
	sort.Slice(out.Codes, func(i, j int) bool {
		if out.Codes[i].RPS != out.Codes[j].RPS {
			return out.Codes[i].RPS > out.Codes[j].RPS
		}
		return out.Codes[i].Code < out.Codes[j].Code
	})
	if len(out.Codes) > 10 {
		out.Codes = out.Codes[:10]
	}
	if len(out.Codes) == 0 && len(out.Series) == 0 {
		return nil
	}
	return out
}

// slowest keeps the n longest requests.
func slowest(traces []TraceSummary, n int) []TraceSummary {
	sort.Slice(traces, func(i, j int) bool { return traces[i].DurationMs > traces[j].DurationMs })
	if len(traces) > n {
		traces = traces[:n]
	}
	return traces
}

func endpointSpans(w Workspace, service, endpoint string, group bool) string {
	return fmt.Sprintf("%s && %s && name=%s && (kind=server || kind=consumer)", traceQLWorkspace(w), traceServiceCond(service, group), quote(endpoint))
}

// callGroups are the attributes a downstream call is told apart by.
const callGroups = "name, span.db.system, span.messaging.system, span.server.address"

func callOf(labels map[string]string) (EndpointCall, string) {
	c := EndpointCall{Name: labels["name"], Kind: "http"}
	switch {
	case labels["span.db.system"] != "" && labels["span.db.system"] != "nil":
		c.Kind, c.System = "database", labels["span.db.system"]
	case labels["span.messaging.system"] != "" && labels["span.messaging.system"] != "nil":
		c.Kind, c.System = "queue", labels["span.messaging.system"]
	case labels["span.server.address"] != "" && labels["span.server.address"] != "nil":
		c.System = labels["span.server.address"]
	}
	return c, c.Kind + "\x00" + c.System + "\x00" + c.Name
}

// meanOf averages a series. With positive set it skips zeros: Tempo leaves
// the value out of an empty quantile bucket and it decodes as 0.
func meanOf(points []Point, positive bool) (float64, bool) {
	var sum float64
	n := 0
	for _, p := range points {
		if positive && p.V <= 0 {
			continue
		}
		sum += p.V
		n++
	}
	if n == 0 {
		return 0, false
	}
	return sum / float64(n), true
}

func (s *Service) EndpointOf(ctx context.Context, w Workspace, service, endpoint string, r Range) (*EndpointDetail, error) {
	return s.EndpointWith(ctx, w, service, endpoint, r, "")
}

// EndpointWith is the endpoint page, optionally drawn again one day or week earlier.
func (s *Service) EndpointWith(ctx context.Context, w Workspace, service, endpoint string, r Range, compare string) (*EndpointDetail, error) {
	if !ValidLabel(service) || !ValidEndpoint(endpoint) || !ValidCompare(compare) {
		return nil, ErrUnknownService
	}
	key := fmt.Sprintf("endpoint|%s|%s|%q|%s|%s", w.Key(), service, endpoint, r.Key, compare)
	if value, ok := s.cached(key); ok {
		return value.(*EndpointDetail), nil
	}
	group := s.isJobGroup(ctx, w, r, service)
	filter := []string{serviceLabelFor(service, group), "span_name=" + quote(endpoint)}
	current := 5 * time.Minute
	compared := make(chan *Compare, 1)
	go func() {
		compared <- s.compareFor(ctx, w, r, compare, compareSelectors{by: "span_name", requests: filter, errors: filter, latency: filter})
	}()
	b := s.newBatch(ctx, r)
	b.instant("buckets", fmt.Sprintf("sum by (le) (%s)", bucketIncrease(durationMetric+apmSelector(w, filter...), r.Duration)))
	b.instant("rps", requestRate(w, "span_name", current, filter...))
	b.instant("err", errorPercent(w, "span_name", current, filter...))
	b.rangeQuery("requests", requestRate(w, "span_name", r.Window, filter...))
	b.rangeQuery("errors", errorPercent(w, "span_name", r.Window, filter...))
	for _, q := range []struct {
		name string
		q    float64
	}{{"p50", 0.5}, {"p95", 0.95}, {"p99", 0.99}} {
		b.instant(q.name, latencyQuantile(w, q.q, "span_name", current, filter...))
		b.rangeQuery(q.name, latencyQuantile(w, q.q, "span_name", r.Window, filter...))
	}
	if err := b.wait(); err != nil {
		return nil, err
	}
	if len(b.samples["rps"]) == 0 && len(b.series["requests"]) == 0 {
		return nil, ErrUnknownService
	}
	first := func(name string, factor float64) *float64 {
		for _, sample := range b.samples[name] {
			return scaled(number(sample.Value), factor)
		}
		return nil
	}
	out := &EndpointDetail{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Service: service, Endpoint: endpoint,
		RPS: first("rps", 1), ErrorPct: first("err", 1), P50Ms: first("p50", 1000), P95Ms: first("p95", 1000), P99Ms: first("p99", 1000),
		Calls: []EndpointCall{}, Traces: []TraceSummary{}, ErrorTraces: []TraceSummary{}, SlowTraces: []TraceSummary{}, FailingTraces: []TraceSummary{},
		DisplayName: serverDisplayName(endpoint), LatencyBuckets: latencyBuckets(b.samples["buckets"]), Compare: <-compared}
	end0 := s.endOf(r)
	out.RecentFrom, out.RecentTo = end0.Add(-recentWindow).UTC(), end0.UTC()
	rename := func(lines []NamedSeries, name string) []NamedSeries {
		for i := range lines {
			lines[i].Name = name
		}
		return lines
	}
	out.Requests = rename(named(b.series["requests"], "", 1), "requests")
	out.Errors = rename(named(b.series["errors"], "", 1), "error %")
	out.Latency = []NamedSeries{}
	for _, q := range []string{"p50", "p95", "p99"} {
		out.Latency = append(out.Latency, rename(named(b.series[q], "", 1000), q)...)
	}
	if s.lt == nil {
		s.remember(key, out)
		return out, nil
	}

	end := s.endOf(r)
	span, step, capped := capSpan(r)
	out.CallsCapped = capped
	spans := "{ " + endpointSpans(w, service, endpoint, group) + " }"
	// Calls this service makes while serving the request, at any depth, but
	// not those the services it calls make in turn.
	children := " >> { (kind=client || kind=producer) && " + traceServiceCond(service, group) + " }"
	// An HTTP client span names only its method; the server span it starts
	// in a traced peer names the service and endpoint that answered.
	peers := " >> { kind=client && " + traceServiceCond(service, group) + " } > { kind=server }"
	var served, calls, durations, peerCalls, peerDurations []Series
	var traces, failing []TraceSummary
	// Sample requests and status codes are best effort: the page is complete
	// without them, and the trace store answers metrics for recent data only.
	slow := "{ " + endpointSpans(w, service, endpoint, group) + slowCondition(out.P50Ms) + " }"
	var recentSlow, recentFailing []TraceSummary
	var statusRows []Series
	recentFrom := end.Add(-recentWindow)
	var recent sync.WaitGroup
	recent.Add(3)
	go func() {
		defer recent.Done()
		ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
		defer cancel()
		if found, err := s.lt.TempoSearch(ctx, slow, recentFrom, end, 50); err == nil {
			recentSlow = found
		}
	}()
	go func() {
		defer recent.Done()
		ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
		defer cancel()
		q := "{ " + endpointSpans(w, service, endpoint, group) + " && (status=error || " + statusCodeKey + " >= 500) }"
		if found, err := s.lt.TempoSearch(ctx, q, recentFrom, end, 20); err == nil {
			recentFailing = found
		}
	}()
	go func() {
		defer recent.Done()
		ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
		defer cancel()
		q := "{ " + endpointSpans(w, service, endpoint, group) + " } | rate() by (" + statusCodeKey + ", " + statusCodeOldKey + ")"
		if rows, err := s.lt.TempoMetrics(ctx, q, recentFrom, end, stepFor(recentWindow)); err == nil {
			statusRows = rows
		}
	}()
	err := parallel(
		func() (err error) {
			served, err = s.lt.TempoMetrics(ctx, spans+" | rate()", end.Add(-span), end, step)
			return
		},
		func() (err error) {
			calls, err = s.lt.TempoMetrics(ctx, spans+children+" | rate() by ("+callGroups+")", end.Add(-span), end, step)
			return
		},
		func() (err error) {
			durations, err = s.lt.TempoMetrics(ctx, spans+children+" | quantile_over_time(duration, .5) by ("+callGroups+")", end.Add(-span), end, step)
			return
		},
		func() (err error) {
			peerCalls, err = s.lt.TempoMetrics(ctx, spans+peers+" | rate() by (resource.service.name, name)", end.Add(-span), end, step)
			return
		},
		func() (err error) {
			peerDurations, err = s.lt.TempoMetrics(ctx, spans+peers+" | quantile_over_time(duration, .5) by (resource.service.name, name)", end.Add(-span), end, step)
			return
		},
		func() (err error) {
			traces, err = s.lt.TempoSearch(ctx, spans, end.Add(-r.Duration), end, 20)
			return
		},
		func() (err error) {
			failing, err = s.lt.TempoSearch(ctx, "{ "+endpointSpans(w, service, endpoint, group)+" && status=error }", end.Add(-r.Duration), end, 20)
			return
		},
	)
	recent.Wait()
	if err == nil {
		if out.CoveredFrom = coverageNote(s.tempoCoverage(ctx, w, end.Add(-span), end), end.Add(-span), step); out.CoveredFrom != nil {
			at := out.CoveredFrom.Unix()
			served, calls, durations = trimBefore(served, at), trimBefore(calls, at), trimBefore(durations, at)
			peerCalls, peerDurations = trimBefore(peerCalls, at), trimBefore(peerDurations, at)
		}
	}
	if err != nil {
		return nil, err
	}
	sort.Slice(recentFailing, func(i, j int) bool { return recentFailing[i].Start.After(recentFailing[j].Start) })
	out.SlowTraces, out.FailingTraces = append(out.SlowTraces, slowest(recentSlow, 10)...), append(out.FailingTraces, recentFailing...)
	out.StatusCodes = endpointStatus(statusRows, recentWindow, end)
	var servedRate float64
	for _, series := range served {
		if mean, ok := meanOf(series.Points, false); ok {
			servedRate += mean
		}
	}
	median := map[string]float64{}
	for _, series := range durations {
		if mean, ok := meanOf(series.Points, true); ok {
			_, k := callOf(series.Labels)
			median[k] = mean * 1000
		}
	}
	peerOf := func(labels map[string]string) (EndpointCall, string) {
		c := EndpointCall{Name: labels["name"], Kind: "service", System: labels["resource.service.name"]}
		return c, c.Kind + "\x00" + c.System + "\x00" + c.Name
	}
	for _, series := range peerDurations {
		if mean, ok := meanOf(series.Points, true); ok {
			_, k := peerOf(series.Labels)
			median[k] = mean * 1000
		}
	}
	type rated struct {
		labels map[string]string
		peer   bool
		points []Point
	}
	all := []rated{}
	for _, series := range peerCalls {
		all = append(all, rated{series.Labels, true, series.Points})
	}
	for _, series := range calls {
		// HTTP calls to traced peers are listed by the peer instead.
		if call, _ := callOf(series.Labels); call.Kind == "http" && len(peerCalls) > 0 {
			continue
		}
		all = append(all, rated{series.Labels, false, series.Points})
	}
	for _, series := range all {
		mean, ok := meanOf(series.points, false)
		if !ok || mean <= 0 {
			continue
		}
		call, k := callOf(series.labels)
		if series.peer {
			call, k = peerOf(series.labels)
		}
		if servedRate > 0 {
			call.CallsPerRequest = number(mean / servedRate)
		}
		if ms, ok := median[k]; ok {
			call.MedianMs = number(ms)
			if call.CallsPerRequest != nil {
				call.TimePerRequestMs = number(*call.CallsPerRequest * ms)
			}
		}
		out.Calls = append(out.Calls, call)
	}
	sort.Slice(out.Calls, func(i, j int) bool {
		a, b := out.Calls[i].TimePerRequestMs, out.Calls[j].TimePerRequestMs
		if a == nil || b == nil {
			return b == nil && a != nil
		}
		return *a > *b
	})
	sort.Slice(traces, func(i, j int) bool { return traces[i].Start.After(traces[j].Start) })
	sort.Slice(failing, func(i, j int) bool { return failing[i].Start.After(failing[j].Start) })
	out.Traces, out.ErrorTraces = append(out.Traces, traces...), append(out.ErrorTraces, failing...)
	s.remember(key, out)
	return out, nil
}

// slowCondition keeps the requests slower than the endpoint's median, so a
// search that returns its newest few dozen still holds the slow ones.
func slowCondition(p50Ms *float64) string {
	if p50Ms == nil || *p50Ms < 1 {
		return ""
	}
	return fmt.Sprintf(" && duration > %dms", int64(*p50Ms))
}
