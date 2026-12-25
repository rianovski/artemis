package artemis

import (
	"context"
	"errors"
	"fmt"
	"sort"
	"strings"
	"sync"
	"time"
)

// Phase 10.3: an Error Tracking issue page, after Datadog's — when it
// happened, which versions, environments, endpoints and pods it hit, its
// stack trace and sample traces — and an issue status (open, ignored,
// resolved) kept per workspace. Status is the only thing stored; the
// numbers are read from Tempo each time.

// IssueStatuses are the states an issue can be put in.
var IssueStatuses = []string{"open", "ignored", "resolved"}

// IssueState is an issue's stored status.
type IssueState struct {
	Status    string    `json:"status"`
	UpdatedBy string    `json:"updated_by"`
	UpdatedAt time.Time `json:"updated_at"`
}

// ErrInvalidIssueStatus is an unknown status or a malformed issue id.
var ErrInvalidIssueStatus = errors.New("artemis: invalid issue status")

func validIssueID(id string) bool {
	if len(id) != 12 {
		return false
	}
	for _, r := range id {
		if !strings.ContainsRune("0123456789abcdef", r) {
			return false
		}
	}
	return true
}

// IssueStates returns the workspace's stored statuses by issue id.
func (a *SQLAdapter) IssueStates(ctx context.Context, w Workspace) (map[string]IssueState, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `SELECT issue_id, status, updated_by, updated_at FROM observability.observability_issue_status
		WHERE cluster = $1 AND project = $2`, w.Cluster, w.Project)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]IssueState{}
	for rows.Next() {
		var id string
		var st IssueState
		if err := rows.Scan(&id, &st.Status, &st.UpdatedBy, &st.UpdatedAt); err != nil {
			return nil, err
		}
		out[id] = st
	}
	return out, rows.Err()
}

// SetIssueState stores an issue's status; "open" removes the row.
func (a *SQLAdapter) SetIssueState(ctx context.Context, w Workspace, id, status, actor string) error {
	if !(validIssueID(id) || ValidMobileIssueID(id)) || !contains(IssueStatuses, status) {
		return ErrInvalidIssueStatus
	}
	a.ensureSchema(ctx)
	if status == "open" {
		_, err := a.db.ExecContext(ctx, `DELETE FROM observability.observability_issue_status WHERE cluster = $1 AND project = $2 AND issue_id = $3`, w.Cluster, w.Project, id)
		return err
	}
	_, err := a.db.ExecContext(ctx, `INSERT INTO observability.observability_issue_status (cluster, project, issue_id, status, updated_by, updated_at)
		VALUES ($1, $2, $3, $4, $5, NOW())
		ON CONFLICT (cluster, project, issue_id) DO UPDATE SET status = EXCLUDED.status, updated_by = EXCLUDED.updated_by, updated_at = NOW()`,
		w.Cluster, w.Project, id, status, actor)
	return err
}

// IssueBreakdown is how one issue spreads over one attribute.
type IssueBreakdown struct {
	Key    string      `json:"key"`
	Values []NameCount `json:"values"`
}

// IssueDetail is the issue page.
type IssueDetail struct {
	Workspace   Workspace `json:"workspace"`
	Range       string    `json:"range"`
	GeneratedAt time.Time `json:"generated_at"`
	Capped      bool      `json:"capped"`
	// CoveredFrom: see Errors; the timeline, count and breakdowns start there.
	CoveredFrom *time.Time       `json:"covered_from,omitempty"`
	Issue       Issue            `json:"issue"`
	Breakdowns  []IssueBreakdown `json:"breakdowns"`
	// Counted is how many spans the breakdowns were counted from. A breakdown
	// lists only its largest values, so their sum can be less.
	Counted float64 `json:"counted"`
	Samples     []TraceSummary   `json:"samples"`
	// Stack is the exception a sample trace recorded on the failing span.
	ExceptionType    string `json:"exception_type"`
	ExceptionMessage string `json:"exception_message"`
	Stacktrace       string `json:"stacktrace"`
	SampleTraceID    string `json:"sample_trace_id"`
	// LogException and LogStack are read from the failing pod's logs when no
	// span recorded an exception. They are the pod's logs at that moment, so
	// they may come from another request; LogTraceID is the trace they sit beside.
	LogException string `json:"log_exception"`
	LogStack     string `json:"log_stack"`
	LogTraceID   string `json:"log_trace_id"`
	// Source is the commit and repository the failing service ran (phase
	// 17.0), from a sample span's resource; nil when it does not say.
	Source *SourceRef `json:"source,omitempty"`
	// Partial is an answer without the count, timeline and breakdowns
	// (IssueSummaryOf): the panel shows it while those are counted.
	Partial bool `json:"partial,omitempty"`
}

