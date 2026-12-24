package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"net/url"
	"regexp"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Phase 7: Metrics Explorer. People pick a metric, an aggregation, a group-by
// and filters; this builds the PromQL. Nobody writes PromQL, so the workspace
// scope is always applied: by its labels when the metric carries them (APM
// metrics' k8s_cluster_name/artemis_project, integration metrics' cluster/
// project), by the workspace's pods or hosts otherwise. A metric with none of
// those is not offered.

// Metadata is what Explorer needs beyond queries; Client is the real one.
type Metadata interface {
	LabelNames(ctx context.Context, matchers []string, start, end time.Time) ([]string, error)
	LabelValues(ctx context.Context, name string, matchers []string, start, end time.Time) ([]string, error)
}

func (c *Client) labelsGet(ctx context.Context, path string, matchers []string, start, end time.Time) ([]string, error) {
	params := url.Values{"start": {strconv.FormatInt(start.Unix(), 10)}, "end": {strconv.FormatInt(end.Unix(), 10)}}
	for _, m := range matchers {
		params.Add("match[]", m)
	}
	var decoded struct {
		Status string   `json:"status"`
		Data   []string `json:"data"`
	}
	if err := c.getJSON(ctx, c.promBase(start)+path+"?"+params.Encode(), &decoded); err != nil {
		return nil, err
	}
	return decoded.Data, nil
}

func (c *Client) LabelNames(ctx context.Context, matchers []string, start, end time.Time) ([]string, error) {
	return c.labelsGet(ctx, "/api/v1/labels", matchers, start, end)
}

func (c *Client) LabelValues(ctx context.Context, name string, matchers []string, start, end time.Time) ([]string, error) {
	return c.labelsGet(ctx, "/api/v1/label/"+url.PathEscape(name)+"/values", matchers, start, end)
}

// ErrMetadataUnavailable means the querier cannot list metrics.
var ErrMetadataUnavailable = errors.New("artemis: metric metadata is not available")

// ErrInvalidQuery is a query spec that fails validation.
var ErrInvalidQuery = errors.New("artemis: invalid metric query")

// Metric scopes, strongest first.
const (
	scopeAPM     = "apm"
	scopeProject = "project"
	scopePod     = "pod"
	scopeNode    = "node"
)

func scopeMatchers(w Workspace) map[string]string {
	// An Azure application's metrics are its workspace's checked Azure
	// resources, one scope (azure_apm.go).
	if w.Cluster == ProjectAzure {
		return map[string]string{scopeProject: azureScopeOf(w)}
	}
	c, p := quote(w.Cluster), quote(w.Project)
	return map[string]string{
		scopeAPM:     fmt.Sprintf("{k8s_cluster_name=%s,artemis_project=%s}", c, p),
		scopeProject: fmt.Sprintf("{cluster=%s,project=%s}", c, p),
		scopePod:     fmt.Sprintf(`{cluster=%s,namespace!="",pod!=""}`, c),
		scopeNode:    fmt.Sprintf(`{cluster=%s,node!=""}`, c),
	}
}

var scopeOrder = []string{scopeAPM, scopeProject, scopePod, scopeNode}

// MetricInfo is one metric the workspace can graph.
type MetricInfo struct {
	Name  string `json:"name"`
	Kind  string `json:"kind"` // counter, gauge, histogram
	Scope string `json:"scope"`
	// Series is how many series of the metric the workspace has now, for
	// the Metrics Summary (phase 11.6); 0 for a metric seen in the last hour
	// but not now.
	Series int `json:"series"`
	// LastSeen is the newest sample's time across the metric's series, when
	// one is in Prometheus' 5-minute lookback; null for a metric seen in the
	// last hour but not since.
	LastSeen *time.Time `json:"last_seen"`
}

// MetricCatalog lists the workspace's metrics.
type MetricCatalog struct {
	Workspace Workspace    `json:"workspace"`
	Metrics   []MetricInfo `json:"metrics"`
}

