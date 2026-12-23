package artemis

import (
	"context"
	"sort"
	"sync"
	"time"
)

// ListPage says which part of the range a newest-first list covers, so the
// page can ask for the next, older part (Before) until the range's start.
type ListPage struct {
	// RangeStart is where the range begins: the list is complete once From reaches it.
	RangeStart time.Time `json:"range_start"`
	// From is the oldest item listed; the next page asks for items before it.
	From *time.Time `json:"from,omitempty"`
	// Older: the page was full, so older items may remain in the range.
	Older bool `json:"older"`
}

// pageBounds is the window one page reads: the range, ending at the cursor
// when one is given inside it. A cursor outside the range is ignored.
func pageBounds(start, end, before time.Time) (time.Time, time.Time) {
	if !before.IsZero() && before.After(start) && before.Before(end) {
		return start, before
	}
	return start, end
}

// tempoEnd: Tempo takes whole seconds, so a cursor is rounded up and the
// items at or after it are dropped by the caller.
func tempoEnd(end time.Time) time.Time {
	if t := end.Truncate(time.Second); t.Before(end) {
		return t.Add(time.Second)
	}
	return end
}

// newestTraces is the newest traces of a range that match q, newest first. The
// store answers a search with the first matches from the start of its window
// (TraceSample), so the newest 20 of a day were from a day ago. The range is
// searched in windows instead, the last minute and then each five times
// further back than the one before, all at once; the newest that fill the
// list are kept.
func (s *Service) newestTraces(ctx context.Context, q string, start, end time.Time, limit int) ([]TraceSummary, error) {
	windows := []spreadWindow{}
	for to, back := end, time.Minute; to.After(start); back *= 5 {
		from := end.Add(-back)
		if from.Before(start) {
			from = start
		}
		windows = append(windows, spreadWindow{from, to})
		to = from
	}
	found, errs := make([][]TraceSummary, len(windows)), make([]error, len(windows))
	var wait sync.WaitGroup
	for i, window := range windows {
		wait.Add(1)
		go func() {
			defer wait.Done()
			found[i], errs[i] = s.lt.TempoSearch(ctx, q, window.from, window.to, limit)
		}()
	}
	wait.Wait()
	out, seen := []TraceSummary{}, map[string]bool{}
	for i := range windows {
		if errs[i] != nil {
			return nil, errs[i]
		}
		sort.SliceStable(found[i], func(a, b int) bool { return found[i][a].Start.After(found[i][b].Start) })
		for _, trace := range found[i] {
			if !seen[trace.TraceID] {
				seen[trace.TraceID] = true
				out = append(out, trace)
			}
		}
		if len(out) >= limit {
			return out[:limit], nil
		}
	}
	return out, nil
}

func newListPage(start time.Time, oldest time.Time, full bool) ListPage {
	p := ListPage{RangeStart: start.UTC(), Older: full}
	if !oldest.IsZero() {
		t := oldest.UTC()
		p.From = &t
	}
	return p
}

// TraceSample says how a trace or span list was read. The hub's trace store
// (Artemis) answers a search with the first matches its scan meets, from the
// start of the window, and one search takes a second or more: asking the
// whole range for the newest 50 listed a few seconds of traces from minutes
// ago (2026-12-07). The range is read in slices at once instead, each giving
// up to spreadPerSlice, so the list spans it. A slice that comes back short
// holds every match.
type TraceSample struct {
	// Sampled: at least one slice held more matches than were listed.
	Sampled bool `json:"sampled"`
	// Round is how finely this page cut the range (0: spreadSlices parts).
	Round int `json:"round"`
	// Slices is how many parts this page read.
	Slices int `json:"slices"`
	// Finer: Round+1 reads more parts (a denser sample), until maxSpreadRound.
	Finer bool `json:"finer"`
	// Failed is how many parts could not be read: the list lacks their matches.
	Failed int `json:"failed,omitempty"`
}

// hasHoles: a list that lacks a part is read again soon (shared.go).
func (t TraceSample) hasHoles() bool { return t.Failed > 0 }

const (
	spreadSlices   = 20
	spreadPerSlice = 10
	spreadWorkers  = 10
	// maxSpreadRound bounds Load more: 20, 40, then 80 slices.
	maxSpreadRound = 2
)

