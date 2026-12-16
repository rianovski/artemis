package artemis

import (
	"context"
	"errors"
	"fmt"
	"regexp"
	"sort"
	"strings"
	"time"
)

// Phase 10.3: the explorers' search syntax, as Datadog's
// (`service:orders -status:error @http.status_code:500 "connection reset"`).
// The text is parsed here and turned into TraceQL or LogQL by fixed rules:
// keys map to known attributes, every value is quoted or checked, and the
// workspace's own scope is always added first. The page never sends a query
// language.

// QueryTerm is one key:value of a search; Negate is the leading "-".
type QueryTerm struct {
	Key    string
	Value  string
	Negate bool
}

// SearchQuery is a parsed search.
type SearchQuery struct {
	Terms []QueryTerm
	Text  []string
}

// ErrInvalidSearch is a search the rules cannot express.
var ErrInvalidSearch = errors.New("artemis: invalid search")

var (
	searchToken = regexp.MustCompile(`-?[@\w.-]+:(?:"[^"]*"|\S+)|"[^"]*"|\S+`)
	searchTerm  = regexp.MustCompile(`^(-?)(@?[\w.-]+):("?)(.*)$`)
	searchKey   = regexp.MustCompile(`^[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}$`)
)

const (
	maxSearchTerms  = 20
	maxSearchLength = 1000
)

// ParseSearch reads the search syntax. Empty input is an empty search.
func ParseSearch(input string) (SearchQuery, error) {
	out := SearchQuery{}
	input = strings.TrimSpace(input)
	if len(input) > maxSearchLength || strings.ContainsAny(input, "\n\r\x00") {
		return out, ErrInvalidSearch
	}
	for _, token := range searchToken.FindAllString(input, -1) {
		if m := searchTerm.FindStringSubmatch(token); m != nil {
			value := m[4]
			if m[3] == `"` {
				value = strings.TrimSuffix(value, `"`)
			}
			if value != "" {
				key := strings.TrimPrefix(m[2], "@")
				if !searchKey.MatchString(key) || len(value) > 200 {
					return out, ErrInvalidSearch
				}
				out.Terms = append(out.Terms, QueryTerm{Key: key, Value: value, Negate: m[1] == "-"})
				continue
			}
		}
		text := strings.Trim(token, `"`)
		if text != "" {
			if len(text) > 200 {
				return out, ErrInvalidSearch
			}
			out.Text = append(out.Text, text)
		}
	}
	if len(out.Terms)+len(out.Text) > maxSearchTerms {
		return out, ErrInvalidSearch
	}
	return out, nil
}

// grouped keeps each key's values together so `service:a service:b` is "a or b".
func (q SearchQuery) grouped() (keys []string, values map[string][]QueryTerm) {
	values = map[string][]QueryTerm{}
	for _, t := range q.Terms {
		k := t.Key
		if t.Negate {
			k = "-" + k
		}
		if _, ok := values[k]; !ok {
			keys = append(keys, k)
		}
		values[k] = append(values[k], t)
	}
	return keys, values
}

// --- Traces ---

// traceAttributes are the search keys with a fixed TraceQL attribute.
var traceAttributes = map[string]string{
	"service": "resource.service.name", "env": "resource.deployment.environment.name", "version": "resource.service.version",
	"namespace": "resource.k8s.namespace.name", "pod": "resource.k8s.pod.name", "host": "resource.k8s.node.name", "node": "resource.k8s.node.name",
	"resource": "name", "operation": "name", "name": "name",
}

var (
	traceStatusValues = map[string]bool{"error": true, "ok": true, "unset": true}
	traceKindValues   = map[string]bool{"server": true, "client": true, "producer": true, "consumer": true, "internal": true}
	durationValue     = regexp.MustCompile(`^(>=|<=|>|<)?(\d+(?:\.\d+)?)(ns|us|µs|ms|s|m)$`)
	integerValue      = regexp.MustCompile(`^-?\d{1,12}$`)
)

