package httpapi

import (
	"fmt"
	"net/http"
	"strconv"
	"sync/atomic"
	"time"
)

// GET /api/v1/observability/live?every=5000 is a server-sent event stream
// that tells an open page when to re-read, instead of each page keeping its
// own timer.
//
// The pages' answers are cached in windows of 5 seconds aligned to the clock
// (artemis.Service.batchEnd). A page polling on its own timer lands anywhere
// in a window: two viewers of one workspace read twice as often as needed,
// and a beat that drifts can read the same window twice and show nothing new.
// A beat sent here comes just after a window turns over, for every viewer at
// once, so each beat reads a new window and viewers share its one answer.
//
// The stream carries no data, only beats: every tab keeps reading through
// its usual routes, with their access checks and caches.
//
//	retry: 5000
//	event: hello   data: {"every":5000,"at":<unix ms>}
//	event: beat    data: {"seq":1,"at":<unix ms>}
//	: ping         every livePing, so proxies keep an idle stream open
//
// A stream ends after liveMaxAge; the browser opens a new one, which checks
// the caller's session again.

// liveEvery is the beats a page may ask for, as the web's LIVE_CHOICES.
var liveEvery = []time.Duration{5 * time.Second, 10 * time.Second, 15 * time.Second, 30 * time.Second, time.Minute}

const (
	// liveLag: a beat comes this long after its window turns over, so a
	// clock a little behind the API's still reads the new window.
	liveLag = 300 * time.Millisecond
	// livePing keeps a stream open through proxies that close an idle one
	// (a 60 s beat is longer than many proxies wait).
	livePing = 20 * time.Second
	// liveMaxAge: a stream is closed after this long and the page opens a
	// new one, so a session that ended stops getting beats.
	liveMaxAge = 30 * time.Minute
	// liveMaxStreams bounds the open streams of one API: past it a page is
	// told to poll on its own timer instead.
	liveMaxStreams = 4096
)

var liveStreams atomic.Int64

// liveInterval reads ?every= in milliseconds; empty is the shortest beat.
func liveInterval(raw string) (time.Duration, bool) {
	if raw == "" {
		return liveEvery[0], true
	}
	ms, err := strconv.Atoi(raw)
	if err != nil {
		return 0, false
	}
	for _, every := range liveEvery {
		if every == time.Duration(ms)*time.Millisecond {
			return every, true
		}
	}
	return 0, false
}

// nextLiveBeat is the first beat after now: liveLag past the next boundary
// of every, counted from the Unix epoch, so every API replica and every
// viewer beats at the same moments.
func nextLiveBeat(now time.Time, every time.Duration) time.Time {
	return now.Add(-liveLag).Truncate(every).Add(every + liveLag)
}

func (h *ConsoleObservabilityHandler) live(w http.ResponseWriter, r *http.Request, _ observabilityCaller) {
	if r.Method != http.MethodGet {
		writeMethodNotAllowed(w, "GET, OPTIONS")
		return
	}
	every, ok := liveInterval(r.URL.Query().Get("every"))
	if !ok {
		writeJSONError(w, http.StatusBadRequest, "every must be one of 5000, 10000, 15000, 30000, 60000")
		return
	}
	if liveStreams.Add(1) > liveMaxStreams {
		liveStreams.Add(-1)
		w.Header().Set("Retry-After", "60")
		writeJSONError(w, http.StatusServiceUnavailable, "Too many live pages are open; this one refreshes on its own timer")
		return
	}
	defer liveStreams.Add(-1)

	control := http.NewResponseController(w)
	// The server's write timeout, where one is set, would cut the stream.
	_ = control.SetWriteDeadline(time.Time{})
	header := w.Header()
	header.Set("Content-Type", "text/event-stream")
	header.Set("Cache-Control", "no-store")
	// nginx and similar proxies hold a response until it ends unless told not to.
	header.Set("X-Accel-Buffering", "no")
	w.WriteHeader(http.StatusOK)
	send := func(format string, args ...any) bool {
		if _, err := fmt.Fprintf(w, format, args...); err != nil {
			return false
		}
		return control.Flush() == nil
	}
	now := time.Now()
	if !send("retry: %d\nevent: hello\ndata: {\"every\":%d,\"at\":%d}\n\n", every.Milliseconds(), every.Milliseconds(), now.UnixMilli()) {
		return
	}

	ctx := r.Context()
	end := time.NewTimer(liveMaxAge)
	defer end.Stop()
	ping := time.NewTicker(livePing)
	defer ping.Stop()
	beat := time.NewTimer(time.Until(nextLiveBeat(now, every)))
	defer beat.Stop()
	for seq := 1; ; {
		select {
		case <-ctx.Done():
			return
		case <-end.C:
			return
		case <-ping.C:
			if !send(": ping\n\n") {
				return
			}
		case at := <-beat.C:
			if !send("event: beat\ndata: {\"seq\":%d,\"at\":%d}\n\n", seq, at.UnixMilli()) {
				return
			}
			seq++
			beat.Reset(time.Until(nextLiveBeat(time.Now(), every)))
		}
	}
}
