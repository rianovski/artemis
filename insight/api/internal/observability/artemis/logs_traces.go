package artemis

import (
	"context"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"net/http"
	"net/url"
	"regexp"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Phase 3: logs (Loki), traces (Tempo), RUM (Faro events in Loki) and the
// statement text the database agent logs. Every Loki selector starts with the
// workspace's cluster and project labels and every TraceQL query with its
// resource attributes; a trace is shown only by its spans from the workspace.

// LogsTraces is what Service needs from Loki and Tempo; Client is the real one.
type LogsTraces interface {
	TempoSpans(ctx context.Context, traceQL string, start, end time.Time, limit int) ([]SpanHit, error)
	LokiStreams(ctx context.Context, query string, start, end time.Time, limit int) ([]LogStream, error)
	LokiMatrix(ctx context.Context, query string, start, end time.Time, step time.Duration) ([]Series, error)
	LokiVector(ctx context.Context, query string, at time.Time) ([]Sample, error)
	LokiLabelValues(ctx context.Context, name, selector string, start, end time.Time) ([]string, error)
	TempoSearch(ctx context.Context, traceQL string, start, end time.Time, limit int) ([]TraceSummary, error)
	TempoTrace(ctx context.Context, traceID string, when TraceTime) (*OTLPTrace, error)
	TempoMetrics(ctx context.Context, traceQL string, start, end time.Time, step time.Duration) ([]Series, error)
}

// ErrNotFound is a trace that does not exist or has no span in the workspace.
var ErrNotFound = errors.New("artemis: not found")

// ErrLogsUnavailable means the service was built without a Loki/Tempo reader.
var ErrLogsUnavailable = errors.New("artemis: logs and traces are not configured")

// LogStream is one Loki stream with its lines, newest first.
type LogStream struct {
	Labels map[string]string
	Lines  []LogEntry
}

// LogEntry is one line of a stream.
type LogEntry struct {
	Time time.Time
	Line string
}

// --- Client: Loki and Tempo over the same mTLS route ---

func (c *Client) LokiStreams(ctx context.Context, query string, start, end time.Time, limit int) ([]LogStream, error) {
	start = eventStart(start, end)
	form := url.Values{"query": {query}, "start": {strconv.FormatInt(start.UnixNano(), 10)}, "end": {strconv.FormatInt(end.UnixNano(), 10)},
		"limit": {strconv.Itoa(limit)}, "direction": {"backward"}}
	decoded, err := c.postTo(ctx, c.sibling("loki")+"/loki/api/v1/query_range", form)
	if err != nil {
		return nil, err
	}
	if decoded.Data.ResultType != "streams" {
		return nil, fmt.Errorf("%w: unexpected result type %q", ErrUnavailable, decoded.Data.ResultType)
	}
	streams := make([]LogStream, 0, len(decoded.Data.Result))
	for _, raw := range decoded.Data.Result {
		var item struct {
			Stream map[string]string `json:"stream"`
			Values [][2]string       `json:"values"`
		}
		if err := json.Unmarshal(raw, &item); err != nil {
			return nil, fmt.Errorf("%w: stream: %v", ErrUnavailable, err)
		}
		stream := LogStream{Labels: item.Stream, Lines: make([]LogEntry, 0, len(item.Values))}
		for _, v := range item.Values {
			ns, err := strconv.ParseInt(v[0], 10, 64)
			if err != nil {
				continue
			}
			stream.Lines = append(stream.Lines, LogEntry{Time: time.Unix(0, ns).UTC(), Line: v[1]})
		}
		streams = append(streams, stream)
	}
	return streams, nil
}

func (c *Client) LokiMatrix(ctx context.Context, query string, start, end time.Time, step time.Duration) ([]Series, error) {
	start = eventStart(start, end)
	asked := end
	// Loki evaluates at step multiples up to end, so with a long step the bucket
	// still filling (7 days at 1 h: up to the last hour, often all the data) was
	// never asked for. Ask up to the next step boundary; that point covers now.
	if step >= partialBucketStep && end.Truncate(step) != end {
		end = end.Truncate(step).Add(step)
	}
	query = capSelectors(query, eventRetention)
	form := url.Values{"query": {query}, "start": {strconv.FormatInt(start.UnixNano(), 10)}, "end": {strconv.FormatInt(end.UnixNano(), 10)},
		"step": {strconv.FormatInt(int64(step/time.Second), 10)}}
	decoded, err := c.postTo(ctx, c.sibling("loki")+"/loki/api/v1/query_range", form)
	if err != nil {
		return nil, err
	}
	if decoded.Data.ResultType != "matrix" {
		return nil, fmt.Errorf("%w: unexpected result type %q", ErrUnavailable, decoded.Data.ResultType)
	}
	series, err := decodeMatrix(decoded)
	if err != nil {
		return nil, err
	}
	// Loki aligns the last step past end, and agents ship logs in batches:
	// a bucket closing in the last 30 s is still filling and would draw
	// every line dropping at the right edge. With a long step that bucket is
	// most of the data (7 days at 1 h: up to the last hour, often all of it),
	// so from 5 minutes on it is kept: a partial last bar beats a range that
	// reads as empty and totals that disagree with the counters.
	if step >= partialBucketStep {
		return clampLastPoint(series, asked.Unix()), nil
	}
	return trimSeries(series, end.Add(-lokiIngestDelay).Unix()), nil
}

// clampLastPoint labels the still-filling bucket (asked up to the next step
// boundary) with the time it really ends, now: a 7-day chart at 23:26 drew a
// point at 00:00 the next day.
func clampLastPoint(series []Series, last int64) []Series {
	for i := range series {
		points := series[i].Points
		if n := len(points); n > 0 && points[n-1].T > last {
			if n > 1 && points[n-2].T >= last {
				continue
			}
			points[n-1].T = last
		}
	}
	return series
}

// partialBucketStep is the step from which the still-filling last bucket is kept.
const partialBucketStep = 5 * time.Minute

// lokiIngestDelay is how long a log line may take to become queryable.
const lokiIngestDelay = 30 * time.Second

// trimSeries drops points after last.
func trimSeries(series []Series, last int64) []Series {
	for i := range series {
		points := series[i].Points
		for len(points) > 0 && points[len(points)-1].T > last {
			points = points[:len(points)-1]
		}
		series[i].Points = points
	}
	return series
}

func (c *Client) LokiVector(ctx context.Context, query string, at time.Time) ([]Sample, error) {
	query = capSelectors(query, eventRetention)
	form := url.Values{"query": {query}, "time": {strconv.FormatInt(at.UnixNano(), 10)}}
	decoded, err := c.postTo(ctx, c.sibling("loki")+"/loki/api/v1/query", form)
	if err != nil {
		return nil, err
	}
	if decoded.Data.ResultType != "vector" {
		return nil, fmt.Errorf("%w: unexpected result type %q", ErrUnavailable, decoded.Data.ResultType)
	}
	return decodeVector(decoded)
}

// LokiLabelValues lists a label's values on the streams selector matches, from
// Loki's index alone: no log line is read, so it answers in well under a second
// where a count over the same hour takes tens of seconds.
func (c *Client) LokiLabelValues(ctx context.Context, name, selector string, start, end time.Time) ([]string, error) {
	start = eventStart(start, end)
	params := url.Values{"query": {selector}, "start": {strconv.FormatInt(start.UnixNano(), 10)}, "end": {strconv.FormatInt(end.UnixNano(), 10)}}
	var decoded struct {
		Data []string `json:"data"`
	}
	if err := c.getJSON(ctx, c.sibling("loki")+"/loki/api/v1/label/"+url.PathEscape(name)+"/values?"+params.Encode(), &decoded); err != nil {
		return nil, err
	}
	return decoded.Data, nil
}

func (c *Client) getJSON(ctx context.Context, target string, into any) error {
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, target, nil)
	if err != nil {
		return fmt.Errorf("%w: %v", ErrUnavailable, err)
	}
	body, status, err := c.do(request)
	if err != nil {
		return err
	}
	if status == http.StatusNotFound {
		return ErrNotFound
	}
	if status != http.StatusOK {
		return fmt.Errorf("%w: status %d", ErrUnavailable, status)
	}
	if err := json.Unmarshal(body, into); err != nil {
		return fmt.Errorf("%w: undecodable body", ErrUnavailable)
	}
	return nil
}

// TraceSummary is one trace a search found.
type TraceSummary struct {
	TraceID     string    `json:"trace_id"`
	RootService string    `json:"root_service"`
	RootName    string    `json:"root_name"`
	Start       time.Time `json:"start"`
	DurationMs  float64   `json:"duration_ms"`
	Matched     int       `json:"matched_spans"`
	// Spans and Errors count the whole trace, from Tempo's per-service stats.
	Spans  int `json:"spans"`
	Errors int `json:"errors"`
	// SpanName, Route and Status describe the first span the search matched
	// (the failing one on an error search), when the query selected them:
	// a root named only "GET" says little, its route and status say what failed.
	SpanName string `json:"span_name,omitempty"`
	Route    string `json:"route,omitempty"`
	Status   string `json:"status,omitempty"`
	// RootMissing is set when the span that started the trace never arrived:
	// the request came with a traceparent from a caller outside this store
	// (a mobile app, a browser, a service traced elsewhere). RootService and
	// RootName then name the earliest matched span instead.
	RootMissing bool `json:"root_missing,omitempty"`
	// tracerCall is set when that span is a call to another tracer's own
	// agent (dd-trace posting to datadog-agent:8126): not the app's request.
	tracerCall bool
	// spanAttrs are every returned span's attributes (selected ones
	// included), for reads that look past the first span.
	spanAttrs []map[string]string
}