func metricKind(name string) string {
	switch {
	// Azure Monitor values are per-minute totals or averages, already rates.
	case strings.HasPrefix(name, "azure_"):
		return "gauge"
	case strings.HasSuffix(name, "_bucket"):
		return "histogram"
	case strings.HasSuffix(name, "_total"), strings.HasSuffix(name, "_count"), strings.HasSuffix(name, "_sum"):
		return "counter"
	}
	return "gauge"
}

var metricNamePattern = regexp.MustCompile(`^[a-zA-Z_:][a-zA-Z0-9_:]*$`)
var labelNamePattern = regexp.MustCompile(`^[a-zA-Z_][a-zA-Z0-9_]*$`)

// Labels that describe the collection pipeline, not the thing measured.
var plumbingLabels = map[string]bool{"__name__": true, "collector_hub": true, "exported_instance": true, "exported_job": true, "http_scheme": true,
	"instance": true, "job": true, "net_host_name": true, "net_host_port": true, "otel_scope_name": true, "otel_scope_version": true,
	"server_address": true, "server_port": true, "service_instance_id": true, "url_scheme": true, "id": true, "uid": true}

func (s *Service) metadata() (Metadata, error) {
	md, ok := s.q.(Metadata)
	if !ok {
		return nil, ErrMetadataUnavailable
	}
	return md, nil
}

// MetricCatalog lists every metric the workspace can graph, each with the
// strongest scope it supports.
// MetricCatalog is read through shared (shared.go): served at once while fresh or
// stale, read once per key, kept warm while people look at it.
func (s *Service) MetricCatalog(ctx context.Context, w Workspace) (*MetricCatalog, error) {
	key := "metric-catalog|" + w.Key()
	if w.Cluster == ProjectAzure {
		key += "|" + azureScopeOf(w)
	}
	value, err := s.shared(ctx, key, catalogRange, func(ctx context.Context) (any, error) { return s.metricCatalogRead(ctx, w) })
	if err != nil {
		return nil, err
	}
	return value.(*MetricCatalog), nil
}

func (s *Service) metricCatalogRead(ctx context.Context, w Workspace) (*MetricCatalog, error) {
	md, err := s.metadata()
	if err != nil {
		return nil, err
	}
	end := s.now()
	matchers := scopeMatchers(w)
	found := make([]scopeMetrics, len(scopeOrder))
	var mu sync.Mutex
	read := make([]bool, len(scopeOrder))
	funcs := []func() error{}
	for i, scope := range scopeOrder {
		if matchers[scope] == "" {
			read[i] = true
			continue
		}
		funcs = append(funcs, func() error {
			got, err := s.scopeMetricsRead(ctx, md, w, scope, matchers[scope], end)
			if err != nil {
				return err
			}
			mu.Lock()
			defer mu.Unlock()
			found[i], read[i] = got, true
			// A metric belongs to the first scope that has it, so a part is
			// the scopes up to the first one still being read: the hosts'
			// take 3 s, the pods' 1 s (2026-12-23).
			upTo := slices.Index(read, false)
			if upTo > i {
				publishPart(ctx, catalogOf(w, found[:upTo]))
			}
			return nil
		})
	}
	if err := parallel(funcs...); err != nil {
		return nil, err
	}
	return catalogOf(w, found), nil
}

// scopeMetrics is what one of scopeOrder's scopes has: its metrics' names,
// how many series each has now and its newest sample's time.
type scopeMetrics struct {
	names   []string
	counted map[string]int
	newest  map[string]float64
}

