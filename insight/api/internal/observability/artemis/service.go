package artemis

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"math"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// cacheTTL is how long an answer is reused. Agents send every 5 seconds and pages
// re-read as often, so each read sees new data; every viewer of a workspace in
// the same 5 seconds shares one set of queries to the hub.
const cacheTTL = 5 * time.Second

// ErrUnknownService is a service the workspace has not reported in the range.
var ErrUnknownService = errors.New("artemis: service not found in this workspace")

// Service answers the Observability pages from Prometheus.
type Service struct {
	q     Querier
	lt    LogsTraces // nil when the querier cannot read Loki and Tempo
	pf    Profiler   // nil when the querier cannot read Pyroscope
	now   func() time.Time
	mu    sync.Mutex
	cache map[string]cacheEntry

	// What each trace-data source covers (coverage.go).
	covMu sync.Mutex
	cov   map[string]coverageEntry

	// Scorecard log counts, kept longer than cache (scorecard.go).
	logsMu        sync.Mutex
	logCounts     map[string]scorecardLogCounts
	logRefreshing map[string]bool

	// Endpoint breakdowns being joined in the background (repeated_calls.go),
	// guarded by mu.
	breakdownWarming map[string]bool

	// Gatus statuses for Uptime Checks (gatus.go); nil = metrics only.
	gatus *GatusReader

	// R8 mappings for mobile stack traces (mobile_r8.go); nil = none.
	r8      MobileMappings
	r8Mu    sync.Mutex
	r8Cache map[string]string

	// Reads of the trace store under way, by cache key (shared.go); guarded by mu.
	inflight map[string]*sharedCall
	// Reads kept warm while people look at them (shared.go); guarded by mu.
	warm map[string]*warmKey
	// Where answers are kept between API starts (kept_answers.go); nil =
	// nowhere. Guarded by mu.
	keeper *keeper

	// Query texts already read (statement_texts.go).
	texts knownTexts

	mobileSettings *mobileSettingsCache
	// Stored issue statuses, for mobile issues (mobile_issues.go); nil = none.
	issueStates IssueStatesSource
	// CISA KEV for the known-exploited monitor (security_more.go); nil = none.
	exploits ExploitReader
}

type cacheEntry struct {
	at    time.Time
	value any
	// ttl and keep are set by shared (shared.go): how long the answer is
	// fresh, and how long it may still be served while a newer one is read.
	// Zero means cacheTTL and no stale serving.
	ttl, keep time.Duration
	// holes: the answer left out a part still being read (leftOut).
	holes bool
}

// fresh is how long the entry answers without a new read.
func (e cacheEntry) fresh() time.Duration {
	if e.ttl > 0 {
		return e.ttl
	}
	return cacheTTL
}

// kept is how long the entry stays in the cache at all.
func (e cacheEntry) kept() time.Duration {
	if e.keep > e.fresh() {
		return e.keep
	}
	return e.fresh()
}

func NewService(q Querier) *Service {
	s := &Service{q: limitBackground(q), now: time.Now, cache: map[string]cacheEntry{}, logCounts: map[string]scorecardLogCounts{}, logRefreshing: map[string]bool{}}
	if lt, ok := q.(LogsTraces); ok {
		s.lt = limitLogsTraces(lt, s.q)
	}
	if pf, ok := q.(Profiler); ok {
		s.pf = pf
	}
	return s
}

// WithClock replaces the clock, for tests.
// WithGatus reads failing conditions and connected Gatus for Uptime Checks.
func (s *Service) WithGatus(g *GatusReader) *Service {
	s.gatus = g
	return s
}

func (s *Service) WithClock(now func() time.Time) *Service {
	s.now = now
	return s
}

func (s *Service) cached(key string) (any, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	entry, ok := s.cache[key]
	if !ok || s.now().Sub(entry.at) > entry.fresh() {
		return nil, false
	}
	return entry.value, true
}

func (s *Service) remember(key string, value any) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.store(key, cacheEntry{at: s.now(), value: value})
}

// rememberFor is remember with its own freshness and no stale serving: an
// answer read on request that is too costly to keep warm (an issue's detail
// scans its spans in Tempo) but stays valid as long as the range's answers.
func (s *Service) rememberFor(key string, value any, ttl time.Duration) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.store(key, cacheEntry{at: s.now(), value: value, ttl: ttl})
}

// maxCacheEntries bounds the cache: answers are kept for days to be served
// while a newer one is read (sharedStaleFor), and a list of logs or traces
// can be a few hundred kilobytes, under an API memory limit of 512 MiB. Past
// it the answers read longest ago go first: what is still looked at is read
// again, so it stays.
const maxCacheEntries = 600

// store keeps entry under key; s.mu is held.
func (s *Service) store(key string, entry cacheEntry) {
	if s.cache == nil {
		s.cache = map[string]cacheEntry{}
	}
	if len(s.cache) > 256 {
		for k, old := range s.cache {
			if entry.at.Sub(old.at) > old.kept() {
				delete(s.cache, k)
			}
		}
	}
	if _, replaces := s.cache[key]; !replaces && len(s.cache) >= maxCacheEntries {
		s.dropOldest(len(s.cache) - maxCacheEntries*9/10)
	}
	s.cache[key] = entry
}

// dropOldest removes the n answers read longest ago; s.mu is held.
func (s *Service) dropOldest(n int) {
	keys := make([]string, 0, len(s.cache))
	for k := range s.cache {
		keys = append(keys, k)
	}
	sort.Slice(keys, func(i, j int) bool { return s.cache[keys[i]].at.Before(s.cache[keys[j]].at) })
	for _, k := range keys[:min(n, len(keys))] {
		delete(s.cache, k)
	}
}

// batch runs instant and range queries concurrently and fails if any fails.
type batch struct {
	s       *Service
	ctx     context.Context
	at      time.Time
	r       Range
	wg      sync.WaitGroup
	mu      sync.Mutex
	err     error
	samples map[string][]Sample
	series  map[string][]Series
	// skipped names the optional reads the stores refused.
	skipped []string
}

// batchEnd is where a batch of reads ends. Aligned to the cache's lifetime so
// concurrent viewers see the same window. Not to the step: a 1-minute step
// would hold every figure still for a minute while the page re-reads every 5
// seconds.
func (s *Service) batchEnd(r Range) time.Time {
	if !r.End.IsZero() {
		return r.End
	}
	return s.now().Truncate(cacheTTL)
}

func (s *Service) newBatch(ctx context.Context, r Range) *batch {
	at := s.batchEnd(r)
	return &batch{s: s, ctx: ctx, at: at, r: r, samples: map[string][]Sample{}, series: map[string][]Series{}}
}

// endOf is where a range ends: its fixed end, or now for a relative range.
func (s *Service) endOf(r Range) time.Time {
	if !r.End.IsZero() {
		return r.End
	}
	return s.now()
}

func (b *batch) fail(err error) {
	b.mu.Lock()
	if b.err == nil {
		b.err = err
	}
	b.mu.Unlock()
}

func (b *batch) instant(name, expr string) {
	b.wg.Add(1)
	go func() {
		defer b.wg.Done()
		result, err := b.s.q.Query(b.ctx, expr, b.at)
		if err != nil {
			b.fail(err)
			return
		}
		b.mu.Lock()
		b.samples[name] = result
		b.mu.Unlock()
	}()
}

// optional is an instant read the page can stand without: when the stores
// refuse it (too large for their limits, too slow), its samples stay empty
// and its name goes to b.skipped instead of failing the whole batch.
func (b *batch) optional(name, expr string) {
	b.wg.Add(1)
	go func() {
		defer b.wg.Done()
		result, err := b.s.q.Query(b.ctx, expr, b.at)
		b.mu.Lock()
		defer b.mu.Unlock()
		if err != nil {
			b.skipped = append(b.skipped, name)
			slog.Default().WarnContext(b.ctx, "observability: optional read skipped", slog.String("read", name), slog.String("cause", err.Error()))
			return
		}
		b.samples[name] = result
	}()
}

// wasSkipped says whether an optional read was refused.
func (b *batch) wasSkipped(name string) bool {
	b.mu.Lock()
	defer b.mu.Unlock()
	for _, n := range b.skipped {
		if n == name {
			return true
		}
	}
	return false
}

func (b *batch) rangeQuery(name, expr string) {
	if b.days() {
		expr = namespacesOnce(expr)
	}
	b.wg.Add(1)
	go func() {
		defer b.wg.Done()
		result, err := b.s.q.QueryRange(b.ctx, expr, b.at.Add(-b.r.Duration), b.at, b.r.Step)
		if err != nil {
			b.fail(err)
			return
		}
		b.mu.Lock()
		b.series[name] = result
		b.mu.Unlock()
	}()
}

