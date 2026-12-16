package artemis

import (
	"context"
	"encoding/json"
	"fmt"
	"regexp"
	"strings"
	"testing"
	"time"
)

func testPeerTable() *peerTable {
	t := newPeerTable(demo)
	t.loadPods(
		[]Sample{
			{Labels: map[string]string{"namespace": "app", "pod": "fe-cms-7d9f8c6b5d-abcde", "pod_ip": "10.42.0.7"}},
			{Labels: map[string]string{"namespace": "app", "pod": "be-1-6f7d8c9b4-xyz12", "pod_ip": "10.42.0.8"}},
		},
		[]Sample{{Labels: map[string]string{"namespace": "app", "pod": "fe-cms-7d9f8c6b5d-abcde", "service": "fe-cms"}}},
	)
	point := []Point{{T: 1, V: 2}}
	t.loadSpans([]Series{
		{Labels: map[string]string{"span.server.address": "10.28.145.159", "span.server.port": "5432", "span.db.system.name": "postgresql", "span.db.namespace": "nil"}, Points: point},
		{Labels: map[string]string{"span.server.address": "10.28.145.145", "span.server.port": "5432", "span.db.system.name": "postgresql", "span.db.namespace": "cms"}, Points: point},
		{Labels: map[string]string{"span.server.address": "10.28.145.20", "span.server.port": "5432", "span.db.system.name": "nil"}, Points: point},
		{Labels: map[string]string{"span.server.address": "10.28.9.9", "span.server.port": "6379", "span.db.system": "redis"}, Points: point},
	})
	return t
}

func TestPeersAreNamedWithoutAddresses(t *testing.T) {
	table := testPeerTable()
	known := map[string]bool{"temporal": true}
	names := []string{"temporal", "10.42.0.7", "10.42.0.8", "kubernetes", "127.0.0.1", "10.28.145.159", "10.28.145.145", "10.28.145.20",
		"10.28.9.9", "10.28.77.1", "20.150.28.100", "104.18.5.193", "api.vendor.example.com", "100.64.3.4", "fd00::1", "db.prod.svc.cluster.local", "temporal.app.svc"}
	peers := table.resolveAll(names, known, nil)
	want := map[string]Peer{
		"temporal":         {ID: "temporal", Name: "temporal", Kind: "service"},
		"10.42.0.7":        {ID: "fe-cms", Name: "fe-cms", Kind: "service"},
		"10.42.0.8":        {ID: "be-1", Name: "be-1", Kind: "service"},
		"kubernetes":       {ID: "kubernetes", Name: "Kubernetes API", Kind: "kubernetes"},
		"127.0.0.1":        {ID: "localhost", Name: "Same pod (localhost)", Kind: "local"},
		"20.150.28.100":    {ID: "internet-other", Name: "Internet", Kind: "external"},
		"temporal.app.svc": {ID: "temporal", Name: "temporal", Kind: "service"},
	}
	for name, w := range want {
		if got := peers[name]; got != w {
			t.Errorf("%s = %+v, want %+v", name, got, w)
		}
	}
	if p := peers["10.28.145.145"]; p.Name != "PostgreSQL · cms" || p.Kind != "database" || p.System != "postgresql" {
		t.Errorf("named database = %+v", p)
	}
	a, b := peers["10.28.145.159"], peers["10.28.145.20"]
	if a.Kind != "database" || b.Kind != "database" || a.ID == b.ID || a.Name == b.Name ||
		!strings.HasPrefix(a.Name, "PostgreSQL ") || !strings.HasPrefix(b.Name, "PostgreSQL ") {
		t.Errorf("numbered databases = %+v %+v", a, b)
	}
	if p := peers["10.28.9.9"]; p.Kind != "cache" || p.Name != "Redis 1" {
		t.Errorf("redis = %+v", p)
	}
	for _, n := range []string{"10.28.77.1", "100.64.3.4", "fd00::1", "db.prod.svc.cluster.local"} {
		if p := peers[n]; p.Kind != "private" || !strings.HasPrefix(p.Name, "Private endpoint ") {
			t.Errorf("%s = %+v", n, p)
		}
	}
	ip := regexp.MustCompile(`\d+\.\d+\.\d+\.\d+|:|\.com|\.svc`)
	encoded, _ := json.Marshal(peers)
	var sent map[string]Peer
	_ = json.Unmarshal(encoded, &sent)
	for key, p := range sent {
		if ip.MatchString(p.ID) || ip.MatchString(p.Name) {
			t.Errorf("%s leaks %+v", key, p)
		}
	}
}

