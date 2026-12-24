package artemis

import (
	"context"
	"errors"
	"fmt"
	"math"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Phase 7: log patterns, log analytics and trace analytics.
//
// Patterns group recent lines by their template — numbers, ids, hashes,
// addresses and quoted values replaced by <*> — the way Datadog's Patterns
// view does. Analytics counts logs, or spans, grouped by one attribute over
// the range.

// maxPatternLines is how many recent lines patterns are built from.
const maxPatternLines = 2000

var patternRules = []struct {
	re   *regexp.Regexp
	with string
}{
	{regexp.MustCompile(`"[^"]*"`), `"<*>"`},
	{regexp.MustCompile(`\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b`), "<uuid>"},
	{regexp.MustCompile(`\b[0-9a-fA-F]{16,}\b`), "<hex>"},
	{regexp.MustCompile(`\b\d{1,3}(\.\d{1,3}){3}(:\d+)?\b`), "<ip>"},
	{regexp.MustCompile(`\b\d{4}-\d{2}-\d{2}[T ][0-9:.]+(Z|[+-]\d{2}:?\d{2})?\b`), "<time>"},
	{regexp.MustCompile(`\b\d+(\.\d+)?(ms|s|µs|us|ns|m|h|%|KiB|MiB|GiB|B)?\b`), "<n>"},
}

// LogTemplate reduces a line to its pattern.
func LogTemplate(line string) string {
	out := line
	if len(out) > 500 {
		out = out[:500]
	}
	for _, rule := range patternRules {
		out = rule.re.ReplaceAllString(out, rule.with)
	}
	return strings.Join(strings.Fields(out), " ")
}

// LogPattern is one group of similar lines.
type LogPattern struct {
	Pattern  string    `json:"pattern"`
	Count    int       `json:"count"`
	Level    string    `json:"level"`
	Services []string  `json:"services"`
	Sample   string    `json:"sample"`
	LastSeen time.Time `json:"last_seen"`
	// Phase 13.7: what a pattern row opens. Up to five newest lines (those
	// that carry a trace id first), when it started, how it is spread over
	// the range (patternBuckets counts) and on how many pods.
	FirstSeen time.Time `json:"first_seen"`
	Samples   []LogLine `json:"samples"`
	Timeline  []int     `json:"timeline"`
	Pods      int       `json:"pods"`
	WithTrace int       `json:"with_trace"`
}

// patternBuckets is how many equal slices of the range a pattern's timeline has.
const patternBuckets = 24

const patternSamples = 5

// LogPatterns is the patterns view.
type LogPatterns struct {
	Workspace   Workspace `json:"workspace"`
	Range       string    `json:"range"`
	GeneratedAt time.Time `json:"generated_at"`
	Lines       int       `json:"lines"`
	Truncated   bool      `json:"truncated"`
	// Sampled is how many lines the counts are estimated from, when there
	// were too many to read them all.
	Sampled int `json:"sampled,omitempty"`
	// CoveredFrom is where the timelines start: the range's start, or the
	// oldest line read when Truncated.
	CoveredFrom time.Time    `json:"covered_from"`
	Patterns    []LogPattern `json:"patterns"`
}

// maxPatterns keeps the view to the commonest.
const maxPatterns = 100

func (s *Service) LogPatternsOf(ctx context.Context, w Workspace, r Range, f LogFilter) (*LogPatterns, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	if err := f.Validate(); err != nil {
		return nil, err
	}
	key := fmt.Sprintf("log-patterns|%s|%s|%q|%q|%q|%q", w.Key(), r.Key, f.Service, f.Level, f.Text, f.Query)
	if value, ok := s.cached(key); ok {
		return value.(*LogPatterns), nil
	}
	end := s.endOf(r)
	streams, err := s.lt.LokiStreams(ctx, logSelector(w, f), end.Add(-r.Duration), end, maxPatternLines)
	if err != nil {
		return nil, err
	}
	lines := toLines(streams)
	out := &LogPatterns{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Lines: len(lines), CoveredFrom: end.Add(-r.Duration).UTC()}
	if len(lines) < maxPatternLines {
		out.Patterns = patternsOf(lines, end.Add(-r.Duration), r.Duration, nil)
	} else if spread, err := s.spreadPatternLines(ctx, logSelector(w, f), end, r.Duration); err == nil && len(spread.lines) > 0 {
		out.Lines, out.Sampled, out.CoveredFrom = spread.total, len(spread.lines), spread.start.UTC()
		out.Patterns = patternsOf(spread.lines, spread.start, spread.width*patternBuckets, spread.weights)
	} else {
		// The newest lines alone: from the oldest of them, or every pattern
		// would seem to have begun where the reading stopped.
		from := oldestLine(lines, end)
		out.Truncated, out.CoveredFrom = true, from.UTC()
		out.Patterns = patternsOf(lines, from, end.Sub(from), nil)
	}
	s.remember(key, out)
	return out, nil
}

// oldestLine is when the oldest line was written, end when there is none.
func oldestLine(lines []LogLine, end time.Time) time.Time {
	oldest := end
	for _, line := range lines {
		if line.Time.Before(oldest) {
			oldest = line.Time
		}
	}
	return oldest
}

// patternsOf groups lines by their template (LogTemplate), the most common
// first, each spread over patternBuckets parts of [start, start+d).
// A line counts as often as its part's weight; without weights, once.
func patternsOf(lines []LogLine, start time.Time, d time.Duration, weights []float64) []LogPattern {
	type sums struct {
		count, traced float64
		timeline      [patternBuckets]float64
	}
	groups := map[string]*LogPattern{}
	added := map[string]*sums{}
	services := map[string]map[string]bool{}
	pods := map[string]map[string]bool{}
	bucket := d / patternBuckets
	for _, line := range lines {
		t := LogTemplate(line.Message)
		g := groups[t]
		if g == nil {
			g = &LogPattern{Pattern: t, Sample: line.Message, Level: line.Level, LastSeen: line.Time, FirstSeen: line.Time, Timeline: make([]int, patternBuckets)}
			groups[t] = g
			added[t] = &sums{}
			services[t] = map[string]bool{}
			pods[t] = map[string]bool{}
		}
		weight, sum, part := 1.0, added[t], -1
		if bucket > 0 {
			if i := int(line.Time.Sub(start) / bucket); i >= 0 && i < patternBuckets {
				part = i
			}
		}
		if part >= 0 {
			if weights != nil {
				weight = weights[part]
			}
			sum.timeline[part] += weight
		}
		sum.count += weight
		if line.Time.After(g.LastSeen) {
			g.LastSeen = line.Time
		}
		if line.Time.Before(g.FirstSeen) {
			g.FirstSeen = line.Time
		}
		if line.Service != "" {
			services[t][line.Service] = true
		}
		if line.Pod != "" {
			pods[t][line.Namespace+"/"+line.Pod] = true
		}
		if line.TraceID != "" {
			sum.traced += weight
		}
		g.Samples = addSample(g.Samples, line)
	}
	out := []LogPattern{}
	for t, g := range groups {
		g.Count, g.WithTrace = int(math.Round(added[t].count)), int(math.Round(added[t].traced))
		for i, n := range added[t].timeline {
			g.Timeline[i] = int(math.Round(n))
		}
		for name := range services[t] {
			g.Services = append(g.Services, name)
		}
		sort.Strings(g.Services)
		if g.Services == nil {
			g.Services = []string{}
		}
		g.Pods = len(pods[t])
		sort.Slice(g.Samples, func(i, j int) bool { return g.Samples[i].Time.After(g.Samples[j].Time) })
		out = append(out, *g)
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Count != out[j].Count {
			return out[i].Count > out[j].Count
		}
		return out[i].Pattern < out[j].Pattern
	})
	if len(out) > maxPatterns {
		out = out[:maxPatterns]
	}
	return out
}