// traceSelect asks Tempo for the matched spans' route and status, so a list
// row can name the request rather than the bare method.
const traceSelect = " | select(span.http.route, span.url.path, span.http.target, span.url.full, span.http.response.status_code, span.http.status_code, span.server.address, span.server.port, resource.service.name, name)"

func (c *Client) TempoSearch(ctx context.Context, traceQL string, start, end time.Time, limit int) ([]TraceSummary, error) {
	start = eventStart(start, end)
	params := url.Values{"q": {traceQL}, "start": {strconv.FormatInt(start.Unix(), 10)}, "end": {strconv.FormatInt(end.Unix(), 10)},
		"limit": {strconv.Itoa(limit)}, "spss": {"3"}}
	var decoded struct {
		Traces []struct {
			TraceID           string  `json:"traceID"`
			RootServiceName   string  `json:"rootServiceName"`
			RootTraceName     string  `json:"rootTraceName"`
			StartTimeUnixNano string  `json:"startTimeUnixNano"`
			DurationMs        float64 `json:"durationMs"`
			SpanSet           struct {
				Matched int `json:"matched"`
				Spans   []struct {
					Name       string          `json:"name"`
					Attributes []otlpAttribute `json:"attributes"`
				} `json:"spans"`
			} `json:"spanSet"`
			ServiceStats map[string]struct {
				SpanCount  int `json:"spanCount"`
				ErrorCount int `json:"errorCount"`
			} `json:"serviceStats"`
		} `json:"traces"`
	}
	if err := c.getJSON(ctx, c.sibling("tempo")+"/api/search?"+params.Encode(), &decoded); err != nil {
		return nil, err
	}
	out := make([]TraceSummary, 0, len(decoded.Traces))
	for _, t := range decoded.Traces {
		ns, _ := strconv.ParseInt(t.StartTimeUnixNano, 10, 64)
		summary := TraceSummary{TraceID: NormalizeTraceID(t.TraceID), RootService: t.RootServiceName, RootName: t.RootTraceName,
			Start: time.Unix(0, ns).UTC(), DurationMs: t.DurationMs, Matched: t.SpanSet.Matched}
		for _, stats := range t.ServiceStats {
			summary.Spans += stats.SpanCount
			summary.Errors += stats.ErrorCount
		}
		for _, span := range t.SpanSet.Spans {
			attrs := map[string]string{}
			for _, a := range span.Attributes {
				attrs[a.Key] = a.text()
			}
			summary.spanAttrs = append(summary.spanAttrs, attrs)
		}
		if len(t.SpanSet.Spans) > 0 {
			span := t.SpanSet.Spans[0]
			attrs := map[string]string{}
			for _, a := range span.Attributes {
				attrs[a.Key] = a.text()
			}
			summary.SpanName = span.Name
			summary.Route = firstOf(attrs, "http.route", "url.path", "http.target", "url.full")
			summary.Status = firstOf(attrs, "http.response.status_code", "http.status_code")
			port, _ := strconv.Atoi(attrs["server.port"])
			summary.tracerCall = isTracerAgent(attrs["server.address"], port) || tracerMessagePattern.MatchString(attrs["url.full"])
			if missingRoot(t.RootServiceName) {
				summary.RootMissing = true
				summary.RootService = attrs["service.name"]
				summary.RootName = span.Name
				if summary.RootName == "" {
					summary.RootName = summary.Route
				}
			}
		} else if missingRoot(t.RootServiceName) {
			summary.RootMissing = true
			summary.RootService = ""
		}
		out = append(out, summary)
	}
	return out, nil
}

// missingRoot is Tempo's placeholder for a trace whose root span it has not
// received ("<root span not yet received>").
func missingRoot(name string) bool { return strings.HasPrefix(name, "<root span") }

// OTLPTrace is Tempo's /api/v2/traces answer, the OTLP JSON encoding.
type OTLPTrace struct {
	Trace struct {
		ResourceSpans []struct {
			Resource struct {
				Attributes []otlpAttribute `json:"attributes"`
			} `json:"resource"`
			ScopeSpans []struct {
				Spans []otlpSpan `json:"spans"`
			} `json:"scopeSpans"`
		} `json:"resourceSpans"`
	} `json:"trace"`
}

type otlpAttribute struct {
	Key   string `json:"key"`
	Value struct {
		StringValue *string  `json:"stringValue"`
		IntValue    *string  `json:"intValue"`
		DoubleValue *float64 `json:"doubleValue"`
		BoolValue   *bool    `json:"boolValue"`
	} `json:"value"`
}

func (a otlpAttribute) text() string {
	switch {
	case a.Value.StringValue != nil:
		return *a.Value.StringValue
	case a.Value.IntValue != nil:
		return *a.Value.IntValue
	case a.Value.DoubleValue != nil:
		return strconv.FormatFloat(*a.Value.DoubleValue, 'f', -1, 64)
	case a.Value.BoolValue != nil:
		return strconv.FormatBool(*a.Value.BoolValue)
	}
	return ""
}

type otlpSpan struct {
	SpanID            string          `json:"spanId"`
	ParentSpanID      string          `json:"parentSpanId"`
	Name              string          `json:"name"`
	Kind              string          `json:"kind"`
	StartTimeUnixNano string          `json:"startTimeUnixNano"`
	EndTimeUnixNano   string          `json:"endTimeUnixNano"`
	Attributes        []otlpAttribute `json:"attributes"`
	Status            struct {
		Code    string `json:"code"`
		Message string `json:"message"`
	} `json:"status"`
	Events []struct {
		Name         string          `json:"name"`
		TimeUnixNano string          `json:"timeUnixNano"`
		Attributes   []otlpAttribute `json:"attributes"`
	} `json:"events"`
}

var traceIDPattern = regexp.MustCompile(`^[0-9a-fA-F]{16,32}$`)

var traceparentPattern = regexp.MustCompile(`^[0-9a-f]{2}-([0-9a-f]{32})-[0-9a-f]{16}-[0-9a-f]{2}$`)

// NormalizeTraceID turns what a person pastes or a store returns into the
// 32-hex form that apps write into their logs: spaces and "0x" go, a W3C
// traceparent gives its trace id, a UUID loses its dashes, and an id that
// Tempo shortened by dropping leading zeros (or a 64-bit id) is padded back.
// Anything that is not hex is returned trimmed, for ValidTraceID to refuse.
func NormalizeTraceID(id string) string {
	id = strings.ToLower(strings.TrimSpace(id))
	id = strings.TrimPrefix(id, "0x")
	// Grouped for reading ("195a5bcf 7a414dce …"): the spaces go when what is left is hex.
	if strings.ContainsAny(id, " \t") {
		if packed := strings.Join(strings.Fields(id), ""); traceIDPattern.MatchString(packed) {
			id = packed
		}
	}
	if m := traceparentPattern.FindStringSubmatch(id); m != nil {
		return m[1]
	}
	if len(id) == 36 && strings.Count(id, "-") == 4 {
		id = strings.ReplaceAll(id, "-", "")
	}
	if len(id) >= 16 && len(id) < 32 && traceIDPattern.MatchString(id) {
		id = strings.Repeat("0", 32-len(id)) + id
	}
	return id
}

// spanIDHex gives a span id as apps, logs and sqlcommenter print it: 16 hex.
// Tempo's OTLP JSON carries ids as base64 of their 8 bytes; anything else
// (already hex, empty, a test's short id) is returned as it is.
func spanIDHex(id string) string {
	if len(id) != 12 || spanIDPattern.MatchString(strings.ToLower(id)) {
		return id
	}
	raw, err := base64.StdEncoding.DecodeString(id)
	if err != nil || len(raw) != 8 {
		return id
	}
	return hex.EncodeToString(raw)
}

// ValidTraceID reports whether id looks like a trace id.
func ValidTraceID(id string) bool { return traceIDPattern.MatchString(id) }

// TraceTime is when a trace ran, as a search told. The store then reads only
// what it holds around that time (an hour either side) instead of looking in
// every block it keeps: 2-6 s a trace (2026-12-22). Zero reads everything,
// for a trace known by its id alone.
type TraceTime struct{ From, To time.Time }

// when is the time of a trace a search found.
func (t TraceSummary) when() TraceTime {
	if t.Start.IsZero() {
		return TraceTime{}
	}
	return TraceTime{From: t.Start, To: t.Start.Add(time.Duration(t.DurationMs * float64(time.Millisecond)))}
}

func (t TraceTime) query() string {
	if t.From.IsZero() || t.To.Before(t.From) {
		return ""
	}
	return "?" + url.Values{"start": {strconv.FormatInt(t.From.Unix(), 10)}, "end": {strconv.FormatInt(tempoEnd(t.To).Unix(), 10)}}.Encode()
}

func (c *Client) TempoTrace(ctx context.Context, traceID string, when TraceTime) (*OTLPTrace, error) {
	if !ValidTraceID(traceID) {
		return nil, ErrNotFound
	}
	var trace OTLPTrace
	if err := c.getJSON(ctx, c.sibling("tempo")+"/api/v2/traces/"+traceID+when.query(), &trace); err != nil {
		return nil, err
	}
	return &trace, nil
}

func decodeVector(decoded *apiResponse) ([]Sample, error) {
	samples := make([]Sample, 0, len(decoded.Data.Result))
	for _, raw := range decoded.Data.Result {
		var item struct {
			Metric map[string]string `json:"metric"`
			Value  json.RawMessage   `json:"value"`
		}
		if err := json.Unmarshal(raw, &item); err != nil {
			return nil, fmt.Errorf("%w: sample: %v", ErrUnavailable, err)
		}
		_, value, err := parseValue(item.Value)
		if err != nil {
			return nil, fmt.Errorf("%w: sample value: %v", ErrUnavailable, err)
		}
		samples = append(samples, Sample{Labels: item.Metric, Value: value})
	}
	return samples, nil
}

