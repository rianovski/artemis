package artemis

import (
	"context"
	"crypto/sha1"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"net/url"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"
)

// Phase 4: error tracking. Datadog groups APM errors into issues; this does
// the same from the traces Artemis keeps, with TraceQL metrics: an issue is one
// service + operation + status message + HTTP status, counted per span.

// tempoMetricsMax is the longest range Tempo's TraceQL metrics accept (the
// hub's query_frontend.metrics.max_duration; it was 24 hours before hub chart
// 1.6.7). A longer range is cut to its newest part and says so (capped).
const tempoMetricsMax = 7 * 24 * time.Hour

// spanMetricsFirst is the range past which the error counts are read from the
// error span metrics Prometheus keeps before asking Tempo.
const spanMetricsFirst = 24 * time.Hour

// tempoExemplars is how many traces a metrics query names per series: an
// issue whose search finds nothing still has the traces it was counted from.
const tempoExemplars = 20

// TempoMetrics runs a TraceQL metrics query over a range.
func (c *Client) TempoMetrics(ctx context.Context, traceQL string, start, end time.Time, step time.Duration) ([]Series, error) {
	start = eventStart(start, end)
	params := url.Values{"q": {traceQL}, "start": {strconv.FormatInt(start.Unix(), 10)}, "end": {strconv.FormatInt(end.Unix(), 10)},
		"step": {strconv.FormatInt(int64(step/time.Second), 10)}, "exemplars": {strconv.Itoa(tempoExemplars)}}
	var decoded struct {
		Series []struct {
			Exemplars []struct {
				Labels []struct {
					Key   string                     `json:"key"`
					Value map[string]json.RawMessage `json:"value"`
				} `json:"labels"`
				TimestampMs string `json:"timestampMs"`
			} `json:"exemplars"`
			Labels []struct {
				Key   string                     `json:"key"`
				Value map[string]json.RawMessage `json:"value"`
			} `json:"labels"`
			Samples []struct {
				TimestampMs string  `json:"timestampMs"`
				Value       float64 `json:"value"`
			} `json:"samples"`
		} `json:"series"`
	}
	if err := c.getJSON(ctx, c.sibling("tempo")+"/api/metrics/query_range?"+params.Encode(), &decoded); err != nil {
		return nil, err
	}
	out := make([]Series, 0, len(decoded.Series))
	for _, s := range decoded.Series {
		labels := map[string]string{}
		for _, l := range s.Labels {
			for _, raw := range l.Value {
				var text string
				if json.Unmarshal(raw, &text) != nil {
					text = strings.Trim(string(raw), `"`)
				}
				labels[l.Key] = text
			}
		}
		points := make([]Point, 0, len(s.Samples))
		for _, p := range s.Samples {
			ms, _ := strconv.ParseInt(p.TimestampMs, 10, 64)
			points = append(points, Point{T: ms / 1000, V: p.Value})
		}
		var exemplars []Exemplar
		for _, e := range s.Exemplars {
			for _, l := range e.Labels {
				if l.Key != "trace:id" {
					continue
				}
				var id string
				for _, raw := range l.Value {
					_ = json.Unmarshal(raw, &id)
				}
				if ValidTraceID(id) {
					ms, _ := strconv.ParseInt(e.TimestampMs, 10, 64)
					exemplars = append(exemplars, Exemplar{TraceID: strings.ToLower(id), T: ms / 1000})
				}
			}
		}
		out = append(out, Series{Labels: labels, Points: points, Exemplars: exemplars})
	}
	// A bucket that ends after end is incomplete (Tempo pads it with zero).
	return trimSeries(out, end.Add(-step).Unix()), nil
}

func traceQLWorkspace(w Workspace) string {
	return "resource.k8s.cluster.name=" + quote(w.Cluster) + " && resource.artemis.project=" + quote(w.Project)
}