// addSample keeps a pattern's newest lines, preferring lines with a trace id
// so a sample can open the request it came from.
func addSample(samples []LogLine, line LogLine) []LogLine {
	if len(samples) < patternSamples {
		return append(samples, line)
	}
	worst := 0
	for i := range samples {
		if sampleWorse(samples[i], samples[worst]) {
			worst = i
		}
	}
	if sampleWorse(samples[worst], line) {
		samples[worst] = line
	}
	return samples
}

// sampleWorse says a is a worse sample than b: no trace id, then older.
func sampleWorse(a, b LogLine) bool {
	if (a.TraceID == "") != (b.TraceID == "") {
		return a.TraceID == ""
	}
	return a.Time.Before(b.Time)
}

// LogGroupings are the attributes log analytics may group by.
var LogGroupings = []string{"service_name", "detected_level", "namespace", "pod", "container"}

// LogAnalytics is a log count grouped by one attribute.
type LogAnalytics struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	GroupBy     string        `json:"group_by"`
	Series      []NamedSeries `json:"series"`
	Totals      []NameCount   `json:"totals"`
}

// ErrInvalidGrouping is a group-by outside the allowed attributes.
var ErrInvalidGrouping = errors.New("artemis: invalid grouping")

// maxAnalyticsSeries keeps a chart readable.
const maxAnalyticsSeries = 15

