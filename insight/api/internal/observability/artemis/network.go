package artemis

import (
	"context"
	"fmt"
	"sort"
	"strings"
	"time"
)

// Phase 5: network. Pod traffic and interface errors come from cAdvisor;
// HTTP seen on the wire without an SDK comes from Pixie, whose pod label is
// "namespace/pod" and is reduced to the pod name before the workspace join.

// PodTraffic is one pod's network use.
type PodTraffic struct {
	Namespace  string   `json:"namespace"`
	Pod        string   `json:"pod"`
	RxBps      *float64 `json:"rx_bytes_per_sec"`
	TxBps      *float64 `json:"tx_bytes_per_sec"`
	ErrorsPS   *float64 `json:"errors_per_sec"`
	HTTPRPS    *float64 `json:"http_rps"`
	HTTPErrPct *float64 `json:"http_error_pct"`
	HTTPMeanMs *float64 `json:"http_mean_ms"`
}

// Network is the network page.
type Network struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	RxBps       *float64      `json:"rx_bytes_per_sec"`
	TxBps       *float64      `json:"tx_bytes_per_sec"`
	ErrorsPS    *float64      `json:"errors_per_sec"`
	HTTPStatus  []NameCount   `json:"http_status"`
	Pods        []PodTraffic  `json:"pods"`
	Receive     []NamedSeries `json:"receive"`
	Transmit    []NamedSeries `json:"transmit"`
	// Pending names the parts still being read: traffic (the charts).
	Pending []string `json:"pending,omitempty"`
}

// pixieWindow is the rolling window Pixie's HTTP gauges count over.
const pixieWindow = 30.0

func pixieInPods(w Workspace, expr string) string {
	return inPods(w, fmt.Sprintf(`label_replace(%s, "pod", "$1", "pod", ".*/(.+)")`, expr))
}