func (s *Service) scopeMetricsRead(ctx context.Context, md Metadata, w Workspace, scope, matcher string, end time.Time) (scopeMetrics, error) {
	out := scopeMetrics{counted: map[string]int{}, newest: map[string]float64{}}
	joined := scope == scopePod || scope == scopeNode
	series := matcher
	if joined {
		if scope == scopePod {
			// The workspace's namespaces are named: a cluster's pods have
			// 107k series for a workspace's 31k, and the join read them all
			// (3.5 s, 1.2 s with the names, 2026-12-23).
			samples, err := s.q.Query(ctx, fmt.Sprintf("group by (namespace) (%s)", podScope(w)), end)
			if err != nil {
				return out, err
			}
			names := []string{}
			for _, sample := range samples {
				if ns := sample.Labels["namespace"]; ns != "" {
					names = append(names, regexp.QuoteMeta(ns))
				}
			}
			if len(names) > 0 {
				sort.Strings(names)
				matcher = fmt.Sprintf(`{cluster=%s,namespace=~%s,pod!=""}`, quote(w.Cluster), quote(strings.Join(names, "|")))
			}
		}
		series = scopeMetricSeries(w, scope, matcher)
	}
	funcs := []func() error{
		func() error {
			samples, err := s.q.Query(ctx, "count by (__name__) ("+series+")", end)
			for _, sample := range samples {
				name := sample.Labels["__name__"]
				out.counted[name] = int(sample.Value)
				if joined {
					out.names = append(out.names, name)
				}
			}
			return err
		},
		func() error {
			// timestamp() drops __name__, so the name rides along as a label.
			samples, err := s.q.Query(ctx, `max by (metric_name) (timestamp(label_replace(`+series+`, "metric_name", "$1", "__name__", "(.+)")))`, end)
			for _, sample := range samples {
				out.newest[sample.Labels["metric_name"]] = sample.Value
			}
			return err
		},
	}
	if !joined {
		funcs = append(funcs, func() (err error) {
			out.names, err = md.LabelValues(ctx, "__name__", []string{matcher}, end.Add(-time.Hour), end)
			return
		})
	}
	return out, parallel(funcs...)
}

// catalogOf lists the scopes' metrics, each once, under the first scope that
// has it.
func catalogOf(w Workspace, scopes []scopeMetrics) *MetricCatalog {
	out := &MetricCatalog{Workspace: w, Metrics: []MetricInfo{}}
	listed := map[string]bool{}
	for i, scope := range scopes {
		for _, name := range scope.names {
			if listed[name] || !metricNamePattern.MatchString(name) {
				continue
			}
			listed[name] = true
			info := MetricInfo{Name: name, Kind: metricKind(name), Scope: scopeOrder[i], Series: scope.counted[name]}
			if ts, ok := scope.newest[name]; ok && ts > 0 {
				at := time.Unix(int64(ts), 0).UTC()
				info.LastSeen = &at
			}
			out.Metrics = append(out.Metrics, info)
		}
	}
	sort.Slice(out.Metrics, func(i, j int) bool { return out.Metrics[i].Name < out.Metrics[j].Name })
	return out
}

// MetricLabels is a metric's group-by and filter choices.
type MetricLabels struct {
	Metric string              `json:"metric"`
	Labels []string            `json:"labels"`
	Values map[string][]string `json:"values"`
	// Counts is how many values each label has; Values stops at maxLabelValues.
	Counts map[string]int `json:"counts"`
}

// maxLabelValues keeps the filter pickers short.
const maxLabelValues = 200

func (s *Service) metricInfo(ctx context.Context, w Workspace, metric string) (MetricInfo, error) {
	catalog, err := s.MetricCatalog(ctx, w)
	if err != nil {
		return MetricInfo{}, err
	}
	for _, m := range catalog.Metrics {
		if m.Name == metric {
			return m, nil
		}
	}
	return MetricInfo{}, ErrInvalidQuery
}

// MetricLabelsOf lists a metric's labels (plumbing left out) and their values
// within the workspace.
func (s *Service) MetricLabelsOf(ctx context.Context, w Workspace, metric string) (*MetricLabels, error) {
	md, err := s.metadata()
	if err != nil {
		return nil, err
	}
	info, err := s.metricInfo(ctx, w, metric)
	if err != nil {
		return nil, err
	}
	// Shared and served stale while a newer answer is read: read again on
	// each 5 s cache miss, a pod metric's labels cost a
	// join query on the hub before every Explorer query (2026-12-11: Explorer
	// graphs 3.7-4.2 s on DemoShop).
	key := "metric-labels|" + w.Key() + "|" + metric
	value, err := s.sharedFor(withoutWarming(ctx), key, metricLabelsRange, metricLabelsStaleFor, func(ctx context.Context) (any, error) {
		return s.metricLabelsRead(ctx, md, w, info, metric)
	})
	if err != nil {
		return nil, err
	}
	return value.(*MetricLabels), nil
}