func (s *Service) LogAnalyticsOf(ctx context.Context, w Workspace, r Range, f LogFilter, groupBy string) (*LogAnalytics, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	if err := f.Validate(); err != nil {
		return nil, err
	}
	if !contains(LogGroupings, groupBy) {
		return nil, ErrInvalidGrouping
	}
	key := fmt.Sprintf("log-analytics|%s|%s|%s|%q|%q|%q|%q", w.Key(), r.Key, groupBy, f.Service, f.Level, f.Text, f.Query)
	if value, ok := s.cached(key); ok {
		return value.(*LogAnalytics), nil
	}
	end := s.endOf(r)
	selector := logSelectorBy(w, f, groupBy)
	var (
		series []Series
		totals []Sample
	)
	err := parallel(
		func() (err error) {
			q := fmt.Sprintf("topk(%d, sum by (%s) (count_over_time(%s [%s])))", maxAnalyticsSeries, groupBy, selector, promDuration(r.Step))
			series, err = s.lt.LokiMatrix(ctx, q, end.Add(-r.Duration), end, r.Step)
			return
		},
		func() (err error) {
			q := fmt.Sprintf("topk(%d, sum by (%s) (count_over_time(%s [%s])))", 50, groupBy, selector, promDuration(r.Duration))
			totals, err = s.lt.LokiVector(ctx, q, end)
			return
		},
	)
	if err != nil {
		return nil, err
	}
	out := &LogAnalytics{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), GroupBy: groupBy, Series: named(series, groupBy, 1), Totals: []NameCount{}}
	for _, sample := range totals {
		name := sample.Labels[groupBy]
		if name == "" {
			name = "(empty)"
		}
		out.Totals = append(out.Totals, NameCount{Name: name, Count: sample.Value})
	}
	sort.Slice(out.Totals, func(i, j int) bool { return out.Totals[i].Count > out.Totals[j].Count })
	s.remember(key, out)
	return out, nil
}

// Live is the live-tail range: the last five minutes, never cached.
var Live = Range{Key: "live", Duration: 5 * time.Minute, Step: 30 * time.Second, Window: time.Minute}

// TraceGroupings are the span attributes trace analytics may group by.
var TraceGroupings = []string{"resource.service.name", "name", "span.http.route", "span.http.method", statusCodeKey, "span.http.status_code",
	"status", "kind", "resource.service.version", "resource.k8s.namespace.name", "resource.k8s.pod.name"}

// TraceMeasures are what trace analytics may compute.
var TraceMeasures = []string{"count", "errors", "p50", "p95", "p99", "avg"}

// TraceAnalyticsQuery is one trace analytics request.
type TraceAnalyticsQuery struct {
	GroupBy string
	Measure string
	Service string
	// Query is the explorer's search syntax (ParseSearch).
	Query string
}

// TraceAnalytics is a span measure grouped by one attribute.
type TraceAnalytics struct {
	Workspace   Workspace `json:"workspace"`
	Range       string    `json:"range"`
	GeneratedAt time.Time `json:"generated_at"`
	Capped      bool      `json:"capped"`
	// CoveredFrom: the trace store has data only from then on; the series and
	// totals start there instead of counting the earlier steps as zero.
	CoveredFrom *time.Time    `json:"covered_from,omitempty"`
	GroupBy     string        `json:"group_by"`
	Measure     string        `json:"measure"`
	Unit        string        `json:"unit"`
	Series      []NamedSeries `json:"series"`
	Totals      []NameValue   `json:"totals"`
}

