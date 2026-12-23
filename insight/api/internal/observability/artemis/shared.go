package artemis

import (
	"context"
	"time"
)

// Slow reads of the trace store. A TraceQL metrics query over a day takes
// seconds to tens of seconds (2026-11-13 on DemoShop: trace analytics 6.7 s,
// trace facets 25 s), while a page re-reads every live beat and the general
// cache keeps an answer 5 seconds. Such a read goes through shared:
//
//   - fresh for traceFreshFor(range): a day's totals barely move in a minute;
//   - one read per key at a time: callers that arrive meanwhile wait for it;
//   - after that, still served for sharedStaleFor while a newer read runs in
//     the background, so a page opened again shows data at once, is told how
//     old it is (NoteStale) and asks again within seconds;
//   - the read is detached from the request that started it, so a browser
//     that stopped waiting does not throw the work away.
//
// A failed read keeps nothing; the stale answer, if any, stays served.
//
// Kept warm: a key over a range that ends now, asked for by a page in the
// last warmKeepFor, is read again in the background once its page is closed
// and its answer is older than its freshness or warmAtMostEvery, whichever is
// longer, so a page opened again (by anyone with access to that workspace)
// shows recent data at once. Only what people look at is kept warm, never
// every workspace: that would load the trace store for pages nobody opens.
// warmMaxConcurrent bounds how many such reads run at once.

// sharedStaleFor is how long an answer may be served while a newer one is
// read. The page shows how old it is and asks again within seconds, so a page
// nobody opened for hours opens at once instead of waiting for a cold read
// (2026-12-11: Home 8.2 s on DemoShop after a few idle hours, past the 10
// minutes this was). The cache keeps at most maxCacheEntries answers.
const sharedStaleFor = 7 * 24 * time.Hour

// sharedReadTimeout bounds one detached read.
const sharedReadTimeout = 60 * time.Second

// Read again every 45 s for 2 hours after one view, the closed pages of a few
// people kept the hub's queriers busy while it refused queries (2026-12-14).
// A page opened again shows its last answer at once anyway (sharedStaleFor),
// with its age, so the warm loop only keeps that age short.
const (
	warmKeepFor       = 30 * time.Minute
	warmEvery         = 45 * time.Second
	warmAtMostEvery   = 5 * time.Minute
	warmMaxConcurrent = 2
)

// warmKey is a read the warmer repeats while people keep asking for it.
type warmKey struct {
	read      func(context.Context) (any, error)
	fresh     time.Duration
	lastAsked time.Time
}

type sharedCall struct {
	done     chan struct{}
	value    any
	err      error
	progress *callProgress
}

// traceFreshFor is how long an answer over r stays fresh: about a 1/720 of
// the range (6 h → 30 s, 24 h → 2 min, 7 d → 10 min), never under 15 s nor
// over 10 min; the live range stays at the general cache. Each repeat of a
// long range re-reads days of span metrics from the hub (2026-11-19: 7-day
// SLO reads of 5-6 s each, kept warm every 45 s, held about four hub query
// cores busy), while its totals barely move in a few minutes.
func traceFreshFor(r Range) time.Duration {
	if r.Key == Live.Key {
		return cacheTTL
	}
	ttl := r.Duration / 720
	if ttl < traceFreshMin {
		return traceFreshMin
	}
	if ttl > traceFreshMax {
		return traceFreshMax
	}
	return ttl
}

const (
	traceFreshMin = 15 * time.Second
	traceFreshMax = 10 * time.Minute
)

// FreshFor is how long an answer over r stays fresh (traceFreshFor), for
// callers that keep their own answers (the Home page's memo).
func FreshFor(r Range) time.Duration { return traceFreshFor(r) }

// prewarmKey marks a context whose reads are a prewarm (WithPrewarm).
type prewarmKey struct{}

// WithPrewarm marks reads made ahead of a page: they fill the cache once but
// are not kept warm, so only what someone actually opens is read again. They
// are background reads (limit.go).
func WithPrewarm(ctx context.Context) context.Context {
	return context.WithValue(ctx, prewarmKey{}, true)
}

// withoutWarming is shared for reads of the log store: answered from the
// cache and read once per key, but never re-read in the background. Kept
// warm, the Logs, facets and RUM reads of every viewed workspace loaded the
// log store's ingesters (2026-12-10: slow queries up from ~40 to 200 per
// 10 minutes, Logs timing out).
// Unlike a prewarm it is a read someone waits for: neither held to the
// background slots nor paused (limit.go).
func withoutWarming(ctx context.Context) context.Context {
	return context.WithValue(ctx, noWarmKey{}, true)
}

// noWarmKey marks a read that is not kept warm (withoutWarming).
type noWarmKey struct{}

func isPrewarm(ctx context.Context) bool {
	on, _ := ctx.Value(prewarmKey{}).(bool)
	return on
}

