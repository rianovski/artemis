package artemis

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

func TestSharedReadsOnceServesStaleAndSurvivesCaller(t *testing.T) {
	now := time.Unix(1_800_000_000, 0)
	var clock atomic.Int64
	clock.Store(now.UnixNano())
	day := Range{Key: "24h", Duration: 24 * time.Hour}
	s := NewService(nil).WithClock(func() time.Time { return time.Unix(0, clock.Load()) })
	var reads atomic.Int32
	release := make(chan struct{})
	read := func(ctx context.Context) (any, error) {
		reads.Add(1)
		<-release
		if ctx.Err() != nil {
			return nil, ctx.Err()
		}
		return int(reads.Load()), nil
	}

	// A caller that gives up does not cancel the read the others wait for.
	gone, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := s.shared(gone, "k", day, read); !errors.Is(err, context.Canceled) {
		t.Fatalf("a cancelled caller got %v", err)
	}
	var wg sync.WaitGroup
	for i := 0; i < 4; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			if v, err := s.shared(context.Background(), "k", day, read); err != nil || v.(int) != 1 {
				t.Errorf("got %v %v", v, err)
			}
		}()
	}
	time.Sleep(30 * time.Millisecond)
	close(release)
	wg.Wait()
	if reads.Load() != 1 {
		t.Fatalf("%d reads, want 1", reads.Load())
	}

	// Past fresh, within stale: the old answer at once, one new read behind it.
	clock.Store(now.Add(3 * time.Minute).UnixNano())
	if v, err := s.shared(context.Background(), "k", day, read); err != nil || v.(int) != 1 {
		t.Fatalf("stale not served: %v %v", v, err)
	}
	for i := 0; i < 200 && func() bool { s.mu.Lock(); defer s.mu.Unlock(); return s.cache["k"].value.(int) != 2 }(); i++ {
		time.Sleep(5 * time.Millisecond)
	}
	if v, _ := s.shared(context.Background(), "k", day, read); v.(int) != 2 {
		t.Fatalf("background read did not land: %v", v)
	}

	// traceFreshFor scales with the range within 15 s .. 10 min.
	for _, c := range []struct {
		d, want time.Duration
	}{{time.Hour, 15 * time.Second}, {6 * time.Hour, 30 * time.Second}, {24 * time.Hour, 2 * time.Minute}, {7 * 24 * time.Hour, 10 * time.Minute}} {
		if got := traceFreshFor(Range{Duration: c.d}); got != c.want {
			t.Errorf("traceFreshFor(%s) = %s, want %s", c.d, got, c.want)
		}
	}
	if got := traceFreshFor(Live); got != cacheTTL {
		t.Errorf("live stays at the general cache, got %s", got)
	}
}

func TestWarmerRepeatsOnlyWhatPeopleAskedForRecently(t *testing.T) {
	now := time.Unix(1_800_000_000, 0)
	var clock atomic.Int64
	clock.Store(now.UnixNano())
	at := func(d time.Duration) { clock.Store(now.Add(d).UnixNano()) }
	s := NewService(nil).WithClock(func() time.Time { return time.Unix(0, clock.Load()) })
	var reads atomic.Int32
	read := func(context.Context) (any, error) { return int(reads.Add(1)), nil }
	day := Range{Key: "24h", Duration: 24 * time.Hour}
	if _, err := s.shared(context.Background(), "k", day, read); err != nil {
		t.Fatal(err)
	}
	// An absolute range is not kept warm: its answer does not change.
	_, _ = s.shared(context.Background(), "abs", Range{Key: "abs:1-2", Duration: time.Hour, End: now}, read)
	start := reads.Load()

	at(30 * time.Second) // asked a moment ago and still fresh: left alone
	s.warmOnce()
	if reads.Load() != start {
		t.Fatalf("warmed a fresh key")
	}
	at(3 * time.Minute) // no longer fresh, but read less than warmAtMostEvery ago: left alone
	s.warmOnce()
	if reads.Load() != start {
		t.Fatalf("a closed page was read again within %s", warmAtMostEvery)
	}
	at(6 * time.Minute) // past warmAtMostEvery, nobody on it this beat: read again
	s.warmOnce()
	if reads.Load() != start+1 {
		t.Fatalf("reads %d, want %d", reads.Load(), start+1)
	}
	at(3 * time.Hour) // nobody asked for two hours: forgotten
	s.warmOnce()
	s.mu.Lock()
	_, kept := s.warm["k"]
	_, absKept := s.warm["abs"]
	s.mu.Unlock()
	if kept || absKept || reads.Load() != start+1 {
		t.Fatalf("kept %v abs %v reads %d", kept, absKept, reads.Load())
	}
}