func decodeMatrix(decoded *apiResponse) ([]Series, error) {
	series := make([]Series, 0, len(decoded.Data.Result))
	for _, raw := range decoded.Data.Result {
		var item struct {
			Metric map[string]string `json:"metric"`
			Values []json.RawMessage `json:"values"`
		}
		if err := json.Unmarshal(raw, &item); err != nil {
			return nil, fmt.Errorf("%w: series: %v", ErrUnavailable, err)
		}
		points := make([]Point, 0, len(item.Values))
		for _, rawPoint := range item.Values {
			at, value, err := parseValue(rawPoint)
			if err != nil {
				return nil, fmt.Errorf("%w: point: %v", ErrUnavailable, err)
			}
			points = append(points, Point{T: at, V: value})
		}
		series = append(series, Series{Labels: item.Metric, Points: points})
	}
	return series, nil
}

// --- Logs ---

// LogLevels are the levels the filter offers (Loki's detected_level).
var LogLevels = []string{"error", "warn", "info", "debug"}

// LogFilter narrows the logs page. Every field is optional.
type LogFilter struct {
	Service string
	// Group matches every run of a CronJob named Service (set by Logs).
	Group   bool
	Level   string
	Text    string
	TraceID string
	// Query is the explorer's search syntax (ParseSearch), added to the rest.
	Query string
	// Before asks for the lines older than an earlier page's oldest (ListPage).
	Before time.Time
}

// Validate checks the filter before it becomes LogQL.
func (f LogFilter) Validate() error {
	if f.Query != "" {
		q, err := ParseSearch(f.Query)
		if err != nil {
			return err
		}
		if _, _, err := LogQueryParts(q); err != nil {
			return err
		}
	}
	if f.Service != "" && !ValidLabel(f.Service) {
		return errors.New("invalid service")
	}
	if f.Level != "" && !contains(LogLevels, f.Level) {
		return errors.New("invalid level")
	}
	if len(f.Text) > 200 || strings.ContainsAny(f.Text, "\n\r") {
		return errors.New("invalid text")
	}
	if f.TraceID != "" && !ValidTraceID(f.TraceID) {
		return errors.New("invalid trace id")
	}
	return nil
}

func contains(list []string, value string) bool {
	for _, item := range list {
		if item == value {
			return true
		}
	}
	return false
}

// logSources are left out of the logs page: database-agent, browser and mobile
// events have their own tabs, and runtime security events are not the workspace's.
const logSources = `source!~"dbo|rum|mobile|tetragon"`

// logStreams is the filter's stream selector, and the pipeline its search
// adds after it.
func logStreams(w Workspace, f LogFilter) (selector, pipeline string) {
	parts := []string{"cluster=" + quote(w.Cluster), "project=" + quote(w.Project), logSources}
	if f.Service != "" {
		parts = append(parts, serviceLabelFor(f.Service, f.Group))
	}
	if q, err := ParseSearch(f.Query); err == nil {
		// Validate refused a search the rules cannot express.
		if matchers, pipe, err := LogQueryParts(q); err == nil {
			parts, pipeline = append(parts, matchers...), pipe
		}
	}
	return "{" + strings.Join(parts, ", ") + "}", pipeline
}

// readsLines: the filter needs every line read, not only its stream's labels.
func (f LogFilter) readsLines(pipeline string) bool {
	return pipeline != "" || f.Text != "" || f.Level != "" || f.TraceID != ""
}

func logSelector(w Workspace, f LogFilter) string { return logSelectorBy(w, f, "") }

// logSelectorBy is logSelector for a count grouped by one label. The status
// stage reads every line of the range (22 s for 6 h of a busy project, 0.7 s
// without it, 2026-12-23), so it is there only when a level is asked for:
// by the filter, by the search or as the group. The rows of a list get the
// same rule from toLines.
func logSelectorBy(w Workspace, f LogFilter, by string) string {
	query, pipeline := logStreams(w, f)
	if f.Text != "" {
		query += " |= " + quote(f.Text)
	}
	// Before any level filter, so a 404 logged at info is found, counted and
	// shown as warn the same way everywhere.
	if f.Level != "" || pipeline != "" || by == "detected_level" {
		query += statusLevelStage
	}
	query += pipeline
	if f.Level != "" {
		query += levelFilter(f.Level)
	}
	if f.TraceID != "" {
		query += " | trace_id=" + quote(strings.ToLower(f.TraceID))
	}
	return query
}

// LogLine is one line on the logs page.
type LogLine struct {
	Time      time.Time `json:"time"`
	Service   string    `json:"service"`
	Level     string    `json:"level"`
	Namespace string    `json:"namespace"`
	Pod       string    `json:"pod"`
	Message   string    `json:"message"`
	TraceID   string    `json:"trace_id"`
}

// Logs is the logs page.
type Logs struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Lines       []LogLine     `json:"lines"`
	Truncated   bool          `json:"truncated"`
	Volume      []NamedSeries `json:"volume"`
	// VolumeByLevel: the bars are per level. Past levelVolumeLines they are
	// every line's count, and VolumeNote says why (or why there are none).
	VolumeByLevel bool     `json:"volume_by_level"`
	VolumeNote    string   `json:"volume_note,omitempty"`
	Services      []string `json:"services"`
	// VolumePartial: the chart or the service list could not be read in
	// time; the lines stand without them.
	VolumePartial bool `json:"volume_partial,omitempty"`
	// Pending names the parts still being read: volume (the chart and the
	// service list).
	Pending []string `json:"pending,omitempty"`
	ListPage
}

// logsExtrasWait bounds the volume chart and service list of a Logs read.
const logsExtrasWait = 8 * time.Second

// logsLinesWait bounds the read of the whole range's lines before the
// last logsFallbackWindow is read instead.
const logsLinesWait = 10 * time.Second

// logsFallbackWindow is how far back the lines go when the whole range
// could not be read.
const logsFallbackWindow = 15 * time.Minute

// levelVolumeLines: a level needs every line read (the status stage), about
// 2 s a million lines (6 h of a busy project, 8 million, takes about 15 s), and
// the store refuses a query past its visit limit. Past this many lines the
// volume bars count them from the store's index instead, one bar of all levels.
const levelVolumeLines = 10_000_000

// atCapacity: the store refused the query for the work it would take.
func atCapacity(err error) bool {
	return err != nil && strings.Contains(err.Error(), "status 429")
}

// logVolume is the volume bars of the range, per level when there are few
// enough lines to read.
func (s *Service) logVolume(ctx context.Context, w Workspace, r Range, f LogFilter, start, end time.Time) (vol []NamedSeries, byLevel bool, note string, err error) {
	selector, pipeline := logStreams(w, f)
	// Counted from the index (sealed frames by their headers): cheap at any range.
	total, err := s.lt.LokiVector(ctx, fmt.Sprintf("sum(count_over_time(%s [%s]))", selector, promDuration(end.Sub(start))), end)
	lines := 0.0
	if len(total) > 0 {
		lines = total[0].Value
	}
	if err == nil && lines <= levelVolumeLines {
		series, err := s.lt.LokiMatrix(ctx, fmt.Sprintf("sum by (detected_level) (count_over_time(%s [%s]))", logSelectorBy(w, f, "detected_level"), promDuration(r.Step)), start, end, r.Step)
		if err == nil {
			return named(series, "detected_level", 1), true, "", nil
		}
		if !atCapacity(err) {
			return nil, false, "", err
		}
	} else if err != nil && !atCapacity(err) {
		return nil, false, "", err
	}
	if f.readsLines(pipeline) {
		return nil, false, "Too many lines in this range to chart the filtered ones. Narrow the range.", nil
	}
	series, err := s.lt.LokiMatrix(ctx, fmt.Sprintf("sum(count_over_time(%s [%s]))", selector, promDuration(r.Step)), start, end, r.Step)
	if atCapacity(err) {
		return nil, false, "Too many lines in this range to chart. Narrow the range.", nil
	}
	if err != nil {
		return nil, false, "", err
	}
	return named(series, "", 1), false, fmt.Sprintf("Every line, all levels: levels are charted up to %d million lines. Narrow the range or pick a service to see them.", levelVolumeLines/1_000_000), nil
}

// maxLogLines is what one page shows; the next page (Before) reads older lines.
const maxLogLines = 500

func levelOf(labels map[string]string) string {
	for _, key := range []string{"detected_level", "level", "severity_text"} {
		if v := strings.ToLower(labels[key]); v != "" && v != "unknown" {
			return v
		}
	}
	return ""
}

// traceIDOf is the line's trace id: the label when Loki has one, else the
// field the service wrote into the line.
func traceIDOf(labels map[string]string, line string) string {
	if id := labels["trace_id"]; id != "" {
		return id
	}
	return traceIDInLine(line)
}

func toLines(streams []LogStream) []LogLine {
	lines := []LogLine{}
	for _, stream := range streams {
		l := stream.Labels
		for _, entry := range stream.Lines {
			message := ansiCodes.ReplaceAllString(entry.Line, "")
			level := levelOf(l)
			if level == "" {
				level = levelFromText(message)
			}
			level = levelWithStatus(level, message)
			lines = append(lines, LogLine{Time: entry.Time, Service: l["service_name"], Level: level, Namespace: l["namespace"],
				Pod: l["pod"], Message: message, TraceID: traceIDOf(l, message)})
		}
	}
	sort.SliceStable(lines, func(i, j int) bool { return lines[i].Time.After(lines[j].Time) })
	return lines
}

