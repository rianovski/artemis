package httpapi

import (
	"context"
	"errors"
	"log/slog"
	"sync"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// Opening a tab of Observability read its data from the trace and log stores
// only then: on DemoShop (2026-12-10) the first Logs, Traces, Flow Map or
// Service Map took 4-13 s while the same answer, once read, came back in
// 50 ms. Every page asks for health first, so health starts these reads for
// the workspace and range in the background. A tab opened a few seconds
// later joins the read under way (shared.go) or finds its answer.
//
// The reads go through the same shared cache as the pages, so a fresh answer
// costs nothing. They are marked as a prewarm and are not kept warm: only a
// tab somebody opens is read again every warmEvery.

// prewarmEvery is how often one workspace and range is prewarmed at most.
// An answer is served at once for sharedStaleFor (10 min) while a newer one
// is read, so every 5 minutes keeps a tab opened later instant without
// reading the stores on every health beat.
const prewarmEvery = 5 * time.Minute

// prewarmTimeout bounds one prewarm.
const prewarmTimeout = 5 * time.Minute

// prewarmConcurrent bounds the reads of one prewarm that run at once: one,
// so a prewarm never adds a burst to the hub's stores.
const prewarmConcurrent = 1

type prewarmer struct {
	on   bool
	mu   sync.Mutex
	last map[string]time.Time
}

// start prewarms ws over rng unless that was done in the last prewarmEvery;
// with siem (a caller who may see security signals) it also prewarms the
// SIEM trend, on its own schedule. It returns at once; the reads are
// detached from the request.
func (p *prewarmer) start(parent context.Context, metrics ObservabilityMetrics, ws artemis.Workspace, rng artemis.Range, siem bool) {
	if !p.on || metrics == nil || rng.Key == artemis.Live.Key || !rng.End.IsZero() {
		return
	}
	reads := []prewarmRead{}
	if p.due(ws.Key() + "|" + rng.Key) {
		reads = append(reads, prewarmReads(metrics, ws, rng)...)
	}
	if siem && p.due(ws.Key()+"|"+rng.Key+"|siem") {
		reads = append(reads, siemPrewarmReads(metrics, ws, rng)...)
	}
	if len(reads) == 0 {
		return
	}
	ctx, cancel := context.WithTimeout(artemis.WithPrewarm(context.WithoutCancel(parent)), prewarmTimeout)
	go func() {
		defer cancel()
		runPrewarm(ctx, reads)
	}()
}

// due reports whether key was not prewarmed in the last prewarmEvery, and
// marks it prewarmed now if so.
func (p *prewarmer) due(key string) bool {
	now := time.Now()
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.last == nil {
		p.last = map[string]time.Time{}
	}
	if at, ok := p.last[key]; ok && now.Sub(at) < prewarmEvery {
		return false
	}
	for k, at := range p.last {
		if now.Sub(at) > time.Hour {
			delete(p.last, k)
		}
	}
	p.last[key] = now
	return true
}

// siemPrewarmReads is the SIEM page's trend, a log-store read that took up
// to its 8 s deadline (2026-12-11); only for callers who may see signals.
func siemPrewarmReads(metrics ObservabilityMetrics, ws artemis.Workspace, rng artemis.Range) []prewarmRead {
	siem, ok := metrics.(observabilitySiemMetrics)
	if !ok {
		return nil
	}
	return []prewarmRead{{"siem-trend", func(ctx context.Context) error {
		namespaces, err := siem.WorkspaceNamespaces(ctx, ws)
		if err != nil {
			return err
		}
		siem.SiemTrend(ctx, ws, rng, artemis.SiemNamespaces(ws, namespaces), nil)
		return nil
	}}}
}

// prewarmRead is one tab's first read.
type prewarmRead struct {
	name string
	read func(context.Context) error
}

// prewarmReads are the first reads of the tabs, with the filters each tab
// opens with, the most opened first: reads run in this order, one at a time.
func prewarmReads(metrics ObservabilityMetrics, ws artemis.Workspace, rng artemis.Range) []prewarmRead {
	reads := []prewarmRead{}
	add := func(name string, read func(context.Context) error) { reads = append(reads, prewarmRead{name, read}) }
	if directory, ok := metrics.(serviceDirectory); ok {
		add("directory", func(ctx context.Context) error { _, err := directory.ServiceDirectory(ctx, ws, rng); return err })
	}
	add("map", func(ctx context.Context) error { _, err := metrics.ServiceMap(ctx, ws, rng); return err })
	add("logs", func(ctx context.Context) error { _, err := metrics.Logs(ctx, ws, rng, artemis.LogFilter{}); return err })
	add("traces", func(ctx context.Context) error {
		_, err := metrics.Traces(ctx, ws, rng, artemis.TraceFilter{})
		return err
	})
	// Security early: the slowest cold reads (10-11 s), served stale for
	// hours once read (sharedSlow), so a read here is rare.
	add("security", func(ctx context.Context) error { _, err := metrics.Security(ctx, ws, rng); return err })
	if inventory, ok := metrics.(observabilitySecurityInventory); ok {
		add("security-priorities", func(ctx context.Context) error { _, err := inventory.SecurityInventoryOf(ctx, ws, rng); return err })
	}
	// The trend and the overview's lines read 30 days whatever the page's
	// range (securityTrendRange): warm that, not the page's range.
	if trend, ok := metrics.(observabilitySecurityTrend); ok {
		add("security-trend", func(ctx context.Context) error {
			_, err := trend.SecurityTrendOf(ctx, ws, securityTrendRange)
			return err
		})
	}
	if overview, ok := metrics.(observabilitySecurityOverviewTrend); ok {
		add("security-overview-trend", func(ctx context.Context) error {
			_, err := overview.SecurityOverviewTrendOf(ctx, ws, securityTrendRange)
			return err
		})
	}
	if more, ok := metrics.(observabilitySecurityMore); ok {
		add("security-cluster", func(ctx context.Context) error { _, err := more.ClusterFindingsOf(ctx, ws, rng); return err })
		add("security-exposure", func(ctx context.Context) error { _, err := more.SecurityExposureOf(ctx, ws, rng); return err })
	}
	if checks, ok := metrics.(observabilitySecurityChecks); ok {
		add("security-checks", func(ctx context.Context) error { _, err := checks.PostureFailuresOf(ctx, ws, rng); return err })
	}
	add("trace-flow", func(ctx context.Context) error {
		_, err := metrics.TraceFlow(ctx, ws, rng, artemis.TraceFilter{})
		return err
	})
	add("trace-facets", func(ctx context.Context) error { _, err := metrics.TraceFacetsOf(ctx, ws, rng, ""); return err })
	add("processes", func(ctx context.Context) error { _, err := metrics.Processes(ctx, ws, ""); return err })
	add("network", func(ctx context.Context) error { _, err := metrics.Network(ctx, ws, rng); return err })
	add("network-flows", func(ctx context.Context) error { _, err := metrics.NetworkFlowsOf(ctx, ws, rng); return err })
	add("queues", func(ctx context.Context) error { _, err := metrics.Queues(ctx, ws, rng); return err })
	add("db-queries", func(ctx context.Context) error { _, err := metrics.QueryMetricsOf(ctx, ws, rng); return err })
	add("usm", func(ctx context.Context) error { _, err := metrics.UniversalServicesOf(ctx, ws, rng); return err })
	add("rum", func(ctx context.Context) error { _, err := metrics.RUM(ctx, ws, rng); return err })
	add("rum-explorer", func(ctx context.Context) error {
		_, err := metrics.RUMExplorerOf(ctx, ws, rng, artemis.RumFilter{})
		return err
	})
	add("metrics-catalog", func(ctx context.Context) error { _, err := metrics.MetricCatalog(ctx, ws); return err })
	// The graphs an empty Metric Explorer opens with; a workspace without
	// one of the metrics has nothing to read for it.
	for _, q := range artemis.ExplorerStarters {
		add("metrics-explorer "+q.Metric, func(ctx context.Context) error {
			if _, err := metrics.RunMetricQuery(ctx, ws, rng, q); err != nil && !errors.Is(err, artemis.ErrInvalidQuery) {
				return err
			}
			return nil
		})
	}
	add("scorecards", func(ctx context.Context) error { _, err := metrics.ScorecardsOf(ctx, ws, nil); return err })
	// Last: the heaviest read of the log store, behind a folded panel.
	add("log-facets", func(ctx context.Context) error { _, err := metrics.LogFacetsOf(ctx, ws, rng, ""); return err })
	return reads
}

// runPrewarm runs the reads in order, prewarmConcurrent at a time; a
// failure is only logged, the tab reads again when opened.
func runPrewarm(ctx context.Context, reads []prewarmRead) {
	slots := make(chan struct{}, prewarmConcurrent)
	var wg sync.WaitGroup
	for _, r := range reads {
		select {
		case slots <- struct{}{}:
		case <-ctx.Done():
			wg.Wait()
			return
		}
		wg.Add(1)
		go func() {
			defer wg.Done()
			defer func() { <-slots }()
			if err := r.read(ctx); err != nil {
				slog.Default().DebugContext(ctx, "observability: prewarm "+r.name, slog.String("cause", err.Error()))
			}
		}()
	}
	wg.Wait()
}
