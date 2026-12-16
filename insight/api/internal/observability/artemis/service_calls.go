package artemis

import (
	"context"
	"sort"
	"time"
)

// Phase 16.3: which of a service's endpoints call each dependency, from the
// busiest endpoints' joined requests (endpoint_breakdown.go). Breakdowns not
// yet joined are joined in the background; Pending says how many.

// serviceCallEndpoints is how many of the busiest endpoints are read.
const serviceCallEndpoints = 5

// ServiceCallEndpoint is one endpoint's use of a dependency.
type ServiceCallEndpoint struct {
	Endpoint string `json:"endpoint"`
	// Operation is what the call was named: a callee's endpoint, a statement.
	Operation string `json:"operation"`
	// Requests made the call, out of Joined joined requests of the endpoint.
	Requests         int     `json:"requests"`
	Joined           int     `json:"joined"`
	CallsPerRequest  float64 `json:"calls_per_request"`
	MedianMs         float64 `json:"median_ms"`
	TimePerRequestMs float64 `json:"time_per_request_ms"`
	SharePct         float64 `json:"share_pct"`
	Example          string  `json:"example"`
}

// ServiceCall is one dependency and the endpoints that call it.
type ServiceCall struct {
	Kind   string `json:"kind"`
	System string `json:"system"`
	// PeerID and Peer name the dependency as the service graph does.
	PeerID    string                `json:"peer_id"`
	Peer      string                `json:"peer"`
	Endpoints []ServiceCallEndpoint `json:"endpoints"`
}

// ServiceCalls is a service's dependencies by calling endpoint.
type ServiceCalls struct {
	Workspace   Workspace `json:"workspace"`
	Service     string    `json:"service"`
	GeneratedAt time.Time `json:"generated_at"`
	// Endpoints were read (joined or not); Pending are still being joined.
	Endpoints int `json:"endpoints"`
	Pending   int `json:"pending"`
	// Unjoined endpoints had requests but none joined to a call.
	Unjoined []string      `json:"unjoined"`
	Calls    []ServiceCall `json:"calls"`
}

// ServiceCallsOf groups the busiest endpoints' joined calls by dependency.
func (s *Service) ServiceCallsOf(ctx context.Context, w Workspace, service string, r Range) (*ServiceCalls, error) {
	if !ValidLabel(service) {
		return nil, ErrUnknownService
	}
	detail, err := s.ServiceDetailFor(ctx, w, service, r, ServiceFilter{})
	if err != nil {
		return nil, err
	}
	ready, pending := s.busiestBreakdowns(w, service, detail.Endpoints, serviceCallEndpoints, r)
	return buildServiceCalls(w, service, s.now().UTC(), ready, pending), nil
}

// buildServiceCalls groups joined breakdowns' calls by dependency.
func buildServiceCalls(w Workspace, service string, at time.Time, ready []*RequestBreakdown, pending int) *ServiceCalls {
	out := &ServiceCalls{Workspace: w, Service: service, GeneratedAt: at, Endpoints: len(ready) + pending,
		Pending: pending, Unjoined: []string{}, Calls: []ServiceCall{}}
	type depKey struct{ kind, system, peerID, peer string }
	byDep := map[depKey]*ServiceCall{}
	order := []depKey{}
	for _, b := range ready {
		if b.Joined == 0 {
			out.Unjoined = append(out.Unjoined, b.Endpoint)
			continue
		}
		for _, c := range b.Calls {
			k := depKey{c.Kind, c.System, c.PeerID, c.Peer}
			if c.Kind == "service" {
				k.system = c.PeerID // "<svc> (same pod)" and "<svc>" are one dependency
			}
			d := byDep[k]
			if d == nil {
				d = &ServiceCall{Kind: c.Kind, System: c.System, PeerID: c.PeerID, Peer: c.Peer, Endpoints: []ServiceCallEndpoint{}}
				byDep[k] = d
				order = append(order, k)
			}
			d.Endpoints = append(d.Endpoints, ServiceCallEndpoint{Endpoint: b.Endpoint, Operation: c.Name, Requests: c.Requests, Joined: b.Joined,
				CallsPerRequest: c.CallsPerRequest, MedianMs: c.MedianMs, TimePerRequestMs: c.TimePerRequestMs, SharePct: c.SharePct, Example: c.Example})
		}
	}
	for _, k := range order {
		d := byDep[k]
		sort.SliceStable(d.Endpoints, func(i, j int) bool { return d.Endpoints[i].TimePerRequestMs > d.Endpoints[j].TimePerRequestMs })
		out.Calls = append(out.Calls, *d)
	}
	weight := func(c ServiceCall) float64 {
		var sum float64
		for _, e := range c.Endpoints {
			sum += e.TimePerRequestMs
		}
		return sum
	}
	sort.SliceStable(out.Calls, func(i, j int) bool { return weight(out.Calls[i]) > weight(out.Calls[j]) })
	sort.Strings(out.Unjoined)
	return out
}