func (s *Service) Logs(ctx context.Context, w Workspace, r Range, f LogFilter) (*Logs, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	if err := f.Validate(); err != nil {
		return nil, err
	}
	f.Group = s.isJobGroup(ctx, w, r, f.Service)
	key := fmt.Sprintf("logs|%s|%s|%q|%t|%q|%q|%q|%q|%d", w.Key(), r.Key, f.Service, f.Group, f.Level, f.Text, f.TraceID, f.Query, f.Before.UnixNano())
	live := r.Key == Live.Key
	// The list a page opens on (no filter, first page) is shared and kept warm
	// (shared.go): read on each 5 s cache miss it took 4-12 s on DemoShop
	// (2026-12-10). Searches and older pages keep the short cache.
	if !live && f.isDefault() {
		value, err := s.sharedLogStore(ctx, key, r, func(ctx context.Context) (any, error) { return s.logsRead(ctx, w, r, f, key, false) })
		if err != nil {
			return nil, err
		}
		return value.(*Logs), nil
	}
	if value, ok := s.cached(key); ok && !live {
		return value.(*Logs), nil
	}
	return s.logsRead(ctx, w, r, f, key, !live)
}

// isDefault: the filter a log list opens with, nothing narrowed, first page.
func (f LogFilter) isDefault() bool {
	return f.Service == "" && f.Level == "" && f.Text == "" && f.TraceID == "" && f.Query == "" && f.Before.IsZero()
}

// logsRead reads one page of logs; keep stores it in the short cache.
func (s *Service) logsRead(ctx context.Context, w Workspace, r Range, f LogFilter, key string, keep bool) (*Logs, error) {
	end := s.endOf(r)
	start := end.Add(-r.Duration)
	_, pageEnd := pageBounds(start, end, f.Before)
	older := pageEnd.Before(end)
	query := logSelector(w, f)
	// The service filter's choices come from the index; counting every line of the hour per service took half a minute.
	services := fmt.Sprintf("{cluster=%s, project=%s, %s}", quote(w.Cluster), quote(w.Project), logSources)
	var (
		streams []LogStream
		vol     []NamedSeries
		byLevel bool
		note    string
		svc     []string
	)
	// Only the lines are needed: the chart and the service list answer when
	// the log store can, and the lines stand without them. Each has its own
	// deadline, so a busy store shows lines rather than nothing (2026-12-10:
	// the hour's volume took over 30 s on a saturated ingester).
	var volErr, svcErr error
	// The newest lines of a month are there in a second, their count per step
	// takes seven (2026-12-23): the page gets the lines first.
	listed := func(streams []LogStream) *Logs {
		out := &Logs{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Lines: toLines(streams), Volume: []NamedSeries{}, Services: []string{}}
		if len(out.Lines) > maxLogLines {
			out.Lines = out.Lines[:maxLogLines]
		}
		out.Truncated = len(out.Lines) == maxLogLines
		var oldest time.Time
		if n := len(out.Lines); n > 0 {
			oldest = out.Lines[n-1].Time
		}
		out.ListPage = newListPage(start, oldest, out.Truncated)
		return out
	}
	err := parallel(
		func() (err error) {
			lctx, cancel := ctx, context.CancelFunc(func() {})
			if start.Before(end.Add(-logsFallbackWindow)) {
				lctx, cancel = context.WithTimeout(ctx, logsLinesWait)
			}
			defer cancel()
			streams, err = s.lt.LokiStreams(lctx, query, start, pageEnd, maxLogLines)
			if err == nil && !older {
				part := listed(streams)
				part.Pending = []string{"volume"}
				publishPart(ctx, part)
			}
			return
		},
		// An older page only adds lines: the chart and the service list are the first page's.
		func() error {
			if !older {
				vctx, cancel := context.WithTimeout(ctx, logsExtrasWait)
				defer cancel()
				vol, byLevel, note, volErr = s.logVolume(vctx, w, r, f, start, end)
			}
			return nil
		},
		func() error {
			if !older {
				sctx, cancel := context.WithTimeout(ctx, logsExtrasWait)
				defer cancel()
				svc, svcErr = s.lt.LokiLabelValues(sctx, "service_name", services, start, end)
			}
			return nil
		},
	)
	if err != nil && start.Before(end.Add(-logsFallbackWindow)) {
		// The hour's lines did not come: the last minutes' do, on a busy store.
		streams, err = s.lt.LokiStreams(ctx, query, end.Add(-logsFallbackWindow), pageEnd, maxLogLines)
	}
	if err != nil {
		return nil, err
	}
	out := listed(streams)
	out.VolumeByLevel, out.VolumeNote = byLevel, note
	if vol != nil {
		out.Volume = vol
	}
	for _, name := range svc {
		if name != "" && name != "unknown_service" {
			out.Services = append(out.Services, name)
		}
	}
	sort.Strings(out.Services)
	out.VolumePartial = volErr != nil || svcErr != nil
	if keep && !out.VolumePartial {
		s.remember(key, out)
	}
	return out, nil
}

// parallel runs the functions at once and returns the first error.
func parallel(funcs ...func() error) error {
	errs := make(chan error, len(funcs))
	for _, f := range funcs {
		go func(f func() error) { errs <- f() }(f)
	}
	var first error
	for range funcs {
		if err := <-errs; err != nil && first == nil {
			first = err
		}
	}
	return first
}

// --- Traces ---

// TraceFilter narrows the trace search.
type TraceFilter struct {
	Service string
	// Group matches every run of a CronJob named Service (set by Traces).
	Group      bool
	ErrorsOnly bool
	MinMs      int
	// Query is the explorer's search syntax (ParseSearch), added to the rest.
	Query string
	// Polls keeps long-poll spans (Temporal task-queue polls, watches): left
	// out by default, they wait ~60 s on purpose and filled the list.
	Polls bool
	// Round asks for a denser sample of the range (TraceSample).
	Round int
}

// skipsPolls: long polls are left out unless asked for, or the search names
// an operation or a duration (then the viewer chose what to see).
func (f TraceFilter) skipsPolls() bool {
	if f.Polls {
		return false
	}
	q := strings.ToLower(f.Query)
	return !strings.Contains(q, "operation:") && !strings.Contains(q, "resource:") && !strings.Contains(q, "duration:")
}

// A trace of one span, under loneSpanMs and without an error, is a connection
// check or a pool's query with no request around it. The Traces page folds
// these away unless something is searched for (isStray in the web app).
const (
	loneSpanMs    = 5
	workCondition = "(duration >= 5ms || status = error)"
	// workPerSlice is how many traces that did some work a busy slice adds.
	workPerSlice = 30
)

func (t TraceSummary) loneSpan() bool {
	return t.Spans <= 1 && t.Errors == 0 && t.DurationMs < loneSpanMs
}

// foldsLoneSpans: only the list the page opens on folds them away.
func (f TraceFilter) foldsLoneSpans() bool {
	return f.Service == "" && !f.ErrorsOnly && f.MinMs == 0 && strings.TrimSpace(f.Query) == ""
}

// queryConditions parses the filter's search; Traces checks it first.
func (f TraceFilter) queryConditions() ([]string, error) {
	q, err := ParseSearch(f.Query)
	if err != nil {
		return nil, err
	}
	return TraceConditions(q)
}

func traceQL(w Workspace, f TraceFilter) string {
	parts := []string{
		"resource.k8s.cluster.name=" + quote(w.Cluster),
		"resource.artemis.project=" + quote(w.Project),
	}
	if f.Service != "" {
		parts = append(parts, strings.Replace(traceServiceCond(f.Service, f.Group), " = ", "=", 1))
	}
	if f.ErrorsOnly {
		parts = append(parts, "status=error")
	}
	if f.MinMs > 0 {
		parts = append(parts, fmt.Sprintf("duration>%dms", f.MinMs))
	}
	if conditions, err := f.queryConditions(); err == nil {
		parts = append(parts, conditions...)
	}
	if f.skipsPolls() {
		// A trace is listed when one of its spans matches: a trace that is
		// only a poll drops out, one that also did work stays.
		parts = append(parts, "name !~ "+quote(longPollSpanRegex))
	}
	return "{ " + strings.Join(parts, " && ") + " }"
}

// Traces is the trace search page.
type Traces struct {
	Workspace   Workspace      `json:"workspace"`
	Range       string         `json:"range"`
	GeneratedAt time.Time      `json:"generated_at"`
	Traces      []TraceSummary `json:"traces"`
	// TracerNoise counts failing traces left out because the failing span
	// was another tracer posting to its own agent (tracer_noise.go).
	TracerNoise int `json:"tracer_noise,omitempty"`
	// PollsHidden says long-poll-only traces were left out (polls=1 lists them).
	PollsHidden bool `json:"polls_hidden,omitempty"`
	TraceSample
}

// maxTraces is how many traces the flow map and samples read in full.
const maxTraces = 50

