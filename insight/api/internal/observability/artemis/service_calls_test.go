package artemis

import (
	"testing"
	"time"
)

func TestServiceCallsGroupEndpointsByDependency(t *testing.T) {
	a := &RequestBreakdown{Endpoint: "GET /a", Joined: 4, Calls: []BreakdownCall{
		{Name: "GET /stock", Kind: "service", System: "inventory", PeerID: "inventory", Peer: "inventory", Requests: 4, CallsPerRequest: 1, TimePerRequestMs: 30},
		{Name: "SELECT items", Kind: "database", System: "postgresql", PeerID: "ep-1", Peer: "PostgreSQL", Requests: 4, CallsPerRequest: 6, TimePerRequestMs: 240},
	}}
	b := &RequestBreakdown{Endpoint: "POST /b", Joined: 2, Calls: []BreakdownCall{
		{Name: "GET /stock", Kind: "service", System: "inventory (same pod)", PeerID: "inventory", Peer: "inventory", Requests: 1, CallsPerRequest: 0.5, TimePerRequestMs: 90},
	}}
	none := &RequestBreakdown{Endpoint: "GET /c", Joined: 0}
	got := buildServiceCalls(demo, "orders", time.Unix(0, 0), []*RequestBreakdown{a, b, none}, 2)
	if got.Endpoints != 5 || got.Pending != 2 || len(got.Unjoined) != 1 || got.Unjoined[0] != "GET /c" {
		t.Fatalf("counts = %+v", got)
	}
	if len(got.Calls) != 2 {
		t.Fatalf("calls = %+v", got.Calls)
	}
	if got.Calls[0].Kind != "database" || got.Calls[0].Peer != "PostgreSQL" || got.Calls[0].Endpoints[0].CallsPerRequest != 6 {
		t.Errorf("heaviest dependency = %+v", got.Calls[0])
	}
	inv := got.Calls[1]
	if inv.PeerID != "inventory" || len(inv.Endpoints) != 2 || inv.Endpoints[0].Endpoint != "POST /b" || inv.Endpoints[1].Joined != 4 {
		t.Errorf("inventory = %+v", inv)
	}
}
