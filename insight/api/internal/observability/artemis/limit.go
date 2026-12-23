package artemis

import (
	"context"
	"errors"
	"log/slog"
	"strings"
	"sync"
	"time"
)

// Reads nobody waits for (a prewarm, the warm-up of a starting API, the warm
// loop) share a few hub queries at a time per API. A batch sends each of its
// queries at once and a cold Home joins a dozen batches, about 150 queries;
// each API start, prewarm and warm round sent such bursts, and every query
// of the hub's metrics querier then took 10-25 s, the pages people had open
// included (2026-12-11: 100-240 queries over 5 s a minute at those moments,
// against a handful between them). A read someone waits for is not limited.

// backgroundQueries is how many hub queries the background reads of one API
// run at once: metrics queries, and log and trace reads (limitedLogsTraces).
const backgroundQueries = 8

// A query over more than longWindow (the 15-day, 30-day and longer pages)
// scans up to 30 days of every series it matches, and a page sends a dozen of
// them at once. On 2026-12-13 07:20 a 15-day Database page, a 90-day Kubernetes
// refresh and the prewarm of their other tabs left the metrics ingesters too
// busy to answer: 317 queries refused in 2 minutes ("too many ingesters
// unavailable"), the short pages of everyone else included. Each API runs at
// most longQueries of them at once, whether someone waits for them or not;
// shorter queries are not held up by them.
const (
	longQueries = 4
	longWindow  = 7 * 24 * time.Hour
)

// isLong is whether a query reads more than longWindow: a range query over a
// longer span, or a longer range selector or subquery.
func isLong(expr string, span time.Duration) bool {
	return span > longWindow || longestSelector(expr) > longWindow
}

// A hub answer that says the hub lacks capacity (a gateway failure, a refusal
// for lack of ingesters or capacity, no answer in time) pauses the background
// reads of this API for backgroundPause, each new one extending it. On
// 2026-12-14 the warm loops of three APIs kept re-reading what people had
// looked at while the hub refused queries, and the pages people had open
// waited 60 s for the trace store. A paused background read fails at once and
// its older answer stays served; a read someone waits for is never paused.
const backgroundPause = 2 * time.Minute

// errBackgroundPaused is a background read refused during a pause.
var errBackgroundPaused = errors.New("artemis: background reads paused while the hub is overloaded")

// overloadSigns are the parts of a hub error that say it lacked capacity.
var overloadSigns = []string{"status 429", "status 5", "too many ingesters", "capacity exhausted", "deadline exceeded", "Client.Timeout", "timeout awaiting"}

// overloadSign is the sign of overload err shows, or "" when it shows none:
// no error, a wrong query, a reader that went away, a refusal of a pause.
func overloadSign(err error) string {
	switch {
	case err == nil, errors.Is(err, errBackgroundPaused), errors.Is(err, context.Canceled):
		return ""
	case errors.Is(err, context.DeadlineExceeded):
		return "deadline exceeded"
	case !errors.Is(err, ErrUnavailable):
		return ""
	}
	text := err.Error()
	for _, sign := range overloadSigns {
		if strings.Contains(text, sign) {
			return sign
		}
	}
	return ""
}

// hubLogEvery is how often an API logs how many hub queries it sent, so its
// share of the hub's load can be read from its own log.
const hubLogEvery = 10 * time.Minute

// hubState is the pause and the counts the limited readers of one API share.
// A nil *hubState pauses nothing and counts nothing.
type hubState struct {
	now func() time.Time

	mu         sync.Mutex
	pausedTill time.Time
	since      time.Time
	page       int
	background int
	refused    int
	overloaded int
}

func newHubState() *hubState { return &hubState{now: time.Now} }

// paused is whether background reads are paused now.
func (h *hubState) paused() bool {
	if h == nil {
		return false
	}
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.now().Before(h.pausedTill)
}