func TestInternetPeersGroupBySystem(t *testing.T) {
	table := newPeerTable(demo)
	table.loadSpans([]Series{{Labels: map[string]string{"span.server.address": "104.18.5.193", "span.server.port": "443"}, Points: []Point{{T: 1, V: 1}}}})
	peers := table.resolveAll([]string{"104.18.5.193", "52.1.1.1", "api.example.org:443"}, nil, nil)
	if peers["104.18.5.193"].Name != "Internet (HTTPS)" || peers["api.example.org:443"].Name != "Internet (HTTPS)" ||
		peers["104.18.5.193"].ID != peers["api.example.org:443"].ID {
		t.Fatalf("peers = %+v", peers)
	}
	if peers["52.1.1.1"].Name != "Internet" {
		t.Fatalf("plain = %+v", peers["52.1.1.1"])
	}
}

func TestPodWorkloadNameStripsHashes(t *testing.T) {
	for pod, want := range map[string]string{
		"be-cms-7d9f8c6b5d-abcde": "be-cms", "loki-0": "loki", "node-agent-x7k2p": "node-agent", "cron-solr-29897220-x2d4f": "cron-solr",
	} {
		if got := podWorkloadName(pod); got != want {
			t.Errorf("%s -> %s, want %s", pod, got, want)
		}
	}
}

func TestResolveDependenciesMergesPeersOfOneKind(t *testing.T) {
	rows := []DependencyRow{
		{Service: "10.28.145.1", RPS: number(3), ErrorPct: number(10), P95Ms: number(40), Kind: "external",
			RPSTrend: []Point{{T: 1, V: 3}}, ErrTrend: []Point{{T: 1, V: 10}}, P95Trend: []Point{{T: 1, V: 40}}},
		{Service: "10.28.145.2", RPS: number(1), ErrorPct: number(0), P95Ms: number(90), Kind: "external",
			RPSTrend: []Point{{T: 1, V: 1}}, ErrTrend: []Point{{T: 1, V: 0}}, P95Trend: []Point{{T: 1, V: 90}}},
	}
	same := Peer{ID: "internet-https", Name: "Internet (HTTPS)", Kind: "external", System: "http"}
	got := resolveDependencies(rows, map[string]Peer{"10.28.145.1": same, "10.28.145.2": same})
	if len(got) != 1 {
		t.Fatalf("rows = %+v", got)
	}
	row := got[0]
	if row.Service != "Internet (HTTPS)" || *row.RPS != 4 || *row.ErrorPct != 7.5 || *row.P95Ms != 90 {
		t.Fatalf("merged = %+v", row)
	}
	if len(row.RPSTrend) != 1 || row.RPSTrend[0].V != 4 || row.ErrTrend[0].V != 7.5 || row.P95Trend[0].V != 90 {
		t.Fatalf("trends = %+v", row)
	}
}

func TestNodeHealth(t *testing.T) {
	for _, c := range []struct {
		kind string
		e, p *float64
		want string
	}{
		{"service", number(0.1), number(100), "ok"},
		{"service", number(1), number(100), "warn"},
		{"service", number(0), number(500), "warn"},
		{"service", number(5), number(100), "critical"},
		{"service", nil, number(2000), "critical"},
		{"service", nil, nil, "unknown"},
		{"database", number(50), number(5000), "unknown"},
	} {
		if got := nodeHealth(c.kind, c.e, c.p); got != c.want {
			t.Errorf("%+v = %s", c, got)
		}
	}
}