// traceCondition is one term as TraceQL.
func traceCondition(t QueryTerm) (string, error) {
	op := "="
	if t.Negate {
		op = "!="
	}
	switch t.Key {
	case "status":
		if !traceStatusValues[t.Value] {
			return "", ErrInvalidSearch
		}
		return "status" + op + t.Value, nil
	case "kind":
		if !traceKindValues[t.Value] {
			return "", ErrInvalidSearch
		}
		return "kind" + op + t.Value, nil
	case "duration":
		m := durationValue.FindStringSubmatch(t.Value)
		if m == nil || t.Negate {
			return "", ErrInvalidSearch
		}
		cmp := m[1]
		if cmp == "" {
			cmp = ">="
		}
		return "duration" + cmp + m[2] + m[3], nil
	}
	if t.Key == "http.status_code" && integerValue.MatchString(t.Value) {
		// Either attribute name: the agent and SDKs send http.response.status_code.
		if t.Negate {
			return statusCodeKey + "!=" + t.Value, nil
		}
		return statusCondition(t.Value), nil
	}
	attribute, known := traceAttributes[t.Key]
	if !known {
		attribute = "span." + t.Key
	}
	if strings.HasSuffix(t.Key, "status_code") && integerValue.MatchString(t.Value) {
		return attribute + op + t.Value, nil
	}
	return attribute + op + quote(t.Value), nil
}

// TraceConditions turns a search into TraceQL conditions (without the braces
// and without the workspace scope, which the caller adds first).
func TraceConditions(q SearchQuery) ([]string, error) {
	out := []string{}
	keys, values := q.grouped()
	for _, key := range keys {
		parts := []string{}
		for _, t := range values[key] {
			c, err := traceCondition(t)
			if err != nil {
				return nil, err
			}
			parts = append(parts, c)
		}
		if len(parts) == 1 || strings.HasPrefix(key, "-") {
			out = append(out, parts...)
		} else {
			out = append(out, "("+strings.Join(parts, " || ")+")")
		}
	}
	for _, text := range q.Text {
		out = append(out, "name=~"+quote("(?i).*"+regexp.QuoteMeta(text)+".*"))
	}
	return out, nil
}

// --- Logs ---

// logLabels are the search keys that are Loki stream labels.
var logLabels = map[string]string{"service": "service_name", "namespace": "namespace", "pod": "pod", "container": "container", "env": "env", "host": "node", "node": "node"}

// LogQueryParts turns a search into stream matchers and a pipeline.
func LogQueryParts(q SearchQuery) (matchers []string, pipeline string, err error) {
	var pipe strings.Builder
	keys, values := q.grouped()
	for _, key := range keys {
		terms := values[key]
		negate := terms[0].Negate
		name := terms[0].Key
		alternatives := make([]string, 0, len(terms))
		for _, t := range terms {
			alternatives = append(alternatives, regexp.QuoteMeta(t.Value))
		}
		pattern := strings.Join(alternatives, "|")
		switch {
		case logLabels[name] != "":
			op := "=~"
			if negate {
				op = "!~"
			}
			matchers = append(matchers, logLabels[name]+op+quote(pattern))
		case name == "level" || name == "status":
			op := "=~"
			if negate {
				op = "!~"
			}
			if op == "=~" {
				pipe.WriteString(levelFilter("(" + pattern + ")"))
			} else {
				fmt.Fprintf(&pipe, " | detected_level%s%s", op, quote("(?i)("+pattern+").*"))
			}
		case name == "trace_id":
			id := NormalizeTraceID(terms[0].Value)
			if negate || len(terms) > 1 || !ValidTraceID(id) {
				return nil, "", ErrInvalidSearch
			}
			pipe.WriteString(" | trace_id=" + quote(id))
		default:
			// Any other attribute: the line names it with its value, as
			// logfmt (key=value) or JSON ("key":"value") would.
			op := "|~"
			if negate {
				op = "!~"
			}
			fmt.Fprintf(&pipe, " %s %s", op, quote(`(?i)\b`+regexp.QuoteMeta(name)+`"?\s*[=:]\s*"?(`+pattern+`)\b`))
		}
	}
	for _, text := range q.Text {
		pipe.WriteString(" |= " + quote(text))
	}
	return matchers, pipe.String(), nil
}

// --- Facets ---

// Facet is one attribute's values with their counts, Datadog's facet list.
type Facet struct {
	Key    string       `json:"key"`
	Values []FacetValue `json:"values"`
}

// FacetValue is one value of a facet.
type FacetValue struct {
	Value string  `json:"value"`
	Count float64 `json:"count"`
}

// Facets answers the explorer's facet list.
type Facets struct {
	Workspace   Workspace `json:"workspace"`
	Range       string    `json:"range"`
	GeneratedAt time.Time `json:"generated_at"`
	Capped      bool      `json:"capped"`
	// CoveredFrom: the counts add up the trace store's data from then on.
	CoveredFrom *time.Time `json:"covered_from,omitempty"`
	Facets      []Facet    `json:"facets"`
	// Pending names facets still being counted by the trace store; they
	// come with a later read.
	Pending []string `json:"pending,omitempty"`
}

