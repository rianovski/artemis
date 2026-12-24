package artemis

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"
)

var pathDay = time.Date(2026, 12, 24, 10, 0, 0, 0, time.UTC)

func pathSignal(id int64, rule, namespace, workload, severity string, minute int, e SiemEntities) SiemSignal {
	at := pathDay.Add(time.Duration(minute) * time.Minute)
	return SiemSignal{ID: id, Rule: rule, Namespace: namespace, Workload: workload, Severity: severity, Status: "open", FirstSeen: at, LastSeen: at.Add(5 * time.Minute), Entities: e}
}

func named1(names ...string) []NameCount {
	out := []NameCount{}
	for _, n := range names {
		out = append(out, NameCount{Name: n, Count: 1})
	}
	return out
}

// breakIn is a web app broken into from the internet, a login from its node
// on a host, and that account on a database.
func breakIn() []SiemSignal {
	return []SiemSignal{
		pathSignal(1, "SA-002", "shop", "web", "medium", 0, SiemEntities{IPs: named1("203.0.113.45")}),
		pathSignal(2, "TD-002", "shop", "web", "high", 5, SiemEntities{Nodes: named1("node-4")}),
		pathSignal(3, "SH-002", "", "vm-1", "high", 20, SiemEntities{IPs: named1("10.20.4.17"), Users: named1("root", "deploy")}),
		pathSignal(4, "SD-001", "", "orders-db", "critical", 40, SiemEntities{Users: named1("deploy")}),
	}
}

func pathService(q *fakeQuerier) *Service {
	s := NewService(q)
	s.now = func() time.Time { return pathDay.Add(time.Hour) }
	return s
}

func pathsIn(t *testing.T, q *fakeQuerier, signals []SiemSignal) *SiemPaths {
	t.Helper()
	r, _ := ParseRange("24h")
	return pathService(q).SiemPaths(context.Background(), Workspace{Cluster: "k3s", Project: "shop"}, r, signals)
}

func TestSiemPathFollowsABreakIn(t *testing.T) {
	q := &fakeQuerier{instant: []rule{
		{contains: "kube_node_info", samples: []Sample{{Labels: map[string]string{"node": "node-4", "internal_ip": "10.20.4.17"}, Value: 1}}},
	}}
	got := pathsIn(t, q, breakIn())
	if len(got.Paths) != 1 || got.Alone != 0 || len(got.Signals) != 4 || len(got.Missing) != 0 {
		t.Fatalf("paths = %+v", got)
	}
	p := got.Paths[0]
	if p.Severity != "critical" || len(p.Sources) != 1 || p.Sources[0] != "203.0.113.45" || len(p.Targets) != 3 || len(p.Moves) != 2 {
		t.Fatalf("path = %+v", p)
	}
	if kinds := p.Targets[0].Kind + p.Targets[1].Kind + p.Targets[2].Kind; kinds != "workloadhostdatabase" {
		t.Fatalf("kinds = %s", kinds)
	}
	if m := p.Moves[0]; m.Evidence != SiemMoveNode || m.Detail != "10.20.4.17" || m.From != "shop/web" || m.To != "/vm-1" {
		t.Fatalf("first move = %+v", m)
	}
	if m := p.Moves[1]; m.Evidence != SiemMoveAccount || m.Detail != "deploy" || m.From != "/vm-1" || m.To != "db:/orders-db" {
		t.Fatalf("second move = %+v", m)
	}
	// The pod's own address is stronger than its node's.
	q.instant = append(q.instant, rule{contains: "kube_pod_info", samples: []Sample{{Labels: map[string]string{"namespace": "shop", "pod": "web-7d9c5b8f6d-x2x9z", "pod_ip": "10.20.4.17"}, Value: 1}}})
	if m := pathsIn(t, q, breakIn()).Paths[0].Moves[0]; m.Evidence != SiemMoveLogin {
		t.Fatalf("with the pod's address = %+v", m)
	}
}

func TestSiemPathNeedsEvidence(t *testing.T) {
	// Without the node's address the web app and the host only share the hour.
	got := pathsIn(t, &fakeQuerier{}, breakIn())
	if len(got.Paths) != 1 || got.Alone != 1 || len(got.Paths[0].Targets) != 2 || got.Paths[0].Targets[0].Name != "vm-1" {
		t.Fatalf("paths = %+v", got)
	}
	alone := map[string][]SiemSignal{
		"an account every machine has": {
			pathSignal(1, "SH-004", "", "vm-1", "high", 0, SiemEntities{Users: named1("root")}), pathSignal(2, "SH-004", "", "vm-2", "high", 9, SiemEntities{Users: named1("root")})},
		"a private address nobody owns": {
			pathSignal(1, "SH-004", "", "vm-1", "high", 0, SiemEntities{IPs: named1("10.9.9.9")}), pathSignal(2, "SH-004", "", "vm-2", "high", 9, SiemEntities{IPs: named1("10.9.9.9")})},
		"two days later": {
			pathSignal(1, "SH-004", "", "vm-1", "high", 0, SiemEntities{Users: named1("ana")}), pathSignal(2, "SH-004", "", "vm-2", "high", 2*24*60, SiemEntities{Users: named1("ana")})},
	}
	for name, signals := range alone {
		if got := pathsIn(t, &fakeQuerier{}, signals); len(got.Paths) != 0 || got.Alone != 2 {
			t.Errorf("%s: %+v", name, got)
		}
	}
	harmless := breakIn()[2:]
	harmless[1].Status, harmless[1].Resolution = "closed", "benign"
	if got := pathsIn(t, &fakeQuerier{}, harmless); len(got.Paths) != 0 || got.Alone != 1 {
		t.Errorf("a signal closed as benign: %+v", got)
	}
}

