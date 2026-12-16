package observability

import (
	"bytes"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

func TestSlowObservabilityRequestsAreLogged(t *testing.T) {
	var out bytes.Buffer
	previous := slog.Default()
	slog.SetDefault(slog.New(slog.NewJSONHandler(&out, nil)))
	defer slog.SetDefault(previous)
	slow := http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		time.Sleep(5 * time.Millisecond)
		w.WriteHeader(http.StatusBadGateway)
	})
	logSlowerThan(slow, time.Millisecond).ServeHTTP(httptest.NewRecorder(), httptest.NewRequest(http.MethodGet, "/api/v1/observability/logs?cluster=c&project=p&range=1h&search=pod:secret-pod&before=1", nil))
	line := out.String()
	for _, want := range []string{`"msg":"observability: slow request"`, `"path":"/api/v1/observability/logs"`, `"range":"1h"`, `"params":"before,search"`, `"canceled":false`, `"status":502`} {
		if !strings.Contains(line, want) {
			t.Fatalf("log %q lacks %s", line, want)
		}
	}
	if strings.Contains(line, "secret-pod") {
		t.Fatalf("a search's text was logged: %s", line)
	}
	out.Reset()
	logSlowerThan(slow, time.Hour).ServeHTTP(httptest.NewRecorder(), httptest.NewRequest(http.MethodGet, "/api/v1/observability/logs", nil))
	if out.Len() != 0 {
		t.Fatalf("a request within the limit was logged: %s", out.String())
	}
}

func TestTheSlowRequestLogLetsAHandlerFlush(t *testing.T) {
	rec := httptest.NewRecorder()
	logSlowerThan(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte("part"))
		if err := http.NewResponseController(w).Flush(); err != nil {
			t.Fatalf("flush through the log wrapper: %v", err)
		}
	}), time.Hour).ServeHTTP(rec, httptest.NewRequest(http.MethodGet, "/api/v1/observability/live", nil))
	if !rec.Flushed {
		t.Fatal("the flush did not reach the response")
	}
}