func (s *Service) Traces(ctx context.Context, w Workspace, r Range, f TraceFilter) (*Traces, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	if f.Service != "" && !ValidLabel(f.Service) {
		return nil, errors.New("invalid service")
	}
	if f.MinMs < 0 || f.MinMs > 600000 {
		return nil, errors.New("invalid duration")
	}
	if _, err := f.queryConditions(); err != nil {
		return nil, err
	}
	// A search that is only a trace id (bare, or trace_id:<id>) opens that trace:
	// TraceQL has no trace-id condition, and a text search on span names never matched it.
	if id := traceIDSearch(f.Query); id != "" {
		return s.traceByID(ctx, w, r, id)
	}
	f.Group = s.isJobGroup(ctx, w, r, f.Service)
	key := fmt.Sprintf("traces|%s|%s|%q|%t|%t|%d|%q|%t|%d", w.Key(), r.Key, f.Service, f.Group, f.ErrorsOnly, f.MinMs, f.Query, f.skipsPolls(), f.Round)
	// The list the Traces page opens on is shared and kept warm, as Logs; a
	// search is shared too, so a page asking again for the rest of a part
	// (partial.go) finds the read it started.
	if f.Service != "" || f.ErrorsOnly || f.MinMs != 0 || f.Query != "" || f.Round != 0 {
		ctx = withoutWarming(ctx)
	}
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.tracesRead(ctx, w, r, f) })
	if err != nil {
		return nil, err
	}
	return value.(*Traces), nil
}

// tracesRead reads one page of traces, publishing the list so far as each
// slice of the range lands.
func (s *Service) tracesRead(ctx context.Context, w Workspace, r Range, f TraceFilter) (*Traces, error) {
	end := s.endOf(r)
	start := end.Add(-r.Duration)
	base := traceQL(w, f)
	queries := []string{base}
	if f.ErrorsOnly {
		// Another tracer's posts to its own agent fail every few seconds and
		// would fill the page: client errors are read without its ports, the
		// rest as they are, and the two lists merged.
		inner := strings.TrimSuffix(base, " }")
		queries = []string{inner + " && kind != client }", inner + " && kind = client && span.server.port != 8126 && span.server.port != 8125 }"}
	}
	read := func(ctx context.Context, from, to time.Time, limit int) ([]TraceSummary, error) {
		got := []TraceSummary{}
		for _, q := range queries {
			list, err := s.lt.TempoSearch(ctx, q+traceSelect, from, to, limit)
			if err != nil {
				return nil, err
			}
			got = append(got, list...)
		}
		// A busy slice's few places go mostly to lone quick spans, which the
		// page folds away (of 200 traces read, 46 were listed, 2026-12-23):
		// such a slice is asked again for the traces that did some work.
		if f.foldsLoneSpans() && len(got) >= limit && slices.ContainsFunc(got, TraceSummary.loneSpan) {
			list, err := s.lt.TempoSearch(ctx, strings.TrimSuffix(base, " }")+" && "+workCondition+" }"+traceSelect, from, to, workPerSlice)
			if err != nil {
				// The slice was read: it is listed as it is.
				return got, nil
			}
			got = append(got, list...)
		}
		return got, nil
	}
	page := func(list []TraceSummary, sample TraceSample) *Traces {
		out := &Traces{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), PollsHidden: f.skipsPolls(), TraceSample: sample}
		// Never nil: an empty search is an empty list, not null, to the page.
		out.Traces = []TraceSummary{}
		seen := map[string]bool{}
		for _, t := range list {
			if seen[t.TraceID] {
				continue
			}
			seen[t.TraceID] = true
			if f.ErrorsOnly && t.tracerCall {
				out.TracerNoise++
				continue
			}
			out.Traces = append(out.Traces, t)
		}
		sort.Slice(out.Traces, func(i, j int) bool { return out.Traces[i].Start.After(out.Traces[j].Start) })
		return out
	}
	list, sample, err := spreadPage(ctx, start, end, f.Round, read, func(t TraceSummary) time.Time { return t.Start },
		func(list []TraceSummary, sample TraceSample) { publishPart(ctx, page(list, sample)) })
	if err != nil {
		return nil, err
	}
	return page(list, sample), nil
}

// newestFirstWindows are the windows a trace search widens through, each
// ending at the range's end: 5 minutes, then ×4 until the whole range.
func newestFirstWindows(span time.Duration) []time.Duration {
	out := []time.Duration{}
	for w := 5 * time.Minute; w < span; w *= 4 {
		out = append(out, w)
	}
	return append(out, span)
}

// traceIDSearch is the trace id a search consists of, normalised, or "".
func traceIDSearch(query string) string {
	q := strings.TrimSpace(query)
	if lower := strings.ToLower(q); strings.HasPrefix(lower, "trace_id:") || strings.HasPrefix(lower, "@trace_id:") {
		q = q[strings.Index(q, ":")+1:]
	}
	q = strings.Trim(q, `"' `)
	if q == "" {
		return ""
	}
	id := NormalizeTraceID(q)
	if !ValidTraceID(id) || len(id) != 32 {
		return ""
	}
	return id
}

// traceByID lists the one trace a trace-id search names, wherever it falls in
// time (the id says which trace; the range does not narrow it).
func (s *Service) traceByID(ctx context.Context, w Workspace, r Range, id string) (*Traces, error) {
	out := &Traces{Workspace: w, Range: r.Key, GeneratedAt: s.endOf(r).UTC(), Traces: []TraceSummary{}}
	detail, err := s.traceSpans(ctx, w, id)
	if errors.Is(err, ErrNotFound) {
		return out, nil
	}
	if err != nil {
		return nil, err
	}
	if len(detail.Spans) == 0 {
		return out, nil
	}
	root := detail.Spans[0]
	summary := TraceSummary{TraceID: detail.TraceID, RootService: root.Service, RootName: root.Name, Start: detail.Start, DurationMs: detail.DurationMs,
		Matched: 1, Spans: len(detail.Spans), SpanName: root.Name}
	for _, sp := range detail.Spans {
		if sp.Error {
			summary.Errors++
		}
	}
	if v := root.Attributes["http.route"]; v != "" {
		summary.Route = v
	}
	if v := root.Attributes["http.status_code"]; v != "" {
		summary.Status = v
	} else if v := root.Attributes["http.response.status_code"]; v != "" {
		summary.Status = v
	}
	out.Traces = append(out.Traces, summary)
	return out, nil
}

// SpanEvent is an event on a span, an exception most often.
type SpanEvent struct {
	Name       string            `json:"name"`
	OffsetMs   float64           `json:"offset_ms"`
	Attributes map[string]string `json:"attributes"`
}

// SpanRow is one span of the waterfall.
type SpanRow struct {
	ID         string            `json:"id"`
	ParentID   string            `json:"parent_id"`
	Service    string            `json:"service"`
	Name       string            `json:"name"`
	Kind       string            `json:"kind"`
	StartMs    float64           `json:"start_ms"`
	DurationMs float64           `json:"duration_ms"`
	Error      bool              `json:"error"`
	Status     string            `json:"status_message"`
	Attributes map[string]string `json:"attributes"`
	Events     []SpanEvent       `json:"events"`
	Depth      int               `json:"depth"`
	// Resource is where the span ran: version, environment and the pod,
	// node and container (spanResourceKeys), for the span's tabs.
	Resource map[string]string `json:"resource"`
	// SelfMs is the span's own time: its duration less the time its children
	// cover, the measure Datadog's "% Exec Time" adds up.
	SelfMs float64 `json:"self_ms"`
	// SkewMs is how far the span was moved to sit inside its parent when the
	// two services' clocks disagree (adjustClockSkew); 0 when not moved.
	SkewMs float64 `json:"skew_ms,omitempty"`
}

// spanResourceKeys are the resource attributes a span carries to the page,
// and the commit and repository it ran (the issue page links its stack frames
// to that code).
var spanResourceKeys = append(append([]string{"service.version", "deployment.environment.name", "k8s.namespace.name", "k8s.pod.name", "k8s.node.name", "k8s.container.name", "telemetry.sdk.language"},
	sourceCommitKeys...), sourceRepositoryKeys...)

// TraceDetail is one trace, as far as the workspace owns it.
type TraceDetail struct {
	TraceID     string    `json:"trace_id"`
	Start       time.Time `json:"start"`
	DurationMs  float64   `json:"duration_ms"`
	Spans       []SpanRow `json:"spans"`
	HiddenSpans int       `json:"hidden_spans"`
	Logs        []LogLine `json:"logs"`
	// NearbyLogs are lines from the pods of spans whose service has no line
	// with this trace id, written while the trace ran. They may belong to
	// other requests in the same pod.
	NearbyLogs []LogLine `json:"nearby_logs"`
	// LogsPending: the waterfall is whole, its logs and percentile are still
	// being read (partial.go).
	LogsPending bool `json:"logs_pending,omitempty"`
	// RootPercentile is where the root span's duration falls among its
	// endpoint's requests in the hour before (Datadog's p70 badge).
	RootPercentile *int `json:"root_percentile"`
	// ClockSkewMs is the largest shift adjustClockSkew applied; 0 when every
	// span already sat inside its parent.
	ClockSkewMs float64 `json:"clock_skew_ms"`
}

func nanos(text string) int64 {
	v, _ := strconv.ParseInt(text, 10, 64)
	return v
}

// spanRowOf turns one OTLP span into the row the page renders, with its
// absolute start and end in nanoseconds. Attributes are passed through as
// they are; resource keeps only spanResourceKeys.
func spanRowOf(resource map[string]string, sp otlpSpan) (SpanRow, int64, int64) {
	start, end := nanos(sp.StartTimeUnixNano), nanos(sp.EndTimeUnixNano)
	row := SpanRow{ID: spanIDHex(sp.SpanID), ParentID: spanIDHex(sp.ParentSpanID), Service: resource["service.name"], Name: sp.Name,
		Kind: strings.ToLower(strings.TrimPrefix(sp.Kind, "SPAN_KIND_")), DurationMs: float64(end-start) / 1e6,
		Error: sp.Status.Code == "STATUS_CODE_ERROR", Status: sp.Status.Message, Attributes: map[string]string{}, Events: []SpanEvent{},
		Resource: map[string]string{}}
	for _, k := range spanResourceKeys {
		if v := resource[k]; v != "" {
			row.Resource[k] = v
		}
	}
	for _, a := range sp.Attributes {
		row.Attributes[a.Key] = a.text()
	}
	for _, ev := range sp.Events {
		event := SpanEvent{Name: ev.Name, OffsetMs: float64(nanos(ev.TimeUnixNano)-start) / 1e6, Attributes: map[string]string{}}
		for _, a := range ev.Attributes {
			event.Attributes[a.Key] = a.text()
		}
		row.Events = append(row.Events, event)
	}
	return row, start, end
}