// splitRangeSpan is the longest piece a histogram range query reads at once:
// the hub keeps span metrics at a few seconds' resolution, and 24 hours of a
// workspace's ~48k bucket series selected over VictoriaMetrics' billion-sample
// limit (the Overview's latency chart failed, and Scorecards with it).
const splitRangeSpan = 12 * time.Hour

// rangeQuerySplit is rangeQuery read in pieces of at most splitRangeSpan
// (aligned to the step, four at a time) and joined per series.
func (b *batch) rangeQuerySplit(name, expr string) { b.rangeQueryPieces(name, expr, splitRangeSpan) }

// rangeQueryPieces is rangeQuerySplit in pieces of at most longest.
func (b *batch) rangeQueryPieces(name, expr string, longest time.Duration) {
	start, end, step := b.at.Add(-b.r.Duration), b.at, b.r.Step
	if b.r.Duration <= longest || step <= 0 {
		b.rangeQuery(name, expr)
		return
	}
	span := longest.Truncate(step)
	if span <= 0 {
		span = step
	}
	type piece struct{ from, to time.Time }
	var pieces []piece
	for from := start; !from.After(end); from = from.Add(span) {
		to := from.Add(span - step)
		if to.After(end) {
			to = end
		}
		pieces = append(pieces, piece{from, to})
	}
	b.wg.Add(1)
	go func() {
		defer b.wg.Done()
		results := make([][]Series, len(pieces))
		errs := make([]error, len(pieces))
		sem := make(chan struct{}, 4)
		var wg sync.WaitGroup
		for i, p := range pieces {
			wg.Add(1)
			sem <- struct{}{}
			go func() {
				defer func() { <-sem; wg.Done() }()
				results[i], errs[i] = b.s.q.QueryRange(b.ctx, expr, p.from, p.to, step)
			}()
		}
		wg.Wait()
		for _, err := range errs {
			if err != nil {
				b.fail(err)
				return
			}
		}
		b.mu.Lock()
		b.series[name] = joinSeries(results)
		b.mu.Unlock()
	}()
}

// joinSeries joins the pieces of one range query: points of the same labels
// in time order, a time read twice kept once.
func joinSeries(pieces [][]Series) []Series {
	index := map[string]int{}
	var out []Series
	for _, list := range pieces {
		for _, se := range list {
			key := labelsKey(se.Labels)
			i, ok := index[key]
			if !ok {
				i = len(out)
				index[key] = i
				out = append(out, Series{Labels: se.Labels})
			}
			out[i].Points = append(out[i].Points, se.Points...)
		}
	}
	for i := range out {
		pts := out[i].Points
		sort.Slice(pts, func(a, c int) bool { return pts[a].T < pts[c].T })
		kept := pts[:0]
		for _, p := range pts {
			if len(kept) > 0 && kept[len(kept)-1].T == p.T {
				continue
			}
			kept = append(kept, p)
		}
		out[i].Points = kept
	}
	return out
}

func labelsKey(labels map[string]string) string {
	keys := make([]string, 0, len(labels))
	for k := range labels {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	var sb strings.Builder
	for _, k := range keys {
		sb.WriteString(k)
		sb.WriteByte(0)
		sb.WriteString(labels[k])
		sb.WriteByte(0)
	}
	return sb.String()
}

func (b *batch) wait() error {
	b.wg.Wait()
	return b.err
}

// number is a value a page can show: NaN and ±Inf (a ratio over no traffic,
// a quantile over no requests) become null.
func number(v float64) *float64 {
	if math.IsNaN(v) || math.IsInf(v, 0) {
		return nil
	}
	return &v
}

func scaled(v *float64, factor float64) *float64 {
	if v == nil {
		return nil
	}
	out := *v * factor
	return &out
}

func byLabel(samples []Sample, label string) map[string]float64 {
	out := make(map[string]float64, len(samples))
	for _, sample := range samples {
		out[sample.Labels[label]] = sample.Value
	}
	return out
}

func lookup(values map[string]float64, key string) *float64 {
	v, ok := values[key]
	if !ok {
		return nil
	}
	return number(v)
}

// NamedSeries is one line of a chart.
type NamedSeries struct {
	Name   string  `json:"name"`
	Points []Point `json:"points"`
}

// namedByPod names each series "namespace/pod", as PodRow keys a pod.
func namedByPod(series []Series) []NamedSeries {
	// Name before named() sorts: indexing series[i] after the sort gave
	// every pod another pod's line.
	keyed := make([]Series, len(series))
	for i, s := range series {
		keyed[i] = Series{Labels: map[string]string{"pod": podKey(s.Labels)}, Points: s.Points}
	}
	return named(keyed, "pod", 1)
}

func named(series []Series, label string, factor float64) []NamedSeries {
	out := make([]NamedSeries, 0, len(series))
	for _, s := range series {
		points := make([]Point, 0, len(s.Points))
		for _, p := range s.Points {
			if math.IsNaN(p.V) || math.IsInf(p.V, 0) {
				continue
			}
			points = append(points, Point{T: p.T, V: p.V * factor})
		}
		name := s.Labels[label]
		if name == "" {
			name = "total"
		}
		out = append(out, NamedSeries{Name: name, Points: points})
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Name < out[j].Name })
	return out
}

// --- Workspaces ---

// WorkspaceSummary is a workspace as discovery saw it.
type WorkspaceSummary struct {
	Workspace
	Namespaces []string `json:"namespaces"`
	Pods       int      `json:"pods"`
	Services   int      `json:"services"`
	Hosts      int      `json:"hosts"`
	// Registered is true for a project an administrator created (or the
	// seeding did); the fields below describe it. A pair that reports data
	// but belongs to no project is unassigned and shown to administrators only.
	Registered  bool   `json:"registered"`
	Reporting   bool   `json:"reporting"`
	ProjectID   int64  `json:"project_id,omitempty"`
	ProjectName string `json:"project_name,omitempty"`
	Kind        string `json:"kind,omitempty"`
	// Platform is where an agent project's agent runs: empty for Kubernetes,
	// "linux" or "windows" for hosts, "hosts" for a group of both.
	Platform      string `json:"platform,omitempty"`
	WorkspaceID   int64  `json:"workspace_id,omitempty"`
	WorkspaceSlug string `json:"workspace_slug,omitempty"`
	WorkspaceName string `json:"workspace_name,omitempty"`
}

// WithRegistry joins what the stores report with the registered projects: a
// registered project is listed even before it sends anything, and a reporting
// pair without a project is kept, unregistered.
func WithRegistry(discovered []WorkspaceSummary, projects []ProjectRef) []WorkspaceSummary {
	byKey := map[string]int{}
	out := make([]WorkspaceSummary, 0, len(discovered)+len(projects))
	for _, summary := range discovered {
		summary.Reporting = true
		byKey[summary.Key()] = len(out)
		out = append(out, summary)
	}
	for _, p := range projects {
		i, ok := byKey[p.Key()]
		if !ok {
			i = len(out)
			byKey[p.Key()] = i
			out = append(out, WorkspaceSummary{Workspace: p.Workspace, Namespaces: []string{}})
		}
		s := &out[i]
		s.Registered, s.ProjectID, s.ProjectName, s.Kind, s.Platform = true, p.ProjectID, p.ProjectName, p.Kind, p.Platform
		s.WorkspaceID, s.WorkspaceSlug, s.WorkspaceName = p.WorkspaceID, p.WorkspaceSlug, p.WorkspaceName
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Key() < out[j].Key() })
	return out
}

// Workspaces lists every cluster/project that sent pod tags or traces in the
// last day. This is how a newly installed agent appears without registration.
// Workspaces lists the workspaces the hub hears from, read through shared
// (shared.go): every page asks for it, and its service count reads a day of
// span metrics (3-7 s on a busy hub), so a page gets the last answer at once.
func (s *Service) Workspaces(ctx context.Context) ([]WorkspaceSummary, error) {
	value, err := s.shared(ctx, "workspaces", workspacesRange, func(ctx context.Context) (any, error) { return s.workspacesRead(ctx) })
	if err != nil {
		return nil, err
	}
	return value.([]WorkspaceSummary), nil
}

// workspacesRange gives the workspace list a freshness of 30 s.
var workspacesRange = Range{Key: "workspaces", Duration: 6 * time.Hour}