// metricLabelsStaleFor: a metric's labels and their values change slowly.
const metricLabelsStaleFor = sharedStaleFor

// metricLabelsRange is the hour a metric's labels are read over.
var metricLabelsRange = Range{Key: "1h", Duration: time.Hour}

func (s *Service) metricLabelsRead(ctx context.Context, md Metadata, w Workspace, info MetricInfo, metric string) (*MetricLabels, error) {
	end := s.now()
	start := end.Add(-time.Hour)
	matcher := metric + scopeMatchers(w)[info.Scope]
	if info.Scope == scopePod || info.Scope == scopeNode {
		// Metadata selectors cannot express the project join. Read labels from
		// the joined series so another project's pods and values stay private.
		samples, err := s.q.Query(ctx, scopeMetricSeries(w, info.Scope, matcher), end)
		if err != nil {
			return nil, err
		}
		out := &MetricLabels{Metric: metric, Labels: []string{}, Values: map[string][]string{}, Counts: map[string]int{}}
		values := map[string]map[string]bool{}
		for _, sample := range samples {
			for name, value := range sample.Labels {
				if plumbingLabels[name] || !labelNamePattern.MatchString(name) || name == "le" {
					continue
				}
				if values[name] == nil {
					values[name] = map[string]bool{}
				}
				values[name][value] = true
			}
		}
		for name, choices := range values {
			out.Labels = append(out.Labels, name)
			for value := range choices {
				out.Values[name] = append(out.Values[name], value)
			}
			sort.Strings(out.Values[name])
			out.Counts[name] = len(out.Values[name])
			if len(out.Values[name]) > maxLabelValues {
				out.Values[name] = out.Values[name][:maxLabelValues]
			}
		}
		sort.Strings(out.Labels)
		return out, nil
	}
	names, err := md.LabelNames(ctx, []string{matcher}, start, end)
	if err != nil {
		return nil, err
	}
	out := &MetricLabels{Metric: metric, Labels: []string{}, Values: map[string][]string{}, Counts: map[string]int{}}
	for _, name := range names {
		if !plumbingLabels[name] && labelNamePattern.MatchString(name) && name != "le" {
			out.Labels = append(out.Labels, name)
		}
	}
	sort.Strings(out.Labels)
	values := make([][]string, len(out.Labels))
	funcs := []func() error{}
	for i, name := range out.Labels {
		i, name := i, name
		funcs = append(funcs, func() (err error) {
			values[i], err = md.LabelValues(ctx, name, []string{matcher}, start, end)
			return
		})
	}
	if err := parallel(funcs...); err != nil {
		return nil, err
	}
	for i, name := range out.Labels {
		v := values[i]
		sort.Strings(v)
		out.Counts[name] = len(v)
		if len(v) > maxLabelValues {
			v = v[:maxLabelValues]
		}
		out.Values[name] = v
	}
	return out, nil
}

func scopeMetricSeries(w Workspace, scope, expr string) string {
	if scope == scopePod {
		return "(" + expr + ") and on (cluster, namespace, pod) " + podScope(w)
	}
	return "(" + expr + ") and on (cluster, node) " + hostScope(w)
}

// MetricFilter is one label condition.
type MetricFilter struct {
	Label string `json:"label"`
	Op    string `json:"op"` // =, !=, =~, !~
	Value string `json:"value"`
}

// MetricQuery is what the explorer and dashboard widgets send.
type MetricQuery struct {
	Metric      string         `json:"metric"`
	Aggregation string         `json:"aggregation"` // avg, sum, min, max, count
	Function    string         `json:"function"`    // auto, none, rate, p50, p90, p95, p99
	GroupBy     []string       `json:"group_by"`
	Filters     []MetricFilter `json:"filters"`
	// Overlay adds an expected band ("anomaly") or a trend line ("forecast").
	Overlay string `json:"overlay,omitempty"`
}

