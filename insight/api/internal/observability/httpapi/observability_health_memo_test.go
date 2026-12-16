package httpapi

import (
	"context"
	"errors"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"artemis-insight/internal/observability/artemis"
)

func waitFor(t *testing.T, cond func() bool) {
	t.Helper()
	for i := 0; i < 200; i++ {
		if cond() {
			return
		}
		time.Sleep(5 * time.Millisecond)
	}
	t.Fatal("condition not reached")
}

func TestHealthMemoSharesOneReadServesStaleAndKeepsOnlySuccess(t *testing.T) {
	var m healthMemo
	var reads atomic.Int32
	release := make(chan struct{})
	first := &artemis.Health{}
	read := func() (*artemis.Health, error) { reads.Add(1); <-release; return first, nil }

	var wg sync.WaitGroup
	for i := 0; i < 5; i++ {
		wg.Add(1)
		go func() { defer wg.Done(); _, _ = m.get("ws|24h|false", time.Now(), read) }()
	}
	time.Sleep(50 * time.Millisecond)
	close(release)
	wg.Wait()
	if got := reads.Load(); got != 1 {
		t.Fatalf("concurrent callers ran %d reads, want 1", got)
	}
	if _, err := m.get("ws|24h|false", time.Now(), read); err != nil || reads.Load() != 1 {
		t.Fatalf("a fresh answer was not reused (reads %d, err %v)", reads.Load(), err)
	}

	// Past the TTL: the older answer comes back at once, a new read starts.
	second := &artemis.Health{}
	slow := make(chan struct{})
	next := func() (*artemis.Health, error) { reads.Add(1); <-slow; return second, nil }
	got, err := m.get("ws|24h|false", time.Now().Add(healthMemoTTL), next)
	if err != nil || got != first {
		t.Fatalf("stale answer not served at once (err %v)", err)
	}
	waitFor(t, func() bool { return reads.Load() == 2 })
	close(slow)
	waitFor(t, func() bool { g, _ := m.get("ws|24h|false", time.Now(), next); return g == second })

	fail := func() (*artemis.Health, error) { reads.Add(1); return nil, errors.New("down") }
	if _, err := m.get("other", time.Now(), fail); err == nil {
		t.Fatal("a failure with nothing older must fail")
	}
	_, _ = m.get("other", time.Now(), fail)
	if reads.Load() != 4 {
		t.Fatalf("a failure was kept (reads %d)", reads.Load())
	}
}

func TestHealthMemoWarmsRecentKeysOnly(t *testing.T) {
	var m healthMemo
	var reads atomic.Int32
	read := func() (*artemis.Health, error) { reads.Add(1); return &artemis.Health{}, nil }
	now := time.Now()
	if _, err := m.get("k", now, read); err != nil {
		t.Fatal(err)
	}
	m.warmOnce(now.Add(10 * time.Second))
	if reads.Load() != 1 {
		t.Fatalf("warmed a fresh key (reads %d)", reads.Load())
	}
	m.mu.Lock()
	m.answers["k"] = healthAnswer{at: now.Add(-3 * time.Minute), out: &artemis.Health{}}
	m.mu.Unlock()
	m.warmOnce(now.Add(time.Minute))
	if reads.Load() != 1 {
		t.Fatalf("a closed Home was read again within %s (reads %d)", healthWarmAtMostEvery, reads.Load())
	}
	m.mu.Lock()
	m.answers["k"] = healthAnswer{at: now.Add(-5 * time.Minute), out: &artemis.Health{}}
	m.mu.Unlock()
	m.warmOnce(now.Add(time.Minute))
	if reads.Load() != 2 {
		t.Fatalf("stale key not warmed (reads %d)", reads.Load())
	}
	m.warmOnce(now.Add(3 * time.Hour))
	m.mu.Lock()
	_, kept := m.warm["k"]
	m.mu.Unlock()
	if kept {
		t.Fatal("a key nobody asked for in half an hour is still warm")
	}
}

