package artemis

import (
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math"
	"net/url"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Phase 10.6: Database Monitoring's query page, after Datadog's — the
// samples the database agent took of one normalized query (when it ran,
// how long, what it waited on), its latest explain plan, and the wait events
// it spent time in. Everything comes from the db-o11y lines in Loki, under
// the workspace's own cluster and project labels. Client addresses are never
// read into the answer.

// QuerySample is one observation of a running query.
type QuerySample struct {
	Time       time.Time `json:"time"`
	Database   string    `json:"database"`
	User       string    `json:"user"`
	State      string    `json:"state"`
	DurationMs *float64  `json:"duration_ms"`
	WaitEvent  string    `json:"wait_event"`
	// TraceID and SpanID name the span that ran this execution, when the
	// service put a sqlcommenter traceparent in the statement (agent 0.18.1,
	// PostgreSQL and MySQL); empty otherwise.
	TraceID string `json:"trace_id,omitempty"`
	SpanID  string `json:"span_id,omitempty"`
}

var spanIDPattern = regexp.MustCompile(`^[0-9a-f]{16}$`)

// sampleTrace is the trace and span of a query_sample line, when both are well formed.
func sampleTrace(line string) (traceID, spanID string) {
	traceID, spanID = logfmtValue(line, "trace_id"), logfmtValue(line, "span_id")
	if !traceIDPattern.MatchString(traceID) || !spanIDPattern.MatchString(spanID) {
		return "", ""
	}
	return traceID, spanID
}

// QueryDetail is the database query page.
type QueryDetail struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	QueryID     string        `json:"query_id"`
	Text        string        `json:"text"`
	Samples     []QuerySample `json:"samples"`
	Waits       []NameCount   `json:"waits"`
	// WaitUnit is "ms" when Waits counts time waited, "samples" when it counts sightings.
	WaitUnit string `json:"wait_unit"`
	// Plan is the latest explain plan as the agent produced it (a JSON tree
	// of operation, details and children); null when none was taken.
	Plan     json.RawMessage `json:"plan"`
	PlanTime *time.Time      `json:"plan_time"`
	// Plans are the distinct plan shapes the agent saw for the query over
	// the past 7 days, newest first; more than one means the plan changed.
	Plans []PlanVersion `json:"plans"`
	// Services sent a statement matching Text (spans per service, by text,
	// over the range up to 7 days); empty when none matched or traces
	// carry no statements.
	Services []NameCount `json:"services"`
	// CommentedService is the service the statement's sqlcommenter comment
	// names (dd-trace's ddps, OpenTelemetry's service or application), read
	// from the text when no traced span matched it.
	CommentedService string `json:"commented_service,omitempty"`
	// Metrics is the query's pg_stat_statements over the range, Datadog's
	// per-query charts: calls_per_sec, mean_ms, rows_per_call,
	// time_ms_per_sec and block_read_ms_per_sec, each summed over the
	// instances and databases that ran it.
	Metrics []NamedSeries `json:"metrics"`
}

const maxQuerySamples = 200

// planHistory is how far back plans are read; maxPlanLines bounds the lines.
const (
	planHistory  = 7 * 24 * time.Hour
	maxPlanLines = 1000
)

// PlanVersion is one plan shape of a query.
type PlanVersion struct {
	// Signature identifies the shape: operations, joins, relations, indexes
	// and conditions, without the estimates that move with statistics.
	Signature string          `json:"signature"`
	FirstSeen time.Time       `json:"first_seen"`
	LastSeen  time.Time       `json:"last_seen"`
	Count     int             `json:"count"`
	Cost      *float64        `json:"cost"`
	Plan      json.RawMessage `json:"plan"`
}

