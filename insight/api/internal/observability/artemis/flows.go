package artemis

import (
	"context"
	"fmt"
	"sort"
	"strings"
	"time"
)

// Phase 11.7: network flows, Datadog's Cloud Network Monitoring. The Pixie
// flows exporter (deploy/artemis/pixie-flows-exporter, its own Deployment in the
// agent's namespace) publishes bytes per pod and remote end from Pixie's
// conn_stats; this keeps the pairs where either end is one of the workspace's
// pods and orients each from the end that opened the connection. Remote
// addresses never reach Prometheus: an end Pixie could not name is
// "external" (public address) or "unresolved" (private address).

// NetworkFlow is traffic between a source and a destination.
type NetworkFlow struct {
	Source               string   `json:"source"`
	SourceKind           string   `json:"source_kind"` // pod, service, external, unresolved
	SourceNamespace      string   `json:"source_namespace"`
	Destination          string   `json:"destination"`
	DestinationKind      string   `json:"destination_kind"`
	DestinationNamespace string   `json:"destination_namespace"`
	SentBps              *float64 `json:"sent_bytes_per_sec"` // source → destination
	RecvBps              *float64 `json:"recv_bytes_per_sec"` // destination → source
	Connections          *float64 `json:"connections"`
	// RequestsPerSec and LatencyMs are request-level (HTTP, PostgreSQL,
	// MySQL, Redis, DNS, AMQP) from Pixie's protocol tables.
	RequestsPerSec *float64 `json:"requests_per_sec"`
	LatencyMs      *float64 `json:"latency_ms"`
	// RetransmitsPerSec is TCP segments sent again; nil while the exporter
	// publishes none for the flow. Round-trip time is not collected.
	RetransmitsPerSec *float64 `json:"retransmits_per_sec"`
	// ConnectFailedPerSec is connects that failed (refused, timed out); nil
	// while the exporter publishes none for the flow.
	ConnectFailedPerSec *float64 `json:"connect_failed_per_sec"`
	// ObservedAt is the end Pixie traced: "source" or "destination".
	ObservedAt string `json:"observed_at"`
}

// NetworkFlows is the Flows tab.
type NetworkFlows struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Flows       []NetworkFlow `json:"flows"`
	// Available is false when the cluster has no flows exporter.
	Available bool `json:"available"`
}

// flowWindow is the exporter's query window; its gauges are bytes per window.
const flowWindow = 30.0

// endKind names what a remote end is.
func endKind(pod, service string) string {
	switch {
	case pod != "":
		return "pod"
	case service == "external" || service == "unresolved":
		return service
	}
	return "service"
}

func namespaceOfName(name string) string {
	if i := strings.IndexByte(name, '/'); i > 0 {
		return name[:i]
	}
	return ""
}

