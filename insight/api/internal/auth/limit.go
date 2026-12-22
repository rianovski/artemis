package auth

import (
	"log/slog"
	"net"
	"net/http"
	"net/netip"
	"strings"
	"sync"
	"time"
)

const (
	// Wrong passwords in 15 minutes: for one person from one address, and
	// from one address over all usernames (trying one password on many).
	maxLoginFails   = 5
	maxAddressFails = 50
	loginWindow     = 15 * time.Minute

	// maxLimiterKeys bounds the memory made-up usernames can take.
	maxLimiterKeys = 20_000
	// maxHashing password checks run at once; each costs a tenth of a second
	// of a core on purpose, so a flood must not take them all.
	maxHashing = 4
)

// limiter counts attempts per key in a window. An attempt counts from its
// start, so many at once cannot slip past the limit together; one that turned
// out right is taken back.
type limiter struct {
	mu       sync.Mutex
	max      int
	window   time.Duration
	attempts map[string][]time.Time
}

func newLimiter(max int, window time.Duration) *limiter {
	return &limiter{max: max, window: window, attempts: map[string][]time.Time{}}
}

// begin counts an attempt, or reports that the key has used its attempts.
func (l *limiter) begin(key string, now time.Time) bool {
	l.mu.Lock()
	defer l.mu.Unlock()
	if len(l.attempts) >= maxLimiterKeys {
		l.prune(now)
	}
	kept := l.live(key, now)
	if len(kept) >= l.max {
		l.attempts[key] = kept
		return false
	}
	l.attempts[key] = append(kept, now)
	return true
}

func (l *limiter) live(key string, now time.Time) []time.Time {
	kept := l.attempts[key][:0]
	for _, t := range l.attempts[key] {
		if now.Sub(t) < l.window {
			kept = append(kept, t)
		}
	}
	return kept
}

// prune drops keys whose attempts are over, and when all are recent, some of
// those that are not blocked.
func (l *limiter) prune(now time.Time) {
	for key := range l.attempts {
		if kept := l.live(key, now); len(kept) == 0 {
			delete(l.attempts, key)
		} else {
			l.attempts[key] = kept
		}
	}
	for key, kept := range l.attempts {
		if len(l.attempts) < maxLimiterKeys*3/4 {
			return
		}
		if len(kept) < l.max {
			delete(l.attempts, key)
		}
	}
}

// undo takes back the key's latest attempt.
func (l *limiter) undo(key string) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if n := len(l.attempts[key]); n > 1 {
		l.attempts[key] = l.attempts[key][:n-1]
	} else {
		delete(l.attempts, key)
	}
}

func (l *limiter) reset(key string) {
	l.mu.Lock()
	defer l.mu.Unlock()
	delete(l.attempts, key)
}

// proxiesFrom reads ARTEMIS_TRUSTED_PROXIES: addresses and CIDR ranges,
// separated by commas or spaces.
func proxiesFrom(text string) []netip.Prefix {
	var out []netip.Prefix
	for _, item := range strings.Fields(strings.ReplaceAll(text, ",", " ")) {
		if p, err := netip.ParsePrefix(item); err == nil {
			out = append(out, p.Masked())
		} else if a, err := netip.ParseAddr(item); err == nil {
			out = append(out, netip.PrefixFrom(a.Unmap(), a.Unmap().BitLen()))
		} else {
			slog.Warn("auth: ARTEMIS_TRUSTED_PROXIES entry is not an address or range", slog.String("entry", item))
		}
	}
	return out
}

// clientAddress is who made the request. known is false when it may be a
// proxy many people share: a private address nobody listed as a proxy. A
// limit for everyone behind it would let one person lock the others out.
func (s *Service) clientAddress(r *http.Request) (address string, known bool) {
	host, _, err := net.SplitHostPort(r.RemoteAddr)
	if err != nil {
		host = r.RemoteAddr
	}
	peer, err := netip.ParseAddr(host)
	if err != nil {
		return host, false
	}
	peer = peer.Unmap()
	if !s.trustedProxy(peer) {
		return peer.String(), !peer.IsPrivate() && !peer.IsLoopback() && !peer.IsLinkLocalUnicast()
	}
	// Each proxy adds the address it saw at the end; the last one that is not
	// a proxy of ours is the client. What is before it, the client wrote.
	hops := strings.Split(strings.Join(r.Header.Values("X-Forwarded-For"), ","), ",")
	for i := len(hops) - 1; i >= 0; i-- {
		hop, err := netip.ParseAddr(strings.TrimSpace(hops[i]))
		if err != nil {
			break
		}
		if hop = hop.Unmap(); !s.trustedProxy(hop) {
			return hop.String(), true
		}
	}
	return peer.String(), false
}

func (s *Service) trustedProxy(a netip.Addr) bool {
	for _, p := range s.cfg.TrustedProxies {
		if p.Contains(a) {
			return true
		}
	}
	return false
}