// planShape drops the estimates from a plan node, recursively.
func planShape(node any) any {
	m, ok := node.(map[string]any)
	if !ok {
		return node
	}
	out := map[string]any{}
	for k, v := range m {
		switch k {
		case "details":
			if d, ok := v.(map[string]any); ok {
				kept := map[string]any{}
				for dk, dv := range d {
					if !strings.HasPrefix(dk, "estimated") && !strings.HasPrefix(dk, "actual") {
						kept[dk] = dv
					}
				}
				out[k] = kept
			}
		case "children", "plans":
			if list, ok := v.([]any); ok {
				shaped := make([]any, len(list))
				for i, c := range list {
					shaped[i] = planShape(c)
				}
				out[k] = shaped
			}
		default:
			out[k] = v
		}
	}
	return out
}

func planSignature(plan json.RawMessage) string {
	var tree any
	if json.Unmarshal(plan, &tree) != nil {
		return ""
	}
	encoded, _ := json.Marshal(planShape(tree))
	sum := sha256.Sum256(encoded)
	return hex.EncodeToString(sum[:6])
}

// planCost is the plan's estimated total: the agent writes each node's own
// cost (its total less its children's), so the total is their sum.
func planCost(plan json.RawMessage) *float64 {
	var root any
	if json.Unmarshal(plan, &root) != nil {
		return nil
	}
	total, found := 0.0, false
	var walk func(node any)
	walk = func(node any) {
		m, ok := node.(map[string]any)
		if !ok {
			return
		}
		if d, ok := m["details"].(map[string]any); ok {
			if c, ok := d["estimatedCost"].(float64); ok {
				total, found = total+c, true
			}
		}
		for _, key := range []string{"children", "plans"} {
			if list, ok := m[key].([]any); ok {
				for _, c := range list {
					walk(c)
				}
			}
		}
	}
	walk(root)
	if !found {
		return nil
	}
	return &total
}

// planVersions groups the agent's plan lines by shape, newest first; each
// version keeps its newest plan.
func planVersions(streams []LogStream) []PlanVersion {
	by := map[string]*PlanVersion{}
	for _, stream := range streams {
		for _, e := range stream.Lines {
			raw, err := base64.StdEncoding.DecodeString(logfmtValue(e.Line, "explain_plan_output"))
			if err != nil || len(raw) > 256<<10 || !json.Valid(raw) {
				continue
			}
			var line struct {
				Plan json.RawMessage `json:"plan"`
			}
			if json.Unmarshal(raw, &line) != nil || len(line.Plan) == 0 || string(line.Plan) == "null" {
				continue
			}
			sig := planSignature(line.Plan)
			if sig == "" {
				continue
			}
			at := e.Time.UTC()
			v, ok := by[sig]
			if !ok {
				by[sig] = &PlanVersion{Signature: sig, FirstSeen: at, LastSeen: at, Count: 1, Cost: planCost(line.Plan), Plan: line.Plan}
				continue
			}
			v.Count++
			if at.Before(v.FirstSeen) {
				v.FirstSeen = at
			}
			if at.After(v.LastSeen) {
				v.LastSeen, v.Cost, v.Plan = at, planCost(line.Plan), line.Plan
			}
		}
	}
	out := make([]PlanVersion, 0, len(by))
	for _, v := range by {
		out = append(out, *v)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].LastSeen.After(out[j].LastSeen) })
	return out
}

// parseDurationText reads "613µs" / "108.663ms" / "1.2s" as milliseconds.
func parseDurationText(text string) *float64 {
	text = strings.TrimSpace(text)
	if text == "" {
		return nil
	}
	d, err := time.ParseDuration(strings.ReplaceAll(text, "µ", "u"))
	if err != nil {
		return nil
	}
	ms := float64(d) / float64(time.Millisecond)
	return &ms
}