var aggregations = []string{"avg", "sum", "min", "max", "count"}
var functions = []string{"auto", "none", "rate", "p50", "p90", "p95", "p99"}
var overlays = []string{"", "anomaly", "forecast"}

// Validate checks the spec's shape; labels are checked against the metric.
func (q MetricQuery) Validate() error {
	if !metricNamePattern.MatchString(q.Metric) || !contains(aggregations, q.Aggregation) || !contains(functions, q.Function) || !contains(overlays, q.Overlay) ||
		len(q.GroupBy) > 4 || len(q.Filters) > 10 {
		return ErrInvalidQuery
	}
	for _, g := range q.GroupBy {
		if !labelNamePattern.MatchString(g) {
			return ErrInvalidQuery
		}
	}
	for _, f := range q.Filters {
		if !labelNamePattern.MatchString(f.Label) || !contains([]string{"=", "!=", "=~", "!~"}, f.Op) || len(f.Value) > 200 || strings.ContainsAny(f.Value, "\n\r") {
			return ErrInvalidQuery
		}
		if strings.Contains(f.Op, "~") {
			if _, err := regexp.Compile(f.Value); err != nil {
				return ErrInvalidQuery
			}
		}
	}
	return nil
}

// buildMetricQuery turns a validated spec into scoped PromQL.
func buildMetricQuery(w Workspace, info MetricInfo, q MetricQuery, window time.Duration) (string, error) {
	scopeSel := strings.TrimSuffix(strings.TrimPrefix(scopeMatchers(w)[info.Scope], "{"), "}")
	parts := []string{scopeSel}
	for _, f := range q.Filters {
		parts = append(parts, f.Label+f.Op+quote(f.Value))
	}
	selector := info.Name + "{" + strings.Join(parts, ",") + "}"
	by := strings.Join(q.GroupBy, ", ")
	function := q.Function
	if function == "auto" {
		switch info.Kind {
		case "counter":
			function = "rate"
		case "histogram":
			function = "p95"
		default:
			function = "none"
		}
	}
	if strings.HasPrefix(function, "p") && info.Kind != "histogram" {
		return "", ErrInvalidQuery
	}
	var inner string
	switch function {
	case "rate":
		inner = fmt.Sprintf("rate(%s[%s])", selector, promDuration(window))
	case "none":
		inner = selector
	default:
		inner = fmt.Sprintf("rate(%s[%s])", selector, promDuration(window))
	}
	// Pod and node metrics carry no project: join to the workspace first.
	switch info.Scope {
	case scopePod:
		inner = inPods(w, inner)
	case scopeNode:
		inner = onHosts(w, inner)
	}
	if strings.HasPrefix(function, "p") {
		quantile := map[string]string{"p50": "0.5", "p90": "0.9", "p95": "0.95", "p99": "0.99"}[function]
		groups := "le"
		if by != "" {
			groups = by + ", le"
		}
		return fmt.Sprintf("histogram_quantile(%s, sum by (%s) (%s))", quantile, groups, inner), nil
	}
	return fmt.Sprintf("%s by (%s) (%s)", q.Aggregation, by, inner), nil
}

// MetricResult is a graphed query.
type MetricResult struct {
	Query   MetricQuery   `json:"query"`
	Range   string        `json:"range"`
	Series  []NamedSeries `json:"series"`
	Current []NameValue   `json:"current"`
	// Bands are each series' expected range (anomaly overlay).
	Bands []Band `json:"bands,omitempty"`
	// Forecast is each series' linear trend from now on (forecast overlay).
	Forecast []NamedSeries `json:"forecast,omitempty"`
}

// Band is the expected range of one series: its rolling mean ± 2σ over the
// trailing day (a week for ranges past a day), Datadog's "basic" anomaly
// algorithm. Outside counts the points that left it.
type Band struct {
	Name    string      `json:"name"`
	Points  []BandPoint `json:"points"`
	Outside int         `json:"outside"`
}

// BandPoint is a band's bounds at one time.
type BandPoint struct {
	T  int64   `json:"t"`
	Lo float64 `json:"lo"`
	Hi float64 `json:"hi"`
}