func TestAnOlderHomeAnswerIsServedAtOnceWithItsAge(t *testing.T) {
	var m healthMemo
	first := &artemis.Health{}
	if _, err := m.get("ws|1h|false", time.Now(), func() (*artemis.Health, error) { return first, nil }); err != nil {
		t.Fatal(err)
	}
	release := make(chan struct{})
	defer close(release)
	ctx, note := artemis.WithStaleNote(context.Background())
	// Nine hours on: the last answer at once, while the newer one is read.
	got, err := m.getFor(ctx, "ws|1h|false", time.Now().Add(9*time.Hour), healthMemoTTL, 0, func(func(*artemis.Health)) (*artemis.Health, error) {
		<-release
		return &artemis.Health{}, nil
	})
	if err != nil || got != first {
		t.Fatalf("got %p (%v), want the last answer %p at once", got, err, first)
	}
	if note.Oldest().IsZero() {
		t.Fatal("the older Home answer was served without its age")
	}
}

func TestAHomeNotReadYetShowsThePartsReadSoFar(t *testing.T) {
	var m healthMemo
	release := make(chan struct{})
	soFar := &artemis.Health{Pending: true, Progress: &artemis.HealthProgress{Done: 3, Total: 13}}
	whole := &artemis.Health{}
	read := func(report func(*artemis.Health)) (*artemis.Health, error) {
		report(soFar)
		<-release
		return whole, nil
	}
	ctx, note := artemis.WithStaleNote(context.Background())
	got, err := m.getFor(ctx, "ws|24h|true", time.Now(), healthMemoTTL, 20*time.Millisecond, read)
	if err != nil || got != soFar {
		t.Fatalf("got %p (%v), want the parts read so far %p after the wait", got, err, soFar)
	}
	if !note.Pending() {
		t.Fatal("a part of an answer was served without saying more is coming")
	}
	// The parts are not kept as the answer: the next ask waits for the rest.
	close(release)
	ctx, note = artemis.WithStaleNote(context.Background())
	got, err = m.getFor(ctx, "ws|24h|true", time.Now(), healthMemoTTL, time.Second, read)
	if err != nil || got != whole || note.Pending() {
		t.Fatalf("got %p (%v, pending %v), want the whole answer %p", got, err, note.Pending(), whole)
	}
}

func TestAHomeAskerThatLeavesStopsWaiting(t *testing.T) {
	var m healthMemo
	release := make(chan struct{})
	defer close(release)
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	// No part is read yet, so there is nothing to show: wait for the read,
	// but not for a page that is gone.
	_, err := m.getFor(ctx, "ws|1h|false", time.Now(), healthMemoTTL, 10*time.Millisecond, func(func(*artemis.Health)) (*artemis.Health, error) {
		<-release
		return &artemis.Health{}, nil
	})
	if !errors.Is(err, context.Canceled) {
		t.Fatalf("err = %v, want the page's own cancel", err)
	}
}

func TestTheHomeWarmLoopUsesItsBackgroundRead(t *testing.T) {
	var m healthMemo
	var pages, warms atomic.Int32
	page := func(func(*artemis.Health)) (*artemis.Health, error) { pages.Add(1); return &artemis.Health{}, nil }
	warm := func(func(*artemis.Health)) (*artemis.Health, error) { warms.Add(1); return &artemis.Health{}, nil }
	now := time.Now()
	if _, err := m.getWarmedBy(context.Background(), "k", now, healthMemoTTL, 0, page, warm); err != nil {
		t.Fatal(err)
	}
	m.mu.Lock()
	m.answers["k"] = healthAnswer{at: now.Add(-10 * time.Minute), out: &artemis.Health{}}
	m.mu.Unlock()
	m.warmOnce(now.Add(time.Minute))
	if pages.Load() != 1 || warms.Load() != 1 {
		t.Fatalf("page reads %d, warm reads %d; want 1 and 1", pages.Load(), warms.Load())
	}
}
