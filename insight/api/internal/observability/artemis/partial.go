package artemis

import (
	"context"
	"errors"
	"sync"
	"time"
)

// Answers in parts. A trace list is read in slices of its range and a trace
// brings its logs along: the page waited 5-15 s for the slowest of them
// (2026-12-22). A request made with WithPartial gets what is read after
// partialWait, noted pending (NotePending), and the page asks again until the
// whole answer is there. The read itself runs once per key (shared.go) and
// publishes its parts as they land.

type allowPartialKey struct{}

// WithPartial lets the reads of ctx answer with a part of what they read.
func WithPartial(ctx context.Context) context.Context {
	return context.WithValue(ctx, allowPartialKey{}, true)
}

func allowsPartial(ctx context.Context) bool {
	on, _ := ctx.Value(allowPartialKey{}).(bool)
	return on
}

// partialWait is how long a request waits for the whole answer before it
// takes the part read so far.
var partialWait = 700 * time.Millisecond

// abandonAfter is how long a read goes on when nobody asks for it any more:
// a page asks again within a second while its answer is pending, so a search
// that was typed over or closed stops loading the trace store. Longer than
// the 3 s a page rests between reads of a stale answer.
var abandonAfter = 6 * time.Second

var errAbandoned = errors.New("artemis: nobody waits for this read any more")

type sharedCallKey struct{}

// callProgress is the part of a shared read its callers see before it ends.
type callProgress struct {
	mu sync.Mutex
	// first is closed when the first part lands.
	first     chan struct{}
	part      any
	waiters   int
	lastAsked time.Time
	// abandonable: the read was started by a page that asks again.
	abandonable bool
	// holes: the answer left out a part that was still being read (leftOut).
	holes bool
}

func newCallProgress(abandonable bool) *callProgress {
	return &callProgress{first: make(chan struct{}), abandonable: abandonable, lastAsked: time.Now()}
}

// publishPart gives the callers of the shared read ctx belongs to what it has
// so far; outside one it does nothing. value must not change afterwards.
func publishPart(ctx context.Context, value any) {
	p, _ := ctx.Value(sharedCallKey{}).(*callProgress)
	if p == nil {
		return
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.part == nil {
		close(p.first)
	}
	p.part = value
}

// partsWanted says the shared read ctx belongs to was started by a page that
// takes parts: only then is it worth reading one ahead of the whole.
func partsWanted(ctx context.Context) bool {
	p, _ := ctx.Value(sharedCallKey{}).(*callProgress)
	return p != nil && p.abandonable
}

// leftOut marks the answer ctx's shared read is making as lacking a part that
// is still being read: it stays fresh for traceFreshMin at most, and so does
// every answer made from it.
func leftOut(ctx context.Context) {
	p, _ := ctx.Value(sharedCallKey{}).(*callProgress)
	if p == nil {
		return
	}
	p.mu.Lock()
	p.holes = true
	p.mu.Unlock()
}

func (p *callProgress) hasHoles() bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.holes
}

// abandoned says whether the shared read ctx belongs to can stop.
func abandoned(ctx context.Context) bool {
	p, _ := ctx.Value(sharedCallKey{}).(*callProgress)
	if p == nil {
		return false
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.abandonable && p.waiters == 0 && time.Since(p.lastAsked) > abandonAfter
}

func (p *callProgress) enter() {
	p.mu.Lock()
	p.waiters++
	p.lastAsked = time.Now()
	p.mu.Unlock()
}

func (p *callProgress) leave() {
	p.mu.Lock()
	p.waiters--
	p.lastAsked = time.Now()
	p.mu.Unlock()
}

func (p *callProgress) soFar() any {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.part
}

// wait returns the call's answer, or for a request that takes parts the part
// read by partialWait (the first one, when none is there yet).
func (c *sharedCall) wait(ctx context.Context) (any, error) {
	c.progress.enter()
	defer c.progress.leave()
	if !allowsPartial(ctx) {
		select {
		case <-c.done:
			return c.answer(ctx)
		case <-ctx.Done():
			return nil, ctx.Err()
		}
	}
	timer := time.NewTimer(partialWait)
	defer timer.Stop()
	select {
	case <-c.done:
		return c.answer(ctx)
	case <-ctx.Done():
		return nil, ctx.Err()
	case <-timer.C:
	}
	select {
	case <-c.done:
		return c.answer(ctx)
	case <-ctx.Done():
		return nil, ctx.Err()
	case <-c.progress.first:
	}
	// Both may be ready: the whole answer wins.
	select {
	case <-c.done:
		return c.answer(ctx)
	default:
	}
	NotePending(ctx)
	return c.progress.soFar(), nil
}

// answer is the finished call's; what it left out, ctx's own answer lacks too.
func (c *sharedCall) answer(ctx context.Context) (any, error) {
	if c.progress.hasHoles() {
		leftOut(ctx)
	}
	return c.value, c.err
}

// shortLived is an answer with holes (parts that could not be read): it is
// read again soon rather than after its range's freshness.
type shortLived interface{ hasHoles() bool }