func (s *Service) workspacesRead(ctx context.Context) ([]WorkspaceSummary, error) {
	b := s.newBatch(ctx, Range{Step: cacheTTL})
	b.instant("pods", podsPerNamespace)
	b.instant("services", servicesPerWorkspace(24*time.Hour))
	b.instant("hosts", hostsPerWorkspace)
	if err := b.wait(); err != nil {
		return nil, err
	}
	found := map[string]*WorkspaceSummary{}
	get := func(cluster, project string) *WorkspaceSummary {
		w := Workspace{Cluster: cluster, Project: project}
		if found[w.Key()] == nil {
			found[w.Key()] = &WorkspaceSummary{Workspace: w, Namespaces: []string{}}
		}
		return found[w.Key()]
	}
	for _, sample := range b.samples["pods"] {
		cluster, project := sample.Labels["cluster"], sample.Labels["project"]
		if !ValidLabel(cluster) || !ValidLabel(project) {
			continue
		}
		summary := get(cluster, project)
		summary.Pods += int(sample.Value)
		if ns := sample.Labels["namespace"]; ns != "" {
			summary.Namespaces = append(summary.Namespaces, ns)
		}
	}
	for _, sample := range b.samples["services"] {
		cluster, project := sample.Labels["k8s_cluster_name"], sample.Labels["artemis_project"]
		if !ValidLabel(cluster) || !ValidLabel(project) {
			continue
		}
		get(cluster, project).Services = int(sample.Value)
	}
	for _, sample := range b.samples["hosts"] {
		cluster, project := sample.Labels["cluster"], sample.Labels["project"]
		if !ValidLabel(cluster) || !ValidLabel(project) {
			continue
		}
		get(cluster, project).Hosts = int(sample.Value)
	}
	out := make([]WorkspaceSummary, 0, len(found))
	for _, summary := range found {
		sort.Strings(summary.Namespaces)
		out = append(out, *summary)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Key() < out[j].Key() })
	return out, nil
}

// --- Overview ---

// ServiceRow is one service's current health, Datadog's service list row.
type ServiceRow struct {
	Name        string   `json:"name"`
	Namespace   string   `json:"namespace"`
	Environment string   `json:"environment"`
	RPS         *float64 `json:"rps"`
	ErrorPct    *float64 `json:"error_pct"`
	P95Ms       *float64 `json:"p95_ms"`
	// LatencyIsMean: P95Ms holds the average response time (an Azure App
	// Service with neither Application Insights nor HTTP logs).
	LatencyIsMean bool `json:"latency_is_mean,omitempty"`
	// SLO burn inputs over the last hour (recording rules on the hub; target
	// 99.5% success and 95% of requests within 500 ms).
	SLOErrorRatio1h *float64 `json:"slo_error_ratio_1h"`
	SLOSlowRatio1h  *float64 `json:"slo_slow_ratio_1h"`
	// Traced is false for a service whose pods run in the workspace but
	// answered no traced request in the range.
	Traced bool `json:"traced"`
	// OutboundRPS is the service's own calls out (client and producer
	// spans) per second over the range: a worker that serves no request
	// but calls others is busy, not idle.
	OutboundRPS *float64 `json:"outbound_rps,omitempty"`
	// Kind is "application", "platform" or "job" (ServiceKind). Group is set
	// on a CronJob's row: the name its runs share, which is also the row's name.
	Kind  string `json:"kind"`
	Group string `json:"group,omitempty"`
	// Language is the OpenTelemetry SDK's language (telemetry.sdk.language)
	// as the service's traces report it or, without SDK spans, the runtime
	// its pods' busiest process runs (java, nodejs, go, ...) or the well-known
	// server it is (nginx, redis, mongodb, ...); empty when neither says.
	Language string `json:"language,omitempty"`
}

// OverviewTiles are the numbers at the top of the page. RPS, ErrorPct and
// WorstP95Ms describe application services only, so a platform component's
// traffic or a CronJob's slow run does not set the headline; a workspace with
// no application falls back to every row. Services counts every row.
type OverviewTiles struct {
	Services               int      `json:"services"`
	RPS                    *float64 `json:"rps"`
	ErrorPct               *float64 `json:"error_pct"`
	WorstP95Ms             *float64 `json:"worst_p95_ms"`
	Pods                   int      `json:"pods"`
	PodsNotRunning         int      `json:"pods_not_running"`
	Restarts               int      `json:"restarts"`
	DeploymentsUnavailable int      `json:"deployments_unavailable"`
	ProbesUp               int      `json:"probes_up"`
	ProbesDown             int      `json:"probes_down"`
}

// Overview is the workspace landing page.
type Overview struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Tiles       OverviewTiles `json:"tiles"`
	Services    []ServiceRow  `json:"services"`
	Traffic     []NamedSeries `json:"traffic"`
	Errors      []NamedSeries `json:"errors"`
	// Latency is each service's p95 in milliseconds, for the table's
	// sparklines (phase 11.1).
	Latency []NamedSeries `json:"latency"`
}

// Overview is read through shared (shared.go).
func (s *Service) Overview(ctx context.Context, w Workspace, r Range) (*Overview, error) {
	key := "overview|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.overviewRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Overview), nil
}

func (s *Service) overviewRead(ctx context.Context, w Workspace, r Range) (*Overview, error) {
	b := s.newBatch(ctx, r)
	current := 5 * time.Minute
	b.instant("seen", servicesSeen(w, r))
	b.instant("deployed", servicesDeployed(w))
	b.instant("out", outboundRate(w, r))
	b.instant("rps", requestRate(w, "service_name", current))
	b.instant("err", errorPercent(w, "service_name", current, errorExclusions()...))
	b.instant("p95", latencyQuantile(w, 0.95, "service_name", current, latencyExclusions()...))
	b.instant("slo_err", sloRatio(w, "unified_slo:errors:ratio_rate1h"))
	b.instant("slo_slow", sloRatio(w, "unified_slo:slow:ratio_rate1h"))
	b.instant("phase", podPhase(w))
	b.instant("restarts", podRestarts(w, r))
	b.instant("deploy_unavailable", deploymentGauge(w, "kube_deployment_status_replicas_unavailable"))
	b.instant("probes", probes(w))
	b.rangeQuery("traffic", requestRate(w, "service_name", r.Window))
	b.rangeQuery("errors", errorPercent(w, "service_name", r.Window, errorExclusions()...))
	b.rangeQuerySplit("latency", latencyQuantile(w, 0.95, "service_name", r.Window, latencyExclusions()...))
	if err := b.wait(); err != nil {
		return nil, err
	}

	rps, errs, p95 := byLabel(b.samples["rps"], "service_name"), byLabel(b.samples["err"], "service_name"), byLabel(b.samples["p95"], "service_name")
	sloErr, sloSlow := byLabel(b.samples["slo_err"], "service_name"), byLabel(b.samples["slo_slow"], "service_name")
	out := &Overview{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Services: []ServiceRow{}}
	seen := map[string]bool{}
	for _, sample := range b.samples["seen"] {
		name := sample.Labels["service_name"]
		if name == "" || seen[name] {
			continue
		}
		seen[name] = true
		out.Services = append(out.Services, ServiceRow{
			Name: name, Namespace: sample.Labels["k8s_namespace_name"], Environment: sample.Labels["deployment_environment_name"],
			RPS: lookup(rps, name), ErrorPct: lookup(errs, name), P95Ms: scaled(lookup(p95, name), 1000),
			SLOErrorRatio1h: lookup(sloErr, name), SLOSlowRatio1h: lookup(sloSlow, name), Traced: true,
		})
	}
	for _, sample := range b.samples["deployed"] {
		name := sample.Labels["service"]
		if name == "" || seen[name] {
			continue
		}
		seen[name] = true
		out.Services = append(out.Services, ServiceRow{Name: name, Namespace: sample.Labels["namespace"], Environment: sample.Labels["env"]})
	}
	outbound := byLabel(b.samples["out"], "service_name")
	for i := range out.Services {
		out.Services[i].OutboundRPS = lookup(outbound, out.Services[i].Name)
	}
	out.Services = mergeCronJobs(out.Services)
	sort.Slice(out.Services, func(i, j int) bool { return out.Services[i].Name < out.Services[j].Name })

	tiles := &out.Tiles
	tiles.Services = len(out.Services)
	tiles.RPS, tiles.ErrorPct, tiles.WorstP95Ms = headline(out.Services)
	for _, sample := range b.samples["phase"] {
		tiles.Pods++
		if phase := sample.Labels["phase"]; phase != "Running" && phase != "Succeeded" {
			tiles.PodsNotRunning++
		}
	}
	for _, sample := range b.samples["restarts"] {
		tiles.Restarts += int(math.Round(sample.Value))
	}
	for _, sample := range b.samples["deploy_unavailable"] {
		if sample.Value > 0 {
			tiles.DeploymentsUnavailable++
		}
	}
	for _, sample := range b.samples["probes"] {
		if sample.Value >= 1 {
			tiles.ProbesUp++
		} else {
			tiles.ProbesDown++
		}
	}
	out.Traffic = mergeJobSeries(named(b.series["traffic"], "service_name", 1), true)
	out.Errors = mergeJobSeries(named(b.series["errors"], "service_name", 1), false)
	out.Latency = mergeJobSeries(named(b.series["latency"], "service_name", 1000), false)
	return out, nil
}