// QueryDetailOf reads one query's samples, waits and explain plan.
func (s *Service) QueryDetailOf(ctx context.Context, w Workspace, r Range, queryID string) (*QueryDetail, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	if !isQueryID(queryID) {
		return nil, ErrInvalidQuery
	}
	key := fmt.Sprintf("db-query|%s|%s|%s", w.Key(), r.Key, queryID)
	if value, ok := s.cached(key); ok {
		return value.(*QueryDetail), nil
	}
	end := s.endOf(r)
	base := fmt.Sprintf(`{cluster=%s, project=%s, source="dbo"}`, quote(w.Cluster), quote(w.Project))
	id := quote(queryID)
	var samples, waits, plans []LogStream
	err := parallel(
		func() (err error) {
			samples, err = s.lt.LokiStreams(ctx, base+` | op="query_sample" | logfmt | queryid=`+id, end.Add(-r.Duration), end, maxQuerySamples)
			return
		},
		func() (err error) {
			waits, err = s.lt.LokiStreams(ctx, base+` | op="wait_event" | logfmt | queryid=`+id, end.Add(-r.Duration), end, 500)
			return
		},
		func() (err error) {
			// Plans are taken about once a minute at most; a week of them
			// (newest first, bounded) gives the plan history.
			plans, err = s.lt.LokiStreams(ctx, base+` | op="explain_plan_output" | logfmt | digest=`+id, end.Add(-planHistory), end, maxPlanLines)
			return
		},
	)
	if err != nil {
		return nil, err
	}
	out := &QueryDetail{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), QueryID: queryID, Samples: []QuerySample{}, Waits: []NameCount{}}
	if out.Metrics, err = s.queryMetricSeries(ctx, w, r, queryID); err != nil {
		return nil, err
	}
	out.Text = s.statementTexts(ctx, w, []string{queryID})[queryID]
	if out.Services = s.queryServices(ctx, w, r, end, out.Text); out.Services == nil {
		out.Services = []NameCount{}
	}
	out.CommentedService = commentedService(out.Text)
	for _, stream := range samples {
		for _, e := range stream.Lines {
			trace, span := sampleTrace(e.Line)
			out.Samples = append(out.Samples, QuerySample{Time: e.Time, Database: logfmtValue(e.Line, "datname"), User: logfmtValue(e.Line, "user"),
				State: logfmtValue(e.Line, "state"), DurationMs: parseDurationText(logfmtValue(e.Line, "query_time")), WaitEvent: logfmtValue(e.Line, "wait_event_name"),
				TraceID: trace, SpanID: span})
		}
	}
	sort.Slice(out.Samples, func(i, j int) bool { return out.Samples[i].Time.After(out.Samples[j].Time) })
	if len(out.Samples) > maxQuerySamples {
		out.Samples = out.Samples[:maxQuerySamples]
	}
	// Time waited per event; when no line carries a wait time above zero
	// (PostgreSQL's activity samples only name the event), how often each
	// event was seen, so the list is not a column of "0 ms".
	waited, seen := map[string]float64{}, map[string]float64{}
	total := 0.0
	for _, stream := range waits {
		for _, e := range stream.Lines {
			name := logfmtValue(e.Line, "wait_event_name")
			if name == "" {
				continue
			}
			seen[name]++
			if ms := parseDurationText(logfmtValue(e.Line, "wait_time")); ms != nil {
				waited[name] += *ms
				total += *ms
			}
		}
	}
	out.WaitUnit = "ms"
	if total <= 0 {
		waited, out.WaitUnit = seen, "samples"
	}
	for name, v := range waited {
		if v > 0 {
			out.Waits = append(out.Waits, NameCount{Name: name, Count: v})
		}
	}
	sort.Slice(out.Waits, func(i, j int) bool { return out.Waits[i].Count > out.Waits[j].Count })
	out.Plans = planVersions(plans)
	if len(out.Plans) > 0 {
		latest := out.Plans[0]
		at := latest.LastSeen
		out.Plan, out.PlanTime = latest.Plan, &at
	}
	s.remember(key, out)
	return out, nil
}