// issueBreakdownKeys are the attributes an issue is broken down by.
var issueBreakdownKeys = [][2]string{{"version", "resource.service.version"}, {"env", "resource.deployment.environment.name"},
	{"pod", "resource.k8s.pod.name"}, {"route", "span.http.route"}}

func (i IssueRef) traceQL(w Workspace) string {
	parts := []string{traceQLWorkspace(w), "status=error", "resource.service.name=" + quote(i.Service), "name=" + quote(i.Operation),
		"statusMessage=" + quote(i.Message)}
	if i.HTTPStatus != "" {
		parts = append(parts, statusCondition(i.HTTPStatus))
	}
	return "{ " + strings.Join(parts, " && ") + " }"
}

// issueCountQL counts a filter's spans by every breakdown attribute at once.
func issueCountQL(filter string) string {
	by := make([]string, len(issueBreakdownKeys))
	for i, pair := range issueBreakdownKeys {
		by[i] = pair[1]
	}
	return fmt.Sprintf("%s | count_over_time() by (%s)", filter, strings.Join(by, ", "))
}

// issueBreakdowns sums the series of issueCountQL per attribute, and in all.
func issueBreakdowns(combined []Series) ([]IssueBreakdown, float64) {
	out := make([]IssueBreakdown, len(issueBreakdownKeys))
	total := 0.0
	for i, pair := range issueBreakdownKeys {
		counts := map[string]float64{}
		for _, se := range combined {
			for _, p := range se.Points {
				counts[se.Labels[pair[1]]] += p.V
				if i == 0 {
					total += p.V
				}
			}
		}
		b := IssueBreakdown{Key: pair[0], Values: []NameCount{}}
		for _, v := range facetOf(pair[0], counts).Values {
			name := v.Value
			if name == "" {
				name = "(empty)"
			}
			b.Values = append(b.Values, NameCount{Name: name, Count: v.Count})
		}
		out[i] = b
	}
	return out, total
}

// IssueTraffic is every request to an issue's operation, failed or not, broken
// down as the issue is: errors on one version mean something only beside how
// much of the traffic that version took.
type IssueTraffic struct {
	Breakdowns []IssueBreakdown `json:"breakdowns"`
	Counted    float64          `json:"counted"`
}

// IssueTrafficOf counts the requests to the issue's operation over the same
// window as IssueDetailOf's breakdowns. It is a read of its own because it
// scans more spans than the issue has: the panel shows the issue first.
func (s *Service) IssueTrafficOf(ctx context.Context, w Workspace, r Range, ref IssueRef) (*IssueTraffic, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	if err := ref.Validate(); err != nil {
		return nil, err
	}
	key := fmt.Sprintf("issue-traffic|%s|%s|%q|%q", w.Key(), r.Key, ref.Service, ref.Operation)
	if value, ok := s.cached(key); ok {
		return value.(*IssueTraffic), nil
	}
	end := s.endOf(r)
	span, step, _ := capSpan(r)
	filter := "{ " + strings.Join([]string{traceQLWorkspace(w), "resource.service.name=" + quote(ref.Service), "name=" + quote(ref.Operation)}, " && ") + " }"
	series, err := s.lt.TempoMetrics(ctx, issueCountQL(filter), end.Add(-span), end, step)
	if err != nil {
		return nil, err
	}
	out := &IssueTraffic{}
	out.Breakdowns, out.Counted = issueBreakdowns(series)
	s.rememberFor(key, out, traceFreshFor(r))
	return out, nil
}