// mergeCronJobs sets every row's kind and folds the runs of one CronJob into
// one row named after the CronJob: requests added, p95 the worst run's, error
// rate weighted by requests (the worst run's when none reports any), traced
// when any run was. The first run's namespace and environment stand.
func mergeCronJobs(rows []ServiceRow) []ServiceRow {
	out := make([]ServiceRow, 0, len(rows))
	index := map[string]int{}
	type weight struct{ errSum, rps float64 }
	weights := map[string]*weight{}
	for _, row := range rows {
		row.Kind = ServiceKind(row.Name, row.Namespace)
		if row.Kind != KindJob {
			out = append(out, row)
			continue
		}
		group := ServiceGroup(row.Name)
		at, ok := index[group]
		if !ok {
			row.Name, row.Group = group, group
			index[group] = len(out)
			weights[group] = &weight{}
			if row.RPS != nil && row.ErrorPct != nil {
				weights[group].errSum, weights[group].rps = *row.ErrorPct**row.RPS, *row.RPS
			}
			out = append(out, row)
			continue
		}
		merged := &out[at]
		if row.RPS != nil {
			sum := *row.RPS
			if merged.RPS != nil {
				sum += *merged.RPS
			}
			merged.RPS = &sum
		}
		if row.OutboundRPS != nil {
			sum := *row.OutboundRPS
			if merged.OutboundRPS != nil {
				sum += *merged.OutboundRPS
			}
			merged.OutboundRPS = &sum
		}
		if row.P95Ms != nil && (merged.P95Ms == nil || *row.P95Ms > *merged.P95Ms) {
			v := *row.P95Ms
			merged.P95Ms = &v
		}
		if row.ErrorPct != nil {
			if row.RPS != nil {
				weights[group].errSum += *row.ErrorPct * *row.RPS
				weights[group].rps += *row.RPS
			}
			if merged.ErrorPct == nil || *row.ErrorPct > *merged.ErrorPct {
				v := *row.ErrorPct
				merged.ErrorPct = &v
			}
		}
		merged.Traced = merged.Traced || row.Traced
	}
	for group, at := range index {
		if w := weights[group]; w.rps > 0 {
			v := w.errSum / w.rps
			out[at].ErrorPct = &v
		}
	}
	return out
}

// mergeJobSeries names the lines of a CronJob's runs after the CronJob, to
// match its merged row: summed per timestamp for traffic, the highest for
// error rate and latency.
func mergeJobSeries(series []NamedSeries, sum bool) []NamedSeries {
	out := make([]NamedSeries, 0, len(series))
	index := map[string]int{}
	for _, line := range series {
		if ServiceKind(line.Name, "") != KindJob {
			out = append(out, line)
			continue
		}
		group := ServiceGroup(line.Name)
		at, ok := index[group]
		if !ok {
			index[group] = len(out)
			out = append(out, NamedSeries{Name: group, Points: append([]Point{}, line.Points...)})
			continue
		}
		points := map[int64]float64{}
		for _, p := range out[at].Points {
			points[p.T] = p.V
		}
		for _, p := range line.Points {
			if old, seen := points[p.T]; !seen {
				points[p.T] = p.V
			} else if sum {
				points[p.T] = old + p.V
			} else if p.V > old {
				points[p.T] = p.V
			}
		}
		merged := make([]Point, 0, len(points))
		for t, v := range points {
			merged = append(merged, Point{T: t, V: v})
		}
		sort.Slice(merged, func(i, j int) bool { return merged[i].T < merged[j].T })
		out[at].Points = merged
	}
	return out
}

// headline is the tiles' requests per second, error rate and worst p95,
// from application rows (every row when there is none).
func headline(rows []ServiceRow) (rps, errPct, worst *float64) {
	pick := func(only bool) []ServiceRow {
		out := []ServiceRow{}
		for _, row := range rows {
			if !only || row.Kind == KindApplication {
				out = append(out, row)
			}
		}
		return out
	}
	use := pick(true)
	if len(use) == 0 {
		use = pick(false)
	}
	var total, errSum float64
	counted := false
	for _, row := range use {
		if row.RPS != nil {
			total += *row.RPS
			counted = true
			if row.ErrorPct != nil {
				errSum += *row.ErrorPct * *row.RPS
			}
		}
		if row.P95Ms != nil && (worst == nil || *row.P95Ms > *worst) {
			v := *row.P95Ms
			worst = &v
		}
	}
	if counted {
		rps = &total
		if total > 0 {
			v := errSum / total
			errPct = &v
		} else {
			zero := 0.0
			errPct = &zero
		}
	}
	return rps, errPct, worst
}

// withMatchers returns base followed by extra, as a new slice.
func withMatchers(base []string, extra []string) []string {
	return append(append([]string{}, base...), extra...)
}

// --- Service detail ---

// EndpointRow is one operation of a service (Datadog's resource).
type EndpointRow struct {
	Name     string   `json:"name"`
	RPS      *float64 `json:"rps"`
	ErrorPct *float64 `json:"error_pct"`
	P95Ms    *float64 `json:"p95_ms"`
	// Prev* are the same five minutes one range earlier; null when it had no requests.
	PrevRPS      *float64 `json:"prev_rps"`
	PrevErrorPct *float64 `json:"prev_error_pct"`
	PrevP95Ms    *float64 `json:"prev_p95_ms"`
	// Requests, Errors and TotalSeconds cover the whole range: Datadog's
	// hits, errors and total time (requests times their duration), which
	// ranks the operations that take most of the service's time.
	Requests     *float64 `json:"requests"`
	Errors       *float64 `json:"errors"`
	TotalSeconds *float64 `json:"total_s"`
	RangeP95Ms   *float64 `json:"range_p95_ms"`
	// LongPoll marks an operation that waits for work by design: it stays in
	// the table but is left out of the service's latency. Probe marks scanner
	// traffic; probes are taken out of Endpoints into ServiceDetail.Probes.
	LongPoll bool `json:"long_poll,omitempty"`
	Probe    bool `json:"probe,omitempty"`
	// LongPollReason says how a long poll was recognised: "name" or "shape"
	// (its durations sit at a long fixed wait).
	LongPollReason string `json:"long_poll_reason,omitempty"`
	// HealthCheck marks an operation the nodes' kubelets call; those are taken
	// out of Endpoints into ServiceDetail.HealthChecks.
	HealthCheck bool `json:"health_check,omitempty"`
	// DisplayName is Name for people: an operation the agent could not read
	// the path of is "POST (path not captured)". Name stays the filter key.
	DisplayName string `json:"display_name"`
}

// ProbeSummary is the one row scanner traffic folds into.
type ProbeSummary struct {
	// Count is the distinct operations, Requests their hits over the range.
	Count    int      `json:"count"`
	Requests float64  `json:"requests"`
	Top      []string `json:"top"`
}

// summarizeProbes removes probe rows from endpoints and sums them up; the
// summary is nil when there were none. Top names are the busiest five.
func summarizeProbes(rows []EndpointRow) ([]EndpointRow, *ProbeSummary) {
	return foldRows(rows, func(r EndpointRow) bool { return r.Probe })
}

// summarizeHealthChecks folds the health-check rows the same way.
func summarizeHealthChecks(rows []EndpointRow) ([]EndpointRow, *ProbeSummary) {
	return foldRows(rows, func(r EndpointRow) bool { return r.HealthCheck })
}

func foldRows(rows []EndpointRow, fold func(EndpointRow) bool) ([]EndpointRow, *ProbeSummary) {
	kept := make([]EndpointRow, 0, len(rows))
	probes := []EndpointRow{}
	for _, row := range rows {
		if fold(row) {
			probes = append(probes, row)
		} else {
			kept = append(kept, row)
		}
	}
	if len(probes) == 0 {
		return kept, nil
	}
	hits := func(r EndpointRow) float64 {
		if r.Requests != nil {
			return *r.Requests
		}
		return 0
	}
	sort.SliceStable(probes, func(i, j int) bool { return hits(probes[i]) > hits(probes[j]) })
	sum := &ProbeSummary{Count: len(probes), Top: []string{}}
	for i, row := range probes {
		sum.Requests += hits(row)
		if i < 5 {
			sum.Top = append(sum.Top, row.Name)
		}
	}
	return kept, sum
}

// LatencyBucket is one bar of the latency distribution: requests that took
// longer than the bucket before it and at most UpperMs (null for the rest).
type LatencyBucket struct {
	UpperMs *float64 `json:"upper_ms"`
	Count   float64  `json:"count"`
}

// latencyBuckets turns Prometheus's cumulative buckets into one count per bar.
func latencyBuckets(samples []Sample) []LatencyBucket {
	sort.Slice(samples, func(i, j int) bool {
		a, _ := strconv.ParseFloat(samples[i].Labels["le"], 64)
		b, _ := strconv.ParseFloat(samples[j].Labels["le"], 64)
		return a < b
	})
	out := []LatencyBucket{}
	previous := 0.0
	for _, sample := range samples {
		le, err := strconv.ParseFloat(sample.Labels["le"], 64)
		if err != nil || math.IsNaN(sample.Value) {
			continue
		}
		bucket := LatencyBucket{Count: math.Max(sample.Value-previous, 0)}
		if !math.IsInf(le, 1) {
			upper := le * 1000
			bucket.UpperMs = &upper
		}
		previous = math.Max(previous, sample.Value)
		out = append(out, bucket)
	}
	return out
}

