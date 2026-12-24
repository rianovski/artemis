package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

type connectHub struct {
	fakeQuerier
	pods    float64
	queries int
}

func (h *connectHub) Query(_ context.Context, expr string, _ time.Time) ([]Sample, error) {
	h.queries++
	if strings.HasPrefix(expr, "count(") {
		if h.pods == 0 {
			return nil, nil
		}
		return []Sample{{Value: h.pods}}, nil
	}
	of := func(pod, remotePod, remoteService string, v float64) Sample {
		return Sample{Labels: map[string]string{"namespace": "shop", "pod": pod, "remote_pod": remotePod, "remote_service": remoteService}, Value: v}
	}
	return []Sample{of("api-1", "shop/db-0", "", 0.04), of("api-2", "shop/db-0", "", 0.03), of("api-1", "", "external", 0.01), of("web-1", "", "unresolved", 0.5)}, nil
}

func TestConnectFailures(t *testing.T) {
	w := Workspace{Cluster: "c", Project: "p"}
	none := &connectHub{}
	if got, err := NewService(none).ConnectFailuresOf(context.Background(), w); err != nil || got.Pods != 0 || none.queries != 1 {
		t.Errorf("without a capture = %+v, %v after %d queries", got, err, none.queries)
	}
	got, err := NewService(&connectHub{pods: 12}).ConnectFailuresOf(context.Background(), w)
	if err != nil || got.Pods != 12 || len(got.Failures) != 4 {
		t.Fatalf("failures = %+v, %v", got, err)
	}
	in := healthInputs()
	in.Connects = got
	in.Workloads = &Workloads{Pods: []PodRow{{Namespace: "shop", Pod: "api-1", Owner: "api", OwnerKind: "Deployment"}, {Namespace: "shop", Pod: "api-2", Owner: "api", OwnerKind: "Deployment"},
		{Namespace: "shop", Pod: "db-0", Owner: "db", OwnerKind: "StatefulSet"}}}
	h := BuildHealth(in)
	if len(h.Issues) != 2 {
		t.Fatalf("issues = %+v", h.Issues)
	}
	// Two pods, each under the floor, fail together; one stray failure to the internet does not count.
	api := issueFor(t, h, "workload", "api").Signals
	if len(api) != 1 || api[0].Title != "Cannot connect to db" || !strings.HasPrefix(api[0].Detail, "4 connections a minute") {
		t.Errorf("api = %+v", api)
	}
	if web := issueFor(t, h, "pod", "web-1").Signals; web[0].Title != "Cannot connect to an unknown private address" {
		t.Errorf("web = %+v", web)
	}
}

func TestHealthHostRetransmits(t *testing.T) {
	in := healthInputs()
	in.Hosts = &Hosts{Hosts: []HostRow{{Node: "lossy", RetransPct: f64(7), NetTxBps: f64(900000)}, {Node: "quiet", RetransPct: f64(20), NetTxBps: f64(900)}, {Node: "fine", RetransPct: f64(1), NetTxBps: f64(900000)}}}
	h := BuildHealth(in)
	if len(h.Issues) != 1 || issueFor(t, h, "node", "lossy").Signals[0].Reason != "host_retrans" {
		t.Errorf("issues = %+v", h.Issues)
	}
}
