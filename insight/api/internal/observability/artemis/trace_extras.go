package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"strconv"
	"time"
)

// Phase 10.1: what the trace panel needs beyond the waterfall — each span's
// own time, where a duration falls among its operation's, and the metrics of
// the pod a span ran in.

// selfTimes sets each span's own time: its duration less the union of its
// children's intervals (clipped to the span), as Datadog's "% Exec Time".
func selfTimes(spans []SpanRow) {
	children := map[string][]SpanRow{}
	for _, sp := range spans {
		children[sp.ParentID] = append(children[sp.ParentID], sp)
	}
	for i, sp := range spans {
		start, end := sp.StartMs, sp.StartMs+sp.DurationMs
		type interval struct{ a, b float64 }
		parts := []interval{}
		for _, c := range children[sp.ID] {
			a, b := math.Max(c.StartMs, start), math.Min(c.StartMs+c.DurationMs, end)
			if b > a {
				parts = append(parts, interval{a, b})
			}
		}
		sort.Slice(parts, func(x, y int) bool { return parts[x].a < parts[y].a })
		covered, reach := 0.0, start
		for _, p := range parts {
			if p.b <= reach {
				continue
			}
			covered += p.b - math.Max(p.a, reach)
			reach = p.b
		}
		spans[i].SelfMs = math.Max(0, sp.DurationMs-covered)
	}
}

// percentileOf reads a duration's percentile from cumulative histogram
// buckets (le in seconds), interpolating inside the bucket it falls in. A
// duration past the last finite bucket reads as that bucket's percentile:
// "at least", as no finer answer exists.
func percentileOf(buckets []Sample, seconds float64) *int {
	type bucket struct{ le, count float64 }
	list := []bucket{}
	for _, b := range buckets {
		le, err := strconv.ParseFloat(b.Labels["le"], 64)
		if err != nil {
			if b.Labels["le"] != "+Inf" {
				continue
			}
			le = math.Inf(1)
		}
		list = append(list, bucket{le, b.Value})
	}
	sort.Slice(list, func(i, j int) bool { return list[i].le < list[j].le })
	if len(list) == 0 || list[len(list)-1].count <= 0 {
		return nil
	}
	total := list[len(list)-1].count
	below, lower := 0.0, 0.0
	for _, b := range list {
		if seconds <= b.le {
			within := 0.0
			if !math.IsInf(b.le, 1) && b.le > lower {
				within = (seconds - lower) / (b.le - lower)
			}
			p := int(math.Round(100 * (below + within*(b.count-below)) / total))
			p = int(math.Max(0, math.Min(100, float64(p))))
			return &p
		}
		below, lower = b.count, b.le
	}
	p := 100
	return &p
}

// spanPercentile is where one span's duration falls among the same
// operation's spans in the hour before it. Unknown when nothing was counted.
func (s *Service) spanPercentile(ctx context.Context, w Workspace, service, name string, durationMs float64, at time.Time) *int {
	if !ValidLabel(service) || !ValidEndpoint(name) {
		return nil
	}
	sel := fmt.Sprintf(`{k8s_cluster_name=%s,artemis_project=%s,service_name=%s,span_name=%s}`, quote(w.Cluster), quote(w.Project), quote(service), quote(name))
	samples, err := s.q.Query(ctx, fmt.Sprintf("sum by (le) (increase(%s%s[1h]))", durationMetric, sel), at)
	if err != nil {
		return nil
	}
	return percentileOf(samples, durationMs/1000)
}

// SpanPercentile answers the panel's question for any span it selects.
func (s *Service) SpanPercentile(ctx context.Context, w Workspace, service, name string, durationMs float64, at time.Time) (*int, error) {
	if !ValidLabel(service) || !ValidEndpoint(name) || durationMs < 0 || math.IsNaN(durationMs) {
		return nil, ErrInvalidQuery
	}
	return s.spanPercentile(ctx, w, service, name, durationMs, at), nil
}

// PodMetrics is one pod's CPU and memory over a range: the trace panel's
// Infrastructure tab, and the pod side panel.
type PodMetrics struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Namespace   string        `json:"namespace"`
	Pod         string        `json:"pod"`
	Node        string        `json:"node"`
	Phase       string        `json:"phase"`
	CPULimit    *float64      `json:"cpu_limit_cores"`
	MemoryLimit *float64      `json:"memory_limit_bytes"`
	Restarts    *float64      `json:"restarts"`
	CPU         []NamedSeries `json:"cpu"`
	Memory      []NamedSeries `json:"memory"`
}

// PodMetricsOf reads a pod only if it belongs to the workspace.
func (s *Service) PodMetricsOf(ctx context.Context, w Workspace, r Range, namespace, pod string) (*PodMetrics, error) {
	if !ValidLabel(namespace) || !ValidLabel(pod) {
		return nil, ErrNotFound
	}
	key := fmt.Sprintf("pod|%s|%s|%s/%s", w.Key(), r.Key, namespace, pod)
	if value, ok := s.cached(key); ok {
		return value.(*PodMetrics), nil
	}
	only := fmt.Sprintf(`{namespace=%s,pod=%s}`, quote(namespace), quote(pod))
	in := func(expr string) string {
		return fmt.Sprintf("(%s) and on (namespace, pod) group by (namespace, pod) (artemis_pod_tags%s)", expr, only)
	}
	b := s.newBatch(ctx, r)
	b.instant("owned", inPods(w, fmt.Sprintf(`group by (cluster, namespace, pod, node) (artemis_pod_tags{cluster=%s,namespace=%s,pod=%s})`, quote(w.Cluster), quote(namespace), quote(pod))))
	b.instant("phase", in(fmt.Sprintf(`max by (namespace, pod, phase) (kube_pod_status_phase{cluster=%s} == 1)`, quote(w.Cluster))))
	b.instant("cpu_limit", in(podLimit(w, "cpu")))
	b.instant("mem_limit", in(podLimit(w, "memory")))
	b.instant("restarts", in(fmt.Sprintf(`sum by (namespace, pod) (kube_pod_container_status_restarts_total{cluster=%s})`, quote(w.Cluster))))
	b.rangeQuery("cpu", in(b.podCPUChart(w)))
	b.rangeQuery("memory", in(b.podMemoryChart(w)))
	if err := b.wait(); err != nil {
		return nil, err
	}
	if len(b.samples["owned"]) == 0 {
		return nil, ErrNotFound
	}
	first := func(name string) *float64 {
		for _, sample := range b.samples[name] {
			return number(sample.Value)
		}
		return nil
	}
	out := &PodMetrics{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Namespace: namespace, Pod: pod, Node: b.samples["owned"][0].Labels["node"],
		CPULimit: first("cpu_limit"), MemoryLimit: first("mem_limit"), Restarts: first("restarts")}
	for _, sample := range b.samples["phase"] {
		out.Phase = sample.Labels["phase"]
	}
	out.CPU = named(b.series["cpu"], "pod", 1)
	out.Memory = named(b.series["memory"], "pod", 1)
	s.remember(key, out)
	return out, nil
}