// TraceDetail returns the trace's spans that belong to the workspace, as a
// depth-first waterfall, with the workspace's logs carrying the same trace id.
// Spans from other workspaces are counted, not shown.
func (s *Service) TraceDetail(ctx context.Context, w Workspace, traceID string) (*TraceDetail, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	traceID = NormalizeTraceID(traceID)
	if !ValidTraceID(traceID) {
		return nil, ErrNotFound
	}
	key := "trace|" + w.Key() + "|" + traceID
	value, err := s.sharedFresh(withoutWarming(ctx), key, Range{}, cacheTTL, 0, func(ctx context.Context) (any, error) { return s.traceDetailRead(ctx, w, traceID) })
	if err != nil {
		return nil, err
	}
	return value.(*TraceDetail), nil
}

// traceSpans is the waterfall of a trace alone, for the reads that need none
// of the logs a trace page waits for beside it (up to traceExtrasTimeout).
func (s *Service) traceSpans(ctx context.Context, w Workspace, traceID string) (*TraceDetail, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	traceID = NormalizeTraceID(traceID)
	if !ValidTraceID(traceID) {
		return nil, ErrNotFound
	}
	key := "trace-spans|" + w.Key() + "|" + traceID
	value, err := s.sharedFresh(withoutWarming(ctx), key, Range{}, cacheTTL, 0, func(ctx context.Context) (any, error) { return s.traceSpansRead(ctx, w, traceID) })
	if err != nil {
		return nil, err
	}
	return value.(*TraceDetail), nil
}

// traceDetailRead reads the trace, publishes its waterfall and then reads the
// logs and the percentile beside it.
func (s *Service) traceDetailRead(ctx context.Context, w Workspace, traceID string) (*TraceDetail, error) {
	spans, err := s.traceSpans(ctx, w, traceID)
	if err != nil {
		return nil, err
	}
	waterfall, whole := *spans, *spans
	out := &whole
	waterfall.LogsPending = true
	publishPart(ctx, &waterfall)
	// The percentile and the logs are extras: they run beside each other
	// under their own deadline, so a slow Loki or Prometheus never holds the
	// waterfall (it once held it for the client's 30 s timeout).
	extras, cancel := context.WithTimeout(ctx, traceExtrasTimeout)
	defer cancel()
	var wg sync.WaitGroup
	if root := out.Spans[0]; root.Kind == "server" || root.Kind == "consumer" {
		wg.Add(1)
		go func() {
			defer wg.Done()
			out.RootPercentile = s.spanPercentile(extras, w, root.Service, root.Name, root.DurationMs, out.Start)
		}()
	}
	// Logs around the trace, by trace id; a failure leaves the waterfall alone.
	from, to := out.Start.Add(-time.Minute), out.Start.Add(time.Duration(out.DurationMs*float64(time.Millisecond))+time.Minute)
	out.Logs = s.traceLogs(extras, w, traceID, from, to)
	out.NearbyLogs = s.nearbyLogs(extras, w, out)
	wg.Wait()
	return out, nil
}

func (s *Service) traceSpansRead(ctx context.Context, w Workspace, traceID string) (*TraceDetail, error) {
	trace, err := s.lt.TempoTrace(ctx, traceID, TraceTime{})
	if err != nil {
		return nil, err
	}
	out := &TraceDetail{TraceID: traceID, Spans: []SpanRow{}, Logs: []LogLine{}, NearbyLogs: []LogLine{}}
	var first, last int64
	type raw struct {
		row        SpanRow
		start, end int64
	}
	spans := []raw{}
	for _, rs := range trace.Trace.ResourceSpans {
		resource := map[string]string{}
		for _, a := range rs.Resource.Attributes {
			resource[a.Key] = a.text()
		}
		inWorkspace := resource["k8s.cluster.name"] == w.Cluster && resource["artemis.project"] == w.Project
		for _, ss := range rs.ScopeSpans {
			for _, sp := range ss.Spans {
				if !inWorkspace {
					out.HiddenSpans++
					continue
				}
				row, start, end := spanRowOf(resource, sp)
				spans = append(spans, raw{row: row, start: start, end: end})
			}
		}
	}
	if len(spans) == 0 {
		return nil, ErrNotFound
	}
	// Depth-first by start time; a span whose parent is hidden or missing starts a new root.
	children := map[string][]int{}
	index := map[string]int{}
	for i, sp := range spans {
		index[sp.row.ID] = i
	}
	roots := []int{}
	for i, sp := range spans {
		if _, ok := index[sp.row.ParentID]; ok && sp.row.ParentID != "" {
			children[sp.row.ParentID] = append(children[sp.row.ParentID], i)
		} else {
			roots = append(roots, i)
		}
	}
	// Clock skew: a span from another service that falls outside its parent
	// was timed by a different clock (a browser's, typically), so it and
	// everything under it move inside the parent, as Jaeger does: centred
	// when it fits, so the network time is split evenly, else aligned to the
	// parent's start.
	var shift func(i int, by int64)
	shift = func(i int, by int64) {
		spans[i].start += by
		spans[i].end += by
		spans[i].row.SkewMs += float64(by) / 1e6
		for _, k := range children[spans[i].row.ID] {
			shift(k, by)
		}
	}
	var adjust func(i int)
	adjust = func(i int) {
		parent := spans[i]
		for _, k := range children[parent.row.ID] {
			child := spans[k]
			if child.row.Service != parent.row.Service && (child.start < parent.start || child.end > parent.end) {
				target := parent.start
				if span, room := child.end-child.start, parent.end-parent.start; span <= room {
					target += (room - span) / 2
				}
				shift(k, target-child.start)
			}
			adjust(k)
		}
	}
	for _, root := range roots {
		adjust(root)
	}
	for i, sp := range spans {
		if i == 0 || sp.start < first {
			first = sp.start
		}
		if sp.end > last {
			last = sp.end
		}
		if skew := math.Abs(sp.row.SkewMs); skew > out.ClockSkewMs {
			out.ClockSkewMs = skew
		}
	}
	for i, sp := range spans {
		spans[i].row.StartMs = float64(sp.start-first) / 1e6
	}
	out.Start = time.Unix(0, first).UTC()
	out.DurationMs = float64(last-first) / 1e6
	byStart := func(list []int) {
		sort.Slice(list, func(a, b int) bool { return spans[list[a]].start < spans[list[b]].start })
	}
	byStart(roots)
	var walk func(i, depth int)
	walk = func(i, depth int) {
		row := spans[i].row
		row.Depth = depth
		out.Spans = append(out.Spans, row)
		kids := children[row.ID]
		byStart(kids)
		for _, k := range kids {
			walk(k, depth+1)
		}
	}
	for _, root := range roots {
		walk(root, 0)
	}
	selfTimes(out.Spans)
	return out, nil
}

// traceLogs reads the lines that carry the trace id. OTLP logs carry it as
// structured metadata, but a pod's stdout carries it in the line itself (a
// JSON or logfmt field), where a label filter never sees it. So both are
// read side by side and merged; a line both find is kept once.
func (s *Service) traceLogs(ctx context.Context, w Workspace, traceID string, from, to time.Time) []LogLine {
	id := strings.ToLower(traceID)
	queries := []string{
		logSelector(w, LogFilter{TraceID: id}),
		logSelector(w, LogFilter{}) + " |= " + quote(id),
	}
	found := make([][]LogLine, len(queries))
	var wg sync.WaitGroup
	for i, q := range queries {
		wg.Add(1)
		go func() {
			defer wg.Done()
			if streams, err := s.lt.LokiStreams(ctx, q, from, to, 200); err == nil {
				found[i] = toLines(streams)
			}
		}()
	}
	wg.Wait()
	lines := []LogLine{}
	seen := map[string]bool{}
	for _, batch := range found {
		for _, line := range batch {
			// The text search also matches a line that only mentions the id
			// in passing; keep the ones whose own trace id is this one.
			if line.TraceID != "" && strings.ToLower(line.TraceID) != id {
				continue
			}
			key := line.Time.String() + "\x00" + line.Pod + "\x00" + line.Message
			if !seen[key] {
				seen[key] = true
				lines = append(lines, line)
			}
		}
	}
	sort.SliceStable(lines, func(i, j int) bool { return lines[i].Time.Before(lines[j].Time) })
	return lines
}

// traceIDInLine finds a trace id written into the line: a JSON field or a
// logfmt pair named trace_id, traceId or traceID.
func traceIDInLine(line string) string {
	if strings.HasPrefix(strings.TrimSpace(line), "{") {
		var fields map[string]any
		if json.Unmarshal([]byte(line), &fields) == nil {
			for _, key := range traceIDKeys {
				if v, ok := fields[key].(string); ok && v != "" {
					return v
				}
			}
		}
		return ""
	}
	for _, key := range traceIDKeys {
		// "traceId=<id>," or "[trace_id=<id>]": the punctuation is not part of the id.
		if v := strings.TrimRight(logfmtValue(line, key), ",;])\"'"); v != "" {
			if traceIDPattern.MatchString(v) {
				return NormalizeTraceID(v)
			}
			return v
		}
	}
	// Java/MDC patterns write "[trace_id=<hex>]" or "traceId=<hex>," inside the message.
	if m := traceIDInText.FindStringSubmatch(line); m != nil {
		return strings.ToLower(m[1])
	}
	return ""
}

