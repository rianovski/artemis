package artemis

import (
	"context"
	"fmt"
	"math"
	"strings"
	"time"
)

// A workload that sends out far more than it ever did (SN-003). The agent
// reports what each pair of ends sent as an amount per 30 seconds, whatever
// its own interval, and leaves out a pair that was quiet. The amount sent in a
// window is therefore the sum of the samples over the number of reports the
// agent made in it, not the average of the samples that exist.

const (
	// siemSentFloor is the least a workload must send in one window.
	siemSentFloor = 1 << 30
	// siemSentTimes is how many times its busiest window it must be.
	siemSentTimes = 5
	// siemSentHistory is what it is compared with: a day longer than a week,
	// so that a weekly export is compared with the one before it.
	siemSentHistory = 8 * 24 * time.Hour
	siemSentMetric  = "unified_pixie_conn_bytes_sent_30s"
	siemOutside     = `remote_service=~"external|unresolved"`
)

type sentWorkload struct {
	target siemTarget
	bytes  float64
	pods   float64
	pod    string // the pod that sent the most
	most   float64
}

// sentByWorkload adds a per-pod answer up per workload.
func sentByWorkload(samples []Sample) map[siemTarget]*sentWorkload {
	out := map[siemTarget]*sentWorkload{}
	for _, s := range samples {
		t, pod, ok := flowTarget(s.Labels)
		if !ok || math.IsNaN(s.Value) || s.Value <= 0 {
			continue
		}
		w := out[t]
		if w == nil {
			w = &sentWorkload{target: t}
			out[t] = w
		}
		w.bytes += s.Value
		w.pods++
		if s.Value > w.most {
			w.pod, w.most = pod, s.Value
		}
	}
	return out
}

// sentMore are the workloads that sent at least siemSentFloor out of the
// cluster in the window, and siemSentTimes more than in any window of the week
// before. A workload is judged once it has been watched for a week.
func (e *siemEngine) sentMore(ctx context.Context, r *SiemDetectionRule, scope siemScope, win siemWindow) ([]siemHit, error) {
	if e.metrics == nil {
		return nil, nil
	}
	span := win.End.Sub(win.Start)
	read := func(q string, at time.Time) ([]Sample, error) {
		rctx, cancel := readCtx(ctx)
		defer cancel()
		return e.metrics.Query(rctx, q, at)
	}
	sel, err := flowSelectorOf(siemSentMetric, scope, `role="client"`, siemOutside)
	if err != nil {
		return nil, err
	}
	sums, err := read(fmt.Sprintf("sum by (cluster, src_namespace, src_pod) (sum_over_time(%s[%s]))", sel, promDuration(span)), win.End)
	if err != nil {
		return nil, err
	}
	now := sentByWorkload(sums)
	if len(now) == 0 {
		return nil, nil
	}
	beats, err := read(fmt.Sprintf("max by (cluster) (count_over_time(unified_pixie_flows_query_success[%s]))", promDuration(span)), win.End)
	if err != nil {
		return nil, err
	}
	// scale turns a cluster's sums into bytes per window.
	scale := map[string]float64{}
	for _, b := range beats {
		if b.Value > 0 {
			scale[b.Labels["cluster"]] = span.Seconds() / flowWindow / b.Value
		}
	}
	hits := []siemHit{}
	for t, w := range now {
		sent := w.bytes * scale[t.Cluster]
		if sent < siemSentFloor {
			continue
		}
		one := siemScope{Cluster: t.Cluster, Namespaces: []string{t.Namespace}}
		known, err := e.flowTargets(ctx, one, win.End.Add(-siemLearning-6*time.Hour), win.End.Add(-siemLearning))
		if err != nil {
			return nil, err
		}
		if !hasTarget(known, t) {
			continue
		}
		own, err := flowSelectorOf(siemSentMetric, one, `role="client"`, siemOutside)
		if err != nil {
			return nil, err
		}
		before, err := read(fmt.Sprintf("max_over_time((sum by (cluster, src_namespace, src_pod) (sum_over_time(%s[%s])))[%s:%s])",
			own, promDuration(span), promDuration(siemSentHistory), promDuration(span)), win.Start)
		if err != nil {
			return nil, err
		}
		// Pods come and go within a week: the busiest one's window, times the
		// pods there are now, rather than the sum of all that ever ran.
		usual := 0.0
		if b := sentByWorkload(before)[t]; b != nil {
			usual = b.most * w.pods * scale[t.Cluster]
		}
		if sent < siemSentTimes*usual {
			continue
		}
		h := t.hit(r, win.End)
		h.Pod = w.pod
		past := "it sent nothing there in the week before"
		if usual > 0 {
			past = "at most " + bytesText(usual) + " in the week before"
		}
		h.Line = fmt.Sprintf("%s/%s sent %s out of the cluster in %d minutes; %s", t.Namespace, t.Workload, bytesText(sent), int(span.Minutes()), past)
		hits = append(hits, h)
	}
	return hits, nil
}

func hasTarget(list []siemTarget, t siemTarget) bool {
	for _, one := range list {
		if one == t {
			return true
		}
	}
	return false
}

// flowTarget is the workload and pod a connection metric is about.
func flowTarget(labels map[string]string) (siemTarget, string, bool) {
	// src_pod is namespace/pod.
	_, pod, ok := strings.Cut(labels["src_pod"], "/")
	if !ok {
		pod = labels["src_pod"]
	}
	src, _ := siemSourceOf("network")
	t, ok := src.targetOf(map[string]string{"cluster": labels["cluster"], "namespace": labels["src_namespace"], "pod": pod})
	return t, pod, ok
}

func bytesText(v float64) string {
	units := []string{"B", "KiB", "MiB", "GiB", "TiB"}
	i := 0
	for v >= 1024 && i < len(units)-1 {
		v /= 1024
		i++
	}
	if v < 10 && i > 0 {
		return fmt.Sprintf("%.1f %s", v, units[i])
	}
	return fmt.Sprintf("%.0f %s", v, units[i])
}