// queryMetricSeries is one query's charts. queryID is already checked: a
// query id or a MySQL digest.
func (s *Service) queryMetricSeries(ctx context.Context, w Workspace, r Range, queryID string) ([]NamedSeries, error) {
	pgExtra := []string{"queryid=" + quote(queryID), `user!="artemis_monitor"`}
	sum := func(metric string) string { return statementSum("", metric, w, r.Window, pgExtra, queryID) }
	b := s.newBatch(ctx, r)
	b.rangeQuery("calls_per_sec", sum("pg_stat_statements_calls_total"))
	b.rangeQuery("time_ms_per_sec", "1000 * "+sum("pg_stat_statements_seconds_total"))
	b.rangeQuery("mean_ms", fmt.Sprintf("1000 * %s / (%s > 0)", sum("pg_stat_statements_seconds_total"), sum("pg_stat_statements_calls_total")))
	b.rangeQuery("rows_per_call", fmt.Sprintf("%s / (%s > 0)", sum("pg_stat_statements_rows_total"), sum("pg_stat_statements_calls_total")))
	b.rangeQuery("block_read_ms_per_sec", "1000 * "+sum("pg_stat_statements_block_read_seconds_total"))
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := []NamedSeries{}
	for _, name := range []string{"calls_per_sec", "mean_ms", "rows_per_call", "time_ms_per_sec", "block_read_ms_per_sec"} {
		for _, series := range named(b.series[name], "", 1) {
			out = append(out, NamedSeries{Name: name, Points: series.Points})
		}
	}
	return out, nil
}

// Phase 11.8: Database Monitoring's Query Metrics — every normalized query
// the workspace's databases ran in the range, sortable by total time, average
// latency, calls and rows, with each query's time over the range.

// QueryMetricRow is one normalized query with its time per second.
type QueryMetricRow struct {
	StatementRow
	// TimeMsPerSec is how many milliseconds per second the query kept the
	// database busy over the range (Datadog's "total time" as a rate).
	TimeMsPerSec *float64 `json:"time_ms_per_sec"`
	Trend        []Point  `json:"trend"`
}

// QueryMetrics is the Query Metrics page.
type QueryMetrics struct {
	Workspace   Workspace        `json:"workspace"`
	Range       string           `json:"range"`
	GeneratedAt time.Time        `json:"generated_at"`
	Queries     []QueryMetricRow `json:"queries"`
	Truncated   bool             `json:"truncated"`
}

// maxQueryMetrics bounds the list; maxQueryTrends the queries that get a
// trend; maxMatchQueries those a span is matched with (an agent sends 2000 an instance).
const (
	maxQueryMetrics = 200
	maxQueryTrends  = 50
	maxMatchQueries = 2000
)

func (s *Service) QueryMetricsOf(ctx context.Context, w Workspace, r Range) (*QueryMetrics, error) {
	key := "db-queries|" + w.Key() + "|" + r.Key
	// Shared, not kept warm: on a 5 s cache each load re-read 2-6 s of
	// statement metrics (2026-12-10).
	value, err := s.shared(withoutWarming(ctx), key, r, func(ctx context.Context) (any, error) { return s.queryMetricsRead(ctx, w, r, maxQueryMetrics) })
	if err != nil {
		return nil, err
	}
	return value.(*QueryMetrics), nil
}

// matchableQueries is every query a span is looked up in: past the page's
// busiest 200, since a request's query is mostly a cheap one.
func (s *Service) matchableQueries(ctx context.Context, w Workspace, r Range) (*QueryMetrics, error) {
	value, err := s.shared(withoutWarming(ctx), "db-match|"+w.Key()+"|"+r.Key, r, func(ctx context.Context) (any, error) { return s.queryMetricsRead(ctx, w, r, maxMatchQueries) })
	if err != nil {
		return nil, err
	}
	return value.(*QueryMetrics), nil
}