var traceIDInText = regexp.MustCompile(`(?i)\btrace[_-]?id["']?\s*[=:]\s*["']?([0-9a-f]{32})\b`)

var traceIDKeys = []string{"trace_id", "traceId", "traceID"}

// traceExtrasTimeout bounds what a trace waits for beyond Tempo.
var traceExtrasTimeout = 4 * time.Second

// nearbyLogPods is how many pods one trace reads, failing spans' pods first.
const nearbyLogPods = 4

// nearbyLogs reads what the trace's pods logged while it ran, for services
// with no line carrying the trace id. A failure leaves the trace alone.
func (s *Service) nearbyLogs(ctx context.Context, w Workspace, t *TraceDetail) []LogLine {
	exact := map[string]bool{}
	for _, line := range t.Logs {
		exact[line.Service] = true
	}
	var pods []string
	for _, failing := range []bool{true, false} {
		for _, sp := range t.Spans {
			pod := sp.Resource["k8s.pod.name"]
			if sp.Error == failing && pod != "" && ValidLabel(pod) && !exact[sp.Service] && !contains(pods, pod) && len(pods) < nearbyLogPods {
				pods = append(pods, pod)
			}
		}
	}
	lines := []LogLine{}
	from, to := t.Start.Add(-2*time.Second), t.Start.Add(time.Duration(t.DurationMs*float64(time.Millisecond))+2*time.Second)
	found := make([][]LogLine, len(pods))
	var wg sync.WaitGroup
	for i, pod := range pods {
		wg.Add(1)
		go func() {
			defer wg.Done()
			selector := "{cluster=" + quote(w.Cluster) + ", project=" + quote(w.Project) + ", " + logSources + ", pod=" + quote(pod) + "}"
			if streams, err := s.lt.LokiStreams(ctx, selector, from, to, 100); err == nil {
				found[i] = toLines(streams)
			}
		}()
	}
	wg.Wait()
	for _, f := range found {
		lines = append(lines, f...)
	}
	sort.SliceStable(lines, func(i, j int) bool { return lines[i].Time.Before(lines[j].Time) })
	return lines
}

// --- RUM (Faro browser events) ---

// Vital is one Web Vital at the 75th percentile, Google's threshold.
type Vital struct {
	Name   string   `json:"name"`
	P75    *float64 `json:"p75"`
	Unit   string   `json:"unit"`
	Rating string   `json:"rating"` // good, needs-improvement, poor
}

// RumEvent is one browser event worth reading (an exception, a failed request).
type RumEvent struct {
	Time    time.Time `json:"time"`
	App     string    `json:"app"`
	Kind    string    `json:"kind"`
	Message string    `json:"message"`
	Page    string    `json:"page"`
	TraceID string    `json:"trace_id"`
	Session string    `json:"session"`
	// Detail is a readable line for the session view: method and path of
	// a request, or the vitals a measurement carried. Never a query string.
	Detail     string   `json:"detail,omitempty"`
	Status     int      `json:"status,omitempty"`
	DurationMs *float64 `json:"duration_ms,omitempty"`
	Browser    string   `json:"browser,omitempty"`
	OS         string   `json:"os,omitempty"`
}

// RUM is the real user monitoring page.
type RUM struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Apps        []string      `json:"apps"`
	Vitals      []Vital       `json:"vitals"`
	Counts      []NameCount   `json:"counts"`
	Activity    []NamedSeries `json:"activity"`
	Exceptions  []RumEvent    `json:"exceptions"`
	Failed      []RumEvent    `json:"failed_requests"`
	// Phase 11.4, Datadog's RUM summary: distinct sessions and page views
	// per step, the Core Web Vitals' p75 per step, the pages with the most
	// browser activity (no query strings), and sessions per browser and OS.
	Sessions   []NamedSeries `json:"sessions"`
	PageViews  []NamedSeries `json:"page_views"`
	VitalTrend []NamedSeries `json:"vital_trend"`
	TopPages   []NameCount   `json:"top_pages"`
	Browsers   []NameCount   `json:"browsers"`
	Systems    []NameCount   `json:"systems"`
	// FailedTotal counts every failed request in the range; Failed lists the latest 50.
	FailedTotal float64 `json:"failed_total"`
	// Problems groups the same error or failing request (rum_problems.go),
	// from the lines since ProblemsSince.
	Problems      []RumProblem `json:"problems"`
	ProblemsSince time.Time    `json:"problems_since"`
	// Pending names the parts still being read: apps, exceptions, failed,
	// pages, sessions, vitals.
	Pending []string `json:"pending,omitempty"`
}

// countsBy reads a vector into counts by one label, largest first; an empty
// label value counts as "unknown".
func countsBy(samples []Sample, label string) []NameCount {
	out := []NameCount{}
	for _, sample := range samples {
		name := sample.Labels[label]
		if name == "" {
			name = "unknown"
		}
		out = append(out, NameCount{Name: name, Count: sample.Value})
	}
	sort.Slice(out, func(i, j int) bool {
		return out[i].Count > out[j].Count || (out[i].Count == out[j].Count && out[i].Name < out[j].Name)
	})
	return out
}

// NameCount is a count by name.
type NameCount struct {
	Name  string  `json:"name"`
	Count float64 `json:"count"`
}

// vitals and their good / poor thresholds (web.dev).
var vitals = []struct {
	name, field, unit string
	good, poor        float64
}{
	{"LCP", "lcp", "ms", 2500, 4000},
	{"INP", "inp", "ms", 200, 500},
	{"CLS", "cls", "", 0.1, 0.25},
	{"FCP", "fcp", "ms", 1800, 3000},
	{"TTFB", "ttfb", "ms", 800, 1800},
}

func rating(v, good, poor float64) string {
	switch {
	case v <= good:
		return "good"
	case v <= poor:
		return "needs-improvement"
	}
	return "poor"
}

// logfmtValue returns key's value from a logfmt line, unquoted.
func logfmtValue(line, key string) string {
	i := strings.Index(" "+line, " "+key+"=")
	if i < 0 {
		return ""
	}
	rest := line[i+len(key)+1:]
	if strings.HasPrefix(rest, `"`) {
		if v, err := strconv.QuotedPrefix(rest); err == nil {
			if u, err := strconv.Unquote(v); err == nil {
				return u
			}
		}
		return strings.Trim(rest, `"`)
	}
	if j := strings.IndexByte(rest, ' '); j >= 0 {
		return rest[:j]
	}
	return rest
}