// keptWarm is whether a read in ctx keeps its key warm: one a page asked
// for, not a background read (a prewarm, the warm-up, the warm loop itself)
// nor one marked withoutWarming.
func keptWarm(ctx context.Context) bool {
	off, _ := ctx.Value(noWarmKey{}).(bool)
	return !off && !isBackground(ctx)
}

func (s *Service) shared(ctx context.Context, key string, r Range, read func(context.Context) (any, error)) (any, error) {
	return s.sharedFor(ctx, key, r, sharedStaleFor, read)
}

// logStoreStaleFor is how long an answer of the log store is served stale
// while a newer read runs. Those reads are never kept warm (withoutWarming):
// re-read every 45 s for 2 hours after one view, Scorecards and Mobile kept
// the logs ingesters at 30-55 slow queries per 10 minutes (2026-12-11). In
// exchange a page opened again shows the last answer, with its age, instead
// of waiting 2-50 s for a cold read.
const logStoreStaleFor = sharedStaleFor

// sharedLogStore is shared for reads of the log store: never kept warm,
// served stale for up to logStoreStaleFor.
func (s *Service) sharedLogStore(ctx context.Context, key string, r Range, read func(context.Context) (any, error)) (any, error) {
	return s.sharedFor(withoutWarming(ctx), key, r, logStoreStaleFor, read)
}

// slowStaleFor is how long a slow-changing answer (security findings, which
// change when a scan runs) is served stale while a newer read runs: a cold
// read took 10-11 s on DemoShop (2026-12-11).
const slowStaleFor = sharedStaleFor

// sharedSlow is shared for slow-changing answers: served stale for up to
// slowStaleFor.
func (s *Service) sharedSlow(ctx context.Context, key string, r Range, read func(context.Context) (any, error)) (any, error) {
	return s.sharedFor(ctx, key, r, slowStaleFor, read)
}

func (s *Service) sharedFor(ctx context.Context, key string, r Range, staleFor time.Duration, read func(context.Context) (any, error)) (any, error) {
	return s.sharedFresh(ctx, key, r, traceFreshFor(r), staleFor, read)
}

// sharedFresh is sharedFor with the answer's own freshness.
func (s *Service) sharedFresh(ctx context.Context, key string, r Range, fresh, staleFor time.Duration, read func(context.Context) (any, error)) (any, error) {
	s.mu.Lock()
	if s.inflight == nil {
		s.inflight = map[string]*sharedCall{}
	}
	now := s.now()
	if keptWarm(ctx) {
		s.keepWarm(key, r, fresh, now, read)
	}
	entry, ok := s.cache[key]
	age := now.Sub(entry.at)
	if ok && age <= staleFor && entry.holes {
		leftOut(ctx)
	}
	if ok && age <= min(fresh, entry.fresh()) {
		s.mu.Unlock()
		return entry.value, nil
	}
	call := s.startSharedFor(ctx, key, fresh, staleFor, read)
	if ok && age <= staleFor {
		s.mu.Unlock()
		call.progress.enter()
		call.progress.leave()
		NoteStale(ctx, entry.at, now, fresh)
		return entry.value, nil
	}
	s.mu.Unlock()
	return call.wait(ctx)
}

// startShared returns the read under way for key, starting one if none is;
// s.mu is held.
func (s *Service) startShared(ctx context.Context, key string, fresh time.Duration, read func(context.Context) (any, error)) *sharedCall {
	return s.startSharedFor(ctx, key, fresh, sharedStaleFor, read)
}

func (s *Service) startSharedFor(ctx context.Context, key string, fresh, staleFor time.Duration, read func(context.Context) (any, error)) *sharedCall {
	if call, running := s.inflight[key]; running {
		return call
	}
	call := &sharedCall{done: make(chan struct{}), progress: newCallProgress(allowsPartial(ctx))}
	s.inflight[key] = call
	go s.runShared(ctx, key, fresh, staleFor, call, read)
	return call
}

func (s *Service) runShared(parent context.Context, key string, fresh, staleFor time.Duration, call *sharedCall, read func(context.Context) (any, error)) {
	ctx, cancel := context.WithTimeout(context.WithoutCancel(parent), sharedReadTimeout)
	defer cancel()
	// A read inside this one waits for whole answers: kept as part of this
	// answer, a part would pass for all there is.
	ctx = context.WithValue(ctx, allowPartialKey{}, false)
	call.value, call.err = read(context.WithValue(ctx, sharedCallKey{}, call.progress))
	left := call.progress.hasHoles()
	if holes, ok := call.value.(shortLived); left || ok && call.err == nil && holes.hasHoles() {
		fresh = min(fresh, traceFreshMin)
	}
	s.mu.Lock()
	delete(s.inflight, key)
	if call.err == nil {
		entry := cacheEntry{at: s.now(), value: call.value, ttl: fresh, keep: staleFor, holes: left}
		s.store(key, entry)
		// Kept for the next API start too (kept_answers.go).
		if s.keeper != nil {
			s.keeper.offer(key, entry)
		}
	}
	s.mu.Unlock()
	close(call.done)
}