// IssueDetailOf reads one issue: its timeline, breakdowns, samples and stack.
func (s *Service) IssueDetailOf(ctx context.Context, w Workspace, r Range, ref IssueRef) (*IssueDetail, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	if err := ref.Validate(); err != nil {
		return nil, err
	}
	key := fmt.Sprintf("issue|%s|%s|%q|%q|%q|%q", w.Key(), r.Key, ref.Service, ref.Operation, ref.Message, ref.HTTPStatus)
	if value, ok := s.cached(key); ok {
		return value.(*IssueDetail), nil
	}
	end := s.endOf(r)
	span, step, capped := capSpan(r)
	filter := ref.traceQL(w)
	out := &IssueDetail{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Capped: capped,
		Samples: []TraceSummary{}}
	out.Issue = Issue{ID: issueID(ref.Service, ref.Operation, ref.Message, ref.HTTPStatus), Service: ref.Service, Operation: ref.Operation, Message: ref.Message,
		HTTPStatus: ref.HTTPStatus, Points: []Point{}}
	var timeline, combined []Series
	var tempoCov *time.Time
	var stackDetails []*TraceDetail
	tempoCovRead := false
	fromMetrics := false
	jobs := []func() error{
		// One TraceQL metrics query, broken down by every attribute at once:
		// the timeline and each breakdown are sums of its series. Tempo scans
		// the issue's spans once instead of once per breakdown (five scans of
		// 20-40 s each on a busy cluster, against one of 8-18 s).
		func() (err error) {
			combined, err = s.lt.TempoMetrics(ctx, issueCountQL(filter), end.Add(-span), end, step)
			return
		},
		func() (err error) {
			if out.Samples, err = s.newestTraces(ctx, filter, end.Add(-r.Duration), end, 20); err != nil {
				return err
			}
			// The traces the stack is read from load while Tempo still counts.
			sortSamples(out.Samples)
			stackDetails = s.traceDetails(ctx, w, out.Samples[:min(issueStackSamples, len(out.Samples))])
			return nil
		},
	}
	if r.Duration > spanMetricsFirst {
		// The issue's count and timeline over the whole range come from the
		// error span metrics; the breakdowns stay on Tempo's range.
		jobs = append(jobs, func() error {
			match := fmt.Sprintf(",service_name=%s,span_name=%s,artemis_error_message=%s,http_status_code=~%s", quote(ref.Service), quote(ref.Operation),
				// The span metrics carry only the old attribute: an issue whose
				// status came from the current one has none there.
				quote(truncateMessage(ref.Message)), quote(ref.HTTPStatus+"|"))
			if series, err := s.errorCounts(ctx, w, r, end, match); err == nil && len(series) > 0 {
				timeline, fromMetrics = series, true
			}
			return nil
		})
	} else {
		jobs = append(jobs, func() error {
			tempoCov, tempoCovRead = s.tempoCoverage(ctx, w, end.Add(-span), end), true
			return nil
		})
	}
	if err := parallel(jobs...); err != nil {
		return nil, err
	}
	if !fromMetrics {
		timeline = sumSeriesPoints(combined)
	}
	out.Breakdowns, out.Counted = issueBreakdowns(combined)
	// The timeline may span more than the breakdowns do (span metrics), so
	// its own start decides what is covered.
	tlStart, tlStep := end.Add(-span), step
	if fromMetrics {
		tlStart, tlStep = end.Add(-r.Duration), r.Step
		out.CoveredFrom = coverageNote(s.spanMetricsCoverage(ctx, w, tlStart, end), tlStart, tlStep)
	} else {
		if !tempoCovRead {
			tempoCov = s.tempoCoverage(ctx, w, tlStart, end)
		}
		out.CoveredFrom = coverageNote(tempoCov, tlStart, tlStep)
	}
	if out.CoveredFrom != nil {
		timeline = trimBefore(timeline, out.CoveredFrom.Unix())
	}
	for _, se := range timeline {
		for _, p := range se.Points {
			out.Issue.Points = append(out.Issue.Points, p)
			if p.V <= 0 {
				continue
			}
			out.Issue.Count += int(p.V + 0.5)
			at := time.Unix(p.T, 0).UTC()
			if out.Issue.FirstSeen.IsZero() || at.Before(out.Issue.FirstSeen) {
				out.Issue.FirstSeen = at
			}
			if at.After(out.Issue.LastSeen) {
				out.Issue.LastSeen = at
			}
		}
	}
	out.Issue.SinceCoverage = seenSince(out.Issue.FirstSeen, out.CoveredFrom, tlStep)
	if len(out.Samples) == 0 {
		// Tempo's search can come back empty for spans its metrics counted
		// (one path reads the ingesters, the other the generator's blocks);
		// the traces the count was made from are then the samples.
		out.Samples = s.exemplarSamples(ctx, w, append(append([]Series{}, timeline...), combined...))
		sortSamples(out.Samples)
		stackDetails = s.traceDetails(ctx, w, out.Samples[:min(issueStackSamples, len(out.Samples))])
	}
	s.fillIssueStack(out, stackDetails, ref)
	s.rememberFor(key, out, traceFreshFor(r))
	return out, nil
}