// sent counts a query sent to the hub, or refused during a pause.
func (h *hubState) sent(background, refused bool) {
	if h == nil {
		return
	}
	h.mu.Lock()
	switch {
	case refused:
		h.refused++
	case background:
		h.background++
	default:
		h.page++
	}
	h.logDue()
	h.mu.Unlock()
}

// answered pauses background reads for backgroundPause when err is a sign of
// overload, logging when a pause starts.
func (h *hubState) answered(err error) {
	sign := overloadSign(err)
	if h == nil || sign == "" {
		return
	}
	h.mu.Lock()
	now := h.now()
	starts := !now.Before(h.pausedTill)
	h.pausedTill = now.Add(backgroundPause)
	h.overloaded++
	h.mu.Unlock()
	if starts {
		slog.Default().Warn("observability: background reads paused, the hub is overloaded",
			slog.String("sign", sign), slog.Duration("for", backgroundPause))
	}
}

// logDue logs the counts once hubLogEvery has passed since they started and
// starts them again; h.mu is held.
func (h *hubState) logDue() {
	now := h.now()
	if h.since.IsZero() {
		h.since = now
		return
	}
	if now.Sub(h.since) < hubLogEvery {
		return
	}
	slog.Default().Info("observability: hub queries",
		slog.Int("page", h.page), slog.Int("background", h.background),
		slog.Int("paused", h.refused), slog.Int("overloaded", h.overloaded),
		slog.Duration("over", now.Sub(h.since).Round(time.Second)))
	h.since, h.page, h.background, h.refused, h.overloaded = now, 0, 0, 0, 0
}

// backgroundKey marks the warm loop's reads; WithPrewarm marks the others.
type backgroundKey struct{}

func withBackground(ctx context.Context) context.Context {
	return context.WithValue(ctx, backgroundKey{}, true)
}

func isBackground(ctx context.Context) bool {
	on, _ := ctx.Value(backgroundKey{}).(bool)
	return on || isPrewarm(ctx)
}

// limitBackground wraps q so background reads wait for one of
// backgroundQueries slots and long queries for one of longQueries, and
// background reads are refused during a pause; the label lookups of Metadata
// pass through.
func limitBackground(q Querier) Querier {
	if q == nil {
		return nil
	}
	limited := limitedQuerier{Querier: q, slots: make(chan struct{}, backgroundQueries), long: make(chan struct{}, longQueries), hub: newHubState()}
	if md, ok := q.(Metadata); ok {
		return limitedMetadataQuerier{limitedQuerier: limited, Metadata: md}
	}
	return limited
}

// limiterFor is the limiter of a Querier limitBackground returned.
func limiterFor(q Querier) (limitedQuerier, bool) {
	switch l := q.(type) {
	case limitedQuerier:
		return l, true
	case limitedMetadataQuerier:
		return l.limitedQuerier, true
	}
	return limitedQuerier{}, false
}

type limitedQuerier struct {
	Querier
	slots chan struct{}
	long  chan struct{}
	hub   *hubState
}

type limitedMetadataQuerier struct {
	limitedQuerier
	Metadata
}

// take refuses a background read during a pause; otherwise it waits for a
// background slot when ctx is a background read, then for a long slot when
// the query is long (always in that order, so no two reads wait on each
// other); release gives them back.
func (l limitedQuerier) take(ctx context.Context, long bool) (release func(), err error) {
	background := isBackground(ctx)
	if background && l.hub.paused() {
		l.hub.sent(true, true)
		return nil, errBackgroundPaused
	}
	var gates, held []chan struct{}
	if background {
		gates = append(gates, l.slots)
	}
	if long {
		gates = append(gates, l.long)
	}
	release = func() {
		for _, slots := range held {
			<-slots
		}
	}
	for _, slots := range gates {
		select {
		case slots <- struct{}{}:
			held = append(held, slots)
		case <-ctx.Done():
			release()
			return nil, ctx.Err()
		}
	}
	l.hub.sent(background, false)
	return release, nil
}