func (s *Service) Network(ctx context.Context, w Workspace, r Range) (*Network, error) {
	key := "network|" + w.Key() + "|" + r.Key
	// Shared, not kept warm (shared.go): a 5 s cache made each beat of the
	// page a cold 2-17 s read on DemoShop (2026-12-10).
	value, err := s.shared(withoutWarming(ctx), key, r, func(ctx context.Context) (any, error) { return s.networkRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*Network), nil
}

func (s *Service) networkRead(ctx context.Context, w Workspace, r Range) (*Network, error) {
	current := 5 * time.Minute
	sel := containerNetSelector(w)
	by := "cluster, namespace, pod"
	podRate := func(metric string, window time.Duration) string {
		return inPods(w, fmt.Sprintf("sum by (%s) (%s)", by, rateExpr(metric, sel, window)))
	}
	errorsRate := fmt.Sprintf("(%s) + (%s)", podRate("container_network_receive_errors_total", current), podRate("container_network_transmit_errors_total", current))
	pixieSel := fmt.Sprintf(`{cluster=%s,pod!=""}`, quote(w.Cluster))
	requests := pixieInPods(w, fmt.Sprintf("sum by (%s, http_status) (unified_pixie_http_requests_30s%s)", by, pixieSel))
	b := s.newBatch(ctx, r)
	b.instant("rx", podRate("container_network_receive_bytes_total", current))
	b.instant("tx", podRate("container_network_transmit_bytes_total", current))
	b.instant("errors", errorsRate)
	b.instant("http", requests)
	// Mean latency weighted by each status's request count.
	b.instant("http_latency", pixieInPods(w, fmt.Sprintf("sum by (%s) (unified_pixie_http_latency_mean_seconds_30s%s * ignoring(__name__) unified_pixie_http_requests_30s%s) / sum by (%s) (unified_pixie_http_requests_30s%s)",
		by, pixieSel, pixieSel, by, pixieSel)))
	// The charts read the range, 4 s over a week and 15 over a month; the
	// numbers and the table read five minutes and are shown meanwhile.
	charts := s.newBatch(ctx, r)
	charts.rangeQuery("rx", podRate("container_network_receive_bytes_total", r.Window))
	charts.rangeQuery("tx", podRate("container_network_transmit_bytes_total", r.Window))
	if err := b.wait(); err != nil {
		return nil, err
	}
	index := func(name string) map[string]float64 {
		m := map[string]float64{}
		for _, sample := range b.samples[name] {
			m[podKey(sample.Labels)] += sample.Value
		}
		return m
	}
	rx, tx, errs, latency := index("rx"), index("tx"), index("errors"), index("http_latency")
	httpTotal, httpErr := map[string]float64{}, map[string]float64{}
	statuses := map[string]float64{}
	for _, sample := range b.samples["http"] {
		k := podKey(sample.Labels)
		httpTotal[k] += sample.Value
		status := sample.Labels["http_status"]
		if len(status) == 3 && status[0] >= '5' {
			httpErr[k] += sample.Value
		}
		if status != "" {
			statuses[status] += sample.Value / pixieWindow
		}
	}
	out := &Network{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), HTTPStatus: []NameCount{}, Pods: []PodTraffic{}}
	pods := map[string]PodTraffic{}
	for _, list := range [][]Sample{b.samples["rx"], b.samples["tx"], b.samples["http"]} {
		for _, sample := range list {
			k := podKey(sample.Labels)
			if _, ok := pods[k]; ok || sample.Labels["pod"] == "" {
				continue
			}
			row := PodTraffic{Namespace: sample.Labels["namespace"], Pod: sample.Labels["pod"], RxBps: lookup(rx, k), TxBps: lookup(tx, k), ErrorsPS: lookup(errs, k)}
			if total, ok := httpTotal[k]; ok {
				row.HTTPRPS = number(total / pixieWindow)
				if total > 0 {
					row.HTTPErrPct = number(100 * httpErr[k] / total)
				}
				row.HTTPMeanMs = scaled(lookup(latency, k), 1000)
			}
			pods[k] = row
		}
	}
	var sumRx, sumTx, sumErr float64
	for _, row := range pods {
		out.Pods = append(out.Pods, row)
		if row.RxBps != nil {
			sumRx += *row.RxBps
		}
		if row.TxBps != nil {
			sumTx += *row.TxBps
		}
		if row.ErrorsPS != nil {
			sumErr += *row.ErrorsPS
		}
	}
	if len(rx) > 0 {
		out.RxBps, out.TxBps, out.ErrorsPS = number(sumRx), number(sumTx), number(sumErr)
	}
	traffic := func(p PodTraffic) float64 {
		v := 0.0
		if p.RxBps != nil {
			v += *p.RxBps
		}
		if p.TxBps != nil {
			v += *p.TxBps
		}
		return v
	}
	sort.Slice(out.Pods, func(i, j int) bool { return traffic(out.Pods[i]) > traffic(out.Pods[j]) })
	for status, rps := range statuses {
		out.HTTPStatus = append(out.HTTPStatus, NameCount{Name: status, Count: rps})
	}
	sort.Slice(out.HTTPStatus, func(i, j int) bool { return out.HTTPStatus[i].Name < out.HTTPStatus[j].Name })
	soFar := *out
	soFar.Receive, soFar.Transmit, soFar.Pending = []NamedSeries{}, []NamedSeries{}, []string{"traffic"}
	publishPart(ctx, &soFar)
	if err := charts.wait(); err != nil {
		return nil, err
	}
	out.Receive = named(topSeries(charts.series["rx"], chartPods), "pod", 1)
	out.Transmit = named(topSeries(charts.series["tx"], chartPods), "pod", 1)
	return out, nil
}

func containerNetSelector(w Workspace) string {
	return fmt.Sprintf(`{cluster=%s,component="cadvisor",interface!="lo"}`, quote(w.Cluster))
}

// DNS: the node agent's network capture counts each pod's DNS queries per
// answer code over 30 second windows, client side, and labels the pod
// "namespace/pod" like the other capture series. Nothing is returned until the
// agent sends them.

// DNSPod is one pod's DNS use, averaged over the last 5 minutes.
type DNSPod struct {
	Namespace string `json:"namespace"`
	Pod       string `json:"pod"`
	// RequestsPS is queries per second; the shares below are of those queries.
	RequestsPS *float64 `json:"requests_per_sec"`
	// ErrorPct is SERVFAIL, REFUSED, FORMERR and NOTIMP: the resolver failed.
	ErrorPct *float64 `json:"error_pct"`
	// NXDomainPct is names that do not exist, often a search-domain artefact.
	NXDomainPct *float64 `json:"nxdomain_pct"`
	TimeoutsPS  *float64 `json:"timeouts_per_sec"`
	MeanMs      *float64 `json:"mean_latency_ms"`
}

// DNS is the DNS tab of the Network page.
type DNS struct {
	Workspace   Workspace `json:"workspace"`
	Range       string    `json:"range"`
	GeneratedAt time.Time `json:"generated_at"`
	// Available is false while no pod of the workspace has sent DNS series.
	Available bool     `json:"available"`
	Pods      []DNSPod `json:"pods"`
}

