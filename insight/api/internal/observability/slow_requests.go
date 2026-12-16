package observability

import (
	"log/slog"
	"net/http"
	"sort"
	"strings"
	"time"
)

// slowRequestAfter: the Observability pages aim to answer within 2 s
// (2026-12-10). A slower request is logged with its path and workspace, so a
// slow page shows in the API's log without anyone timing it in a browser.
const slowRequestAfter = 2 * time.Second

// logSlowRequests wraps next and logs each request slower than
// slowRequestAfter.
func logSlowRequests(next http.Handler) http.Handler { return logSlowerThan(next, slowRequestAfter) }

func logSlowerThan(next http.Handler, after time.Duration) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		start := time.Now()
		rec := &statusRecorder{ResponseWriter: w, status: http.StatusOK}
		next.ServeHTTP(rec, r)
		// A live stream stays open by design (httpapi/observability_live.go).
		if strings.HasSuffix(r.URL.Path, "/live") {
			return
		}
		if took := time.Since(start); took > after {
			query := r.URL.Query()
			// The other parameters by name only: a search's text stays out
			// of the log, which filter was slow does not.
			params := []string{}
			for name := range query {
				if name != "cluster" && name != "project" && name != "range" {
					params = append(params, name)
				}
			}
			sort.Strings(params)
			slog.Default().WarnContext(r.Context(), "observability: slow request",
				slog.String("path", r.URL.Path),
				slog.String("cluster", query.Get("cluster")),
				slog.String("project", query.Get("project")),
				slog.String("range", query.Get("range")),
				slog.String("params", strings.Join(params, ",")),
				// The page went away before the answer: its status is the
				// handler's, not what anyone saw.
				slog.Bool("canceled", r.Context().Err() != nil),
				slog.Int("status", rec.status),
				slog.Int64("ms", took.Milliseconds()))
		}
	})
}

// statusRecorder keeps the status a handler wrote.
type statusRecorder struct {
	http.ResponseWriter
	status int
	wrote  bool
}

func (r *statusRecorder) WriteHeader(code int) {
	if !r.wrote {
		r.status, r.wrote = code, true
	}
	r.ResponseWriter.WriteHeader(code)
}

func (r *statusRecorder) Write(b []byte) (int, error) {
	r.wrote = true
	return r.ResponseWriter.Write(b)
}

// Unwrap lets http.ResponseController reach the connection underneath.
func (r *statusRecorder) Unwrap() http.ResponseWriter { return r.ResponseWriter }

// Flush passes a flush on, for a handler that streams.
func (r *statusRecorder) Flush() {
	if f, ok := r.ResponseWriter.(http.Flusher); ok {
		f.Flush()
	}
}