// Issue is one group of errors.
type Issue struct {
	ID         string    `json:"id"`
	Service    string    `json:"service"`
	Operation  string    `json:"operation"`
	Message    string    `json:"message"`
	HTTPStatus string    `json:"http_status"`
	Count      int       `json:"count"`
	FirstSeen  time.Time `json:"first_seen"`
	LastSeen   time.Time `json:"last_seen"`
	Points     []Point   `json:"points"`
	// SinceCoverage is true when first_seen is the start of the measured data
	// (covered_from): the issue was seen since measuring began, which says
	// nothing about when it appeared, so it is not a new issue.
	SinceCoverage bool `json:"since_coverage,omitempty"`
}

// Errors is the error tracking page.
type Errors struct {
	Workspace   Workspace `json:"workspace"`
	Range       string    `json:"range"`
	GeneratedAt time.Time `json:"generated_at"`
	// Capped is true when the page covers the newest 7 days of a longer range.
	Capped bool `json:"capped"`
	// CoveredFrom is set when the trace store has data only from then on: the
	// counts and points start there, and nothing before it is counted as zero.
	CoveredFrom *time.Time `json:"covered_from,omitempty"`
	// measured is true when the store held data for the range (or covered_from
	// says where it begins): without it an empty page may mean nothing was
	// kept, not that nothing failed.
	measured bool
	Total    int     `json:"total"`
	Services int     `json:"services"`
	Issues   []Issue `json:"issues"`
	// TracerNoise counts errors left out because they were another tracer
	// failing to reach its own agent (tracer_noise.go).
	TracerNoise int `json:"tracer_noise,omitempty"`
}

const (
	issueService   = "resource.service.name"
	issueOperation = "name"
	issueMessage   = "statusMessage"
	issueStatus    = statusCodeOldKey
)

func issueID(service, operation, message, status string) string {
	sum := sha1.Sum([]byte(service + "\x00" + operation + "\x00" + message + "\x00" + status))
	return hex.EncodeToString(sum[:6])
}

func (s *Service) Errors(ctx context.Context, w Workspace, r Range) (*Errors, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	key := "errors|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.errorsRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Errors), nil
}

func (s *Service) errorsRead(ctx context.Context, w Workspace, r Range) (*Errors, error) {
	end := s.endOf(r)
	var series []Series
	var err error
	span, step, capped := capSpan(r)
	fromMetrics := false
	if r.Duration > spanMetricsFirst {
		// Over a long range the counts come from the error span metrics,
		// which Prometheus (and its long-term store) keeps.
		series, err = s.errorCounts(ctx, w, r, end, "")
		fromMetrics = err == nil && len(series) > 0
	}
	if err == nil && !fromMetrics {
		series, err = s.lt.TempoMetrics(ctx, s.issueQuery(w), end.Add(-span), end, step)
	} else if fromMetrics {
		span, step, capped = r.Duration, r.Step, false
	}
	if err != nil {
		return nil, err
	}
	var cov *time.Time
	var measured bool
	if fromMetrics {
		cov, measured = s.spanMetricsMeasured(ctx, w, end.Add(-span), end)
	} else {
		cov, measured = s.tempoMeasured(ctx, w, end.Add(-span), end)
	}
	covered := coverageNote(cov, end.Add(-span), step)
	if covered != nil {
		series = trimBefore(series, covered.Unix())
	}
	out := &Errors{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Capped: capped, CoveredFrom: covered, measured: measured, Issues: []Issue{}}
	services := map[string]bool{}
	for _, se := range series {
		l := se.Labels
		issue := Issue{Service: l[issueService], Operation: l[issueOperation], Message: l[issueMessage], HTTPStatus: statusCodeOf(l), Points: []Point{}}
		if issue.Service == "" && issue.Operation == "" {
			continue
		}
		if tracerNoise(issue.Operation, issue.Message) {
			out.TracerNoise += sumPoints(se.Points)
			continue
		}
		issue.ID = issueID(issue.Service, issue.Operation, issue.Message, issue.HTTPStatus)
		for _, p := range se.Points {
			if p.V <= 0 {
				issue.Points = append(issue.Points, Point{T: p.T})
				continue
			}
			issue.Count += int(p.V + 0.5)
			at := time.Unix(p.T, 0).UTC()
			if issue.FirstSeen.IsZero() {
				issue.FirstSeen = at
			}
			issue.LastSeen = at
			issue.Points = append(issue.Points, p)
		}
		if issue.Count == 0 {
			continue
		}
		// Seen in the range's first bucket: it was there when the range began and
		// may be much older (Age read "1h" on a 1-hour range for a week-old issue).
		rangeStart := end.Add(-span)
		issue.SinceCoverage = seenSince(issue.FirstSeen, covered, step) || !issue.FirstSeen.After(rangeStart.Add(step))
		services[issue.Service] = true
		out.Total += issue.Count
		out.Issues = append(out.Issues, issue)
	}
	// An issue whose error counter already stood above zero when the range began
	// happened before it: not new (107 of 519 "new" issues at 24h were days old).
	if before := s.errorsBefore(ctx, w, end.Add(-span)); len(before) > 0 {
		for i := range out.Issues {
			is := &out.Issues[i]
			if before[issueID(is.Service, is.Operation, is.Message, is.HTTPStatus)] {
				is.SinceCoverage = true
			}
		}
	}
	markGapStart(out.Issues, end.Add(-span), step)
	sort.Slice(out.Issues, func(i, j int) bool {
		if out.Issues[i].Count != out.Issues[j].Count {
			return out.Issues[i].Count > out.Issues[j].Count
		}
		return out.Issues[i].ID < out.Issues[j].ID
	})
	out.Services = len(services)
	return out, nil
}