func (s *Service) queryMetricsRead(ctx context.Context, w Workspace, r Range, limit int) (*QueryMetrics, error) {
	stmt := "db_instance, datname, queryid"
	app := []string{`user!="artemis_monitor"`}
	rateBy := func(metric string, window time.Duration) string {
		return statementSum(stmt, metric, w, window, app, "")
	}
	b := s.newBatch(ctx, r)
	// The table is the whole range, as its title says: rates over r.Duration, not the
	// trend's per-point window (5m at 1h, 2h at 7d), which made 1h, 24h and 7d read the same last minutes.
	whole := r.Duration
	// A statement that ran once shows no growth yet: the page leaves it out, a
	// span that ran it is matched all the same.
	ran := " > 0"
	if limit > maxQueryMetrics {
		ran = ""
	}
	b.instant("time", fmt.Sprintf("topk(%d, %s%s)", limit+1, rateBy("pg_stat_statements_seconds_total", whole), ran))
	b.instant("total", statementSum("db_instance", "pg_stat_statements_seconds_total", w, whole, app, ""))
	b.instant("calls", rateBy("pg_stat_statements_calls_total", whole))
	b.instant("rows", rateBy("pg_stat_statements_rows_total", whole))
	if limit <= maxQueryMetrics { // the page's rows are drawn with a trend, a match is not
		b.rangeQuery("trend", fmt.Sprintf("topk(%d, %s > 0)", maxQueryTrends, rateBy("pg_stat_statements_seconds_total", r.Window)))
	}
	if err := b.wait(); err != nil {
		return nil, err
	}
	keyOf := func(l map[string]string) string { return l["db_instance"] + "/" + l["datname"] + "/" + l["queryid"] }
	index := func(name string) map[string]float64 {
		out := map[string]float64{}
		for _, sample := range b.samples[name] {
			out[keyOf(sample.Labels)] = sample.Value
		}
		return out
	}
	calls, rows := index("calls"), index("rows")
	totals := map[string]float64{}
	for _, sample := range b.samples["total"] {
		totals[sample.Labels["db_instance"]] = sample.Value
	}
	trends := map[string][]Point{}
	for _, series := range b.series["trend"] {
		points := make([]Point, 0, len(series.Points))
		for _, p := range series.Points {
			if !math.IsNaN(p.V) && !math.IsInf(p.V, 0) {
				points = append(points, Point{T: p.T, V: p.V * 1000})
			}
		}
		trends[keyOf(series.Labels)] = points
	}
	out := &QueryMetrics{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Queries: []QueryMetricRow{}}
	for _, sample := range b.samples["time"] {
		k := keyOf(sample.Labels)
		row := QueryMetricRow{StatementRow: StatementRow{Instance: sample.Labels["db_instance"], Database: sample.Labels["datname"], QueryID: sample.Labels["queryid"],
			CallsPerSec: lookup(calls, k)}, TimeMsPerSec: number(sample.Value * 1000), Trend: trends[k]}
		if c := calls[k]; c > 0 {
			row.MeanMs = number(1000 * sample.Value / c)
			row.RowsPerCall = number(rows[k] / c)
		}
		if total := totals[sample.Labels["db_instance"]]; total > 0 {
			row.TimeShare = number(100 * sample.Value / total)
		}
		if row.Trend == nil {
			row.Trend = []Point{}
		}
		out.Queries = append(out.Queries, row)
	}
	sort.Slice(out.Queries, func(i, j int) bool { return *out.Queries[i].TimeMsPerSec > *out.Queries[j].TimeMsPerSec })
	if len(out.Queries) > limit {
		out.Queries, out.Truncated = out.Queries[:limit], true
	}
	ids := make([]string, 0, len(out.Queries))
	for _, q := range out.Queries {
		ids = append(ids, q.QueryID)
	}
	// A match reads the older texts itself, only of the queries it needs.
	read := s.statementTexts
	if limit > maxQueryMetrics {
		read = s.recentStatementTexts
	}
	texts := read(ctx, w, ids)
	for i := range out.Queries {
		out.Queries[i].Text = texts[out.Queries[i].QueryID]
	}
	return out, nil
}

var sqlCommentService = regexp.MustCompile(`/\*[^*]*?\b(?:ddps|service|application)='([^']{1,128})'`)

// commentedService is the service a sqlcommenter comment in the statement
// names, URL-unescaped ("" when there is none).
func commentedService(text string) string {
	m := sqlCommentService.FindStringSubmatch(text)
	if m == nil {
		return ""
	}
	if v, err := url.QueryUnescape(m[1]); err == nil {
		return v
	}
	return m[1]
}