// traceFacetKeys: search key → TraceQL attribute the counts are grouped by.
var traceFacetKeys = [][2]string{{"service", "resource.service.name"}, {"resource", "name"}, {"status", "status"}, {"http.status_code", statusCodeKey},
	{"http.method", "span.http.method"}, {"env", "resource.deployment.environment.name"}, {"version", "resource.service.version"}, {"kind", "kind"}}

// logFacetKeys: search key → LogQL label.
var logFacetKeys = [][2]string{{"service", "service_name"}, {"level", "detected_level"}, {"namespace", "namespace"}, {"pod", "pod"}, {"container", "container"}}

const maxFacetValues = 30

func facetOf(key string, counts map[string]float64) Facet {
	f := Facet{Key: key, Values: []FacetValue{}}
	for value, count := range counts {
		if count > 0 {
			if value == "nil" {
				value = ""
			}
			f.Values = append(f.Values, FacetValue{Value: value, Count: count})
		}
	}
	sort.Slice(f.Values, func(i, j int) bool {
		if f.Values[i].Count != f.Values[j].Count {
			return f.Values[i].Count > f.Values[j].Count
		}
		return f.Values[i].Value < f.Values[j].Value
	})
	if len(f.Values) > maxFacetValues {
		f.Values = f.Values[:maxFacetValues]
	}
	return f
}

// TraceFacetsOf counts spans per value of each trace facet under a search.
func (s *Service) TraceFacetsOf(ctx context.Context, w Workspace, r Range, search string) (*Facets, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	q, err := ParseSearch(search)
	if err != nil {
		return nil, err
	}
	conditions, err := TraceConditions(q)
	if err != nil {
		return nil, err
	}
	key := fmt.Sprintf("trace-facets|%s|%s|%q", w.Key(), r.Key, search)
	if len(conditions) == 0 {
		return s.unfilteredTraceFacets(ctx, w, r, key)
	}
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.traceFacetsRead(ctx, w, r, conditions, nil) })
	if err != nil {
		return nil, err
	}
	return value.(*Facets), nil
}

// traceFacetsRead counts the facets in the trace store: all of them, or only
// the indexes of traceFacetKeys in only (the others are left empty).
func (s *Service) traceFacetsRead(ctx context.Context, w Workspace, r Range, conditions []string, only []int) (*Facets, error) {
	filter := "{ " + strings.Join(append([]string{traceQLWorkspace(w)}, conditions...), " && ") + " }"
	end := s.endOf(r)
	span, _, capped := capSpan(r)
	out := &Facets{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Capped: capped, Facets: make([]Facet, len(traceFacetKeys))}
	if only == nil {
		for i := range traceFacetKeys {
			only = append(only, i)
		}
	}
	jobs := make([]func() error, 0, len(only))
	for _, i := range only {
		i, pair := i, traceFacetKeys[i]
		jobs = append(jobs, func() error {
			series, err := s.lt.TempoMetrics(ctx, fmt.Sprintf("%s | count_over_time() by (%s)", filter, pair[1]), end.Add(-span), end, span)
			if err != nil {
				return err
			}
			counts := map[string]float64{}
			for _, se := range series {
				for _, p := range se.Points {
					counts[se.Labels[pair[1]]] += p.V
				}
			}
			out.Facets[i] = facetOf(pair[0], counts)
			return nil
		})
	}
	coverage := make(chan *time.Time, 1)
	go func() { coverage <- s.tempoCoverage(ctx, w, end.Add(-span), end) }()
	if err := parallel(jobs...); err != nil {
		return nil, err
	}
	out.CoveredFrom = coverageNote(<-coverage, end.Add(-span), capStep(span))
	return out, nil
}

