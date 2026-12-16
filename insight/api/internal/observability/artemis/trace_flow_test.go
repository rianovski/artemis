package artemis

import "testing"

func TestPeerOf(t *testing.T) {
	cases := []struct {
		kind string
		a    map[string]string
		k, n string
	}{
		{"client", map[string]string{"db.system": "postgresql", "db.name": "orders"}, "db", "orders"},
		{"client", map[string]string{"db.system": "redis", "net.peer.name": "10.0.0.1"}, "db", "redis"},
		{"producer", map[string]string{"messaging.system": "kafka", "messaging.destination.name": "events"}, "queue", "events"},
		{"client", map[string]string{"peer.service": "billing"}, "service", "billing"},
		{"client", map[string]string{"http.url": "https://api.example.com/x"}, "http", "External HTTP"},
		{"client", map[string]string{"http.url": "http://10.1.2.3/x"}, "http", "External HTTP"},
		{"server", map[string]string{"http.url": "https://api.example.com/x"}, "", ""},
	}
	for _, c := range cases {
		if k, n := peerOf(c.kind, c.a); k != c.k || n != c.n {
			t.Errorf("peerOf(%v) = %s %s, want %s %s", c.a, k, n, c.k, c.n)
		}
	}
}

func TestFlowTotalsAdd(t *testing.T) {
	spans := []SpanRow{
		{ID: "a", Service: "web", Name: "GET /", Kind: "server", StartMs: 0, DurationMs: 100},
		{ID: "b", ParentID: "a", Service: "web", Name: "call", Kind: "client", StartMs: 10, DurationMs: 80, Attributes: map[string]string{"peer.service": "api"}},
		{ID: "c", ParentID: "b", Service: "api", Name: "POST /", Kind: "server", StartMs: 20, DurationMs: 60, Error: true},
		{ID: "d", ParentID: "c", Service: "api", Name: "SELECT", Kind: "client", StartMs: 30, DurationMs: 20, Attributes: map[string]string{"db.system": "postgresql", "db.name": "orders"}},
	}
	selfTimes(spans)
	totals := newFlowTotals()
	cost := totals.add("t1", spans)
	totals.add("t2", spans)
	out := &TraceFlow{}
	totals.fill(out)
	if cost.Spans != 4 || cost.Errors != 1 {
		t.Fatalf("cost = %+v", cost)
	}
	if cost.Services[0].Service != "api" || cost.Services[0].SelfMs != 60 || cost.Services[1].SelfMs != 40 {
		t.Fatalf("own time: %+v", cost.Services)
	}
	edges := map[string]FlowEdge{}
	for _, e := range out.Edges {
		edges[e.From+">"+e.To] = e
	}
	if len(edges) != 2 {
		t.Fatalf("a client span with a callee adds no inferred peer: %+v", out.Edges)
	}
	if e := edges["web>api"]; e.Calls != 2 || e.Traces != 2 || e.Errors != 2 {
		t.Fatalf("web>api = %+v", e)
	}
	if e := edges["api>db:orders"]; e.Calls != 2 || e.AvgMs != 20 {
		t.Fatalf("api>db = %+v", e)
	}
	for _, n := range out.Nodes {
		if n.ID == "db:orders" && (!n.Inferred || n.Kind != "db" || n.Name != "orders") {
			t.Fatalf("db node = %+v", n)
		}
	}
}
