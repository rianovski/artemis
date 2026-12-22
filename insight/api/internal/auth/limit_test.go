package auth

import (
	"fmt"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

func TestLimiterStaysBoundedAndKeepsBlocks(t *testing.T) {
	l, now := newLimiter(2, time.Minute), time.Now()
	for i, want := range []bool{true, true, false} {
		if l.begin("target", now) != want {
			t.Fatalf("attempt %d", i)
		}
	}
	for i := range 3 * maxLimiterKeys {
		l.begin(fmt.Sprint("made-up-", i), now)
	}
	if len(l.attempts) > maxLimiterKeys {
		t.Fatalf("%d keys kept", len(l.attempts))
	}
	if l.begin("target", now) {
		t.Fatal("made-up names unblocked a blocked one")
	}
	if !l.begin("target", now.Add(time.Minute)) {
		t.Fatal("the window never ends")
	}
}

func TestClientAddressBelievesOnlyListedProxies(t *testing.T) {
	for _, c := range []struct {
		proxies, peer, forwarded, want string
		known                          bool
	}{
		{"", "203.0.113.9:1", "198.51.100.1", "203.0.113.9", true},
		{"", "10.0.0.5:1", "198.51.100.1", "10.0.0.5", false}, // perhaps a proxy: no shared limit
		{"10.0.0.0/8", "10.0.0.5:1", "198.51.100.1", "198.51.100.1", true},
		{"10.0.0.0/8", "10.0.0.5:1", "1.1.1.1, 198.51.100.1, 10.2.2.2", "198.51.100.1", true}, // the first is the client's word
		{"10.0.0.5", "10.0.0.5:1", "", "10.0.0.5", false},
		{"10.0.0.0/8", "[::ffff:10.0.0.5]:1", "2001:db8::1", "2001:db8::1", true},
	} {
		s := &Service{cfg: Config{TrustedProxies: proxiesFrom(c.proxies)}}
		r := httptest.NewRequest("POST", "/", nil)
		r.RemoteAddr = c.peer
		r.Header.Set("X-Forwarded-For", c.forwarded)
		if got, known := s.clientAddress(r); got != c.want || known != c.known {
			t.Errorf("%+v: got %s %v", c, got, known)
		}
	}
}

func TestOneAddressCannotTryManyPeople(t *testing.T) {
	svc, h, _ := testServer(t)
	svc.addresses = newLimiter(3, loginWindow)
	try := func(from, user, password string) int {
		req := httptest.NewRequest("POST", "/api/auth/login", strings.NewReader(fmt.Sprintf(`{"username":%q,"password":%q}`, user, password)))
		req.RemoteAddr = from
		rec := httptest.NewRecorder()
		h.ServeHTTP(rec, req)
		return rec.Code
	}
	for i := range 3 {
		if code := try("203.0.113.9:1", fmt.Sprint("user", i), "Spring-2026!"); code != 401 {
			t.Fatalf("attempt %d = %d", i, code)
		}
	}
	if code := try("203.0.113.9:1", "root", "correct-horse-1"); code != 429 {
		t.Fatalf("fourth person = %d", code)
	}
	if code := try("203.0.113.10:1", "root", "correct-horse-1"); code != 200 {
		t.Fatalf("someone else = %d", code)
	}
}

func TestChangingThePasswordEndsOtherSessions(t *testing.T) {
	_, h, _ := testServer(t)
	mine, other := &client{t: t, h: h}, &client{t: t, h: h}
	for _, c := range []*client{mine, other} {
		if code, _ := c.do("POST", "/api/auth/login", `{"username":"root","password":"correct-horse-1"}`, true); code != 200 {
			t.Fatalf("login = %d", code)
		}
	}
	if code, out := mine.do("POST", "/api/auth/password", `{"current":"correct-horse-1","new":"correct-horse-2"}`, true); code != 200 {
		t.Fatalf("change = %d %v", code, out)
	}
	if code, _ := mine.do("GET", "/api/auth/me", "", false); code != 200 {
		t.Fatalf("my session ended: %d", code)
	}
	if code, _ := other.do("GET", "/api/auth/me", "", false); code != 401 {
		t.Fatalf("the other session goes on: %d", code)
	}
	for i := range maxLoginFails {
		if code, _ := mine.do("POST", "/api/auth/password", `{"current":"a-wrong-guess","new":"correct-horse-3"}`, true); code != 400 {
			t.Fatalf("guess %d = %d", i, code)
		}
	}
	if code, _ := mine.do("POST", "/api/auth/password", `{"current":"correct-horse-2","new":"correct-horse-3"}`, true); code != 429 {
		t.Fatalf("a sixth guess = %d", code)
	}
}