// LogFacetsOf counts log lines per value of each log facet under a search.
func (s *Service) LogFacetsOf(ctx context.Context, w Workspace, r Range, search string) (*Facets, error) {
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	f := LogFilter{Query: search}
	if err := f.Validate(); err != nil {
		return nil, err
	}
	key := fmt.Sprintf("log-facets|%s|%s|%q", w.Key(), r.Key, search)
	// The facets the Logs page opens on are shared like its lines (never
	// kept warm, served stale for logStoreStaleFor). Counting them takes
	// 5-10 s from a cold log store (2026-12-11), so a page with no answer
	// yet gets them pending at once, as the trace facets, and a later read
	// has them.
	if search == "" && r.Key != Live.Key {
		value, ready := s.sharedNoWaitFor(withoutWarming(ctx), key, r, logStoreStaleFor, func(ctx context.Context) (any, error) { return s.logFacetsRead(ctx, w, r, f, key, false) })
		if !ready {
			out := &Facets{Workspace: w, Range: r.Key, GeneratedAt: s.endOf(r).UTC(), Facets: []Facet{}}
			for _, pair := range logFacetKeys {
				out.Pending = append(out.Pending, pair[0])
			}
			return out, nil
		}
		return value.(*Facets), nil
	}
	if value, ok := s.cached(key); ok {
		return value.(*Facets), nil
	}
	return s.logFacetsRead(ctx, w, r, f, key, true)
}

// logFacetsRead counts the log facets; keep stores them in the short cache.
func (s *Service) logFacetsRead(ctx context.Context, w Workspace, r Range, f LogFilter, key string, keep bool) (*Facets, error) {
	selector := logSelector(w, f)
	end := s.endOf(r)
	out := &Facets{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Facets: make([]Facet, len(logFacetKeys))}
	jobs := make([]func() error, len(logFacetKeys))
	for i, pair := range logFacetKeys {
		i, pair := i, pair
		jobs[i] = func() error {
			samples, err := s.lt.LokiVector(ctx, fmt.Sprintf("sum by (%s) (count_over_time(%s [%s]))", pair[1], selector, promDuration(r.Duration)), end)
			if err != nil {
				return err
			}
			out.Facets[i] = facetOf(pair[0], byLabel(samples, pair[1]))
			return nil
		}
	}
	if err := parallel(jobs...); err != nil {
		return nil, err
	}
	if keep {
		s.remember(key, out)
	}
	return out, nil
}

// unfilteredTraceFacets answers the facets with no search: the ones the span
// metrics carry at once, the trace store's (http.status_code, http.method,
// version) when it has counted them. A first read leaves those pending and
// starts counting; a later read, the page's next beat, has them.
func (s *Service) unfilteredTraceFacets(ctx context.Context, w Workspace, r Range, key string) (*Facets, error) {
	fastValue, err := s.shared(ctx, key+"|spanmetrics", r, func(ctx context.Context) (any, error) {
		end := s.endOf(r)
		coverage := make(chan *time.Time, 1)
		go func() { cov, _ := s.spanMetricsMeasured(ctx, w, end.Add(-r.Duration), end); coverage <- cov }()
		facets, err := s.facetsFromSpanMetrics(ctx, w, r, end)
		if err != nil {
			return nil, err
		}
		return fastFacets{at: end, facets: facets, covered: coverageNote(<-coverage, end.Add(-r.Duration), r.Step)}, nil
	})
	if err != nil {
		return nil, err
	}
	fast := fastValue.(fastFacets)
	rest := []int{}
	for i, pair := range traceFacetKeys {
		if _, ok := fast.facets[pair[0]]; !ok {
			rest = append(rest, i)
		}
	}
	slow, ready := s.sharedNoWait(ctx, key+"|tempo", r, func(ctx context.Context) (any, error) {
		return s.traceFacetsRead(ctx, w, r, nil, rest)
	})
	out := &Facets{Workspace: w, Range: r.Key, GeneratedAt: fast.at.UTC(), CoveredFrom: fast.covered, Facets: make([]Facet, 0, len(traceFacetKeys))}
	var slowFacets map[string]Facet
	if ready {
		slowFacets = map[string]Facet{}
		for _, f := range slow.(*Facets).Facets {
			if f.Key != "" {
				slowFacets[f.Key] = f
			}
		}
		out.Capped = slow.(*Facets).Capped
	}
	for _, pair := range traceFacetKeys {
		if f, ok := fast.facets[pair[0]]; ok {
			out.Facets = append(out.Facets, f)
		} else if f, ok := slowFacets[pair[0]]; ok {
			out.Facets = append(out.Facets, f)
		} else {
			out.Pending = append(out.Pending, pair[0])
		}
	}
	return out, nil
}

// fastFacets is the span-metrics half of the unfiltered facets.
type fastFacets struct {
	at      time.Time
	facets  map[string]Facet
	covered *time.Time
}