// dnsFailureCodes are the answer codes that mean the resolver failed.
var dnsFailureCodes = map[string]bool{"SERVFAIL": true, "REFUSED": true, "FORMERR": true, "NOTIMP": true}

// dnsSummary turns a pod's counts per answer code into the page's numbers.
func dnsSummary(byCode map[string]float64) (rps float64, errPct, nxPct *float64) {
	var failed, nx float64
	for code, v := range byCode {
		rps += v
		switch {
		case dnsFailureCodes[code]:
			failed += v
		case code == "NXDOMAIN":
			nx += v
		}
	}
	if rps > 0 {
		errPct, nxPct = number(100*failed/rps), number(100*nx/rps)
	}
	return rps, errPct, nxPct
}

// dnsSelector matches the capture series of a cluster; the pod label is
// "namespace/pod".
func dnsSelector(w Workspace, extra ...string) string {
	labels := append([]string{"cluster=" + quote(w.Cluster), `pod!=""`}, extra...)
	return "{" + strings.Join(labels, ",") + "}"
}

// DNSOf is read through shared (shared.go).
func (s *Service) DNSOf(ctx context.Context, w Workspace, r Range) (*DNS, error) {
	key := "dns|" + w.Key() + "|" + r.Key
	value, err := s.shared(ctx, key, r, func(ctx context.Context) (any, error) { return s.dNSOfRead(ctx, w, r) })
	if err != nil {
		return nil, err
	}
	return value.(*DNS), nil
}

func (s *Service) dNSOfRead(ctx context.Context, w Workspace, r Range) (*DNS, error) {
	by := "cluster, namespace, pod"
	sel := dnsSelector(w)
	avg := func(metric, group string) string {
		return pixieInPods(w, fmt.Sprintf("sum by (%s) (avg_over_time(%s%s[5m]))", group, metric, sel))
	}
	b := s.newBatch(ctx, r)
	b.instant("requests", avg("unified_dns_requests_30s", by+", rcode"))
	b.instant("timeouts", avg("unified_dns_timeouts_30s", by))
	b.instant("latency", pixieInPods(w, fmt.Sprintf("avg by (%s) (avg_over_time(unified_dns_latency_mean_seconds_30s%s[5m]))", by, sel)))
	if err := b.wait(); err != nil {
		return nil, err
	}
	out := &DNS{Workspace: w, Range: r.Key, GeneratedAt: b.at.UTC(), Pods: []DNSPod{}}
	codes := map[string]map[string]float64{}
	pods := map[string]*DNSPod{}
	touch := func(l map[string]string) *DNSPod {
		k := podKey(l)
		if pods[k] == nil {
			pods[k] = &DNSPod{Namespace: l["namespace"], Pod: l["pod"]}
		}
		return pods[k]
	}
	for _, sample := range b.samples["requests"] {
		k := podKey(sample.Labels)
		if codes[k] == nil {
			codes[k] = map[string]float64{}
		}
		codes[k][strings.ToUpper(sample.Labels["rcode"])] += sample.Value / pixieWindow
		touch(sample.Labels)
	}
	for _, sample := range b.samples["timeouts"] {
		touch(sample.Labels).TimeoutsPS = number(sample.Value / pixieWindow)
	}
	for _, sample := range b.samples["latency"] {
		touch(sample.Labels).MeanMs = number(sample.Value * 1000)
	}
	for k, pod := range pods {
		if byCode, ok := codes[k]; ok {
			rps, errPct, nxPct := dnsSummary(byCode)
			pod.RequestsPS, pod.ErrorPct, pod.NXDomainPct = number(rps), errPct, nxPct
		}
		out.Pods = append(out.Pods, *pod)
	}
	out.Available = len(out.Pods) > 0
	value := func(v *float64) float64 {
		if v == nil {
			return 0
		}
		return *v
	}
	// Worst first: resolver failures, then unanswered queries, then volume.
	sort.Slice(out.Pods, func(i, j int) bool {
		a, c := out.Pods[i], out.Pods[j]
		if x, y := value(a.ErrorPct), value(c.ErrorPct); x != y {
			return x > y
		}
		if x, y := value(a.TimeoutsPS), value(c.TimeoutsPS); x != y {
			return x > y
		}
		if x, y := value(a.RequestsPS), value(c.RequestsPS); x != y {
			return x > y
		}
		return a.Namespace+"/"+a.Pod < c.Namespace+"/"+c.Pod
	})
	return out, nil
}