func (s *Service) issueQuery(w Workspace) string {
	// Spans carry the status under the current name (http.response.status_code,
	// what the agent and SDKs send) or the old one; group by both.
	return fmt.Sprintf("{ %s && status=error } | count_over_time() by (%s, %s, %s, %s, %s)", traceQLWorkspace(w), issueService, issueOperation, issueMessage, statusCodeKey, issueStatus)
}

// errorMetric counts error spans per service, operation, status message
// (its first 200 characters) and HTTP status; the hub derives it from the
// traces it receives.
const errorMetric = "traces_errors_calls_total"

// errorCounts reads errors per issue and step from the error span metrics,
// labelled as TempoMetrics labels them; match narrows them to one issue.
// errorsBefore is the set of issue IDs whose error counter was above zero in
// the week before at. Span metrics drop a quiet issue's series, so an hour
// before the range found 16 of the 93 issues the 7-day view dates earlier. A failed read is an empty set: issues stay as measured.
func (s *Service) errorsBefore(ctx context.Context, w Workspace, at time.Time) map[string]bool {
	sel := fmt.Sprintf("{k8s_cluster_name=%s,artemis_project=%s}", quote(w.Cluster), quote(w.Project))
	samples, err := s.q.Query(ctx, fmt.Sprintf("max by (service_name, span_name, artemis_error_message, http_status_code) (max_over_time(%s%s[7d])) > 0", errorMetric, sel), at)
	if err != nil {
		return nil
	}
	out := make(map[string]bool, len(samples))
	for _, sample := range samples {
		l := sample.Labels
		out[issueID(l["service_name"], l["span_name"], l["artemis_error_message"], l["http_status_code"])] = true
	}
	return out
}

func (s *Service) errorCounts(ctx context.Context, w Workspace, r Range, end time.Time, match string) ([]Series, error) {
	sel := fmt.Sprintf("{k8s_cluster_name=%s,artemis_project=%s%s}", quote(w.Cluster), quote(w.Project), match)
	expr := fmt.Sprintf("sum by (service_name, span_name, artemis_error_message, http_status_code) (increase(%s%s[%s])) > 0", errorMetric, sel, promDuration(r.Step))
	series, err := s.q.QueryRange(ctx, expr, end.Add(-r.Duration), end, r.Step)
	if err != nil {
		return nil, err
	}
	for i := range series {
		l := series[i].Labels
		series[i].Labels = map[string]string{issueService: l["service_name"], issueOperation: l["span_name"], issueMessage: l["artemis_error_message"],
			issueStatus: l["http_status_code"]}
	}
	return series, nil
}

