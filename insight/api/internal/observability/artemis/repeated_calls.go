package artemis

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"sort"
	"time"
)

// Phase 16.2: calls a request repeats, as a finding on the service page.
//
// Joining requests takes seconds (endpoint_breakdown.go), longer than the
// service page may wait. The finding is read from breakdowns already joined
// for the service's busiest endpoints; those that are not are joined in the
// background, so a repeated call shows on the page's next read.

const (
	// repeatedEndpoints is how many of a service's busiest endpoints are
	// checked for repeated calls.
	repeatedEndpoints  = 3
	repeatedWarmBudget = 40 * time.Second
)

// repeatedCallFindings turns the repeated calls of the busiest endpoints'
// joined requests into findings, and starts joining the endpoints that have
// no breakdown yet.
func (s *Service) repeatedCallFindings(w Workspace, service string, endpoints []EndpointRow, r Range) []Finding {
	ready, _ := s.busiestBreakdowns(w, service, endpoints, repeatedEndpoints, r)
	out := []Finding{}
	for _, b := range ready {
		for _, rep := range b.Repeated {
			out = append(out, repeatedFinding(b, b.Endpoint, rep))
		}
	}
	return out
}

// busiestBreakdowns returns the joined breakdowns of a service's n busiest
// endpoints that are cached, busiest first, and how many are still being
// joined in the background. Long polls and probes are left out.
func (s *Service) busiestBreakdowns(w Workspace, service string, endpoints []EndpointRow, n int, r Range) ([]*RequestBreakdown, int) {
	if s.lt == nil {
		return nil, 0
	}
	busiest := make([]EndpointRow, 0, len(endpoints))
	for _, e := range endpoints {
		if e.LongPoll || e.Probe || e.RPS == nil || *e.RPS <= 0 || !ValidEndpoint(e.Name) {
			continue
		}
		busiest = append(busiest, e)
	}
	sort.SliceStable(busiest, func(i, j int) bool { return *busiest[i].RPS > *busiest[j].RPS })
	if len(busiest) > n {
		busiest = busiest[:n]
	}
	end := s.endOf(r)
	ready := []*RequestBreakdown{}
	pending := 0
	for _, e := range busiest {
		key := breakdownKey(w, service, e.Name, end)
		if b := s.cachedBreakdown(key); b != nil {
			ready = append(ready, b)
			continue
		}
		pending++
		s.warmBreakdown(key, w, service, e.Name, r)
	}
	return ready, pending
}

// warmBreakdown joins one endpoint's requests in the background, once at a time.
func (s *Service) warmBreakdown(key string, w Workspace, service, endpoint string, r Range) {
	s.mu.Lock()
	if s.breakdownWarming == nil {
		s.breakdownWarming = map[string]bool{}
	}
	if s.breakdownWarming[key] {
		s.mu.Unlock()
		return
	}
	s.breakdownWarming[key] = true
	s.mu.Unlock()
	go func() {
		defer func() {
			s.mu.Lock()
			delete(s.breakdownWarming, key)
			s.mu.Unlock()
		}()
		ctx, cancel := context.WithTimeout(context.Background(), repeatedWarmBudget)
		defer cancel()
		_, _ = s.EndpointBreakdownOf(ctx, w, service, endpoint, r)
	}()
}

func repeatedFinding(b *RequestBreakdown, endpoint string, rep RepeatedCall) Finding {
	sum := sha256.Sum256([]byte(endpoint + "\x00" + rep.Kind + "\x00" + rep.System + "\x00" + rep.Name))
	f := Finding{
		ID:       "repeated-" + hex.EncodeToString(sum[:6]),
		Severity: "info",
		Kind:     "repeated_call",
		Target:   FindingTarget{Type: "endpoint", Name: endpoint},
		Trace:    &FindingTarget{Type: "trace", ID: rep.Example},
		Evidence: fmt.Sprintf("%d of %d joined requests in the last hour made it %d times or more; the worst %d times, %.0f ms in total.",
			rep.Requests, b.Joined, RepeatedCallMin, rep.MaxCalls, rep.MaxTotalMs),
	}
	target := rep.Name
	if rep.System != "" {
		target += " on " + rep.System
	}
	if rep.Kind == "database" {
		f.Kind = "n_plus_one"
		f.Title = fmt.Sprintf("N+1 queries in %s", endpoint)
		f.Detail = fmt.Sprintf("One request runs %s once per item (%s). Load the rows in one query instead.", rep.Name, rep.System)
	} else {
		f.Title = fmt.Sprintf("Repeated calls in %s", endpoint)
		f.Detail = fmt.Sprintf("One request calls %s once per item. Batch the calls or keep the answer for the request.", target)
	}
	// Worth a warning when it costs time: 100 ms in the worst request, or most
	// joined requests do it.
	if rep.MaxTotalMs >= 100 || (b.Joined > 0 && 2*rep.Requests >= b.Joined) {
		f.Severity = "warning"
	}
	// On the other findings' scale: a second of repeated calls ranks with a
	// tenfold slowdown.
	f.score = rep.MaxTotalMs / 100
	return f
}
