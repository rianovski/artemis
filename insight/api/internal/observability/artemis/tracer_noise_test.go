package artemis

import (
	"regexp"
	"testing"
)

func TestTracerNoiseMatchesOnlyATracersOwnAgent(t *testing.T) {
	cases := []struct {
		op, msg string
		want    bool
	}{
		{"POST", "getaddrinfo ENOTFOUND datadog-agent.datadog.svc.cluster.local", true},
		{"GET", "connect ECONNREFUSED 127.0.0.1:8126", true},
		{"POST", "connect ECONNREFUSED 127.0.0.1:8125", true},
		{"PUT http://datadog-agent.datadog.svc.cluster.local:8126/v0.4/traces", "", true},
		{"GET /api/datadog-report", "", false},
		{"GET", "connect ECONNREFUSED 127.0.0.1:8080", false},
		{"POST", "connect ECONNREFUSED 10.0.0.5:8126", false},
		{"GET /api/orders", "", false},
	}
	for _, c := range cases {
		if got := tracerNoise(c.op, c.msg); got != c.want {
			t.Errorf("tracerNoise(%q, %q) = %v, want %v", c.op, c.msg, got, c.want)
		}
	}
}

func TestTracerPeerIsNamedWithoutAnAddress(t *testing.T) {
	table := newPeerTable(Workspace{Cluster: "c", Project: "p"})
	for _, name := range []string{"datadog-agent.datadog.svc.cluster.local", "datadog-agent:8126", "127.0.0.1:8126", "localhost:8125"} {
		peer, _ := table.resolveOne(name, nil, "")
		if peer.Kind != PeerTelemetry || looksLikeHost(peer.Name) {
			t.Errorf("%s resolved to %+v, want a telemetry peer without an address", name, peer)
		}
	}
	if peer, _ := table.resolveOne("127.0.0.1:8080", nil, ""); peer.Kind != PeerLocal {
		t.Errorf("a local call on another port is the pod's own, got %+v", peer)
	}
}

func TestTracerGraphRegexMatchesTheSamePeers(t *testing.T) {
	re := regexp.MustCompile(`^(?:` + tracerGraphPeerRegex + `)$`)
	for name, want := range map[string]bool{
		"datadog-agent.datadog.svc.cluster.local": true,
		"datadog-agent:8126":                      true,
		"127.0.0.1:8126":                          true,
		"demo-shopv2-be-content-apps-service":     false,
		"10.0.0.5:5432":                           false,
	} {
		if re.MatchString(name) != want {
			t.Errorf("graph regex on %q = %v, want %v", name, !want, want)
		}
	}
}
