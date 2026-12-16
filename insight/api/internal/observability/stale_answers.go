package observability

import (
	"net/http"
	"strconv"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// StaleAgeHeader says, in seconds, how old the oldest part of an answer is
// when an older answer was served while a newer one is read (artemis
// NoteStale): the page shows the data's age and asks again within seconds.
const StaleAgeHeader = "X-Observability-Stale-Age"

// PendingHeader says the answer is a part of one still being read (artemis
// NotePending): the page shows what is there and asks again within a second.
const PendingHeader = "X-Observability-Pending"

// markStaleAnswers gives each request a stale note and answers with
// StaleAgeHeader when the note has one, and PendingHeader when an answer
// served is still being completed.
func markStaleAnswers(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		ctx, note := artemis.WithStaleNote(r.Context())
		next.ServeHTTP(&staleWriter{ResponseWriter: w, note: note}, r.WithContext(ctx))
	})
}

type staleWriter struct {
	http.ResponseWriter
	note  *artemis.StaleNote
	wrote bool
}

// mark sets the header before the first byte: the answer's reads are done
// by then.
func (w *staleWriter) mark() {
	if w.wrote {
		return
	}
	w.wrote = true
	if oldest := w.note.Oldest(); !oldest.IsZero() {
		w.Header().Set(StaleAgeHeader, strconv.Itoa(max(1, int(time.Since(oldest).Seconds()))))
	}
	if w.note.Pending() {
		w.Header().Set(PendingHeader, "1")
	}
}

func (w *staleWriter) WriteHeader(code int) {
	w.mark()
	w.ResponseWriter.WriteHeader(code)
}

func (w *staleWriter) Write(b []byte) (int, error) {
	w.mark()
	return w.ResponseWriter.Write(b)
}

func (w *staleWriter) Unwrap() http.ResponseWriter { return w.ResponseWriter }

func (w *staleWriter) Flush() {
	w.mark()
	if flusher, ok := w.ResponseWriter.(http.Flusher); ok {
		flusher.Flush()
	}
}
