package observability

import (
	"net/http"
	"net/http/httptest"
	"strconv"
	"testing"
	"time"

	"artemis-insight/internal/observability/artemis"
)

func TestAnOlderAnswerIsSentWithItsAge(t *testing.T) {
	older := markStaleAnswers(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		artemis.NoteStale(r.Context(), time.Now().Add(-time.Hour), time.Now(), time.Minute)
		artemis.NoteStale(r.Context(), time.Now().Add(-3*time.Hour), time.Now(), time.Minute)
		_, _ = w.Write([]byte("{}"))
	}))
	rec := httptest.NewRecorder()
	older.ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/api/v1/observability/health", nil))
	age, err := strconv.Atoi(rec.Header().Get(StaleAgeHeader))
	if err != nil || age < 3*3600-5 || age > 3*3600+5 {
		t.Fatalf("%s = %q, want the oldest part's age, about 3 hours", StaleAgeHeader, rec.Header().Get(StaleAgeHeader))
	}
	fresh := httptest.NewRecorder()
	markStaleAnswers(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte("{}"))
	})).ServeHTTP(fresh, httptest.NewRequest(http.MethodGet, "/api/v1/observability/health", nil))
	if got := fresh.Header().Get(StaleAgeHeader); got != "" {
		t.Fatalf("a fresh answer was sent with an age: %q", got)
	}
}