func (s *Service) TraceAnalyticsOf(ctx context.Context, w Workspace, r Range, q TraceAnalyticsQuery) (*TraceAnalytics, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	if !contains(TraceGroupings, q.GroupBy) || !contains(TraceMeasures, q.Measure) || (q.Service != "" && !ValidLabel(q.Service)) {
		return nil, ErrInvalidGrouping
	}
	search, err := ParseSearch(q.Query)
	if err != nil {
		return nil, ErrInvalidGrouping
	}
	conditions, err := TraceConditions(search)
	if err != nil {
		return nil, ErrInvalidGrouping
	}
	key := fmt.Sprintf("trace-analytics|%s|%s|%s|%s|%q|%q", w.Key(), r.Key, q.GroupBy, q.Measure, q.Service, q.Query)
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.traceAnalyticsRead(ctx, w, r, q, conditions) })
	if err != nil {
		return nil, err
	}
	return value.(*TraceAnalytics), nil
}

func (s *Service) traceAnalyticsRead(ctx context.Context, w Workspace, r Range, q TraceAnalyticsQuery, conditions []string) (*TraceAnalytics, error) {
	filter := strings.Join(append([]string{traceQLWorkspace(w)}, conditions...), " && ")
	if q.Service != "" {
		filter += " && resource.service.name=" + quote(q.Service)
	}
	unit := "/s"
	var pipeline string
	switch q.Measure {
	case "count":
		pipeline = "rate()"
	case "errors":
		filter += " && status=error"
		pipeline = "rate()"
	case "avg":
		pipeline, unit = "avg_over_time(duration)", "ms"
	default:
		pipeline, unit = "quantile_over_time(duration, ."+strings.TrimPrefix(q.Measure, "p")+")", "ms"
	}
	traceQL := fmt.Sprintf("{ %s } | %s by (%s)", filter, pipeline, q.GroupBy)
	end := s.endOf(r)
	span, step, capped := capSpan(r)
	// An unfiltered grouping the span metrics carry is read there
	// (spanmetrics_fast.go), over the whole range; the rest from the trace
	// store. Either way the coverage probe runs beside the query, not after
	// it: it has its own 8-second budget, which used to add to the query's time.
	coverage := make(chan *time.Time, 1)
	_, fast := spanMetricLabels[q.GroupBy]
	fast = fast && strings.TrimSpace(q.Query) == ""
	if fast {
		span, step, capped = r.Duration, r.Step, false
		go func() { cov, _ := s.spanMetricsMeasured(ctx, w, end.Add(-span), end); coverage <- cov }()
	} else {
		go func() { coverage <- s.tempoCoverage(ctx, w, end.Add(-span), end) }()
	}
	var series []Series
	var err error
	if fast {
		series, _, err = s.analyticsFromSpanMetrics(ctx, w, r, q, end)
	} else {
		series, err = s.lt.TempoMetrics(ctx, traceQL, end.Add(-span), end, step)
	}
	if err != nil {
		return nil, err
	}
	covered := coverageNote(<-coverage, end.Add(-span), step)
	if covered != nil {
		series = trimBefore(series, covered.Unix())
	}
	factor := 1.0
	if unit == "ms" {
		factor = 1000
	}
	out := &TraceAnalytics{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Capped: capped, CoveredFrom: covered, GroupBy: q.GroupBy, Measure: q.Measure, Unit: unit,
		Series: []NamedSeries{}, Totals: []NameValue{}}
	type ranked struct {
		line  NamedSeries
		score float64
	}
	all := []ranked{}
	for _, se := range series {
		name := se.Labels[q.GroupBy]
		if name == "" || name == "nil" {
			name = "(empty)"
		}
		line := named([]Series{se}, "", factor)[0]
		line.Name = name
		// Rank by the mean over the range: rate or duration alike.
		var sum float64
		for _, p := range line.Points {
			sum += p.V
		}
		score := 0.0
		if len(line.Points) > 0 {
			score = sum / float64(len(line.Points))
		}
		all = append(all, ranked{line: line, score: score})
	}
	sort.Slice(all, func(i, j int) bool { return all[i].score > all[j].score })
	for i, item := range all {
		if i < maxAnalyticsSeries {
			out.Series = append(out.Series, item.line)
		}
		out.Totals = append(out.Totals, NameValue{Name: item.line.Name, Value: number(item.score)})
	}
	sort.Slice(out.Series, func(i, j int) bool { return out.Series[i].Name < out.Series[j].Name })
	return out, nil
}
