package artemis

import (
	"context"
	"sync"
	"time"
)

// A request notes the age of an older answer it served while a newer one is
// read (shared.go, the Home memo), so its page can say how old the data on
// screen is and ask again within seconds: the API answers with the header
// X-Observability-Stale-Age.

type staleNoteKey struct{}

// StaleNote holds when the oldest stale answer a request served was read,
// and whether an answer it served is still being completed.
type StaleNote struct {
	mu      sync.Mutex
	oldest  time.Time
	pending bool
}

// WithStaleNote returns ctx carrying a new, empty note.
func WithStaleNote(ctx context.Context) (context.Context, *StaleNote) {
	note := &StaleNote{}
	return context.WithValue(ctx, staleNoteKey{}, note), note
}

// StaleNoticeAfter is how far past its freshness an answer must be before
// the page is told: a page that is open keeps its answers warm (read again
// every 45 s once no longer fresh), so they are often a minute past fresh;
// noted, the live badge of an open page flipped between "just now" and "Data
// from 59s ago" (2026-12-11). Past this, nobody had the page open.
const StaleNoticeAfter = 2 * time.Minute

// NoteStale records that an answer read at `at`, fresh for `fresh`, was
// served at `now` while a newer one is read, when it is more than
// StaleNoticeAfter past fresh. Without a note in ctx (prewarm, warm-up) it
// does nothing.
func NoteStale(ctx context.Context, at, now time.Time, fresh time.Duration) {
	note, _ := ctx.Value(staleNoteKey{}).(*StaleNote)
	if note == nil || now.Sub(at) <= fresh+StaleNoticeAfter {
		return
	}
	note.mu.Lock()
	defer note.mu.Unlock()
	if note.oldest.IsZero() || at.Before(note.oldest) {
		note.oldest = at
	}
}

// Oldest is when the oldest stale answer served was read; zero when every
// answer was fresh.
func (n *StaleNote) Oldest() time.Time {
	n.mu.Lock()
	defer n.mu.Unlock()
	return n.oldest
}

// NotePending records that the answer served is a part of one still being
// read (the Home memo answers with the sources read so far): the page shows
// it and asks again within a second. Without a note in ctx it does nothing.
func NotePending(ctx context.Context) {
	note, _ := ctx.Value(staleNoteKey{}).(*StaleNote)
	if note == nil {
		return
	}
	note.mu.Lock()
	defer note.mu.Unlock()
	note.pending = true
}

// Pending says whether an answer served is still being completed.
func (n *StaleNote) Pending() bool {
	n.mu.Lock()
	defer n.mu.Unlock()
	return n.pending
}