// DependencyRow is one edge of the service map around a service.
type DependencyRow struct {
	// ID is the peer's stable id (peers.go): the service name for a service,
	// otherwise a hash; Service is its display name, never an address.
	ID       string   `json:"id"`
	Service  string   `json:"service"`
	System   string   `json:"system"`
	RPS      *float64 `json:"rps"`
	ErrorPct *float64 `json:"error_pct"`
	// Kind is what the peer is: service, database, cache, queue, external
	// (the internet, or a browser that sends no traces), private (an
	// unnamed endpoint on the network), kubernetes or local.
	Kind string `json:"kind"`
	// Via is "public-address" when the calls left through a public address
	// and came back in to this service (hairpin.go).
	Via string `json:"via,omitempty"`
	// P95Ms is the 95th percentile of the calls over the last five minutes,
	// from the service graph; the trends cover the range.
	P95Ms    *float64 `json:"p95_ms"`
	RPSTrend []Point  `json:"rps_trend"`
	ErrTrend []Point  `json:"error_trend"`
	P95Trend []Point  `json:"p95_trend"`
}

// ServiceDetail is one service's page.
type ServiceDetail struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Service     ServiceRow    `json:"service"`
	Requests    []NamedSeries `json:"requests"`
	ErrorPct    []NamedSeries `json:"error_pct"`
	Latency     []NamedSeries `json:"latency"`
	Endpoints   []EndpointRow `json:"endpoints"`
	// LatencyBuckets is the distribution of request durations over the range.
	LatencyBuckets []LatencyBucket `json:"latency_buckets"`
	Upstream       []DependencyRow `json:"upstream"`
	Downstream     []DependencyRow `json:"downstream"`
	// Probes summarises scanner traffic taken out of Endpoints; null when none.
	Probes *ProbeSummary `json:"probes"`
	// HealthChecks summarises the operations only the nodes call (kubelet
	// probes), taken out of Endpoints and out of latency and error rate.
	HealthChecks *ProbeSummary `json:"health_checks"`
	// Outgoing lists client operations the agent could not name, by where they go.
	Outgoing []OutgoingOperation `json:"outgoing_operations"`
	// Deployments are the versions the service ran in the range (from the
	// image its pods run), newest first; a deployed one is a marker on the
	// charts, and one that made the service worse is flagged.
	Deployments []ServiceDeployment `json:"deployments"`
	// Compare is the same range one day or week earlier (null unless asked).
	Compare *Compare `json:"compare"`
	// Heatmap is the latency histogram over time (null when it cannot be read).
	Heatmap *Heatmap `json:"heatmap"`
	// Pending names the parts still being read (servicePart...): the page
	// shows the rest and asks again. Empty in a whole answer.
	Pending []string `json:"pending,omitempty"`
}

// The parts of a service page that come after its figures and charts.
const (
	servicePartCharts       = "charts" // errors and latency, which wait for the noise
	servicePartEndpoints    = "endpoints"
	servicePartDependencies = "dependencies"
	servicePartDeployments  = "deployments"
	servicePartLatency      = "latency" // distribution, heatmap and the comparison
)

// serviceParts collects a service page read in parts. The page used to wait
// for its slowest read, ~10 s over a day of a busy service (2026-12-23).
type serviceParts struct {
	mu      sync.Mutex
	out     ServiceDetail
	pending []string
	// shown: the figures and charts are in, so what there is can be shown.
	shown bool
}

// add puts one part in and gives the page what there is by now. What fill
// sets must not change afterwards.
func (p *serviceParts) add(ctx context.Context, part string, fill func(*ServiceDetail)) {
	p.mu.Lock()
	defer p.mu.Unlock()
	fill(&p.out)
	if part == "" {
		p.shown = true
	}
	left := []string{}
	for _, name := range p.pending {
		if name != part {
			left = append(left, name)
		}
	}
	p.pending = left
	if p.shown && len(left) > 0 {
		soFar := p.out
		soFar.Pending = left
		publishPart(ctx, &soFar)
	}
}

// maxEndpoints keeps the table readable and the response small.
const maxEndpoints = 50

// ServiceFilter narrows a service page to one environment and/or version,
// as the env and version pickers on Datadog's service page.
type ServiceFilter struct {
	Env     string
	Version string
	// Compare draws the range again one day ("day") or one week ("week") earlier.
	Compare string
}

// Valid reports whether both values may go into a selector.
func (f ServiceFilter) Valid() bool {
	return (f.Env == "" || ValidLabel(f.Env)) && (f.Version == "" || ValidLabel(f.Version)) && ValidCompare(f.Compare)
}

func (f ServiceFilter) matchers() []string {
	out := []string{}
	if f.Env != "" {
		out = append(out, "deployment_environment_name="+quote(f.Env))
	}
	if f.Version != "" {
		out = append(out, "service_version="+quote(f.Version))
	}
	return out
}

func (s *Service) ServiceDetail(ctx context.Context, w Workspace, name string, r Range) (*ServiceDetail, error) {
	return s.ServiceDetailFor(ctx, w, name, r, ServiceFilter{})
}

// ServiceDetailFor is the service page, narrowed by env and version.
func (s *Service) ServiceDetailFor(ctx context.Context, w Workspace, name string, r Range, f ServiceFilter) (*ServiceDetail, error) {
	if !ValidLabel(name) || !f.Valid() {
		return nil, ErrUnknownService
	}
	key := "service|" + w.Key() + "|" + name + "|" + r.Key + "|" + f.Env + "|" + f.Version + "|" + f.Compare
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.serviceDetailForRead(ctx, w, name, r, f, key) })
	if err != nil {
		return nil, err
	}
	return value.(*ServiceDetail), nil
}