// fillIssueStack takes the stack from the newest sample that recorded an
// exception, else from the logs around a sample: a stack trace first, then an
// error line. details are the reads of out.Samples' first entries, in order.
func (s *Service) fillIssueStack(out *IssueDetail, details []*TraceDetail, ref IssueRef) {
	var plain *LogException
	plainTrace := ""
	stackFrom := out.Samples[:min(issueStackSamples, len(out.Samples))]
	for i, detail := range details {
		if detail == nil {
			continue
		}
		if out.Source == nil {
			out.Source = detail.sourceOf(ref.Service)
		}
		if s.takeException(out, detail, ref) {
			out.SampleTraceID = stackFrom[i].TraceID
			plain = nil
			break
		}
		if found := detail.logException(ref.Service); found != nil && (plain == nil || (plain.Type == "" && found.Type != "")) {
			plain, plainTrace = found, stackFrom[i].TraceID
		}
	}
	if plain != nil {
		out.LogException, out.LogStack, out.LogTraceID = plain.Type, plain.Stack, plainTrace
	}
}

// IssueSummaryOf is the part of an issue that does not count its spans: the
// samples, the stack and the commit. The trace search and the sample reads
// take a second or two, where counting a busy issue over the range takes
// Tempo 8-18 s (2026-11-19, DemoShop), so the panel shows this first.
// Partial is set; the count, timeline and breakdowns come from IssueDetailOf.
func (s *Service) IssueSummaryOf(ctx context.Context, w Workspace, r Range, ref IssueRef) (*IssueDetail, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	if err := ref.Validate(); err != nil {
		return nil, err
	}
	full := fmt.Sprintf("issue|%s|%s|%q|%q|%q|%q", w.Key(), r.Key, ref.Service, ref.Operation, ref.Message, ref.HTTPStatus)
	if value, ok := s.cached(full); ok {
		return value.(*IssueDetail), nil
	}
	key := "issue-summary" + strings.TrimPrefix(full, "issue")
	if value, ok := s.cached(key); ok {
		return value.(*IssueDetail), nil
	}
	end := s.endOf(r)
	out := &IssueDetail{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Partial: true, Breakdowns: []IssueBreakdown{}, Samples: []TraceSummary{}}
	out.Issue = Issue{ID: issueID(ref.Service, ref.Operation, ref.Message, ref.HTTPStatus), Service: ref.Service, Operation: ref.Operation, Message: ref.Message,
		HTTPStatus: ref.HTTPStatus, Points: []Point{}}
	samples, err := s.newestTraces(ctx, ref.traceQL(w), end.Add(-r.Duration), end, 20)
	if err != nil {
		return nil, err
	}
	out.Samples = samples
	sortSamples(out.Samples)
	s.fillIssueStack(out, s.traceDetails(ctx, w, out.Samples[:min(issueStackSamples, len(out.Samples))]), ref)
	s.rememberFor(key, out, traceFreshFor(r))
	return out, nil
}

// logException looks for an error in the logs of the service's failing pods
// while its failing spans ran.
func (t *TraceDetail) logException(service string) *LogException {
	var plain *LogException
	all := append(append([]LogLine{}, t.Logs...), t.NearbyLogs...)
	for _, sp := range t.Spans {
		if !sp.Error || sp.Service != service {
			continue
		}
		var lines []LogLine
		for _, line := range all {
			if line.Pod == sp.Resource["k8s.pod.name"] {
				lines = append(lines, line)
			}
		}
		from := t.Start.Add(time.Duration(sp.StartMs*float64(time.Millisecond)) - 2*time.Second)
		to := from.Add(time.Duration(sp.DurationMs*float64(time.Millisecond)) + 4*time.Second)
		found := findLogException(lines, from, to)
		if found != nil && found.Type != "" {
			return found
		}
		if plain == nil {
			plain = found
		}
	}
	return plain
}

// sourceOf is the commit the service's spans in this trace say they ran.
func (detail *TraceDetail) sourceOf(service string) *SourceRef {
	for _, sp := range detail.Spans {
		if sp.Service == service {
			if ref := SourceOf(sp.Resource); ref != nil {
				ref.TraceID = detail.TraceID
				return ref
			}
		}
	}
	return nil
}

