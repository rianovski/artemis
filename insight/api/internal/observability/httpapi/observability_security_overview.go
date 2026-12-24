package httpapi

import (
	"context"
	"errors"
	"net/http"
	"sort"
	"sync"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// The Security overview, GET /security-overview?cluster&project&range: what
// to do first in a workspace, built from the reads the Security page already
// makes. Only the Security read is needed; a part that cannot be read is
// named in "missing" and the rest still answers.

// errNotOffered: this server has no reader for the part asked for.
var errNotOffered = errors.New("not offered")

// securityTrendRange is the range the SLA, history and overview trend read
// whatever the page's range: the Security page's own trend range.
var securityTrendRange = mustParseRange("30d")

func mustParseRange(key string) artemis.Range {
	r, ok := artemis.ParseRange(key)
	if !ok {
		panic("unknown range " + key)
	}
	return r
}

// observabilitySecurityOverviewTrend reads the overview's 30-day lines.
type observabilitySecurityOverviewTrend interface {
	SecurityOverviewTrendOf(ctx context.Context, w artemis.Workspace, r artemis.Range) (*artemis.SecurityOverviewTrend, error)
}

// findingStates is the workspace's decisions, or none when they cannot be read.
func (h *ObservabilityHandler) findingStates(ctx context.Context, want artemis.Workspace) map[string]artemis.FindingState {
	states := map[string]artemis.FindingState{}
	if store, ok := h.issues.(ObservabilityFindingStates); ok {
		if got, err := store.FindingStates(ctx, want); err == nil {
			states = got
		}
	}
	return states
}

// securityRanked is the Fix first ranking and what it was ranked from.
type securityRanked struct {
	priorities *artemis.SecurityPriorities
	inventory  *artemis.SecurityInventory
	exploits   map[string]artemis.Exploitability
	exposure   map[string]string
}

// securityRanked ranks the workspace's vulnerabilities (Fix first).
func (h *ObservabilityHandler) securityRanked(r *http.Request, want artemis.Workspace, rng artemis.Range, states map[string]artemis.FindingState) (*securityRanked, error) {
	reader, ok := h.metrics.(observabilitySecurityInventory)
	if !ok {
		return nil, errNotOffered
	}
	inv, err := reader.SecurityInventoryOf(r.Context(), want, rng)
	if err != nil {
		return nil, err
	}
	exploits, sources := map[string]artemis.Exploitability{}, map[string]string{"kev": "unavailable", "epss": "unavailable"}
	if feeds, ok := h.advisories.(ObservabilityExploits); ok && feeds != nil {
		// Read detached so a slow feed still fills its day-long cache
		// for the next load; this page waits at most exploitsWait.
		var gotExploits map[string]artemis.Exploitability
		var gotSources map[string]string
		done := make(chan struct{})
		ids := inv.VulnIDs()
		go func() {
			defer close(done)
			ctx, cancel := context.WithTimeout(context.WithoutCancel(r.Context()), exploitsReadTimeout)
			defer cancel()
			gotExploits, gotSources = feeds.Exploits(ctx, ids)
		}()
		select {
		case <-done:
			exploits, sources = gotExploits, gotSources
		case <-time.After(exploitsWait):
		}
	}
	// Exposure is a bonus: without a flows exporter the ranking stands without it.
	var exposure map[string]string
	if more, ok := h.metrics.(observabilitySecurityMore); ok {
		if got, exposureErr := more.SecurityExposureOf(r.Context(), want, rng); exposureErr == nil {
			exposure = got
		} else {
			h.logFailure(r, "security exposure", exposureErr)
		}
	}
	return &securityRanked{priorities: artemis.RankSecurityExposed(inv, rng.Key, exploits, sources, states, exposure), inventory: inv, exploits: exploits, exposure: exposure}, nil
}

// securityTrend is the workspace's open and fixed vulnerabilities over rng,
// with what is past its fix window.
func (h *ObservabilityHandler) securityTrend(ctx context.Context, want artemis.Workspace, rng artemis.Range, states map[string]artemis.FindingState) (*artemis.SecurityTrend, error) {
	reader, ok := h.metrics.(observabilitySecurityTrend)
	store, stored := h.issues.(ObservabilitySecurityHistory)
	if !ok || !stored {
		return nil, errNotOffered
	}
	series, err := reader.SecurityTrendOf(ctx, want, rng)
	if err != nil {
		return nil, err
	}
	now := time.Now()
	from := now.Add(-rng.Duration)
	if !rng.End.IsZero() {
		now, from = rng.End, rng.End.Add(-rng.Duration)
	}
	open, resolved, since, err := store.SecurityHistory(ctx, want.Cluster, series.Namespaces, from)
	if err != nil {
		return nil, err
	}
	kev := map[string]bool{}
	if feeds, ok := h.advisories.(ObservabilityExploits); ok && feeds != nil && len(open) > 0 {
		ids := make([]string, 0, len(open))
		for _, f := range open {
			ids = append(ids, f.Vuln)
		}
		waitCtx, cancel := context.WithTimeout(ctx, exploitsWait)
		exploits, _ := feeds.Exploits(waitCtx, ids)
		cancel()
		for id, x := range exploits {
			if x.KEV != nil {
				kev[id] = true
			}
		}
	}
	return artemis.BuildSecurityTrend(series, from, now, artemis.DefaultSecurityPolicy, open, resolved, since, kev, states), nil
}

// securityOverview reads the overview's parts at once and builds it.
func (h *ObservabilityHandler) securityOverview(r *http.Request, caller observabilityCaller, want artemis.Workspace, rng artemis.Range) (*artemis.SecurityOverview, error) {
	ctx := r.Context()
	states := h.findingStates(ctx, want)
	var (
		wg      sync.WaitGroup
		mu      sync.Mutex
		missing []string
		sec     *artemis.Security
		secErr  error
		ranked  *securityRanked
		trend   *artemis.SecurityTrend
		extra   *artemis.SecurityOverviewTrend
		checks  *artemis.PostureFailures
		cluster []artemis.ClusterFinding
		decided []artemis.FindingDecision
		signals []artemis.SiemSignal
		until   *time.Time
	)
	part := func(name string, read func() error) {
		wg.Add(1)
		go func() {
			defer wg.Done()
			if err := read(); err != nil {
				if !errors.Is(err, errNotOffered) {
					h.logFailure(r, "security overview "+name, err)
				}
				mu.Lock()
				missing = append(missing, name)
				mu.Unlock()
			}
		}()
	}
	wg.Add(1)
	go func() {
		defer wg.Done()
		sec, secErr = h.metrics.Security(ctx, want, rng)
	}()
	part("vulnerabilities", func() (err error) {
		ranked, err = h.securityRanked(r, want, rng, states)
		return err
	})
	part("sla", func() (err error) {
		trend, err = h.securityTrend(ctx, want, securityTrendRange, states)
		return err
	})
	part("trend", func() (err error) {
		reader, ok := h.metrics.(observabilitySecurityOverviewTrend)
		if !ok {
			return errNotOffered
		}
		extra, err = reader.SecurityOverviewTrendOf(ctx, want, securityTrendRange)
		return err
	})
	part("misconfigurations", func() (err error) {
		reader, ok := h.metrics.(observabilitySecurityChecks)
		if !ok {
			return errNotOffered
		}
		checks, err = reader.PostureFailuresOf(ctx, want, rng)
		return err
	})
	part("cluster", func() error {
		more, ok := h.metrics.(observabilitySecurityMore)
		if !ok {
			return errNotOffered
		}
		list, err := more.ClusterFindingsOf(ctx, want, rng)
		if err == nil {
			cluster = artemis.ApplyClusterStates(list, states)
		}
		return err
	})
	part("decisions", func() (err error) {
		store, ok := h.issues.(ObservabilityFindingDecisions)
		if !ok {
			return errNotOffered
		}
		decided, err = store.FindingDecisions(ctx, want)
		return err
	})
	// Security signals only for a caller who may see them.
	if caller.siem {
		part("signals", func() error {
			store, okStore := h.issues.(ObservabilitySiemStore)
			metrics, okMetrics := h.metrics.(observabilitySiemMetrics)
			if !okStore || !okMetrics {
				return errNotOffered
			}
			namespaces, err := metrics.WorkspaceNamespaces(ctx, want)
			if err != nil {
				return err
			}
			if signals, err = store.SiemSignalList(ctx, want.Cluster, artemis.SiemNamespaces(want, namespaces), time.Now().Add(-rng.Duration)); err != nil {
				return err
			}
			// As on the Signals page: the list stands without its cursor.
			if until, err = store.SiemCursor(ctx, "artemis-threat"); err != nil {
				h.logFailure(r, "siem cursor", err)
			}
			return nil
		})
	}
	wg.Wait()
	if secErr != nil {
		return nil, secErr
	}
	// The Security read is cached for every caller: decisions go on a copy.
	copied := *sec
	copied.Signals = append([]artemis.ThreatSignal{}, sec.Signals...)
	if _, ok := h.issues.(ObservabilityFindingStates); ok {
		copied.CanTriage = caller.role != "guest" || caller.admin
		artemis.ApplyFindingStates(&copied, states)
	}
	sort.Strings(missing)
	in := artemis.OverviewInput{Workspace: want, Range: rng.Key, Now: time.Now(), Security: &copied, Trend: trend, Extra: extra, Checks: checks,
		Cluster: cluster, SiemVisible: caller.siem, Siem: signals, SiemUntil: until, Decisions: decided, States: states, Missing: missing}
	if ranked != nil {
		in.Inventory, in.Exploits, in.Exposure, in.Priorities = ranked.inventory, ranked.exploits, ranked.exposure, ranked.priorities
	}
	return artemis.BuildSecurityOverview(in), nil
}