// anomalySigmas is how many standard deviations the expected range spans.
const anomalySigmas = 2

// overlayResolution is the subquery step: the range's own, never under 5 min.
func overlayResolution(r Range) time.Duration {
	if r.Step < 5*time.Minute {
		return 5 * time.Minute
	}
	return r.Step
}

// NameValue is one series' latest value.
type NameValue struct {
	Name  string   `json:"name"`
	Value *float64 `json:"value"`
}

// maxExplorerSeries keeps a chart readable.
const maxExplorerSeries = 20

func seriesName(labels map[string]string, groupBy []string) string {
	parts := []string{}
	for _, g := range groupBy {
		if v := labels[g]; v != "" {
			parts = append(parts, v)
		}
	}
	if len(parts) == 0 {
		return "total"
	}
	return strings.Join(parts, " · ")
}

// RunMetricQuery validates and runs a spec.
func (s *Service) RunMetricQuery(ctx context.Context, w Workspace, r Range, q MetricQuery) (*MetricResult, error) {
	if err := q.Validate(); err != nil {
		return nil, err
	}
	info, err := s.metricInfo(ctx, w, q.Metric)
	if err != nil {
		return nil, err
	}
	labels, err := s.MetricLabelsOf(ctx, w, q.Metric)
	if err != nil {
		return nil, err
	}
	for _, name := range append(append([]string{}, q.GroupBy...), filterLabels(q.Filters)...) {
		if !contains(labels.Labels, name) {
			return nil, ErrInvalidQuery
		}
	}
	expr, err := buildMetricQuery(w, info, q, r.Window)
	if err != nil {
		return nil, err
	}
	spec, _ := json.Marshal(q.canonical())
	key := "metric-query|" + w.Key() + "|" + r.Key + "|" + string(spec)
	// Shared and served stale while a newer answer is read, never kept warm:
	// read again on each 5 s cache miss a graph took 2-4 s on the hub
	// (2026-12-11), and a page that refreshes asks again anyway.
	value, err := s.sharedFor(withoutWarming(ctx), key, r, sharedStaleFor, func(ctx context.Context) (any, error) {
		return s.metricQueryRead(ctx, r, q, expr)
	})
	if err != nil {
		return nil, err
	}
	return value.(*MetricResult), nil
}

// canonical is the query whether its lists came empty or were left out, so
// the prewarm's answer and a page's answer share one key.
func (q MetricQuery) canonical() MetricQuery {
	if q.GroupBy == nil {
		q.GroupBy = []string{}
	}
	if q.Filters == nil {
		q.Filters = []MetricFilter{}
	}
	return q
}

// ExplorerStarters are the graphs an empty Metric Explorer opens with (the
// web app's STARTERS in views/ObservabilityExplore.tsx; keep the two alike):
// the prewarm reads them, so the Metrics menu opens from the cache.
var ExplorerStarters = []MetricQuery{
	{Metric: "container_cpu_usage_seconds_total", Aggregation: "sum", Function: "rate", GroupBy: []string{"namespace"}, Filters: []MetricFilter{}},
	{Metric: "container_memory_working_set_bytes", Aggregation: "sum", Function: "none", GroupBy: []string{"namespace"}, Filters: []MetricFilter{}},
	{Metric: "traces_span_metrics_calls_total", Aggregation: "sum", Function: "rate", GroupBy: []string{"service_name"}, Filters: []MetricFilter{}},
	{Metric: "container_network_receive_bytes_total", Aggregation: "sum", Function: "rate", GroupBy: []string{"namespace"}, Filters: []MetricFilter{}},
}