func TestSiemPathReadsConnections(t *testing.T) {
	signals := []SiemSignal{
		pathSignal(1, "TD-002", "shop", "web", "high", 0, SiemEntities{}),
		pathSignal(2, "TD-003", "orders", "api", "high", 9, SiemEntities{}),
		pathSignal(3, "TD-003", "orders", "stock", "high", 12, SiemEntities{}),
	}
	flow := func(src, pod, service, role string) Sample {
		return Sample{Labels: map[string]string{"src_pod": src, "remote_pod": pod, "remote_service": service, "role": role}, Value: 1}
	}
	q := &fakeQuerier{instant: []rule{{contains: "unified_pixie_conn_active", samples: []Sample{
		flow("shop/web-7d9c5b8f6d-x2x9z", "", "orders/api", "client"),
		flow("orders/stock-7d9c5b8f6d-x2x9z", "orders/api-7d9c5b8f6d-x2x9z", "", "server"),
		flow("orders/api-7d9c5b8f6d-x2x9z", "", "external", "client"),
	}}}}
	got := pathsIn(t, q, signals)
	if len(got.Paths) != 1 || len(got.Paths[0].Moves) != 2 || got.Paths[0].Moves[0].To != "orders/api" || got.Paths[0].Moves[1].From != "orders/api" || got.Paths[0].Moves[1].Evidence != SiemMoveFlow {
		t.Fatalf("paths = %+v", got.Paths)
	}
	// The one that was called did not go to its caller.
	back := []SiemSignal{pathSignal(1, "TD-002", "orders", "api", "high", 0, SiemEntities{}), pathSignal(2, "TD-002", "shop", "web", "high", 9, SiemEntities{})}
	if got := pathsIn(t, q, back); len(got.Paths) != 0 {
		t.Fatalf("against the connection = %+v", got.Paths)
	}
}

func TestSiemPathSaysWhatItCouldNotRead(t *testing.T) {
	signals := append(breakIn(), pathSignal(5, "TD-002", "orders", "api", "high", 9, SiemEntities{}))
	got := pathsIn(t, &fakeQuerier{err: errors.New("down")}, signals)
	if strings.Join(got.Missing, ",") != "addresses,connections" || len(got.Paths) != 1 {
		t.Fatalf("= %+v", got)
	}
}

func TestSiemPathFollowsAHostToItsDatabase(t *testing.T) {
	address := func(node, ip string) Sample {
		return Sample{Labels: map[string]string{"node": node, "address": ip}, Value: 1}
	}
	hosts := func(samples ...Sample) *fakeQuerier {
		return &fakeQuerier{instant: []rule{{contains: "artemis_host_address", samples: samples}}}
	}
	signals := []SiemSignal{
		pathSignal(1, "SH-002", "", "vm-1", "high", 0, SiemEntities{}),
		pathSignal(2, "SD-001", "", "erp-db", "medium", 20, SiemEntities{IPs: named1("10.20.4.30"), Users: named1("copy")}),
	}
	got := pathsIn(t, hosts(address("vm-1", "10.20.4.30")), signals)
	if len(got.Paths) != 1 || got.Paths[0].Moves[0].Evidence != SiemMoveLogin || got.Paths[0].Moves[0].Detail != "10.20.4.30" {
		t.Fatalf("a session from the host = %+v", got.Paths)
	}
	// Two machines with the address (a Docker bridge) prove nothing.
	if got := pathsIn(t, hosts(address("vm-1", "10.20.4.30"), address("vm-9", "10.20.4.30"), address("vm-1", "10.20.4.30")), signals); len(got.Paths) != 0 {
		t.Fatalf("an address two hosts have = %+v", got.Paths)
	}
	// Out of the database, onto the server under it: known by its address.
	escape := []SiemSignal{
		pathSignal(1, "SD-002", "", "10.20.4.40", "critical", 0, SiemEntities{}),
		pathSignal(2, "SW-004", "", "sql-1", "high", 5, SiemEntities{}),
		pathSignal(3, "SW-004", "", "sql-2", "high", 6, SiemEntities{}),
	}
	got = pathsIn(t, hosts(address("sql-1", "10.20.4.40"), address("sql-2", "10.20.4.41")), escape)
	if len(got.Paths) != 1 || got.Alone != 1 || got.Paths[0].Moves[0].Evidence != SiemMoveMachine || got.Paths[0].Moves[0].To != "/sql-1" {
		t.Fatalf("the server under the database = %+v", got.Paths)
	}
}

func TestSiemPathReadsAWindowsAccountWithoutItsDomain(t *testing.T) {
	signals := []SiemSignal{
		pathSignal(1, "SW-004", "", "vm-1", "high", 0, SiemEntities{Users: named1("svc-erp")}),
		pathSignal(2, "SD-001", "", "erp-db", "medium", 20, SiemEntities{Users: named1(`CORP\svc-erp`)}),
	}
	got := pathsIn(t, &fakeQuerier{}, signals)
	if len(got.Paths) != 1 || got.Paths[0].Moves[0].Evidence != SiemMoveAccount {
		t.Fatalf("= %+v", got)
	}
}