func TestOlderAnswersAreServedAtOnceWithTheirAge(t *testing.T) {
	s := NewService(&fakeQuerier{})
	now := time.Date(2026, 12, 11, 4, 0, 0, 0, time.UTC)
	s.now = func() time.Time { return now }
	r, _ := ParseRange("1h")
	reads := 0
	release := make(chan struct{})
	read := func(context.Context) (any, error) {
		reads++
		if reads > 1 {
			<-release
		}
		return reads, nil
	}
	defer close(release)
	if v, err := s.sharedSlow(context.Background(), "slow", r, read); err != nil || v != 1 {
		t.Fatalf("first read: %v %v", v, err)
	}
	readAt := now
	ctx, note := WithStaleNote(context.Background())
	if v, err := s.sharedSlow(ctx, "slow", r, read); err != nil || v != 1 || !note.Oldest().IsZero() {
		t.Fatalf("a fresh answer: %v %v, noted as stale %v", v, err, note.Oldest())
	}
	// A minute past fresh, as an open page's kept-warm answer often is:
	// served, and not worth telling the reader about.
	now = readAt.Add(traceFreshFor(r) + time.Minute)
	ctx, note = WithStaleNote(context.Background())
	if v, err := s.sharedSlow(ctx, "slow", r, read); err != nil || v != 1 || !note.Oldest().IsZero() {
		t.Fatalf("an answer a minute past fresh: %v %v, noted as stale %v", v, err, note.Oldest())
	}
	// Hours later, a page nobody opened meanwhile: the old answer at once,
	// with when it was read, while the newer one is read.
	now = readAt.Add(9 * time.Hour)
	ctx, note = WithStaleNote(context.Background())
	if v, err := s.sharedSlow(ctx, "slow", r, read); err != nil || v != 1 {
		t.Fatalf("a 9-hour-old answer was not served at once: %v %v", v, err)
	}
	if !note.Oldest().Equal(readAt) {
		t.Fatalf("the served answer was noted as read at %v, want %v", note.Oldest(), readAt)
	}
}

func TestTheCacheKeepsTheAnswersReadLast(t *testing.T) {
	s := NewService(&fakeQuerier{})
	at := time.Date(2026, 12, 11, 4, 0, 0, 0, time.UTC)
	s.mu.Lock()
	defer s.mu.Unlock()
	for i := range maxCacheEntries + 50 {
		at = at.Add(time.Second)
		s.store(fmt.Sprintf("k%d", i), cacheEntry{at: at, value: i, ttl: time.Minute, keep: sharedStaleFor})
	}
	_, first := s.cache["k0"]
	_, last := s.cache[fmt.Sprintf("k%d", maxCacheEntries+49)]
	if len(s.cache) > maxCacheEntries || first || !last {
		t.Fatalf("%d answers kept (at most %d), the first read kept %v, the last %v", len(s.cache), maxCacheEntries, first, last)
	}
}

func TestASiemReadersNamespacesAreReadOncePerFreshness(t *testing.T) {
	q := &fakeQuerier{instant: []rule{{contains: "artemis_pod_tags", samples: []Sample{{Labels: map[string]string{"namespace": "shop"}}}}}}
	now := time.Date(2026, 12, 11, 16, 0, 0, 0, time.UTC)
	s := NewService(q).WithClock(func() time.Time { return now })
	for range 3 {
		got, err := s.WorkspaceNamespaces(context.Background(), demo)
		if err != nil || len(got) != 1 || got[0] != "shop" {
			t.Fatalf("namespaces: %v %v", got, err)
		}
		now = now.Add(time.Minute)
	}
	if asked := q.count(); asked != 1 {
		t.Fatalf("the 7-day namespace query ran %d times in 3 minutes, want once", asked)
	}
}