func (s *Service) serviceDetailForRead(ctx context.Context, w Workspace, name string, r Range, f ServiceFilter, key string) (*ServiceDetail, error) {
	// Each stage's time, logged when the read is slow (service page and insights waited 14 s here).
	began, marks := time.Now(), []any{}
	var marking sync.Mutex
	mark := func(stage string) {
		marking.Lock()
		defer marking.Unlock()
		marks = append(marks, slog.Duration(stage, time.Since(began)))
	}
	defer func() {
		marking.Lock()
		defer marking.Unlock()
		if time.Since(began) > 5*time.Second {
			slog.Default().InfoContext(ctx, "observability: service detail: slow read", append([]any{slog.String("service", name), slog.String("range", r.Key)}, marks...)...)
		}
	}()
	overview, err := s.Overview(ctx, w, r)
	mark("overview")
	if err != nil {
		return nil, err
	}
	var row *ServiceRow
	for i := range overview.Services {
		if overview.Services[i].Name == name {
			row = &overview.Services[i]
		}
	}
	if row == nil {
		return nil, ErrUnknownService
	}
	filtered := len(f.matchers()) > 0
	group := row.Kind == KindJob && row.Group == name
	sel := append([]string{serviceLabelFor(name, group)}, f.matchers()...)
	current := 5 * time.Minute
	at := s.batchEnd(r)
	newBatch := func() *batch {
		b := s.newBatch(ctx, r)
		b.at = at
		return b
	}
	parts := &serviceParts{pending: []string{servicePartCharts, servicePartEndpoints, servicePartDependencies, servicePartDeployments, servicePartLatency},
		out: ServiceDetail{Workspace: w, Range: r.Key, GeneratedAt: at.UTC(), Service: *row, Requests: []NamedSeries{}, ErrorPct: []NamedSeries{},
			Latency: []NamedSeries{}, Endpoints: []EndpointRow{}, LatencyBuckets: []LatencyBucket{}, Upstream: []DependencyRow{}, Downstream: []DependencyRow{},
			Outgoing: []OutgoingOperation{}, Deployments: []ServiceDeployment{}}}

	// What needs no noise is asked at once, beside the noise.
	eps := newBatch()
	eps.instant("ep_rps", requestRate(w, "span_name", current, sel...))
	eps.instant("ep_err", errorPercent(w, "span_name", current, sel...))
	eps.instant("ep_p95", latencyQuantile(w, 0.95, "span_name", current, sel...))
	before := func(expr string) string {
		return strings.ReplaceAll(expr, "["+promDuration(current)+"]", "["+promDuration(current)+"] offset "+promDuration(r.Duration))
	}
	eps.instant("ep_rps_prev", before(requestRate(w, "span_name", current, sel...)))
	eps.instant("ep_err_prev", before(errorPercent(w, "span_name", current, sel...)))
	eps.instant("ep_p95_prev", before(latencyQuantile(w, 0.95, "span_name", current, sel...)))
	rangeTotal := func(metric string, extra ...string) string {
		return fmt.Sprintf("sum by (span_name) (%s)", callIncrease(metric, apmSelector(w, append(append([]string{}, sel...), extra...)...), "span_name", r.Duration, ""))
	}
	eps.instant("ep_requests", rangeTotal(callsMetric))
	eps.instant("ep_errors", rangeTotal(callsMetric, errorSpans))
	eps.instant("ep_time", rangeTotal(durationSumMetric))
	eps.instant("ep_range_p95", fmt.Sprintf("histogram_quantile(0.95, sum by (span_name, le) (%s))", bucketIncrease(durationMetric+apmSelector(w, sel...), "span_name", r.Duration)))

	// The requests need no noise either: the page opens on them, 1-2 s in,
	// while the errors and the latency are still read (7.5 s over a week of a
	// busy service, 2026-12-23).
	requests := newBatch()
	requests.rangeQuery("requests", requestRate(w, "service_name", r.Window, sel...))
	if filtered {
		requests.instant("rps", requestRate(w, "service_name", current, sel...))
	}
	first := func(b *batch, name string, factor float64) *float64 {
		for _, sample := range b.samples[name] {
			return scaled(number(sample.Value), factor)
		}
		return nil
	}

	var wg sync.WaitGroup
	var requestsErr, depsErr, epsErr error
	wg.Add(2)
	go func() {
		defer wg.Done()
		if requestsErr = requests.wait(); requestsErr != nil {
			return
		}
		mark("requests")
		parts.add(ctx, "", func(d *ServiceDetail) {
			if filtered {
				// The overview's figures are of every version and environment.
				d.Service.RPS = first(requests, "rps", 1)
				if hasString(parts.pending, servicePartCharts) {
					d.Service.ErrorPct, d.Service.P95Ms = nil, nil
				}
			}
			if f.Env != "" {
				d.Service.Environment = f.Env
			}
			d.Requests = named(requests.series["requests"], "", 1)
			for i := range d.Requests {
				d.Requests[i].Name = "requests"
			}
		})
	}()
	go func() {
		defer wg.Done()
		var found *serviceConnections
		if found, depsErr = s.connectionsOf(ctx, w, name, r); depsErr == nil {
			parts.add(ctx, servicePartDependencies, func(d *ServiceDetail) { d.Downstream, d.Upstream = found.down, found.up })
		}
	}()

	noise := s.serviceNoise(ctx, w, name, group, r, sel)
	mark("noise")
	latEx, errEx := latencyExclusionsFor(noise), errorExclusionsFor(noise)
	noisy := len(noise.healthChecks)+len(noise.shapePolls) > 0
	wg.Add(3)
	go func() {
		defer wg.Done()
		found := s.serviceDeployments(ctx, w, name, group, r, sel[:1], latEx, errEx)
		parts.add(ctx, servicePartDeployments, func(d *ServiceDetail) { d.Deployments = found })
	}()
	go func() {
		defer wg.Done()
		if epsErr = eps.wait(); epsErr != nil {
			return
		}
		label := func(name string) map[string]float64 { return byLabel(eps.samples[name], "span_name") }
		rows := endpointRows(eps.samples, label("ep_err"), label("ep_p95"), label("ep_rps_prev"), label("ep_err_prev"), label("ep_p95_prev"), noise)
		rows, probes := summarizeProbes(rows)
		rows, checks := summarizeHealthChecks(rows)
		if len(rows) > maxEndpoints {
			rows = rows[:maxEndpoints]
		}
		parts.add(ctx, servicePartEndpoints, func(d *ServiceDetail) {
			d.Endpoints, d.Probes, d.HealthChecks = rows, probes, checks
			if noise.outgoing != nil {
				d.Outgoing = noise.outgoing
			}
		})
	}()
	// The comparison, the heatmap and the distribution never fail the page.
	go func() {
		defer wg.Done()
		dist := newBatch()
		dist.optional("buckets", fmt.Sprintf("sum by (le) (%s)", bucketIncrease(durationMetric+apmSelector(w, withMatchers(sel, latEx)...), "le", r.Duration)))
		extra := s.serviceExtras(ctx, w, r, f.Compare, sel, latEx, errEx, noise)
		_ = dist.wait()
		if len(dist.skipped) > 0 {
			leftOut(ctx)
		}
		parts.add(ctx, servicePartLatency, func(d *ServiceDetail) {
			d.Compare, d.Heatmap, d.LatencyBuckets = extra.compare, extra.heatmap, latencyBuckets(dist.samples["buckets"])
		})
	}()

	b := newBatch()
	if filtered || noisy {
		b.instant("err", errorPercent(w, "service_name", current, withMatchers(sel, errEx)...))
		b.instant("p95", latencyQuantile(w, 0.95, "service_name", current, withMatchers(sel, latEx)...))
	}
	b.rangeQuery("errors", errorPercent(w, "service_name", r.Window, withMatchers(sel, errEx)...))
	b.percentileChart(w, "service_name", withMatchers(sel, latEx)...)
	err = b.wait()
	mark("charts")
	if err == nil {
		parts.add(ctx, servicePartCharts, func(d *ServiceDetail) {
			if filtered || noisy {
				d.Service.ErrorPct, d.Service.P95Ms = first(b, "err", 1), first(b, "p95", 1000)
			}
			d.ErrorPct = named(b.series["errors"], "", 1)
			for i := range d.ErrorPct {
				d.ErrorPct[i].Name = "error %"
			}
			d.Latency = append(d.Latency, b.percentileLines("service_name")...)
		})
	}
	wg.Wait()
	mark("parts")
	for _, failed := range []error{err, requestsErr, epsErr, depsErr} {
		if failed != nil {
			return nil, failed
		}
	}
	out := parts.out
	return &out, nil
}

// serviceConnections is a service with what it calls and who calls it.
type serviceConnections struct {
	row      ServiceRow
	down, up []DependencyRow
}

// connectionsOf is read once for the service page and its Linked panel, which
// used to wait for the whole page: 11 s over a week (2026-12-23). A reader
// must not change the answer.
func (s *Service) connectionsOf(ctx context.Context, w Workspace, name string, r Range) (*serviceConnections, error) {
	key := "service-connections|" + w.Key() + "|" + name + "|" + r.Key
	// An answer still missing its peers (the trace store was busy) is not
	// handed on: the page made from it would lack them longer than it must.
	s.mu.Lock()
	if s.cache[key].holes {
		delete(s.cache, key)
	}
	s.mu.Unlock()
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) {
		overview, err := s.Overview(ctx, w, r)
		if err != nil {
			return nil, err
		}
		for _, row := range overview.Services {
			if row.Name != name {
				continue
			}
			down, up, err := s.serviceDependencies(ctx, w, name, row.Kind == KindJob && row.Group == name, r, s.newBatch(ctx, r), knownServices(overview))
			if err != nil {
				return nil, err
			}
			return &serviceConnections{row: row, down: down, up: up}, nil
		}
		return nil, ErrUnknownService
	})
	if err != nil {
		return nil, err
	}
	return value.(*serviceConnections), nil
}

// serviceDependencies reads what a service calls and who calls it, with b.
func (s *Service) serviceDependencies(ctx context.Context, w Workspace, name string, group bool, r Range, b *batch, known map[string]bool) (down, up []DependencyRow, err error) {
	current := 5 * time.Minute
	b.instant("down", downstreamRate(w, name, current, false))
	b.instant("down_failed", downstreamRate(w, name, current, true))
	b.instant("up", upstreamRate(w, name, current, false))
	b.instant("up_failed", upstreamRate(w, name, current, true))
	b.instant("down_p95", dependencyP95(w, name, current, true))
	b.instant("up_p95", dependencyP95(w, name, current, false))
	b.rangeQuery("down_trend", downstreamRate(w, name, r.Window, false))
	b.rangeQuery("down_failed_trend", downstreamRate(w, name, r.Window, true))
	b.rangeQuery("down_p95_trend", dependencyP95(w, name, r.Window, true))
	b.rangeQuery("up_trend", upstreamRate(w, name, r.Window, false))
	b.rangeQuery("up_failed_trend", upstreamRate(w, name, r.Window, true))
	b.rangeQuery("up_p95_trend", dependencyP95(w, name, r.Window, false))
	if err := b.wait(); err != nil {
		return nil, nil, err
	}
	down = withTrends(dependencies(b.samples["down"], b.samples["down_failed"], "server"), "server",
		b.samples["down_p95"], b.series["down_trend"], b.series["down_failed_trend"], b.series["down_p95_trend"])
	up = withTrends(dependencies(b.samples["up"], b.samples["up_failed"], "client"), "client",
		b.samples["up_p95"], b.series["up_trend"], b.series["up_failed_trend"], b.series["up_p95_trend"])
	client := name
	if group {
		client = ""
	}
	resolved := s.resolvePeerRows(ctx, w, r, known, client, down, up)
	return resolved[0], resolved[1], nil
}