// takeException copies the exception of the issue's own span: an error span of
// the service named like the issue's operation, else any error span of the
// service. A trace often holds several (a client span that saw the server
// fail, the server span that threw), and each is its own issue.
func (s *Service) takeException(out *IssueDetail, detail *TraceDetail, ref IssueRef) bool {
	for _, sameOperation := range []bool{true, false} {
		for _, sp := range detail.Spans {
			if !sp.Error || sp.Service != ref.Service || (sameOperation && sp.Name != ref.Operation) {
				continue
			}
			for _, ev := range sp.Events {
				if ev.Name != "exception" && ev.Attributes["exception.type"] == "" {
					continue
				}
				out.ExceptionType, out.ExceptionMessage, out.Stacktrace = ev.Attributes["exception.type"], ev.Attributes["exception.message"], ev.Attributes["exception.stacktrace"]
				return true
			}
		}
	}
	return false
}

// truncateMessage is the status message as the error span metrics label it.
func truncateMessage(message string) string {
	if len(message) <= 200 {
		return message
	}
	return message[:200]
}

// maxExemplarSamples bounds the traces read when samples come from exemplars.
const maxExemplarSamples = 5

// exemplarSamples turns the newest exemplar traces of an issue's series into
// samples, reading each trace for its root, start and size.
func (s *Service) exemplarSamples(ctx context.Context, w Workspace, series []Series) []TraceSummary {
	newest := map[string]int64{}
	for _, se := range series {
		for _, e := range se.Exemplars {
			if t, ok := newest[e.TraceID]; !ok || e.T > t {
				newest[e.TraceID] = e.T
			}
		}
	}
	ids := make([]string, 0, len(newest))
	for id := range newest {
		ids = append(ids, id)
	}
	sort.Slice(ids, func(a, b int) bool {
		if newest[ids[a]] != newest[ids[b]] {
			return newest[ids[a]] > newest[ids[b]]
		}
		return ids[a] < ids[b]
	})
	// Read side by side, a few more than are kept: some are gone from the store.
	ids = ids[:min(2*maxExemplarSamples, len(ids))]
	details := make([]*TraceDetail, len(ids))
	var wg sync.WaitGroup
	for i, id := range ids {
		wg.Add(1)
		go func() {
			defer wg.Done()
			if detail, err := s.traceSpans(ctx, w, id); err == nil {
				details[i] = detail
			}
		}()
	}
	wg.Wait()
	out := []TraceSummary{}
	for i, detail := range details {
		if len(out) == maxExemplarSamples {
			break
		}
		if detail == nil || len(detail.Spans) == 0 {
			continue
		}
		summary := TraceSummary{TraceID: ids[i], Start: detail.Start, DurationMs: detail.DurationMs, Spans: len(detail.Spans)}
		root := detail.Spans[0]
		for _, sp := range detail.Spans {
			if sp.ParentID == "" {
				root = sp
				break
			}
		}
		summary.RootService, summary.RootName = root.Service, root.Name
		for _, sp := range detail.Spans {
			if sp.Error {
				summary.Errors++
			}
		}
		out = append(out, summary)
	}
	return out
}

// issueStackSamples is how many of the newest samples the stack is read from.
const issueStackSamples = 3

func sortSamples(samples []TraceSummary) {
	sort.SliceStable(samples, func(a, b int) bool { return samples[a].Start.After(samples[b].Start) })
}

// traceDetails reads the traces at once; a trace that cannot be read is nil.
func (s *Service) traceDetails(ctx context.Context, w Workspace, samples []TraceSummary) []*TraceDetail {
	out := make([]*TraceDetail, len(samples))
	var wg sync.WaitGroup
	for i, sample := range samples {
		wg.Add(1)
		go func(i int, id string) {
			defer wg.Done()
			if detail, err := s.TraceDetail(ctx, w, id); err == nil {
				out[i] = detail
			}
		}(i, sample.TraceID)
	}
	wg.Wait()
	return out
}

// sumSeriesPoints adds the series step by step into one timeline.
func sumSeriesPoints(series []Series) []Series {
	if len(series) == 0 {
		return nil
	}
	sums := map[int64]float64{}
	for _, se := range series {
		for _, p := range se.Points {
			sums[p.T] += p.V
		}
	}
	out := Series{Labels: map[string]string{}, Points: make([]Point, 0, len(sums))}
	for t, v := range sums {
		out.Points = append(out.Points, Point{T: t, V: v})
	}
	sort.Slice(out.Points, func(a, b int) bool { return out.Points[a].T < out.Points[b].T })
	return []Series{out}
}