func (s *Service) warmLoop() {
	tick := time.NewTicker(warmEvery)
	defer tick.Stop()
	for range tick.C {
		s.warmOnce()
	}
}

// warmOnce reads again what people looked at recently and was read more than
// its freshness or warmAtMostEvery ago, at most warmMaxConcurrent at a time,
// and forgets keys nobody asked for in warmKeepFor. A key a page asked for in
// the last warmEvery is left to that page's own beats.
func (s *Service) warmOnce() {
	s.mu.Lock()
	now := s.now()
	due := []*sharedCall{}
	for key, w := range s.warm {
		if now.Sub(w.lastAsked) > warmKeepFor {
			delete(s.warm, key)
			continue
		}
		if len(due) >= warmMaxConcurrent || now.Sub(w.lastAsked) < warmEvery {
			continue
		}
		if entry, ok := s.cache[key]; ok && now.Sub(entry.at) <= max(w.fresh, warmAtMostEvery) {
			continue
		}
		if _, running := s.inflight[key]; running {
			continue
		}
		// Nobody waits for it: it shares the background queries (limit.go).
		due = append(due, s.startShared(withBackground(context.Background()), key, w.fresh, w.read))
	}
	s.mu.Unlock()
	for _, call := range due {
		<-call.done
	}
}

// sharedNoWait is shared for a part a page can show later: the answer if one
// is fresh or may be served stale, otherwise nil and false, with the read
// started (or left running) so a later call has it.
func (s *Service) sharedNoWait(ctx context.Context, key string, r Range, read func(context.Context) (any, error)) (any, bool) {
	return s.sharedNoWaitFor(ctx, key, r, sharedStaleFor, read)
}

// sharedNoWaitFor is sharedNoWait with an answer served stale for staleFor.
func (s *Service) sharedNoWaitFor(ctx context.Context, key string, r Range, staleFor time.Duration, read func(context.Context) (any, error)) (any, bool) {
	fresh := traceFreshFor(r)
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.inflight == nil {
		s.inflight = map[string]*sharedCall{}
	}
	now := s.now()
	if keptWarm(ctx) {
		s.keepWarm(key, r, fresh, now, read)
	}
	entry, ok := s.cache[key]
	age := now.Sub(entry.at)
	if ok && age <= staleFor && entry.holes {
		leftOut(ctx)
	}
	if ok && age <= min(fresh, entry.fresh()) {
		return entry.value, true
	}
	s.startSharedFor(ctx, key, fresh, staleFor, read)
	if ok && age <= staleFor {
		NoteStale(ctx, entry.at, now, fresh)
		return entry.value, true
	}
	return nil, false
}

// sharedWithin is shared for a part a page waits for only a little: the
// answer if one is fresh or no older than staleFor (while it is read again),
// else what the read brings within wait. ok is false when it has not by then;
// the read goes on, a later call has it, and the answer being made is marked
// as lacking it (leftOut).
func (s *Service) sharedWithin(ctx context.Context, key string, fresh, staleFor, wait time.Duration, read func(context.Context) (any, error)) (value any, ok bool) {
	s.mu.Lock()
	if s.inflight == nil {
		s.inflight = map[string]*sharedCall{}
	}
	entry, kept := s.cache[key]
	age := s.now().Sub(entry.at)
	if kept && age <= staleFor && entry.holes {
		leftOut(ctx)
	}
	if kept && age <= min(fresh, entry.fresh()) {
		s.mu.Unlock()
		return entry.value, true
	}
	call := s.startSharedFor(ctx, key, fresh, staleFor, read)
	s.mu.Unlock()
	if kept && age <= staleFor {
		return entry.value, true
	}
	timer := time.NewTimer(wait)
	defer timer.Stop()
	select {
	case <-call.done:
		value, err := call.answer(ctx)
		return value, err == nil
	case <-timer.C:
	case <-ctx.Done():
	}
	leftOut(ctx)
	return nil, false
}

// lastAnswer is what was last read for key, however old; nil when nothing was.
func (s *Service) lastAnswer(key string) any {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.cache[key].value
}

// keepWarm records that a page asked for key now, so the warmer repeats it;
// a range with a fixed end is not kept warm. s.mu is held.
func (s *Service) keepWarm(key string, r Range, fresh time.Duration, now time.Time, read func(context.Context) (any, error)) {
	if !r.End.IsZero() || r.Key == Live.Key {
		return
	}
	if s.warm == nil {
		s.warm = map[string]*warmKey{}
		go s.warmLoop()
	}
	s.warm[key] = &warmKey{read: read, fresh: fresh, lastAsked: now}
}

// watchdogRange and catalogRange give the reads without a range of their own
// a freshness: Watchdog compares now with the last day (15 s), the metric
// catalog changes when an agent starts sending a new metric (2 min).
var (
	watchdogRange = Range{Key: "watchdog", Duration: time.Hour}
	catalogRange  = Range{Key: "catalog", Duration: 24 * time.Hour}
)