// endpointRows joins the last five minutes with the range's totals, so an
// operation that served nothing in the last five minutes is still listed with
// its hits and total time. The busiest by total time come first.
func endpointRows(samples map[string][]Sample, epErr, epP95, prevRPS, prevErr, prevP95 map[string]float64, noise *noiseSet) []EndpointRow {
	rpsNow := byLabel(samples["ep_rps"], "span_name")
	requests, errs, spent := byLabel(samples["ep_requests"], "span_name"), byLabel(samples["ep_errors"], "span_name"), byLabel(samples["ep_time"], "span_name")
	rangeP95 := byLabel(samples["ep_range_p95"], "span_name")
	names := map[string]bool{}
	for _, set := range []map[string]float64{rpsNow, requests} {
		for name := range set {
			if name != "" {
				names[name] = true
			}
		}
	}
	out := make([]EndpointRow, 0, len(names))
	for ep := range names {
		row := EndpointRow{Name: ep, RPS: lookup(rpsNow, ep), ErrorPct: lookup(epErr, ep), P95Ms: scaled(lookup(epP95, ep), 1000),
			PrevRPS: lookup(prevRPS, ep), PrevErrorPct: lookup(prevErr, ep), PrevP95Ms: scaled(lookup(prevP95, ep), 1000),
			Requests: lookup(requests, ep), TotalSeconds: lookup(spent, ep), RangeP95Ms: scaled(lookup(rangeP95, ep), 1000),
			Probe: ProbeOperation(ep), HealthCheck: noise.isHealthCheck(ep), DisplayName: serverDisplayName(ep)}
		if reason := noise.longPollReason(ep); reason != "" {
			row.LongPoll, row.LongPollReason = true, reason
		}
		if row.Requests != nil {
			// A range with requests and no error series had no errors.
			row.Errors = number(errs[ep])
		}
		// An endpoint with no request in the range and none now is not a "top resource"
		// (an idle cms listed 50 of them at 0 requests, A to Z).
		if row.Requests != nil && *row.Requests < 0.5 && (row.RPS == nil || *row.RPS <= 0) {
			continue
		}
		out = append(out, row)
	}
	value := func(v *float64) float64 {
		if v == nil {
			return -1
		}
		return *v
	}
	sort.Slice(out, func(i, j int) bool {
		if a, b := value(out[i].TotalSeconds), value(out[j].TotalSeconds); a != b {
			return a > b
		}
		if a, b := value(out[i].RPS), value(out[j].RPS); a != b {
			return a > b
		}
		return out[i].Name < out[j].Name
	})
	return out
}

// dependencyP95 is the 95th percentile of the calls between a service and
// each peer, from the service graph's server-side duration.
func dependencyP95(w Workspace, service string, window time.Duration, downstream bool) string {
	self, peer := "server", "client"
	if downstream {
		self, peer = "client", "server"
	}
	sel := fmt.Sprintf(`{%s=%s,%s_k8s_cluster_name=%s,%s_artemis_project=%s}`, self, quote(service), self, quote(w.Cluster), self, quote(w.Project))
	return fmt.Sprintf("histogram_quantile(0.95, sum by (%s, le) (%s))", peer, callBuckets(graphLatency, sel, peer+", le", window))
}

const graphLatency = "traces_service_graph_request_server_seconds_bucket"

// withTrends adds each peer's p95 and its requests, error and p95 trends.
func withTrends(rows []DependencyRow, peer string, p95 []Sample, rpsTrend, failedTrend, p95Trend []Series) []DependencyRow {
	now := byLabel(p95, peer)
	trend := func(series []Series, factor float64) map[string][]Point {
		out := map[string][]Point{}
		for _, line := range series {
			name := line.Labels[peer]
			points := make([]Point, 0, len(line.Points))
			for _, p := range line.Points {
				if !math.IsNaN(p.V) && !math.IsInf(p.V, 0) {
					points = append(points, Point{T: p.T, V: p.V * factor})
				}
			}
			out[name] = append(out[name], points...)
		}
		return out
	}
	rps, failed, latency := trend(rpsTrend, 1), trend(failedTrend, 1), trend(p95Trend, 1000)
	for i := range rows {
		name := rows[i].Service
		rows[i].P95Ms = scaled(lookup(now, name), 1000)
		rows[i].RPSTrend, rows[i].P95Trend = orEmpty(rps[name]), orEmpty(latency[name])
		rows[i].ErrTrend = errorShare(rps[name], failed[name])
	}
	return rows
}

func orEmpty(points []Point) []Point {
	if points == nil {
		return []Point{}
	}
	sort.Slice(points, func(i, j int) bool { return points[i].T < points[j].T })
	return points
}

// errorShare is the percentage of calls that failed at each point; a point
// with calls and no failure series is zero.
func errorShare(all, failed []Point) []Point {
	failedAt := map[int64]float64{}
	for _, p := range failed {
		failedAt[p.T] += p.V
	}
	out := []Point{}
	for _, p := range orEmpty(all) {
		if p.V > 0 {
			out = append(out, Point{T: p.T, V: 100 * failedAt[p.T] / p.V})
		}
	}
	return out
}

func dependencyKind(connection string) string {
	switch {
	case connection == "database":
		return "database"
	case connection == "messaging_system":
		return "queue"
	case strings.HasPrefix(connection, "virtual"):
		return "external"
	default:
		return "service"
	}
}

func dependencies(all, failed []Sample, peer string) []DependencyRow {
	failedRate := byLabel(failed, peer)
	rows := map[string]*DependencyRow{}
	for _, sample := range all {
		name := sample.Labels[peer]
		if name == "" {
			continue
		}
		row := rows[name]
		if row == nil {
			row = &DependencyRow{Service: name}
			rows[name] = row
		}
		total := sample.Value
		if row.RPS != nil {
			total += *row.RPS
		}
		row.RPS = number(total)
		if kind := dependencyKind(sample.Labels["connection_type"]); row.Kind == "" || row.Kind == "service" {
			row.Kind = kind
		}
	}
	out := make([]DependencyRow, 0, len(rows))
	for name, row := range rows {
		if row.RPS != nil && *row.RPS > 0 {
			row.ErrorPct = number(100 * failedRate[name] / *row.RPS)
		}
		out = append(out, *row)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Service < out[j].Service })
	return out
}

// --- Workloads ---

// PodRow is one pod of the workspace.
type PodRow struct {
	Namespace     string   `json:"namespace"`
	Pod           string   `json:"pod"`
	Phase         string   `json:"phase"`
	CPUCores      *float64 `json:"cpu_cores"`
	CPULimitCores *float64 `json:"cpu_limit_cores"`
	MemoryBytes   *float64 `json:"memory_bytes"`
	MemoryLimit   *float64 `json:"memory_limit_bytes"`
	Restarts      int      `json:"restarts"`
	// Node, Owner and OwnerKind place the pod on the container map: the node
	// it runs on and the workload (a ReplicaSet reads as its Deployment).
	Node      string `json:"node"`
	Owner     string `json:"owner"`
	OwnerKind string `json:"owner_kind"`
	// Images are the pod's container images (image_spec), in container
	// order, so the list can show what each pod runs.
	Images []string `json:"images,omitempty"`
	// Reason says why a pod is not running as it should: a container's
	// waiting reason (ImagePullBackOff, CrashLoopBackOff), the pod's own
	// (Evicted), Unschedulable, or the reason a restarted container last
	// ended (OOMKilled). Empty for a healthy pod.
	Reason string `json:"reason,omitempty"`
}

// podReason picks the one reason a pod row shows, the most telling first:
// what a container waits on now, then why the pod failed, then why it cannot
// be placed, then why a restarted container last stopped.
func podReason(waiting, status, unschedulable, terminated []Sample) map[string]string {
	out := map[string]string{}
	set := func(samples []Sample, fixed string) {
		for _, sample := range samples {
			if sample.Value <= 0 {
				continue
			}
			k := podKey(sample.Labels)
			if out[k] != "" {
				continue
			}
			reason := fixed
			if reason == "" {
				reason = sample.Labels["reason"]
			}
			if reason != "" && reason != "Completed" {
				out[k] = reason
			}
		}
	}
	set(waiting, "")
	set(status, "")
	set(unschedulable, "Unschedulable")
	set(terminated, "")
	return out
}

// DeploymentRow is one Deployment in the workspace's namespaces.
type DeploymentRow struct {
	Namespace   string `json:"namespace"`
	Name        string `json:"name"`
	Desired     int    `json:"desired"`
	Available   int    `json:"available"`
	Unavailable int    `json:"unavailable"`
}

