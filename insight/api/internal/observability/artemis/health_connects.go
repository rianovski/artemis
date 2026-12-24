package artemis

import (
	"context"
	"fmt"
	"sort"
	"strings"
	"time"
)

// Connections that fail to open (refused or timed out), as the agent's
// network capture counts them at the pod that opened them. An app often turns
// them into a slow answer or a retry, so they show nowhere else.

// ConnectFailure is one pod's failing connections to one destination.
type ConnectFailure struct {
	Namespace   string
	Pod         string
	Destination string
	PerSecond   float64
}

// ConnectFailures is what the workspace's pods could not connect to in the
// last 5 minutes.
type ConnectFailures struct {
	// Pods is how many pods the capture reports connections of.
	Pods     int
	Failures []ConnectFailure
}

const (
	connectWindow = 5 * time.Minute
	// Under this rate (3 a minute) a failed connect is a restart or a deploy.
	healthConnectMin = 0.05
	// A host resending this share of its TCP segments has a lossy network;
	// a quiet host's share is a few packets, so it needs some traffic.
	healthRetransPct, healthRetransMinBps = 5.0, 50_000.0
)

// connectFailedExpr is failed connects per second by the pod that opened
// them. The capture's series carry the exporter's own namespace and pod, so
// both are overwritten.
func connectFailedExpr(w Workspace, by string) string {
	return inPodsSummed(w, "unified_pixie_conn_connect_failed_30s", by)
}

func inPodsSummed(w Workspace, metric, by string) string {
	expr := fmt.Sprintf(`label_replace(label_replace(avg_over_time(%s{cluster=%s,role="client"}[%s]), "namespace", "$1", "src_namespace", "(.*)"), "pod", "$1", "src_pod", "(?:.*/)?(.*)")`,
		metric, quote(w.Cluster), promDuration(connectWindow))
	return fmt.Sprintf("sum by (%s) (%s) / %g", by, inPods(w, expr), flowWindow)
}

// ConnectFailuresOf reads them. A cluster whose agent sends no connections
// has no pods in the answer.
func (s *Service) ConnectFailuresOf(ctx context.Context, w Workspace) (*ConnectFailures, error) {
	at := s.now()
	pods, err := s.q.Query(ctx, fmt.Sprintf("count(%s)", inPodsSummed(w, "unified_pixie_conn_active", "namespace, pod")), at)
	if err != nil {
		return nil, err
	}
	out := &ConnectFailures{Failures: []ConnectFailure{}}
	for _, sample := range pods {
		out.Pods += int(sample.Value)
	}
	if out.Pods == 0 {
		return out, nil
	}
	failed, err := s.q.Query(ctx, connectFailedExpr(w, "namespace, pod, remote_pod, remote_service")+" > 0", at)
	if err != nil {
		return nil, err
	}
	for _, sample := range failed {
		l := sample.Labels
		to := l["remote_pod"]
		if to == "" {
			to = l["remote_service"]
		}
		out.Failures = append(out.Failures, ConnectFailure{Namespace: l["namespace"], Pod: l["pod"], Destination: to, PerSecond: sample.Value})
	}
	return out, nil
}

// destinationName is what a person calls the far end: the workload behind a
// pod, the service, or that the address has no name.
func (b *healthBuilder) destinationName(to string) string {
	switch to {
	case "external":
		return "an address outside the cluster"
	case "", "unresolved":
		return "an unknown private address"
	}
	if namespace, pod, ok := strings.Cut(to, "/"); ok {
		return b.podEntity(namespace, pod).Name
	}
	return to
}

// connects joins the pods of one workload that fail to reach the same place.
func (b *healthBuilder) connects() (checked, found int) {
	type pair struct {
		from HealthEntity
		to   string
	}
	rate := map[pair]float64{}
	for _, f := range b.in.Connects.Failures {
		rate[pair{b.podEntity(f.Namespace, f.Pod), b.destinationName(f.Destination)}] += f.PerSecond
	}
	pairs := make([]pair, 0, len(rate))
	for p, v := range rate {
		if v >= healthConnectMin {
			pairs = append(pairs, p)
		}
	}
	sort.Slice(pairs, func(i, j int) bool {
		if a, b := rate[pairs[i]], rate[pairs[j]]; a != b {
			return a > b
		}
		return pairs[i].from.Name+pairs[i].to < pairs[j].from.Name+pairs[j].to
	})
	for _, p := range pairs {
		found++
		v := rate[p]
		b.add(p.from, HealthSignal{Source: "network", Severity: HealthWarning, Title: "Cannot connect to " + p.to,
			Detail: fmt.Sprintf("%.0f connections a minute are refused or time out, over the last 5 minutes", v*60), Reason: "connect_failing", Value: &v, View: "network"})
	}
	return b.in.Connects.Pods, found
}