func TestServiceMapNamesAddressPeers(t *testing.T) {
	edge := func(client, server string, v float64) Sample {
		return Sample{Labels: map[string]string{"client": client, "server": server, "connection_type": "virtual_node"}, Value: v}
	}
	f := &fakeQuerier{instant: []rule{
		{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{svcSample("temporal", 1), svcSample("be-cms", 1)}},
		{contains: "traces_service_graph_request_total", samples: []Sample{
			edge("temporal", "10.28.145.159", 37), edge("be-cms", "10.28.145.145", 2), edge("temporal", "20.150.28.100", 1), edge("be-cms", "kubernetes", 1),
		}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).ServiceMap(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	encoded, _ := json.Marshal(got)
	if regexp.MustCompile(`\d+\.\d+\.\d+\.\d+`).Match(encoded) {
		t.Fatalf("an address leaked: %s", encoded)
	}
	kinds := map[string]int{}
	for _, n := range got.Nodes {
		kinds[n.Kind]++
		if n.Health == "" {
			t.Errorf("node %s has no health", n.ID)
		}
	}
	if kinds["service"] != 2 || kinds["private"] != 2 || kinds["kubernetes"] != 1 || kinds["external"] != 1 {
		t.Fatalf("kinds = %v", kinds)
	}
}

func TestOperationsFromRanksAndCleans(t *testing.T) {
	series := []Series{
		{Labels: map[string]string{"span.db.operation.name": "select", "span.db.collection.name": "users", "span.db.system.name": "postgresql"}, Points: []Point{{T: 1, V: 1}, {T: 2, V: 3}}},
		{Labels: map[string]string{"span.db.operation.name": "insert", "span.db.collection.name": "10.1.2.3", "span.db.system.name": "postgresql"}, Points: []Point{{T: 1, V: 5}}},
		{Labels: map[string]string{"span.db.operation.name": "nil"}, Points: []Point{{T: 1, V: 9}}},
	}
	got := operationsFrom(series)
	if len(got) != 2 || got[0].Operation != "INSERT" || got[0].Table != "" || got[1].Table != "users" || got[1].CallsPS != 2 {
		t.Fatalf("operations = %+v", got)
	}
}

func TestBareHostnamePeersAreNotShown(t *testing.T) {
	table := testPeerTable()
	table.loadOwners([]Sample{
		{Labels: map[string]string{"owner_kind": "Deployment", "owner_name": "payments"}},
		{Labels: map[string]string{"owner_kind": "StatefulSet", "owner_name": "ledger"}},
		{Labels: map[string]string{"owner_kind": "ReplicaSet", "owner_name": "checkout-5d8f9c7b6"}},
		{Labels: map[string]string{"owner_kind": "Job", "owner_name": "batch-123456789"}},
	})
	known := map[string]bool{"temporal": true}
	peers := table.resolveAll([]string{"temporal", "fe-cms", "payments", "ledger", "checkout", "batch-123456789", "dbhost01", "kubernetes"}, known,
		map[string]string{"dbhost01": PeerDatabase})
	for _, name := range []string{"temporal", "fe-cms", "payments", "ledger", "checkout"} {
		if p := peers[name]; p.Kind != PeerService || p.Name != name {
			t.Errorf("%s = %+v, want the service", name, p)
		}
	}
	if p := peers["kubernetes"]; p.Name != "Kubernetes API" {
		t.Errorf("kubernetes = %+v", p)
	}
	if p := peers["batch-123456789"]; !strings.HasPrefix(p.Name, "Private endpoint ") || strings.Contains(p.ID, "batch") {
		t.Errorf("batch = %+v, want a private endpoint", p)
	}
	// The graph says dbhost01 is a database: it is named as one, never by its host.
	if p := peers["dbhost01"]; p.Kind != PeerDatabase || !strings.HasPrefix(p.Name, "Database ") || strings.Contains(p.ID+p.Name, "dbhost") {
		t.Errorf("hint lost: %+v", p)
	}
	// A short name with a port is a Service, never the internet.
	ported := table.resolveAll([]string{"temporal:7233", "payments:8080", "redis-master:6379"}, known, nil)
	for name, want := range map[string]string{"temporal:7233": "temporal", "payments:8080": "payments"} {
		if p := ported[name]; p.Kind != PeerService || p.Name != want {
			t.Errorf("%s = %+v, want service %s", name, p, want)
		}
	}
	if p := ported["redis-master:6379"]; p.Kind == PeerExternal || strings.Contains(p.Name, "redis-master") {
		t.Errorf("redis-master:6379 = %+v, want a private endpoint", p)
	}
}

// peerTempoLT refuses a metrics query grouped by more than five attributes,
// as Tempo does, and answers the peer resolver's span reads.
type peerTempoLT struct {
	fakeLogsTraces
	byServer, byPeer, byName []Series
	asked                    []string
}

func (f *peerTempoLT) TempoMetrics(_ context.Context, q string, _, _ time.Time, _ time.Duration) ([]Series, error) {
	// The peer resolver reads in parallel.
	f.mu.Lock()
	f.asked = append(f.asked, q)
	f.mu.Unlock()
	if i := strings.LastIndex(q, " by ("); i >= 0 {
		if n := strings.Count(q[i:], ",") + 1; n > peerSpanGroups {
			return nil, fmt.Errorf("compiling query: metrics group by %d values not yet supported", n)
		}
	}
	switch {
	case strings.Contains(q, "by (span.server.address, span.server.port, span.db.system.name"):
		return f.byServer, nil
	case strings.Contains(q, "by (span.network.peer.address"):
		return f.byPeer, nil
	case strings.Contains(q, "span.db.name)"):
		return f.byName, nil
	}
	return nil, nil
}

// A database called by address is named by its technology and database on
// the service map, as on the service page, not "Private endpoint 3".
func TestServiceMapNamesADatabaseFromItsSpans(t *testing.T) {
	f := &peerTempoLT{
		byServer: []Series{hostSeries(map[string]string{"span.server.address": "10.0.3.11", "span.server.port": "5432", "span.db.system": "postgresql", "span.db.namespace": "shopm"}, 3)},
		byPeer:   []Series{hostSeries(map[string]string{"span.network.peer.address": "172.24.251.70", "span.server.port": "6379", "span.db.system": "redis"}, 1)},
		// A second PostgreSQL whose spans name the database the older way (db.name).
		byName: []Series{hostSeries(map[string]string{"span.server.address": "172.24.251.71", "span.server.port": "5432", "span.db.name": "cms"}, 2),
			hostSeries(map[string]string{"span.server.address": "10.0.3.11", "span.server.port": "5432", "span.db.name": "shopm-uat"}, 1)},
	}
	f.byServer = append(f.byServer, hostSeries(map[string]string{"span.server.address": "172.24.251.71", "span.server.port": "5432", "span.db.system": "postgresql", "span.db.namespace": "nil"}, 2))
	// Tempo's service graph marks database calls; the name still comes from the spans.
	edge := func(client, server string, v float64) Sample {
		return Sample{Labels: map[string]string{"client": client, "server": server, "connection_type": "database"}, Value: v}
	}
	f.instant = []rule{
		{contains: "group by (service_name, k8s_namespace_name", samples: []Sample{svcSample("cms", 1)}},
		{contains: "traces_service_graph_request_total", samples: []Sample{edge("cms", "10.0.3.11", 3), edge("cms", "172.24.251.70", 1), edge("cms", "172.24.251.71", 2),
			// Tempo's service graph names this call by its database (db.name), not the address.
			edge("cms", "shopm-uat", 1)}},
	}
	r, _ := ParseRange("1h")
	got, err := NewService(f).ServiceMap(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	names := map[string]bool{}
	for _, n := range got.Nodes {
		names[n.Kind+" "+n.Name] = true
	}
	if !names["database PostgreSQL · shopm"] || !names["database PostgreSQL · cms"] || !names["database PostgreSQL · shopm-uat"] || !names["cache Redis 1"] {
		t.Fatalf("nodes = %+v (asked %q)", got.Nodes, f.asked)
	}
	for _, q := range peerSpansTraceQL(demo) {
		if n := strings.Count(q[strings.LastIndex(q, " by ("):], ",") + 1; n > peerSpanGroups {
			t.Errorf("%d group-by attributes: %s", n, q)
		}
	}
}