// Workloads is the containers and Kubernetes page.
type Workloads struct {
	Workspace   Workspace       `json:"workspace"`
	Range       string          `json:"range"`
	GeneratedAt time.Time       `json:"generated_at"`
	Pods        []PodRow        `json:"pods"`
	Deployments []DeploymentRow `json:"deployments"`
	CPU         []NamedSeries   `json:"cpu"`
	Memory      []NamedSeries   `json:"memory"`
	// PodCPU and PodMemory are every pod's series, named "namespace/pod",
	// for the table's sparklines (phase 11.1); CPU and Memory stay the
	// charts' top pods.
	PodCPU    []NamedSeries `json:"pod_cpu"`
	PodMemory []NamedSeries `json:"pod_memory"`
	// Pending names the parts still being read: charts (all four series).
	Pending []string `json:"pending,omitempty"`
}

// podImages is each pod's distinct images, ordered by container name.
func podImages(samples []Sample) map[string][]string {
	type one struct{ container, image string }
	byPod := map[string][]one{}
	for _, sample := range samples {
		if image := sample.Labels["image_spec"]; image != "" {
			k := podKey(sample.Labels)
			byPod[k] = append(byPod[k], one{sample.Labels["container"], image})
		}
	}
	out := map[string][]string{}
	for k, list := range byPod {
		sort.Slice(list, func(i, j int) bool { return list[i].container < list[j].container })
		seen := map[string]bool{}
		for _, c := range list {
			if !seen[c.image] {
				seen[c.image] = true
				out[k] = append(out[k], c.image)
			}
		}
	}
	return out
}

// waitingReason tells whether a container of the pod waits on something now.
func waitingReason(waiting []Sample, k string) bool {
	for _, sample := range waiting {
		if sample.Value > 0 && podKey(sample.Labels) == k {
			return true
		}
	}
	return false
}

// chartPods is how many pods the CPU and memory charts draw.
const chartPods = 10

func podKey(labels map[string]string) string { return labels["namespace"] + "/" + labels["pod"] }

// Workloads serves the last answer at once while a newer one is read, and keeps
// a visited range warm.
func (s *Service) Workloads(ctx context.Context, w Workspace, r Range) (*Workloads, error) {
	key := "workloads|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.workloadsRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Workloads), nil
}

// workloadsRead gives the tables while the charts, which read every pod's
// CPU and memory over the range, are still being read.
func (s *Service) workloadsRead(ctx context.Context, w Workspace, r Range) (*Workloads, error) {
	// The charts' top pods come from the per-pod series below (topSeries).
	b := s.newBatch(ctx, r)
	b.rangeQuery("pod_cpu", b.podCPUChart(w))
	b.rangeQuery("pod_mem", b.podMemoryChart(w))
	tables, err := s.workloadTables(ctx, w, r)
	if err != nil {
		return nil, err
	}
	soFar := *tables
	soFar.Pending = []string{"charts"}
	publishPart(ctx, &soFar)
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := *tables
	out.CPU = named(topSeries(foldJobRuns(b.series["pod_cpu"]), chartPods), "pod", 1)
	out.Memory = named(topSeries(foldJobRuns(b.series["pod_mem"]), chartPods), "pod", 1)
	out.PodCPU, out.PodMemory = namedByPod(b.series["pod_cpu"]), namedByPod(b.series["pod_mem"])
	return &out, nil
}

// workloadTables is the workloads page without its charts: what each pod and
// deployment is now, and its restarts in the range. A reader changes a copy.
func (s *Service) workloadTables(ctx context.Context, w Workspace, r Range) (*Workloads, error) {
	key := "workload-tables|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.workloadTablesRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Workloads), nil
}

func (s *Service) workloadTablesRead(ctx context.Context, w Workspace, r Range) (*Workloads, error) {
	current := 5 * time.Minute
	b := s.newBatch(ctx, r)
	b.instant("phase", podPhase(w))
	b.instant("cpu", podCPU(w, current))
	b.instant("cpu_limit", podLimit(w, "cpu"))
	b.instant("mem", podMemory(w))
	b.instant("mem_limit", podLimit(w, "memory"))
	b.instant("restarts", podRestarts(w, r))
	b.instant("placement", inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod, node) (artemis_pod_tags{cluster=%s})`, quote(w.Cluster))))
	b.instant("owner", inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod, owner_kind, owner_name) (artemis_pod_owner{cluster=%s})`, quote(w.Cluster))))
	b.instant("images", inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod, container, image_spec) (kube_pod_container_info{cluster=%s})`, quote(w.Cluster))))
	b.instant("waiting", inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod, reason) (kube_pod_container_status_waiting_reason{cluster=%s} > 0)`, quote(w.Cluster))))
	b.instant("status_reason", inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod, reason) (kube_pod_status_reason{cluster=%s} > 0)`, quote(w.Cluster))))
	b.instant("unschedulable", inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod) (kube_pod_status_unschedulable{cluster=%s} > 0)`, quote(w.Cluster))))
	b.instant("terminated", inPods(w, fmt.Sprintf(`max by (cluster, namespace, pod, reason) (kube_pod_container_status_last_terminated_reason{cluster=%s} > 0)`, quote(w.Cluster))))
	b.instant("desired", deploymentGauge(w, "kube_deployment_spec_replicas"))
	b.instant("available", deploymentGauge(w, "kube_deployment_status_replicas_available"))
	b.instant("unavailable", deploymentGauge(w, "kube_deployment_status_replicas_unavailable"))
	if err := b.wait(); err != nil {
		return nil, err
	}
	index := func(name string) map[string]float64 {
		out := map[string]float64{}
		for _, sample := range b.samples[name] {
			out[podKey(sample.Labels)] = sample.Value
		}
		return out
	}
	cpu, cpuLimit, mem, memLimit, restarts := index("cpu"), index("cpu_limit"), index("mem"), index("mem_limit"), index("restarts")
	out := &Workloads{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Pods: []PodRow{}, Deployments: []DeploymentRow{},
		CPU: []NamedSeries{}, Memory: []NamedSeries{}, PodCPU: []NamedSeries{}, PodMemory: []NamedSeries{}}
	nodes := map[string]string{}
	for _, sample := range b.samples["placement"] {
		nodes[podKey(sample.Labels)] = sample.Labels["node"]
	}
	owners := map[string][2]string{}
	for _, sample := range b.samples["owner"] {
		kind, name := workloadOf(sample.Labels["owner_kind"], sample.Labels["owner_name"])
		owners[podKey(sample.Labels)] = [2]string{kind, name}
	}
	images := podImages(b.samples["images"])
	reasons := podReason(b.samples["waiting"], b.samples["status_reason"], b.samples["unschedulable"], b.samples["terminated"])
	for _, sample := range b.samples["phase"] {
		k := podKey(sample.Labels)
		reason := reasons[k]
		if sample.Labels["phase"] == "Succeeded" || (sample.Labels["phase"] == "Running" && restarts[k] < 0.5 && reason != "" && !waitingReason(b.samples["waiting"], k)) {
			// A finished job, or a running pod that has not restarted in
			// range: a stale last-termination reason says nothing now.
			reason = ""
		}
		out.Pods = append(out.Pods, PodRow{Node: nodes[k], OwnerKind: owners[k][0], Owner: owners[k][1], Images: images[k], Reason: reason,
			Namespace: sample.Labels["namespace"], Pod: sample.Labels["pod"], Phase: sample.Labels["phase"],
			CPUCores: lookup(cpu, k), CPULimitCores: lookup(cpuLimit, k), MemoryBytes: lookup(mem, k), MemoryLimit: lookup(memLimit, k),
			Restarts: int(math.Round(restarts[k])),
		})
	}
	sort.Slice(out.Pods, func(i, j int) bool {
		return out.Pods[i].Namespace+"/"+out.Pods[i].Pod < out.Pods[j].Namespace+"/"+out.Pods[j].Pod
	})

	deployKey := func(labels map[string]string) string { return labels["namespace"] + "/" + labels["deployment"] }
	available, unavailable := map[string]float64{}, map[string]float64{}
	for _, sample := range b.samples["available"] {
		available[deployKey(sample.Labels)] = sample.Value
	}
	for _, sample := range b.samples["unavailable"] {
		unavailable[deployKey(sample.Labels)] = sample.Value
	}
	for _, sample := range b.samples["desired"] {
		k := deployKey(sample.Labels)
		out.Deployments = append(out.Deployments, DeploymentRow{
			Namespace: sample.Labels["namespace"], Name: sample.Labels["deployment"], Desired: int(sample.Value),
			Available: int(available[k]), Unavailable: int(unavailable[k]),
		})
	}
	sort.Slice(out.Deployments, func(i, j int) bool {
		return out.Deployments[i].Namespace+"/"+out.Deployments[i].Name < out.Deployments[j].Namespace+"/"+out.Deployments[j].Name
	})
	return out, nil
}