func (s *Service) RUM(ctx context.Context, w Workspace, r Range) (*RUM, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	key := "rum|" + w.Key() + "|" + r.Key
	// Shared and kept warm (shared.go): a 5 s cache made each beat of the
	// page a cold 2-9 s read on DemoShop (2026-12-10).
	value, err := s.sharedLogStore(ctx, key, r, func(ctx context.Context) (any, error) { return s.rumRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*RUM), nil
}

func (s *Service) rumRead(ctx context.Context, w Workspace, r Range) (*RUM, error) {
	end := s.endOf(r)
	start := end.Add(-r.Duration)
	// kind is structured metadata, not an indexed label: it is filtered in
	// the pipeline, never in the selector. Session replay segments share the
	// stream; they are not browser events and are large, so they never count.
	base := fmt.Sprintf(`{cluster=%s, project=%s, source="rum"} | kind!="replay"`, quote(w.Cluster), quote(w.Project))
	window := promDuration(r.Duration)
	vitalValues := make([][]Sample, len(vitals))
	var (
		counts, apps     []Sample
		activity         []Series
		exceptions, fail []LogStream
		sessions, views  []Series
		pages, browsers  []Sample
		systems          []Sample
		failTotal        []Sample
	)
	step := promDuration(r.Step)
	trend := make([][]Series, 3) // LCP, INP, CLS
	navigation := `kind="event" |~ "faro.performance.navigation|view_changed"`
	var (
		mu   sync.Mutex
		left = map[string]int{} // reads to come, by part of the page
	)
	build := func() *RUM {
		out := s.rumFrom(w, r, end, rumReads{counts: counts, apps: apps, activity: activity, exceptions: exceptions, fail: fail, sessions: sessions, views: views,
			pages: pages, browsers: browsers, systems: systems, failTotal: failTotal, vitals: vitalValues, trend: trend})
		for name := range left {
			out.Pending = append(out.Pending, name)
		}
		sort.Strings(out.Pending)
		return out
	}
	// What each event holds is read from its line: over a month that takes a
	// minute, the counts by kind seconds (2026-12-23). The page is given each
	// part as it lands, after the counts, which say whether there is anything.
	part := func(name string, read func() (func(), error)) func() error {
		left[name]++
		return func() error {
			fill, err := read()
			if err != nil {
				return err
			}
			mu.Lock()
			defer mu.Unlock()
			fill()
			if left[name]--; left[name] == 0 {
				delete(left, name)
				if left["counts"] == 0 && len(left) > 0 {
					publishPart(ctx, build())
				}
			}
			return nil
		}
	}
	counted := []func() error{
		part("counts", func() (func(), error) {
			got, err := s.lt.LokiVector(ctx, fmt.Sprintf(`sum by (kind) (count_over_time(%s [%s]))`, base, window), end)
			return func() { counts = got }, err
		}),
		part("counts", func() (func(), error) {
			got, err := s.lt.LokiMatrix(ctx, fmt.Sprintf(`sum by (kind) (count_over_time(%s [%s]))`, base, promDuration(r.Step)), start, end, r.Step)
			return func() { activity = got }, err
		}),
	}
	funcs := []func() error{
		part("sessions", func() (func(), error) {
			got, err := s.lt.LokiMatrix(ctx, fmt.Sprintf(`count(sum by (session_id) (count_over_time(%s | logfmt | __error__="" | session_id!="" [%s])))`, base, step), start, end, r.Step)
			return func() { sessions = got }, err
		}),
		part("pages", func() (func(), error) {
			got, err := s.lt.LokiMatrix(ctx, fmt.Sprintf(`sum(count_over_time(%s | %s [%s]))`, base, navigation, step), start, end, r.Step)
			return func() { views = got }, err
		}),
		part("pages", func() (func(), error) {
			// Page views per page, like the Page views counter, not every event a page sent.
			got, err := s.lt.LokiVector(ctx, fmt.Sprintf(`topk(30, sum by (page_url) (count_over_time(%s | %s | logfmt | __error__="" | page_url!="" [%s])))`, base, navigation, window), end)
			return func() { pages = got }, err
		}),
		part("sessions", func() (func(), error) {
			got, err := s.lt.LokiVector(ctx, fmt.Sprintf(`count by (browser_name) (sum by (browser_name, session_id) (count_over_time(%s | logfmt | __error__="" | session_id!="" [%s])))`, base, window), end)
			return func() { browsers = got }, err
		}),
		part("sessions", func() (func(), error) {
			got, err := s.lt.LokiVector(ctx, fmt.Sprintf(`count by (browser_os) (sum by (browser_os, session_id) (count_over_time(%s | logfmt | __error__="" | session_id!="" [%s])))`, base, window), end)
			return func() { systems = got }, err
		}),
		part("failed", func() (func(), error) {
			got, err := s.lt.LokiVector(ctx, fmt.Sprintf(`sum(count_over_time(%s | kind="event" | logfmt | __error__="" | event_data_http_response_status_code >= 400 or event_data_responseStatus >= 400 | __error__="" [%s]))`, base, window), end)
			return func() { failTotal = got }, err
		}),
		part("apps", func() (func(), error) {
			// The frontend a line names (app_component) when one key serves several, as the explorer does.
			got, err := s.lt.LokiVector(ctx, fmt.Sprintf(`sum by (service_name, app_component) (count_over_time(%s | logfmt | __error__="" [%s]))`, base, window), end)
			return func() { apps = got }, err
		}),
		part("exceptions", func() (func(), error) {
			got, err := s.lt.LokiStreams(ctx, base+` | kind="exception"`, start, end, rumProblemLines)
			return func() { exceptions = got }, err
		}),
		part("failed", func() (func(), error) {
			// Any request the browser saw fail (fetch, XHR, a document), as the explorer counts them.
			got, err := s.lt.LokiStreams(ctx, base+` | kind="event" | logfmt | event_data_http_response_status_code >= 400 or event_data_responseStatus >= 400`, start, end, rumProblemLines)
			return func() { fail = got }, err
		}),
	}
	for i, v := range vitals[:3] {
		i, v := i, v
		funcs = append(funcs, part("vitals", func() (func(), error) {
			// One p75 over every page's measurements ("by ()"), not the worst page's.
			q := fmt.Sprintf(`quantile_over_time(0.75, %s | kind="measurement" | logfmt | type="web-vitals" | unwrap %s | __error__="" [%s]) by ()`, base, v.field, step)
			got, err := s.lt.LokiMatrix(ctx, q, start, end, r.Step)
			return func() { trend[i] = got }, err
		}))
	}
	for i, v := range vitals {
		i, v := i, v
		funcs = append(funcs, part("vitals", func() (func(), error) {
			q := fmt.Sprintf(`quantile_over_time(0.75, %s | kind="measurement" | logfmt | type="web-vitals" | unwrap %s | __error__="" [%s]) by ()`, base, v.field, window)
			got, err := s.lt.LokiVector(ctx, q, end)
			return func() { vitalValues[i] = got }, err
		}))
	}
	if r.Duration > 7*24*time.Hour && partsWanted(ctx) {
		// Beside the reads of every line these took 24 s of a month, alone 4.
		if err := parallel(counted...); err != nil {
			return nil, err
		}
	} else {
		funcs = append(funcs, counted...)
	}
	if err := parallel(funcs...); err != nil {
		return nil, err
	}
	return build(), nil
}

// rumReads is what rumRead has read so far.
type rumReads struct {
	counts, apps, pages, browsers, systems, failTotal []Sample
	activity, sessions, views                         []Series
	exceptions, fail                                  []LogStream
	vitals                                            [][]Sample
	trend                                             [][]Series // LCP, INP, CLS
}

func (s *Service) rumFrom(w Workspace, r Range, end time.Time, in rumReads) *RUM {
	out := &RUM{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Apps: []string{}, Vitals: []Vital{}, Counts: []NameCount{}, Exceptions: []RumEvent{}, Failed: []RumEvent{},
		Sessions: named(in.sessions, "", 1), PageViews: named(in.views, "", 1), VitalTrend: []NamedSeries{}, TopPages: []NameCount{},
		Browsers: countsBy(in.browsers, "browser_name"), Systems: countsBy(in.systems, "browser_os")}
	for i, series := range in.trend {
		for _, line := range named(series, "", 1) {
			out.VitalTrend = append(out.VitalTrend, NamedSeries{Name: vitals[i].name, Points: line.Points})
		}
	}
	byPage := map[string]float64{}
	for _, sample := range in.pages {
		if page := rumPageURL(sample.Labels["page_url"]); page != "" {
			byPage[page] += sample.Value
		}
	}
	for page, n := range byPage {
		out.TopPages = append(out.TopPages, NameCount{Name: page, Count: n})
	}
	sort.Slice(out.TopPages, func(i, j int) bool {
		return out.TopPages[i].Count > out.TopPages[j].Count || (out.TopPages[i].Count == out.TopPages[j].Count && out.TopPages[i].Name < out.TopPages[j].Name)
	})
	if len(out.TopPages) > 10 {
		out.TopPages = out.TopPages[:10]
	}
	seenApp := map[string]bool{}
	for _, sample := range in.apps {
		name := sample.Labels["service_name"]
		if c := sample.Labels["app_component"]; c != "" && ValidLabel(c) {
			name = c
		}
		if name != "" && !seenApp[name] {
			seenApp[name] = true
			out.Apps = append(out.Apps, name)
		}
	}
	sort.Strings(out.Apps)
	for i, v := range vitals {
		vital := Vital{Name: v.name, Unit: v.unit}
		best := -1.0
		for _, sample := range in.vitals[i] {
			if n := number(sample.Value); n != nil && *n > best {
				best = *n
			}
		}
		if best >= 0 {
			vital.P75 = &best
			vital.Rating = rating(best, v.good, v.poor)
		}
		out.Vitals = append(out.Vitals, vital)
	}
	for _, sample := range in.failTotal {
		out.FailedTotal += sample.Value
	}
	if n := float64(len(out.Failed)); n > out.FailedTotal {
		out.FailedTotal = n
	}
	for _, sample := range in.counts {
		out.Counts = append(out.Counts, NameCount{Name: sample.Labels["kind"], Count: sample.Value})
	}
	sort.Slice(out.Counts, func(i, j int) bool { return out.Counts[i].Name < out.Counts[j].Name })
	out.Activity = named(in.activity, "kind", 1)
	event := func(stream LogStream, entry LogEntry, kind, message string) RumEvent {
		page := logfmtValue(entry.Line, "page_url")
		if page == "" {
			page = logfmtValue(entry.Line, "event_data_url.full")
		}
		trace := logfmtValue(entry.Line, "traceID")
		if trace == "" {
			trace = logfmtValue(entry.Line, "trace_id")
		}
		session := logfmtValue(entry.Line, "session_id")
		if session == "" {
			session = logfmtValue(entry.Line, "event_data_session.id")
		}
		return RumEvent{Time: entry.Time, App: rumApp(stream.Labels["service_name"], entry.Line), Kind: kind, Message: message, Page: page, TraceID: trace, Session: session}
	}
	for _, stream := range in.exceptions {
		for _, entry := range stream.Lines {
			message := logfmtValue(entry.Line, "value")
			if t := logfmtValue(entry.Line, "type"); t != "" {
				message = t + ": " + message
			}
			out.Exceptions = append(out.Exceptions, event(stream, entry, "exception", message))
		}
	}
	for _, stream := range in.fail {
		for _, entry := range stream.Lines {
			status := firstRumField(entry.Line, "event_data_http.response.status_code", "event_data_http_response_status_code", "event_data_responseStatus")
			method := firstRumField(entry.Line, "event_data_http.request.method", "event_data_http_request_method")
			ev := event(stream, entry, "fetch", strings.TrimSpace(strings.TrimSpace(method+" → "+status)))
			if strings.HasPrefix(ev.Message, "→ ") {
				ev.Message = "HTTP " + status
			}
			ev.Status, _ = strconv.Atoi(status)
			ev.Detail, _ = rumEventDetail(entry.Line, "event")
			out.Failed = append(out.Failed, ev)
		}
	}
	for _, list := range []*[]RumEvent{&out.Exceptions, &out.Failed} {
		sort.SliceStable(*list, func(i, j int) bool { return (*list)[i].Time.After((*list)[j].Time) })
		*list = (*list)[:min(len(*list), rumEventsListed)]
	}
	out.Problems, out.ProblemsSince = rumProblems(in.exceptions, in.fail, end.Add(-r.Duration), end)
	return out
}
