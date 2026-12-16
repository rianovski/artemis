package httpapi

import (
	"context"
	"log/slog"
	"strconv"
	"strings"
	"sync/atomic"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// A deploy starts the API with an empty cache, so the first person to open
// Observability waited for every tab's cold read (the Logs list 15-20 s on
// DemoShop, 2026-12-11). Home records which workspace and range people open
// (recordView); a starting API reads the latest of them, Home and the tabs'
// first answers, before it says it is ready (StartWarmUp). The Deployment
// rolls with maxUnavailable 0, so the API it replaces serves meanwhile.

// ObservabilityRecentViews keeps the workspaces and ranges people opened.
type ObservabilityRecentViews interface {
	RecordView(ctx context.Context, w artemis.Workspace, rangeKey string, siem bool, at time.Time) error
	RecentViews(ctx context.Context, since time.Time, limit int) ([]artemis.RecentView, error)
}

const (
	// warmUpLookback and warmUpViews: the views a starting API reads, the
	// latest first. Six: a view is a workspace, range and SIEM access, and
	// with three a reader with the other SIEM access found the Home of the
	// range they had open unread and waited 26 s (2026-12-11).
	warmUpLookback = 24 * time.Hour
	warmUpViews    = 6
	// warmUpReadyAfter: the API says it is ready after this even while the
	// warm-up still reads; the rest goes on in the background. Well inside
	// the deploy's wait (helm --wait --timeout 8m).
	warmUpReadyAfter = 90 * time.Second
	// warmUpTimeout bounds the whole warm-up.
	warmUpTimeout = 6 * time.Minute
	// recordViewTimeout bounds one write of a view.
	recordViewTimeout = 5 * time.Second
)

// healthKey is Home's memo key: one answer per workspace, range and SIEM flag.
func healthKey(ws artemis.Workspace, rng artemis.Range, siem bool) string {
	return ws.Cluster + "|" + ws.Project + "|" + rng.Key + "|" + strconv.FormatBool(siem)
}

// recordView notes that ws was opened over rng, at most once per
// prewarmEvery per view. Detached: Home never waits for it.
func (h *ConsoleObservabilityHandler) recordView(parent context.Context, ws artemis.Workspace, rng artemis.Range, siem bool) {
	store, ok := h.issues.(ObservabilityRecentViews)
	if !ok || !h.prewarm.on || rng.Key == artemis.Live.Key || !rng.End.IsZero() {
		return
	}
	if !h.prewarm.due("view|" + healthKey(ws, rng, siem)) {
		return
	}
	go func() {
		ctx, cancel := context.WithTimeout(context.WithoutCancel(parent), recordViewTimeout)
		defer cancel()
		if err := store.RecordView(ctx, ws, rng.Key, siem, time.Now()); err != nil {
			slog.Default().WarnContext(ctx, "observability: record view", slog.String("cause", err.Error()))
		}
	}()
}

// recallTimeout bounds reading back the answers the last API kept.
const recallTimeout = 10 * time.Second

// recallAnswers reads back the answers the last API kept, before this one
// serves at all: a lone API is ready at once (console readiness.go), and a
// tab opened then shows its last answer, with its age, while a newer one is
// read (artemis kept_answers.go).
func (h *ConsoleObservabilityHandler) recallAnswers(parent context.Context) {
	recall, ok := h.metrics.(observabilityRecall)
	if !ok {
		return
	}
	start := time.Now()
	ctx, cancel := context.WithTimeout(parent, recallTimeout)
	defer cancel()
	n, err := recall.RecallAnswers(ctx)
	if err != nil {
		slog.Default().WarnContext(ctx, "observability: answers kept before this start", slog.String("cause", err.Error()))
		return
	}
	slog.Default().InfoContext(ctx, "observability: answers kept before this start read back", slog.Int("answers", n), slog.Int64("ms", time.Since(start).Milliseconds()))
}

// observabilityRecall reads the answers a previous API kept back into the
// cache (artemis.Service).
type observabilityRecall interface {
	RecallAnswers(ctx context.Context) (int, error)
}

// StartWarmUp reads the latest views' Home and first tab answers in the
// background and returns whether the API may say it is ready: once they are
// read, or after warmUpReadyAfter, whichever comes first. Without a store of
// views (or with the prewarm off) it is ready at once.
func (h *ConsoleObservabilityHandler) StartWarmUp(parent context.Context) func() bool {
	return h.startWarmUp(parent, warmUpReadyAfter)
}

func (h *ConsoleObservabilityHandler) startWarmUp(parent context.Context, readyAfter time.Duration) func() bool {
	h.recallAnswers(parent)
	ready := &atomic.Bool{}
	store, ok := h.issues.(ObservabilityRecentViews)
	if !ok || !h.prewarm.on || h.metrics == nil {
		ready.Store(true)
		return ready.Load
	}
	timer := time.AfterFunc(readyAfter, func() { ready.Store(true) })
	go func() {
		defer func() {
			timer.Stop()
			ready.Store(true)
		}()
		ctx, cancel := context.WithTimeout(parent, warmUpTimeout)
		defer cancel()
		h.warmUp(ctx, store)
	}()
	return ready.Load
}

// warmUp reads the Home of every one of the latest views, then, one view
// after another and one read at a time, the tabs' first answers
// (prewarmReads). Its hub queries are background ones (artemis limit.go).
func (h *ConsoleObservabilityHandler) warmUp(ctx context.Context, store ObservabilityRecentViews) {
	start := time.Now()
	views, err := store.RecentViews(ctx, start.Add(-warmUpLookback), warmUpViews)
	if err != nil {
		slog.Default().WarnContext(ctx, "observability: warm-up views", slog.String("cause", err.Error()))
		return
	}
	type warmView struct {
		ws   artemis.Workspace
		rng  artemis.Range
		siem bool
	}
	picked := make([]warmView, 0, len(views))
	for _, v := range views {
		rng, ok := artemis.ParseRange(v.Range)
		if !ok || rng.Key == artemis.Live.Key {
			continue
		}
		picked = append(picked, warmView{v.Workspace, rng, v.SIEM})
	}
	// Marked as a prewarm: these reads fill the cache once and are not kept
	// warm; a page opened later keeps what it shows warm.
	base := artemis.WithPrewarm(ctx)
	// Every view's Home first: the page each one opens on. Read view by view
	// with its other tabs, the second view's Home waited behind the first
	// view's tabs on a busy hub (2026-12-11: three views took over 6 minutes
	// and DemoShop's Home, opened just after the API was ready, read cold in
	// 9.3 s).
	for _, v := range picked {
		caller := observabilityCaller{siem: v.siem}
		_, _ = h.healthMemo.prime(healthKey(v.ws, v.rng, v.siem), func(report func(*artemis.Health)) (*artemis.Health, error) {
			return h.readHealth(base, v.ws, v.rng, caller, report)
		})
		if ctx.Err() != nil {
			break
		}
	}
	names := make([]string, 0, len(picked))
	for _, v := range picked {
		names = append(names, healthKey(v.ws, v.rng, v.siem))
	}
	slog.Default().InfoContext(ctx, "observability: warm-up homes read",
		slog.String("views", strings.Join(names, " ")), slog.Int64("ms", time.Since(start).Milliseconds()))
	read := 0
	for _, v := range picked {
		if ctx.Err() != nil {
			break
		}
		ws, rng := v.ws, v.rng
		// Due marks: the first Home after the start does not read them again.
		reads := []prewarmRead{}
		if h.prewarm.due(ws.Key() + "|" + rng.Key) {
			reads = append(reads, prewarmReads(h.metrics, ws, rng)...)
		}
		if v.siem && h.prewarm.due(ws.Key()+"|"+rng.Key+"|siem") {
			reads = append(reads, siemPrewarmReads(h.metrics, ws, rng)...)
		}
		runPrewarm(base, reads)
		read++
	}
	slog.Default().InfoContext(ctx, "observability: warm-up done",
		slog.Int("views", read), slog.Int64("ms", time.Since(start).Milliseconds()))
}
