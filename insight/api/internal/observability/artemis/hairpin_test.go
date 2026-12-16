package artemis

import (
	"context"
	"encoding/json"
	"strings"
	"testing"
	"time"
)

// hairpinLT answers the peer resolver's TraceQL reads by what they ask.
type hairpinLT struct {
	fakeLogsTraces
	servers, clients []Series
}

func (f *hairpinLT) TempoMetrics(_ context.Context, q string, _, _ time.Time, _ time.Duration) ([]Series, error) {
	switch {
	case strings.Contains(q, "artemis.http.host") && strings.Contains(q, "kind=server"):
		return f.servers, nil
	case strings.Contains(q, "artemis.http.host") && strings.Contains(q, "kind=client"):
		return f.clients, nil
	}
	return nil, nil
}

func hostSeries(labels map[string]string, v float64) Series {
	return Series{Labels: labels, Points: []Point{{T: 1, V: v}}}
}

func TestNormalHost(t *testing.T) {
	for in, want := range map[string]string{
		"Sit.Shop.Example.com:443": "sit.shop.example.com",
		"app.example.com.":         "app.example.com",
		"nil":                      "",
		"localhost":                "",
		"[::1]:80":                 "",
		"bad host.example.com":     "",
		"10.0.0.1":                 "10.0.0.1",
	} {
		if got := normalHost(in); got != want {
			t.Errorf("normalHost(%q) = %q, want %q", in, got, want)
		}
	}
	for addr, want := range map[string]string{"104.18.8.13": HairpinVia, "104.18.8.13:443": HairpinVia, "10.2.3.4": "", "172.16.0.9:8983": "", "solr-svc": ""} {
		if got := viaOf(addr); got != want {
			t.Errorf("viaOf(%q) = %q, want %q", addr, got, want)
		}
	}
}

func TestHairpinsNeedOneAnsweringService(t *testing.T) {
	server := func(svc, host string, v float64) Series {
		return hostSeries(map[string]string{"resource.service.name": svc, "span.artemis.http.host": host}, v)
	}
	client := func(svc, addr, host string, v float64) Series {
		return hostSeries(map[string]string{"resource.service.name": svc, "span.server.address": addr, "span.artemis.http.host": host}, v)
	}
	got := hairpinsOf(
		[]Series{
			server("gateway", "shop.example.co.id", 10),
			server("gateway", "shared.example.co.id", 5),
			server("other-gw", "shared.example.co.id", 5),
		},
		[]Series{
			// The front end's calls to its own site go to the gateway.
			client("fe", "104.18.8.13", "shop.example.co.id", 9),
			client("fe", "104.18.8.13", "cdn.vendor.com", 1),
			// Half its calls to this address go elsewhere: no hairpin.
			client("fe2", "104.18.8.13", "shop.example.co.id", 1),
			client("fe2", "104.18.8.13", "cdn.vendor.com", 1),
			// A host two gateways answer belongs to neither.
			client("fe3", "203.0.113.5", "shared.example.co.id", 4),
			// A service calling itself is not a hairpin.
			client("gateway", "104.18.8.13", "shop.example.co.id", 3),
			// The gateway proxies the host to its backends.
			client("gateway", "be-service", "shop.example.co.id", 6),
			client("gateway", "fe-svc", "shop.example.co.id", 4),
		},
		func(addr string) string { return map[string]string{"be-service": "be", "fe-svc": "fe"}[addr] },
	)
	if got["fe\x00104.18.8.13"] != "gateway" {
		t.Errorf("fe = %q, want gateway (%v)", got["fe\x00104.18.8.13"], got)
	}
	for _, key := range []string{"fe2\x00104.18.8.13", "fe3\x00203.0.113.5", "gateway\x00104.18.8.13"} {
		if svc, ok := got[key]; ok {
			t.Errorf("%q = %q, want none", key, svc)
		}
	}
}

func TestServiceAliasesAndSuffixes(t *testing.T) {
	table := testPeerTable()
	table.loadAliases([]Sample{
		{Labels: map[string]string{"namespace": "app", "k8s_service": "orders-api", "service": "orders"}},
		// One Service name used by two applications: no alias.
		{Labels: map[string]string{"namespace": "a", "k8s_service": "web", "service": "shop-web"}},
		{Labels: map[string]string{"namespace": "b", "k8s_service": "web", "service": "blog-web"}},
	})
	known := map[string]bool{"orders": true, "fe-cms": true}
	peers := table.resolveAll([]string{"orders-api", "orders-api:8080", "fe-cms-service", "fe-cms-svc:80", "web", "unrelated-service", "orders-api.app.svc.cluster.local"}, known, nil)
	for name, want := range map[string]string{
		"orders-api": "orders", "orders-api:8080": "orders", "fe-cms-service": "fe-cms", "fe-cms-svc:80": "fe-cms",
		"orders-api.app.svc.cluster.local": "orders",
	} {
		if p := peers[name]; p.ID != want || p.Kind != PeerService {
			t.Errorf("%s = %+v, want service %s", name, p, want)
		}
	}
	for _, name := range []string{"web", "unrelated-service"} {
		if p := peers[name]; p.Kind == PeerService {
			t.Errorf("%s = %+v, want no service", name, p)
		}
	}
}

func TestServiceMapFollowsHairpinsToTheGateway(t *testing.T) {
	edge := func(client, server string, v float64) Sample {
		return Sample{Labels: map[string]string{"client": client, "server": server, "connection_type": "virtual_node"}, Value: v}
	}
	f := &hairpinLT{
		servers: []Series{
			hostSeries(map[string]string{"resource.service.name": "gateway", "span.artemis.http.host": "shop.example.co.id"}, 3),
			hostSeries(map[string]string{"resource.service.name": "be", "span.artemis.http.host": "shop.example.co.id"}, 3),
		},
		clients: []Series{
			hostSeries(map[string]string{"resource.service.name": "fe", "span.server.address": "104.18.8.13", "span.artemis.http.host": "shop.example.co.id"}, 3),
			hostSeries(map[string]string{"resource.service.name": "gateway", "span.server.address": "be", "span.artemis.http.host": "shop.example.co.id"}, 3),
		},
	}
	f.instant = []rule{
		{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{svcSample("fe", 1), svcSample("gateway", 1), svcSample("be", 1)}},
		{contains: "traces_service_graph_request_total", samples: []Sample{
			edge("fe", "104.18.8.13", 3), edge("gateway", "be", 3), edge("be", "20.150.28.100", 1),
		}},
	}
	r, _ := ParseRange("1h")
	got, err := NewService(f).ServiceMap(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	encoded, _ := json.Marshal(got)
	if strings.Contains(string(encoded), "shop.example") || strings.Contains(string(encoded), "104.18") {
		t.Fatalf("a host or address leaked: %s", encoded)
	}
	var hairpin, internet bool
	for _, e := range got.Edges {
		if e.Source == "fe" && e.Target == "gateway" && e.Via == HairpinVia {
			hairpin = true
		}
		if e.Source == "be" && strings.HasPrefix(e.Target, "internet") && e.Via == "" {
			internet = true
		}
		if e.Source == "fe" && strings.HasPrefix(e.Target, "internet") {
			t.Errorf("fe still calls the internet: %+v", e)
		}
	}
	if !hairpin || !internet {
		t.Fatalf("edges = %+v", got.Edges)
	}
}
