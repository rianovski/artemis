package httpapi

import (
	"context"
	"errors"
	"log/slog"
	"net/http"
	"sync"
	"sync/atomic"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// Observability › Home (phase 14.0): what needs attention in a workspace.
//
//	GET /api/v1/observability/health?cluster&project&range
//
// The page is joined from the pages the handler already serves, read in
// parallel. A page that fails is logged and reported as a source that was not
// read; only when none can be read does the route answer 502. Security
// signals are read only for a session with observability:siem.

// observabilityDeploymentChecks is the optional reader of faulty deployments.
type observabilityDeploymentChecks interface {
	DeploymentChecks(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.DeploymentChecks, error)
}

// observabilityAppChecks is the optional reader of what people meet in the
// web and mobile apps.
type observabilityAppChecks interface {
	AppChecks(ctx context.Context, w artemis.Workspace) ([]artemis.AppCheck, error)
}

// observabilityConnectFailures is the optional reader of connections that
// fail to open.
type observabilityConnectFailures interface {
	ConnectFailuresOf(ctx context.Context, w artemis.Workspace) (*artemis.ConnectFailures, error)
}

// healthReadTimeout bounds the whole page: a slow source is reported as not
// read instead of holding the others back.
const healthReadTimeout = 25 * time.Second

// healthAnswerWait is how long a page with no answer yet waits for the read:
// past it, the page gets the sources read so far (the others marked pending)
// and asks again, so a Home read from the start shows its sources one by one
// instead of nothing for up to healthReadTimeout (2026-12-11: 9-26 s on
// DemoShop after an API start).
const healthAnswerWait = 1200 * time.Millisecond

// healthRead reads a Home answer; report gets the answer joined from the
// parts read so far each time a part is done, before the whole answer.
type healthRead func(report func(*artemis.Health)) (*artemis.Health, error)

func (h *ObservabilityHandler) health(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if r.Method != http.MethodGet {
		writeMethodNotAllowed(w, "GET, OPTIONS")
		return
	}
	if h.metrics == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	rng, ok := artemis.ParseRange(r.URL.Query().Get("range"))
	if !ok {
		writeJSONError(w, http.StatusBadRequest, "unknown range")
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	key := healthKey(ws, rng, caller.siem)
	// Detached once here: the read outlives this request (shared, kept warm)
	// and keeps only its context's values, for the log lines' trace ids.
	base := context.WithoutCancel(r.Context())
	read := func(report func(*artemis.Health)) (*artemis.Health, error) {
		return h.readHealth(base, ws, rng, caller, report)
	}
	warm := func(report func(*artemis.Health)) (*artemis.Health, error) {
		return h.readHealth(artemis.WithPrewarm(base), ws, rng, caller, report)
	}
	out, err := h.healthMemo.getWarmedBy(r.Context(), key, time.Now(), max(healthMemoTTL, artemis.FreshFor(rng)), healthAnswerWait, read, warm)
	// Every Observability page asks for health first: once its own reads are
	// done, read the other tabs' first answers so opening one finds it read.
	// After, not alongside: together they flooded the hub's metrics querier
	// when the API had just started (2026-12-10).
	// Not when the stores could not even answer health: that adds load to a
	// hub already failing.
	if err != nil {
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	// A part of the answer: the page asks again, and the whole answer starts
	// the other tabs' reads.
	// An Azure application has none of those tabs to read.
	if !out.Pending && ws.Cluster != artemis.ProjectAzure {
		h.prewarm.start(r.Context(), h.metrics, ws, rng, caller.siem)
	}
	// For the next API start to read first (observability_warmup.go).
	h.recordView(r.Context(), ws, rng, caller.siem)
	writeJSON(w, r, http.StatusOK, out)
}

// errHealthUnread: no source of the page could be read.
var errHealthUnread = errors.New("observability health: no source could be read")

// readHealth joins the sources. It runs detached from the request that
// started it: callers that share it (healthMemo) and a browser that stopped
// waiting must not cancel the read the next beat will be served from. Each
// time a part is done, report (when not nil) gets the answer joined from the
// parts read so far, the others' sources marked pending.
func (h *ObservabilityHandler) readHealth(base context.Context, ws artemis.Workspace, rng artemis.Range, caller observabilityCaller, report func(*artemis.Health)) (*artemis.Health, error) {
	ctx, cancel := context.WithTimeout(base, healthReadTimeout)
	defer cancel()

	now := time.Now()
	if ws.Cluster == artemis.ProjectAzure {
		return h.readAzureHealth(ctx, ws, rng, now)
	}
	in := artemis.HealthInputs{Workspace: ws, Range: rng, Now: now, SignalsAllowed: caller.siem}
	type healthPart struct {
		name    string
		sources []string
		// load reads the part's page and returns how to keep it in `in`,
		// which happens under mu: the partial answers read `in` meanwhile.
		// What a failed read returned is kept too, as it always was.
		load func() (keep func(), err error)
	}
	parts := []healthPart{}
	part := func(name string, sources []string, load func() (func(), error)) {
		parts = append(parts, healthPart{name: name, sources: sources, load: load})
	}
	part("overview", []string{"services"}, func() (func(), error) {
		page, err := h.metrics.Overview(ctx, ws, rng)
		return func() { in.Overview = page }, err
	})
	part("errors", []string{"errors"}, func() (func(), error) {
		page, err := h.metrics.Errors(ctx, ws, rng)
		return func() { in.Errors = page }, err
	})
	part("watchdog", []string{"watchdog"}, func() (func(), error) {
		page, err := h.metrics.Watchdog(ctx, ws)
		return func() { in.Watchdog = page }, err
	})
	part("kubernetes", []string{"kubernetes"}, func() (func(), error) {
		page, err := h.metrics.Kubernetes(ctx, ws, rng)
		return func() { in.Kubernetes = page }, err
	})
	part("workloads", []string{"workloads"}, func() (func(), error) {
		page, err := h.metrics.Workloads(ctx, ws, rng)
		return func() { in.Workloads = page }, err
	})
	part("hosts", []string{"hosts"}, func() (func(), error) {
		page, err := h.metrics.Hosts(ctx, ws, rng)
		return func() { in.Hosts = page }, err
	})
	part("synthetics", []string{"synthetics"}, func() (func(), error) {
		page, err := h.metrics.Synthetics(ctx, ws, rng)
		return func() { in.Synthetics = page }, err
	})
	part("databases", []string{"database"}, func() (func(), error) {
		page, err := h.metrics.Databases(ctx, ws, rng)
		return func() { in.Databases = page }, err
	})
	part("queues", []string{"queue"}, func() (func(), error) {
		page, err := h.metrics.Queues(ctx, ws, rng)
		return func() { in.Queues = page }, err
	})
	part("dns", []string{"dns"}, func() (func(), error) {
		page, err := h.metrics.DNSOf(ctx, ws, rng)
		return func() { in.DNS = page }, err
	})
	if connects, ok := h.metrics.(observabilityConnectFailures); ok {
		part("connections", []string{"connects"}, func() (func(), error) {
			page, err := connects.ConnectFailuresOf(ctx, ws)
			return func() { in.Connects = page }, err
		})
	}
	if apps, ok := h.metrics.(observabilityAppChecks); ok {
		part("apps", []string{"app"}, func() (func(), error) {
			list, err := apps.AppChecks(ctx, ws)
			return func() { in.Apps = list }, err
		})
	}
	part("events", nil, func() (func(), error) {
		page, err := h.metrics.Events(ctx, ws, rng)
		return func() { in.Events = page }, err
	})
	if checks, ok := h.metrics.(observabilityDeploymentChecks); ok {
		part("deployments", []string{"deployments"}, func() (func(), error) {
			page, err := checks.DeploymentChecks(ctx, ws, rng)
			return func() { in.Deploys = page }, err
		})
	}
	part("slos", []string{"slo"}, func() (func(), error) {
		var targets map[string]artemis.SLOTarget
		if store, ok := h.issues.(ObservabilitySLOTargets); ok {
			if found, targetErr := store.SLOTargets(ctx, ws); targetErr == nil {
				targets = found
			}
		}
		var (
			page *artemis.SLOs
			err  error
		)
		if with, ok := h.metrics.(observabilitySLOsWith); ok {
			page, err = with.SLOsWith(ctx, ws, rng, targets)
		} else {
			page, err = h.metrics.SLOs(ctx, ws, rng)
		}
		return func() { in.SLOs = page }, err
	})
	if h.issues != nil {
		// The errors source leaves out issues closed by hand.
		part("issue states", []string{"errors"}, func() (func(), error) {
			states, err := h.issues.IssueStates(ctx, ws)
			return func() { in.IssueStates = states }, err
		})
	}
	if h.monitors != nil {
		part("monitors", []string{"monitors"}, func() (func(), error) {
			list, err := h.monitors.Monitors(ctx, ws)
			return func() { in.Monitors, in.MonitorsRead = list, err == nil }, err
		})
	}
	store, okStore := h.issues.(ObservabilitySiemStore)
	namespaces, okMetrics := h.metrics.(observabilitySiemMetrics)
	if caller.siem && okStore && okMetrics {
		part("security signals", []string{"security"}, func() (func(), error) {
			list, err := namespaces.WorkspaceNamespaces(ctx, ws)
			if err != nil {
				return nil, err
			}
			signals, err := store.SiemSignalList(ctx, ws.Cluster, artemis.SiemNamespaces(ws, list), now.Add(-7*24*time.Hour))
			return func() { in.Signals, in.SignalsRead = signals, err == nil }, err
		})
	}

	var (
		wg   sync.WaitGroup
		mu   sync.Mutex
		read int
		done int
	)
	// Parts still being read, by the source each feeds.
	reading := map[string]int{}
	for _, p := range parts {
		for _, key := range p.sources {
			reading[key]++
		}
	}
	// tell reports the answer so far; mu is held, so reports keep their order.
	tell := func() {
		if report == nil || done == len(parts) {
			return
		}
		so := in
		so.Pending = map[string]bool{}
		for key, n := range reading {
			if n > 0 {
				so.Pending[key] = true
			}
		}
		so.Progress = &artemis.HealthProgress{Done: done, Total: len(parts)}
		report(artemis.BuildHealth(so))
	}
	mu.Lock()
	tell()
	mu.Unlock()
	for _, p := range parts {
		wg.Add(1)
		go func() {
			defer wg.Done()
			keep, err := p.load()
			mu.Lock()
			defer mu.Unlock()
			done++
			for _, key := range p.sources {
				reading[key]--
			}
			if keep != nil {
				keep()
			}
			// A failed part is logged under its name.
			if err != nil {
				slog.Default().WarnContext(base, "observability: health: "+p.name, slog.String("cause", err.Error()))
			} else {
				read++
			}
			tell()
		}()
	}
	wg.Wait()
	if read == 0 {
		return nil, errHealthUnread
	}
	return artemis.BuildHealth(in), nil
}

// healthMemoTTL is how long a Home answer is fresh. It joins a dozen pages
// over the whole range, which takes seconds on a 24-hour range, while every
// page re-reads it for the menu's badges on each live beat: without reuse,
// beats stacked reads faster than they finished.
const healthMemoTTL = 20 * time.Second

// healthMemoStale is how long an older answer is still served, at once,
// while a newer one is read in the background: the page shows how old it is
// and asks again within seconds (artemis.NoteStale), so a Home nobody opened
// for hours opens at once (2026-12-11: 8.2 s on DemoShop, past the 10
// minutes this was).
const healthMemoStale = 7 * 24 * time.Hour

// healthMemoMax bounds the answers kept (a range with a fixed end has keys
// of its own); past it the answers read longest ago go first.
const healthMemoMax = 200

// healthMemo shares one read per workspace, range and SIEM flag: callers
// that arrive while it runs wait for it (or get the older answer, if one is
// younger than healthMemoStale), and its answer serves the next
// healthMemoTTL. A failure is not kept. The zero value is ready to use.
type healthMemo struct {
	mu       sync.Mutex
	answers  map[string]healthAnswer
	inflight map[string]*healthCall
	// Keys a page asked for, kept warm like the trace reads (artemis shared.go):
	// read again in the background, at most every healthWarmAtMostEvery, for
	// healthWarmKeepFor after the last ask.
	warm map[string]*healthWarm
}

type healthWarm struct {
	read      healthRead
	lastAsked time.Time
	// fresh is how long an answer for this key is fresh: longer for a longer
	// range, whose totals move slowly and whose reads cost the hub most.
	fresh time.Duration
}

// A Home joins about 150 queries. Read again every 45 s for 2 hours after a
// page last asked, on each API, the Homes of a few people kept the hub busy
// while it refused queries (2026-12-14); a Home opened again is served its
// last answer at once anyway (healthMemoStale), with its age.
const (
	healthWarmEvery       = 45 * time.Second
	healthWarmKeepFor     = 30 * time.Minute
	healthWarmAtMostEvery = 5 * time.Minute
	healthWarmMax         = 2
)

type healthAnswer struct {
	at  time.Time
	out *artemis.Health
}

type healthCall struct {
	done chan struct{}
	out  *artemis.Health
	err  error
	// partial is the answer joined from the parts read so far.
	partial atomic.Pointer[artemis.Health]
}

func (m *healthMemo) get(key string, now time.Time, read func() (*artemis.Health, error)) (*artemis.Health, error) {
	return m.getFor(context.Background(), key, now, healthMemoTTL, 0, func(func(*artemis.Health)) (*artemis.Health, error) { return read() })
}

// getFor is get with the key's own freshness; an older answer served is
// noted in ctx (artemis.NoteStale). With no answer to serve, it waits for the
// read up to wait (0: until it is done), then serves the answer joined from
// the parts read so far, noted pending in ctx (artemis.NotePending).
func (m *healthMemo) getFor(ctx context.Context, key string, now time.Time, fresh, wait time.Duration, read healthRead) (*artemis.Health, error) {
	return m.getWarmedBy(ctx, key, now, fresh, wait, read, read)
}

// getWarmedBy is getFor with warm, the read the warm loop repeats for key: a
// background read (artemis.WithPrewarm), held to the background slots and
// paused while the hub is overloaded, whose parts do not count as asked.
func (m *healthMemo) getWarmedBy(ctx context.Context, key string, now time.Time, fresh, wait time.Duration, read, warm healthRead) (*artemis.Health, error) {
	m.mu.Lock()
	if m.answers == nil {
		m.answers = map[string]healthAnswer{}
		m.inflight = map[string]*healthCall{}
	}
	if m.warm == nil {
		m.warm = map[string]*healthWarm{}
		go m.warmLoop()
	}
	m.warm[key] = &healthWarm{read: warm, lastAsked: now, fresh: fresh}
	a, ok := m.answers[key]
	if ok && now.Sub(a.at) < fresh {
		m.mu.Unlock()
		return a.out, nil
	}
	call := m.start(key, read)
	m.mu.Unlock()
	if ok && now.Sub(a.at) < healthMemoStale {
		artemis.NoteStale(ctx, a.at, now, fresh)
		return a.out, nil
	}
	if wait > 0 {
		timer := time.NewTimer(wait)
		defer timer.Stop()
		select {
		case <-call.done:
			return call.out, call.err
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-timer.C:
		}
		if partial := call.partial.Load(); partial != nil {
			artemis.NotePending(ctx)
			return partial, nil
		}
	}
	select {
	case <-call.done:
		return call.out, call.err
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

func (m *healthMemo) run(key string, call *healthCall, read healthRead) {
	call.out, call.err = read(func(partial *artemis.Health) { call.partial.Store(partial) })
	m.mu.Lock()
	delete(m.inflight, key)
	if call.err == nil {
		for k, old := range m.answers {
			if time.Since(old.at) >= healthMemoStale {
				delete(m.answers, k)
			}
		}
		if _, replaces := m.answers[key]; !replaces && len(m.answers) >= healthMemoMax {
			oldest := ""
			for k, old := range m.answers {
				if oldest == "" || old.at.Before(m.answers[oldest].at) {
					oldest = k
				}
			}
			delete(m.answers, oldest)
		}
		m.answers[key] = healthAnswer{at: time.Now(), out: call.out}
	}
	m.mu.Unlock()
	close(call.done)
}

// start returns the read under way for key, starting one if none is; m.mu is held.
// prime reads key once and keeps the answer, without keeping it warm: a
// starting API reads Home ahead of anyone asking (observability_warmup.go),
// and only a page that asks keeps it warm.
func (m *healthMemo) prime(key string, read healthRead) (*artemis.Health, error) {
	m.mu.Lock()
	if m.answers == nil {
		m.answers = map[string]healthAnswer{}
		m.inflight = map[string]*healthCall{}
	}
	call := m.start(key, read)
	m.mu.Unlock()
	<-call.done
	return call.out, call.err
}

func (m *healthMemo) start(key string, read healthRead) *healthCall {
	if call, running := m.inflight[key]; running {
		return call
	}
	call := &healthCall{done: make(chan struct{})}
	m.inflight[key] = call
	go m.run(key, call, read)
	return call
}

func (m *healthMemo) warmLoop() {
	tick := time.NewTicker(healthWarmEvery)
	defer tick.Stop()
	for range tick.C {
		m.warmOnce(time.Now())
	}
}

// warmOnce reads again the answers people looked at recently that were read
// more than their freshness or healthWarmAtMostEvery ago, at most
// healthWarmMax at a time; a key asked for in the last beat is left to its
// page.
func (m *healthMemo) warmOnce(now time.Time) {
	m.mu.Lock()
	due := []*healthCall{}
	for key, w := range m.warm {
		if now.Sub(w.lastAsked) > healthWarmKeepFor {
			delete(m.warm, key)
			continue
		}
		if len(due) >= healthWarmMax || now.Sub(w.lastAsked) < healthWarmEvery {
			continue
		}
		if a, ok := m.answers[key]; ok && now.Sub(a.at) < max(w.fresh, healthMemoTTL, healthWarmAtMostEvery) {
			continue
		}
		due = append(due, m.start(key, w.read))
	}
	m.mu.Unlock()
	for _, call := range due {
		<-call.done
	}
}

// readAzureHealth is an Azure application's home: its monitors and its
// workspace's App Services, read at once (two small reads, no parts).
func (h *ObservabilityHandler) readAzureHealth(ctx context.Context, ws artemis.Workspace, rng artemis.Range, now time.Time) (*artemis.Health, error) {
	in := artemis.HealthInputs{Workspace: ws, Range: rng, Now: now}
	var siteErr, monitorErr error
	if reader, ok := h.metrics.(azureAPM); ok && h.azureSelect != nil && h.registry != nil {
		workspaceID, projectID, err := h.projectOfContext(ctx, ws)
		if err == nil && workspaceID > 0 {
			var items []artemis.AzureCatalogItem
			if items, err = h.azureSelect.AzureSelectionFor(ctx, workspaceID, projectID); err == nil {
				in.Overview, err = reader.AzureOverview(ctx, ws, items, rng)
			}
		}
		siteErr = err
	}
	if h.monitors != nil {
		list, err := h.monitors.Monitors(ctx, ws)
		in.Monitors, in.MonitorsRead, monitorErr = list, err == nil, err
	}
	if in.Overview == nil && !in.MonitorsRead {
		return nil, errors.Join(errHealthUnread, siteErr, monitorErr)
	}
	return artemis.BuildHealth(in), nil
}
