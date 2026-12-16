package httpapi

import (
	"bufio"
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

func TestLiveIntervalTakesOnlyThePagesChoices(t *testing.T) {
	for raw, want := range map[string]time.Duration{"": 5 * time.Second, "5000": 5 * time.Second, "15000": 15 * time.Second, "60000": time.Minute} {
		if got, ok := liveInterval(raw); !ok || got != want {
			t.Errorf("liveInterval(%q) = %v, %v; want %v", raw, got, ok, want)
		}
	}
	for _, raw := range []string{"1", "4999", "abc", "-5000", "120000"} {
		if _, ok := liveInterval(raw); ok {
			t.Errorf("liveInterval(%q) was accepted", raw)
		}
	}
}

func TestNextLiveBeatFollowsTheCacheWindows(t *testing.T) {
	base := time.Unix(1_800_000_000, 0) // a multiple of 5 s and of a minute
	cases := []struct {
		now   time.Duration
		every time.Duration
		want  time.Duration
	}{
		// On a boundary: that window's beat, liveLag later.
		{0, 5 * time.Second, liveLag},
		{time.Second, 5 * time.Second, 5*time.Second + liveLag},
		// Just before a window's beat: that beat, not the next one.
		{5 * time.Second, 5 * time.Second, 5*time.Second + liveLag},
		// At the beat itself (a timer that fired): the next window's.
		{5*time.Second + liveLag, 5 * time.Second, 10*time.Second + liveLag},
		{7 * time.Second, time.Minute, time.Minute + liveLag},
	}
	for _, c := range cases {
		got := nextLiveBeat(base.Add(c.now), c.every).Sub(base)
		if got != c.want {
			t.Errorf("nextLiveBeat(+%v, %v) = +%v; want +%v", c.now, c.every, got, c.want)
		}
	}
}

func TestLiveStreamSaysHelloAndBeats(t *testing.T) {
	// A short beat for the test only.
	saved := liveEvery
	liveEvery = append([]time.Duration{}, append(saved, 200*time.Millisecond)...)
	defer func() { liveEvery = saved }()

	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	server := httptest.NewServer(h)
	defer server.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	request, _ := http.NewRequestWithContext(ctx, http.MethodGet, server.URL+consoleObservabilityPath+"/live?every=200", nil)
	response, err := http.DefaultClient.Do(request)
	if err != nil {
		t.Fatal(err)
	}
	defer response.Body.Close()
	if response.StatusCode != http.StatusOK {
		t.Fatalf("status %d", response.StatusCode)
	}
	if got := response.Header.Get("Content-Type"); got != "text/event-stream" {
		t.Fatalf("content type %q", got)
	}
	if got := response.Header.Get("Cache-Control"); got != "no-store" {
		t.Fatalf("cache control %q", got)
	}
	lines := bufio.NewScanner(response.Body)
	events := []string{}
	for lines.Scan() && len(events) < 3 {
		if name, ok := strings.CutPrefix(lines.Text(), "event: "); ok {
			events = append(events, name)
		}
	}
	if strings.Join(events, ",") != "hello,beat,beat" {
		t.Fatalf("events %v", events)
	}
	if liveStreams.Load() != 1 {
		t.Fatalf("open streams %d while one is open", liveStreams.Load())
	}
	cancel()
	deadline := time.Now().Add(2 * time.Second)
	for liveStreams.Load() != 0 && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if liveStreams.Load() != 0 {
		t.Fatalf("a closed stream is still counted")
	}
}

func TestLiveStreamRefusesAnUnknownBeatAndOtherMethods(t *testing.T) {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "admin"})
	if response, _ := obsGet(t, h, consoleObservabilityPath+"/live?every=1234"); response.Code != http.StatusBadRequest {
		t.Fatalf("every=1234: status %d", response.Code)
	}
	response := httptest.NewRecorder()
	h.ServeHTTP(response, httptest.NewRequest(http.MethodPost, consoleObservabilityPath+"/live", nil))
	if response.Code != http.StatusMethodNotAllowed {
		t.Fatalf("POST: status %d", response.Code)
	}
}

func TestLiveStreamNeedsTheObservabilityPermission(t *testing.T) {
	h := observabilityHandler(discovered(), &fakeObservabilityGrants{}, obsSession{role: "staff", permission: false})
	if response, _ := obsGet(t, h, consoleObservabilityPath+"/live"); response.Code != http.StatusForbidden {
		t.Fatalf("status %d", response.Code)
	}
}
