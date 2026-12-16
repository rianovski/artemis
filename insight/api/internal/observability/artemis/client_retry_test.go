package artemis

import (
	"context"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

func retryTestClient(t *testing.T, handler http.HandlerFunc) *Client {
	t.Helper()
	old := retryDelay
	retryDelay = time.Millisecond
	t.Cleanup(func() { retryDelay = old })
	server := httptest.NewServer(handler)
	t.Cleanup(server.Close)
	return &Client{base: server.URL, http: server.Client()}
}

// A gateway failure on the way to the hub (the proxy restarting, the edge
// out of connections) costs one retry, not a failed page.
func TestDoRetriesAGatewayFailureOnceWithTheSameBody(t *testing.T) {
	var calls atomic.Int32
	var bodies []string
	client := retryTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		bodies = append(bodies, string(body))
		if calls.Add(1) == 1 {
			w.WriteHeader(http.StatusBadGateway)
			return
		}
		w.Write([]byte(`{"status":"success","data":{"resultType":"vector","result":[]}}`))
	})
	if _, err := client.postTo(context.Background(), client.base+"/api/v1/query", url.Values{"query": {"up"}}); err != nil {
		t.Fatalf("postTo after one 502: %v", err)
	}
	if calls.Load() != 2 || bodies[0] != bodies[1] || !strings.Contains(bodies[1], "query=up") {
		t.Fatalf("calls %d, bodies %q", calls.Load(), bodies)
	}
}

func TestDoRetriesOnlyOnce(t *testing.T) {
	var calls atomic.Int32
	client := retryTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		w.WriteHeader(http.StatusServiceUnavailable)
	})
	var into map[string]any
	if err := client.getJSON(context.Background(), client.base+"/api/search", &into); err == nil {
		t.Fatal("expected an error after two 503s")
	}
	if calls.Load() != 2 {
		t.Fatalf("calls = %d, want 2", calls.Load())
	}
}

// An answer from the store itself (a bad query, a 404) is not retried.
func TestDoDoesNotRetryAStoreAnswer(t *testing.T) {
	for _, status := range []int{http.StatusBadRequest, http.StatusNotFound, http.StatusInternalServerError} {
		var calls atomic.Int32
		client := retryTestClient(t, func(w http.ResponseWriter, r *http.Request) {
			calls.Add(1)
			w.WriteHeader(status)
		})
		var into map[string]any
		_ = client.getJSON(context.Background(), client.base+"/api/search", &into)
		if calls.Load() != 1 {
			t.Fatalf("status %d: calls = %d, want 1", status, calls.Load())
		}
	}
}

func TestDoDoesNotRetryACancelledRequest(t *testing.T) {
	var calls atomic.Int32
	ctx, cancel := context.WithCancel(context.Background())
	client := retryTestClient(t, func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		cancel()
		w.WriteHeader(http.StatusBadGateway)
	})
	var into map[string]any
	_ = client.getJSON(ctx, client.base+"/api/search", &into)
	if calls.Load() != 1 {
		t.Fatalf("calls = %d, want 1", calls.Load())
	}
}