// spreadWindow is one part of the range a list is read in.
type spreadWindow struct{ from, to time.Time }

// newestFirst is how much of the range's end is read on its own, before the
// rest of a slice longer than splitNewest: most readers look for what just
// happened, and a minute answers at once.
const (
	newestFirst = time.Minute
	splitNewest = 5 * time.Minute
)

// spreadWindows cuts [start, end) in about n parts, newest first. Their
// bounds are multiples of the part's length since the epoch, not distances
// from now: read again a minute later the past parts ask the store the same
// question, which it answers from its cache.
func spreadWindows(start, end time.Time, n int) []spreadWindow {
	step := max(end.Sub(start)/time.Duration(max(n, 1)), time.Second).Truncate(time.Second)
	secs := int64(step / time.Second)
	grid := time.Unix(end.Unix()/secs*secs, 0).UTC()
	out := []spreadWindow{}
	to := end
	if grid.Before(end) && grid.After(start) {
		if step > splitNewest && end.Sub(grid) > newestFirst {
			edge := end.Add(-newestFirst).Truncate(time.Second)
			out = append(out, spreadWindow{edge, end})
			to = edge
		}
		out = append(out, spreadWindow{grid, to})
		to = grid
	}
	for to.After(start) {
		from := to.Add(-step)
		if !from.After(start) {
			from = start
		}
		out = append(out, spreadWindow{from, to})
		to = from
	}
	return out
}

// spreadPage reads [start, end) in spreadSlices<<round slices, newest first,
// at most spreadWorkers at a time, so the list spans the whole range and not
// only its last minutes. Bounds are whole seconds, as Tempo's are. soFar,
// when given, gets the items of the slices read so far each time one lands.
// Slices that could not be read are counted in the sample; the page fails
// only when none could.
func spreadPage[T any](ctx context.Context, start, end time.Time, round int, read func(ctx context.Context, from, to time.Time, limit int) ([]T, error), at func(T) time.Time, soFar func([]T, TraceSample)) ([]T, TraceSample, error) {
	round = min(max(round, 0), maxSpreadRound)
	n := spreadSlices << round
	if secs := int(end.Sub(start) / time.Second); secs < n {
		n = max(secs, 1)
	}
	windows := spreadWindows(start, end, n)
	got := make([][]T, len(windows))
	var (
		mu       sync.Mutex
		wait     sync.WaitGroup
		done     int
		sample   = TraceSample{Round: round, Slices: len(windows)}
		firstErr error
	)
	collect := func() []T {
		items := []T{}
		for i := range got {
			items = append(items, got[i]...)
		}
		return items
	}
	slots := make(chan struct{}, spreadWorkers)
	for i, window := range windows {
		slots <- struct{}{}
		if ctx.Err() != nil || abandoned(ctx) {
			<-slots
			break
		}
		wait.Add(1)
		go func() {
			defer wait.Done()
			defer func() { <-slots }()
			list, err := read(ctx, window.from.Truncate(time.Second), tempoEnd(window.to), spreadPerSlice)
			mu.Lock()
			defer mu.Unlock()
			done++
			if err != nil {
				sample.Failed++
				if firstErr == nil {
					firstErr = err
				}
				return
			}
			sample.Sampled = sample.Sampled || len(list) >= spreadPerSlice
			for _, item := range list {
				// The store matches spans that overlap the window, so a trace
				// may start a moment before the slice: it is kept while it is
				// in the range (callers drop one listed twice).
				if t := at(item); !t.Before(start) && t.Before(end) {
					got[i] = append(got[i], item)
				}
			}
			if soFar != nil && done < len(windows) {
				if items := collect(); len(items) > 0 {
					soFar(items, sample)
				}
			}
		}()
	}
	wait.Wait()
	if done < len(windows) {
		if err := ctx.Err(); err != nil {
			return nil, sample, err
		}
		return nil, sample, errAbandoned
	}
	if sample.Failed == len(windows) {
		return nil, sample, firstErr
	}
	sample.Finer = sample.Sampled && round < maxSpreadRound && n == spreadSlices<<round
	return collect(), sample, nil
}