func (l limitedQuerier) Query(ctx context.Context, expr string, at time.Time) ([]Sample, error) {
	release, err := l.take(ctx, isLong(expr, 0))
	if err != nil {
		return nil, err
	}
	defer release()
	samples, err := l.Querier.Query(ctx, expr, at)
	l.hub.answered(err)
	return samples, err
}

func (l limitedQuerier) QueryRange(ctx context.Context, expr string, start, end time.Time, step time.Duration) ([]Series, error) {
	release, err := l.take(ctx, isLong(expr, end.Sub(start)))
	if err != nil {
		return nil, err
	}
	defer release()
	series, err := l.Querier.QueryRange(ctx, expr, start, end, step)
	l.hub.answered(err)
	return series, err
}

// limitedLogsTraces holds the reads of the log and trace stores to the same
// background slots and pause as the metrics queries: the warm loop, the
// prewarm and the warm-up read the trace store too, and until 2026-12-14 did
// so without any limit.
type limitedLogsTraces struct {
	LogsTraces
	limit limitedQuerier
}

// limitLogsTraces wraps lt with the limiter of q, a Querier limitBackground
// returned; lt as it is when q has none.
func limitLogsTraces(lt LogsTraces, q Querier) LogsTraces {
	limit, ok := limiterFor(q)
	if !ok {
		return lt
	}
	return limitedLogsTraces{LogsTraces: lt, limit: limit}
}

// limitedRead runs one log or trace read under the limiter of l.
func limitedRead[T any](ctx context.Context, l limitedLogsTraces, read func() (T, error)) (T, error) {
	var none T
	release, err := l.limit.take(ctx, false)
	if err != nil {
		return none, err
	}
	defer release()
	out, err := read()
	l.limit.hub.answered(err)
	return out, err
}

func (l limitedLogsTraces) TempoSpans(ctx context.Context, traceQL string, start, end time.Time, limit int) ([]SpanHit, error) {
	return limitedRead(ctx, l, func() ([]SpanHit, error) { return l.LogsTraces.TempoSpans(ctx, traceQL, start, end, limit) })
}

func (l limitedLogsTraces) LokiStreams(ctx context.Context, query string, start, end time.Time, limit int) ([]LogStream, error) {
	return limitedRead(ctx, l, func() ([]LogStream, error) { return l.LogsTraces.LokiStreams(ctx, query, start, end, limit) })
}

func (l limitedLogsTraces) LokiMatrix(ctx context.Context, query string, start, end time.Time, step time.Duration) ([]Series, error) {
	return limitedRead(ctx, l, func() ([]Series, error) { return l.LogsTraces.LokiMatrix(ctx, query, start, end, step) })
}

func (l limitedLogsTraces) LokiVector(ctx context.Context, query string, at time.Time) ([]Sample, error) {
	return limitedRead(ctx, l, func() ([]Sample, error) { return l.LogsTraces.LokiVector(ctx, query, at) })
}

func (l limitedLogsTraces) LokiLabelValues(ctx context.Context, name, selector string, start, end time.Time) ([]string, error) {
	return limitedRead(ctx, l, func() ([]string, error) { return l.LogsTraces.LokiLabelValues(ctx, name, selector, start, end) })
}

func (l limitedLogsTraces) TempoSearch(ctx context.Context, traceQL string, start, end time.Time, limit int) ([]TraceSummary, error) {
	return limitedRead(ctx, l, func() ([]TraceSummary, error) { return l.LogsTraces.TempoSearch(ctx, traceQL, start, end, limit) })
}

func (l limitedLogsTraces) TempoTrace(ctx context.Context, traceID string, when TraceTime) (*OTLPTrace, error) {
	return limitedRead(ctx, l, func() (*OTLPTrace, error) { return l.LogsTraces.TempoTrace(ctx, traceID, when) })
}

func (l limitedLogsTraces) TempoMetrics(ctx context.Context, traceQL string, start, end time.Time, step time.Duration) ([]Series, error) {
	return limitedRead(ctx, l, func() ([]Series, error) { return l.LogsTraces.TempoMetrics(ctx, traceQL, start, end, step) })
}