func (s *Service) metricQueryRead(ctx context.Context, r Range, q MetricQuery, expr string) (*MetricResult, error) {
	b := s.newBatch(ctx, r)
	top := fmt.Sprintf("topk(%d, %s)", maxExplorerSeries, expr)
	b.rangeQuery("series", top)
	b.instant("current", top)
	res := promDuration(overlayResolution(r))
	horizon := r.Duration / 4
	if horizon < time.Hour {
		horizon = time.Hour
	}
	switch q.Overlay {
	case "anomaly":
		lookback := 24 * time.Hour
		if r.Duration > 24*time.Hour {
			lookback = 7 * 24 * time.Hour
		}
		window := "[" + promDuration(lookback) + ":" + res + "]"
		b.rangeQuery("mean", fmt.Sprintf("avg_over_time((%s)%s) and %s", expr, window, top))
		b.rangeQuery("sd", fmt.Sprintf("stddev_over_time((%s)%s) and %s", expr, window, top))
	case "forecast":
		window := "[" + promDuration(r.Duration) + ":" + res + "]"
		b.instant("from", fmt.Sprintf("predict_linear((%s)%s, 0) and %s", expr, window, top))
		b.instant("to", fmt.Sprintf("predict_linear((%s)%s, %d) and %s", expr, window, int64(horizon/time.Second), top))
	}
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &MetricResult{Query: q, Range: r.Key, Series: []NamedSeries{}, Current: []NameValue{}}
	for _, series := range b.series["series"] {
		line := named([]Series{series}, "", 1)[0]
		line.Name = seriesName(series.Labels, q.GroupBy)
		out.Series = append(out.Series, line)
	}
	sort.Slice(out.Series, func(i, j int) bool { return out.Series[i].Name < out.Series[j].Name })
	for _, sample := range b.samples["current"] {
		out.Current = append(out.Current, NameValue{Name: seriesName(sample.Labels, q.GroupBy), Value: number(sample.Value)})
	}
	if q.Overlay == "anomaly" {
		out.Bands = bands(b.series["series"], b.series["mean"], b.series["sd"], q.GroupBy)
	}
	if q.Overlay == "forecast" {
		to := map[string]float64{}
		for _, sample := range b.samples["to"] {
			to[seriesName(sample.Labels, q.GroupBy)] = sample.Value
		}
		end := b.at.Unix()
		for _, sample := range b.samples["from"] {
			name := seriesName(sample.Labels, q.GroupBy)
			v, ok := to[name]
			if !ok || math.IsNaN(v) || math.IsNaN(sample.Value) {
				continue
			}
			out.Forecast = append(out.Forecast, NamedSeries{Name: name, Points: []Point{{T: end, V: sample.Value}, {T: end + int64(horizon/time.Second), V: v}}})
		}
		sort.Slice(out.Forecast, func(i, j int) bool { return out.Forecast[i].Name < out.Forecast[j].Name })
	}
	sort.Slice(out.Current, func(i, j int) bool {
		a, b := out.Current[i].Value, out.Current[j].Value
		if a == nil || b == nil {
			return a != nil
		}
		return *a > *b
	})
	return out, nil
}

func filterLabels(filters []MetricFilter) []string {
	out := []string{}
	for _, f := range filters {
		out = append(out, f.Label)
	}
	return out
}

// bands pairs each series with its rolling mean and deviation.
func bands(series, mean, sd []Series, groupBy []string) []Band {
	byName := func(list []Series) map[string]map[int64]float64 {
		out := map[string]map[int64]float64{}
		for _, s := range list {
			points := map[int64]float64{}
			for _, p := range s.Points {
				points[p.T] = p.V
			}
			out[seriesName(s.Labels, groupBy)] = points
		}
		return out
	}
	means, sds := byName(mean), byName(sd)
	out := []Band{}
	for _, s := range series {
		name := seriesName(s.Labels, groupBy)
		m, d := means[name], sds[name]
		if m == nil || d == nil {
			continue
		}
		band := Band{Name: name, Points: []BandPoint{}}
		for _, p := range s.Points {
			mv, ok1 := m[p.T]
			dv, ok2 := d[p.T]
			if !ok1 || !ok2 || math.IsNaN(mv) || math.IsNaN(dv) {
				continue
			}
			lo, hi := mv-anomalySigmas*dv, mv+anomalySigmas*dv
			band.Points = append(band.Points, BandPoint{T: p.T, Lo: lo, Hi: hi})
			if p.V < lo || p.V > hi {
				band.Outside++
			}
		}
		out = append(out, band)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Name < out[j].Name })
	return out
}