// IssueRef names an issue for its sample traces.
type IssueRef struct {
	Service    string
	Operation  string
	Message    string
	HTTPStatus string
}

var httpStatusPattern = regexp.MustCompile(`^[1-5][0-9]{2}$`)

// maxIssueMessage is the longest status message an issue can be opened by:
// Artemis traces refuses TraceQL string literals over 4096 bytes.
const maxIssueMessage = 4096

// Validate checks the reference before it becomes TraceQL.
func (i IssueRef) Validate() error {
	if !ValidLabel(i.Service) {
		return errors.New("invalid service")
	}
	if i.Operation == "" || len(i.Operation) > 300 || strings.ContainsAny(i.Operation, "\n\r") || !validIssueMessage(i.Message) {
		return errors.New("invalid issue")
	}
	if i.HTTPStatus != "" && !httpStatusPattern.MatchString(i.HTTPStatus) {
		return errors.New("invalid status")
	}
	return nil
}

// validIssueMessage accepts a status message as the issue list gives it.
// Messages span lines (a Mongo E11000 with "Mongoose Error Code" under it, a
// stack trace), so newlines and tabs are allowed: quote writes them as \n, \r
// and \t, which Artemis (a JSON string) and PromQL/Tempo (Go escapes) both
// read. Other control characters are refused, since quote writes them as \x..
// or \a/\v, which a JSON string cannot hold.
func validIssueMessage(message string) bool {
	if len(message) > maxIssueMessage || !utf8.ValidString(message) {
		return false
	}
	for _, r := range message {
		if (r < 0x20 && r != '\n' && r != '\r' && r != '\t') || r == 0x7f {
			return false
		}
	}
	return true
}

// IssueSamples lists the newest traces of one issue.
func (s *Service) IssueSamples(ctx context.Context, w Workspace, r Range, i IssueRef) (*Traces, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	if err := i.Validate(); err != nil {
		return nil, err
	}
	parts := []string{traceQLWorkspace(w), "status=error", "resource.service.name=" + quote(i.Service), "name=" + quote(i.Operation),
		"statusMessage=" + quote(i.Message)}
	if i.HTTPStatus != "" {
		parts = append(parts, statusCondition(i.HTTPStatus))
	}
	end := s.endOf(r)
	found, err := s.lt.TempoSearch(ctx, "{ "+strings.Join(parts, " && ")+" }", end.Add(-r.Duration), end, 20)
	if err != nil {
		return nil, err
	}
	sort.Slice(found, func(a, b int) bool { return found[a].Start.After(found[b].Start) })
	return &Traces{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Traces: found}, nil
}

// statusCondition matches an HTTP status under either attribute name; code is
// already checked to be three digits.
func statusCondition(code string) string {
	return "(" + statusCodeKey + "=" + code + " || " + statusCodeOldKey + "=" + code + ")"
}

// markGapStart: when several distinct issues all first appear at the same
// step, after a stretch where nothing failed at all, the store most likely
// lost or had not yet received the earlier data (a restart, an ingest gap):
// many unrelated failures do not start in the same minute. Those issues were
// seen since the data resumed, which says nothing about when they began, so
// they are not "new". One or two issues starting together still count as new.
func markGapStart(issues []Issue, rangeStart time.Time, step time.Duration) {
	const together = 3
	var first time.Time
	for _, is := range issues {
		if first.IsZero() || is.FirstSeen.Before(first) {
			first = is.FirstSeen
		}
	}
	if first.IsZero() || !first.After(rangeStart.Add(step)) {
		return
	}
	n := 0
	for _, is := range issues {
		if !is.FirstSeen.After(first.Add(step)) {
			n++
		}
	}
	if n < together {
		return
	}
	for i := range issues {
		if !issues[i].FirstSeen.After(first.Add(step)) {
			issues[i].SinceCoverage = true
		}
	}
}
