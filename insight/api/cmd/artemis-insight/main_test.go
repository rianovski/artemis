package main

import (
	"bufio"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

func TestHeadersOnEveryAnswer(t *testing.T) {
	for _, https := range []bool{true, false} {
		w := httptest.NewRecorder()
		headers(https, http.NotFoundHandler()).ServeHTTP(w, httptest.NewRequest("GET", "/", nil))
		if csp := w.Header().Get("Content-Security-Policy"); !strings.Contains(csp, "script-src 'self';") || !strings.Contains(csp, "frame-ancestors 'none'") {
			t.Errorf("policy %q", csp)
		}
		if got := w.Header().Get("Strict-Transport-Security") != ""; got != https {
			t.Errorf("https %v: HSTS sent: %v", https, got)
		}
	}
}

// The deadline that ends stalled uploads must not end a handler that works
// for longer after it has read the body.
func TestSteadyBodies(t *testing.T) {
	old := bodyPause
	bodyPause = 200 * time.Millisecond
	defer func() { bodyPause = old }()
	srv := httptest.NewServer(steadyBodies(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		b, err := io.ReadAll(r.Body)
		if err != nil {
			http.Error(w, "stalled", http.StatusRequestTimeout)
			return
		}
		select {
		case <-r.Context().Done():
			t.Error("the request was cancelled while its handler worked")
		case <-time.After(3 * bodyPause):
		}
		fmt.Fprint(w, len(b))
	})))
	defer srv.Close()

	send := func(chunks int, pause time.Duration, length int) string {
		conn, err := net.Dial("tcp", srv.Listener.Addr().String())
		if err != nil {
			t.Fatal(err)
		}
		defer conn.Close()
		fmt.Fprintf(conn, "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: %d\r\n\r\n", length)
		for range chunks {
			fmt.Fprint(conn, "x")
			time.Sleep(pause)
		}
		_ = conn.SetReadDeadline(time.Now().Add(5 * time.Second))
		res, err := http.ReadResponse(bufio.NewReader(conn), nil)
		if err != nil {
			t.Fatal(err)
		}
		b, _ := io.ReadAll(res.Body)
		return strings.TrimSpace(string(b))
	}
	if got := send(5, bodyPause/2, 5); got != "5" {
		t.Errorf("a slow upload that keeps moving: %q", got)
	}
	if got := send(1, 0, 5); got != "stalled" {
		t.Errorf("a stalled upload: %q", got)
	}
}