func (s *Service) NetworkFlowsOf(ctx context.Context, w Workspace, r Range) (*NetworkFlows, error) {
	key := "network-flows|" + w.Key() + "|" + r.Key
	// Shared, not kept warm (shared.go): a 5 s cache made each beat of the
	// page a cold 2-17 s read on DemoShop (2026-12-10).
	value, err := s.shared(withoutWarming(ctx), key, r, func(ctx context.Context) (any, error) { return s.networkFlowsRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*NetworkFlows), nil
}

func (s *Service) networkFlowsRead(ctx context.Context, w Workspace, r Range) (*NetworkFlows, error) {
	current := 5 * time.Minute
	by := "src_pod, remote_pod, remote_service, role"
	sel := fmt.Sprintf(`{cluster=%s}`, quote(w.Cluster))
	// side moves one end's labels into namespace/pod so inPods keeps the
	// pairs whose that end is a workspace pod.
	side := func(metric, ns, pod string) string {
		// Both always overwrite (empty for an end without a pod), so the
		// exporter pod's own namespace/pod labels never join the workspace.
		expr := fmt.Sprintf(`label_replace(label_replace(avg_over_time(%s%s[%s]), "namespace", "$1", %q, "(.*)"), "pod", "$1", %q, "(?:.*/)?(.*)")`,
			metric, sel, promDuration(current), ns, pod)
		return fmt.Sprintf("sum by (%s) (%s)", by, inPods(w, expr))
	}
	b := s.newBatch(ctx, r)
	b.instant("available", fmt.Sprintf("max(unified_pixie_flows_query_success%s)", sel))
	for name, metric := range map[string]string{"sent": "unified_pixie_conn_bytes_sent_30s", "recv": "unified_pixie_conn_bytes_recv_30s", "active": "unified_pixie_conn_active",
		"requests": "unified_pixie_conn_requests_30s", "latency": "unified_pixie_conn_latency_mean_seconds_30s", "retrans": "unified_pixie_conn_retransmits_30s", "failed": "unified_pixie_conn_connect_failed_30s"} {
		b.instant(name+"_src", side(metric, "src_namespace", "src_pod"))
		b.instant(name+"_dst", side(metric, "remote_namespace", "remote_pod"))
	}
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &NetworkFlows{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Flows: []NetworkFlow{}, Available: len(b.samples["available"]) > 0}
	// A pair with both ends in the workspace answers both queries: the
	// destination query only adds pairs the source query did not have.
	pairs := map[[4]string]*[7]float64{}
	hasRetrans := map[[4]string]bool{}
	hasFailed := map[[4]string]bool{}
	for i, name := range []string{"sent", "recv", "active", "requests", "latency", "retrans", "failed"} {
		fromSrc := map[[4]string]bool{}
		for _, side := range []string{"_src", "_dst"} {
			for _, sample := range b.samples[name+side] {
				l := sample.Labels
				k := [4]string{l["src_pod"], l["remote_pod"], l["remote_service"], l["role"]}
				if side == "_dst" && fromSrc[k] {
					continue
				}
				if side == "_src" {
					fromSrc[k] = true
				}
				if pairs[k] == nil {
					pairs[k] = &[7]float64{}
				}
				pairs[k][i] = sample.Value
				if name == "retrans" {
					hasRetrans[k] = true
				}
				if name == "failed" {
					hasFailed[k] = true
				}
			}
		}
	}
	for k, p := range pairs {
		local, remotePod, remoteService, role := k[0], k[1], k[2], k[3]
		remote, kind := remotePod, endKind(remotePod, remoteService)
		if remotePod == "" {
			remote = remoteService
		}
		flow := NetworkFlow{Connections: number(p[2])}
		if p[3] > 0 {
			flow.RequestsPerSec, flow.LatencyMs = number(p[3]/flowWindow), number(p[4]*1000)
		}
		if hasRetrans[k] {
			flow.RetransmitsPerSec = number(p[5] / flowWindow)
		}
		if hasFailed[k] {
			flow.ConnectFailedPerSec = number(p[6] / flowWindow)
		}
		sent, recv := number(p[0]/flowWindow), number(p[1]/flowWindow)
		if role == "server" {
			flow.Source, flow.SourceKind, flow.Destination, flow.DestinationKind = remote, kind, local, "pod"
			flow.SentBps, flow.RecvBps, flow.ObservedAt = recv, sent, "destination"
		} else {
			flow.Source, flow.SourceKind, flow.Destination, flow.DestinationKind = local, "pod", remote, kind
			flow.SentBps, flow.RecvBps, flow.ObservedAt = sent, recv, "source"
		}
		flow.SourceNamespace, flow.DestinationNamespace = namespaceOfName(flow.Source), namespaceOfName(flow.Destination)
		out.Flows = append(out.Flows, flow)
	}
	volume := func(f NetworkFlow) float64 {
		v := 0.0
		if f.SentBps != nil {
			v += *f.SentBps
		}
		if f.RecvBps != nil {
			v += *f.RecvBps
		}
		return v
	}
	sort.Slice(out.Flows, func(i, j int) bool {
		if a, b := volume(out.Flows[i]), volume(out.Flows[j]); a != b {
			return a > b
		}
		return out.Flows[i].Source+out.Flows[i].Destination < out.Flows[j].Source+out.Flows[j].Destination
	})
	return out, nil
}
