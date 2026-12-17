package artemis

import (
	"context"
	"math"
	"strings"
	"testing"
	"time"
)

func dnsSample(v float64, pod, rcode string) Sample {
	return labelled(v, "namespace", "shop", "pod", pod, "rcode", rcode)
}

func TestFlowsCarryFailedConnectsOnlyWhenSent(t *testing.T) {
	sample := func(src string, v float64) Sample {
		return Sample{Labels: map[string]string{"src_pod": src, "remote_pod": "", "remote_service": "shop/inventory", "role": "client"}, Value: v}
	}
	f := &fakeQuerier{instant: []rule{
		{contains: `unified_pixie_conn_connect_failed_30s{cluster="shop-k3s"}[5m]), "namespace", "$1", "src_namespace"`, samples: []Sample{sample("shop/orders-1", 60)}},
		{contains: `unified_pixie_conn_bytes_sent_30s{cluster="shop-k3s"}[5m]), "namespace", "$1", "src_namespace"`, samples: []Sample{sample("shop/orders-1", 300), sample("shop/billing-1", 30)}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).NetworkFlowsOf(context.Background(), demo, r)
	if err != nil || len(got.Flows) != 2 {
		t.Fatalf("flows = %+v, %v", got, err)
	}
	for _, fl := range got.Flows {
		switch fl.Source {
		case "shop/orders-1":
			if fl.ConnectFailedPerSec == nil || *fl.ConnectFailedPerSec != 2 {
				t.Errorf("orders failed connects = %v", fl.ConnectFailedPerSec)
			}
		case "shop/billing-1":
			if fl.ConnectFailedPerSec != nil {
				t.Errorf("billing has no series, got %v", *fl.ConnectFailedPerSec)
			}
		}
	}
}

func TestDNSReadsSharesAndStaysEmptyWithoutSeries(t *testing.T) {
	r, _ := ParseRange("1h")
	empty, err := NewService(&fakeQuerier{}).DNSOf(context.Background(), demo, r)
	if err != nil || empty.Available || len(empty.Pods) != 0 {
		t.Fatalf("no series must read as empty, not an error: %+v, %v", empty, err)
	}
	f := &fakeQuerier{instant: []rule{
		{contains: "unified_dns_requests_30s", samples: []Sample{
			dnsSample(210, "api-1", "NOERROR"), dnsSample(20, "api-1", "SERVFAIL"), dnsSample(60, "api-1", "NXDOMAIN"), dnsSample(10, "api-1", "REFUSED"),
			dnsSample(30, "web-1", "NOERROR")}},
		{contains: "unified_dns_timeouts_30s", samples: []Sample{labelled(15, "namespace", "shop", "pod", "api-1")}},
		{contains: "unified_dns_latency_mean_seconds_30s", samples: []Sample{labelled(0.02, "namespace", "shop", "pod", "web-1")}},
	}}
	got, err := NewService(f).DNSOf(context.Background(), demo, r)
	if err != nil || !got.Available || len(got.Pods) != 2 {
		t.Fatalf("dns = %+v, %v", got, err)
	}
	api, web := got.Pods[0], got.Pods[1]
	if api.Pod != "api-1" || math.Abs(*api.RequestsPS-10) > 1e-9 || api.TimeoutsPS == nil || *api.TimeoutsPS != 0.5 {
		t.Fatalf("api = %+v", api)
	}
	// 30 of 300 queries failed at the resolver, 60 of 300 were NXDOMAIN.
	if math.Abs(*api.ErrorPct-10) > 1e-9 || math.Abs(*api.NXDomainPct-20) > 1e-9 || api.MeanMs != nil {
		t.Fatalf("api shares = %v %v", *api.ErrorPct, *api.NXDomainPct)
	}
	if web.Pod != "web-1" || *web.ErrorPct != 0 || web.TimeoutsPS != nil || web.MeanMs == nil || *web.MeanMs != 20 {
		t.Fatalf("web = %+v", web)
	}
	for _, expr := range f.asked {
		if strings.Contains(expr, "unified_dns") && !strings.Contains(expr, `artemis_pod_tags{cluster="shop-k3s",project="shop-platform"}`) {
			t.Errorf("query is not limited to the workspace: %s", expr)
		}
	}
}

func TestPodDetailCarriesOOMKillsAndDNSOnlyWhenSent(t *testing.T) {
	r, _ := ParseRange("1h")
	base := []rule{
		{contains: "group by (cluster, namespace, pod, node) (artemis_pod_tags", samples: []Sample{labelled(1, "node", "n1")}},
		{contains: "kube_pod_container_info", samples: []Sample{labelled(1, "container", "web", "image_spec", "x"), labelled(1, "container", "sidecar", "image_spec", "y")}},
	}
	plain, err := NewService(&fakeQuerier{instant: base}).PodDetailOf(context.Background(), demo, r, "shop", "web-1")
	if err != nil {
		t.Fatal(err)
	}
	if plain.DNS != nil || plain.Containers[0].OOMKills != nil || plain.Containers[1].OOMKills != nil {
		t.Fatalf("nothing sent, yet oom/dns present: %+v", plain)
	}
	f := &fakeQuerier{instant: append([]rule{
		{contains: "container_oom_events_total", samples: []Sample{labelled(2, "container", "web")}},
		{contains: "unified_dns_requests_30s", samples: []Sample{labelled(270, "rcode", "NOERROR"), labelled(30, "rcode", "SERVFAIL")}},
		{contains: "unified_dns_timeouts_30s", samples: []Sample{{Value: 30}}},
	}, base...)}
	got, err := NewService(f).PodDetailOf(context.Background(), demo, r, "shop", "web-1")
	if err != nil {
		t.Fatal(err)
	}
	var web, sidecar ContainerDetail
	for _, c := range got.Containers {
		if c.Name == "web" {
			web = c
		} else {
			sidecar = c
		}
	}
	if web.OOMKills == nil || *web.OOMKills != 2 || sidecar.OOMKills != nil {
		t.Fatalf("oom kills: web %v sidecar %v", web.OOMKills, sidecar.OOMKills)
	}
	if got.DNS == nil || *got.DNS.RequestsPS != 10 || *got.DNS.ErrorPct != 10 || *got.DNS.TimeoutsPS != 1 {
		t.Fatalf("dns = %+v", got.DNS)
	}
	for _, expr := range f.asked {
		if (strings.Contains(expr, "container_oom_events_total") || strings.Contains(expr, "unified_dns")) && !strings.Contains(expr, `namespace="shop"`) {
			t.Errorf("query is not pinned to the pod: %s", expr)
		}
	}
}

func TestKubernetesReadsOOMEvents(t *testing.T) {
	r, _ := ParseRange("1h")
	f := &fakeQuerier{instant: []rule{
		{contains: "container_oom_events_total", samples: []Sample{labelled(1, "namespace", "shop", "pod", "web-1", "container", "web"), labelled(3, "namespace", "shop", "pod", "web-2", "container", "web")}},
	}}
	got, err := NewService(f).Kubernetes(context.Background(), demo, r)
	if err != nil || len(got.OOMEvents) != 2 || got.OOMEvents[0].Pod != "web-2" || got.OOMEvents[0].Kills != 3 {
		t.Fatalf("oom events = %+v, %v", got, err)
	}
	empty, err := NewService(&fakeQuerier{}).Kubernetes(context.Background(), demo, r)
	if err != nil || empty.OOMEvents == nil || len(empty.OOMEvents) != 0 {
		t.Fatalf("no series must give an empty list: %+v, %v", empty.OOMEvents, err)
	}
	for _, expr := range f.asked {
		if strings.Contains(expr, "container_oom_events_total") && !strings.Contains(expr, `artemis_pod_tags{cluster="shop-k3s",project="shop-platform"}`) {
			t.Errorf("query is not limited to the workspace: %s", expr)
		}
	}
}

func TestHealthReportsOOMKillsThatLeftNoTermination(t *testing.T) {
	in := healthInputs()
	in.Workloads = &Workloads{Pods: []PodRow{{Namespace: "shop", Pod: "web-1", Phase: "Running", Owner: "web"}, {Namespace: "shop", Pod: "job-1", Phase: "Running", Owner: "job"}}}
	in.Kubernetes = &Kubernetes{
		Issues: []ContainerIssue{{Namespace: "shop", Pod: "job-1", Container: "main", State: "terminated", Reason: "OOMKilled", At: timePtr(healthNow.Add(-10 * time.Minute))}},
		OOMEvents: []ContainerOOM{
			{Namespace: "shop", Pod: "web-1", Container: "nginx", Kills: 3},
			{Namespace: "shop", Pod: "job-1", Container: "main", Kills: 1},
		},
	}
	h := BuildHealth(in)
	web := issueFor(t, h, "workload", "web")
	if len(web.Signals) != 1 || web.Signals[0].Reason != "oom_kill_process" || web.Signals[0].Source != "container" || web.Signals[0].Severity != HealthWarning || web.Signals[0].Ref != "web-1" {
		t.Fatalf("web = %+v", web.Signals)
	}
	job := issueFor(t, h, "workload", "job")
	if len(job.Signals) != 1 || job.Signals[0].Reason != "terminated:OOMKilled" {
		t.Fatalf("a container that was itself OOMKilled is reported once, by its termination: %+v", job.Signals)
	}
}

func TestHealthReportsFailingDNSOnlyWhenWorthJudging(t *testing.T) {
	in := healthInputs()
	in.Workloads = &Workloads{Pods: []PodRow{{Namespace: "shop", Pod: "api-1", Phase: "Running", Owner: "api"}}}
	in.DNS = &DNS{Available: true, Pods: []DNSPod{
		{Namespace: "shop", Pod: "api-1", RequestsPS: f64(5), ErrorPct: f64(12), NXDomainPct: f64(40)},
		{Namespace: "shop", Pod: "quiet-1", RequestsPS: f64(0.05), ErrorPct: f64(100)},
		{Namespace: "shop", Pod: "nx-1", RequestsPS: f64(20), ErrorPct: f64(0), NXDomainPct: f64(80)},
		{Namespace: "shop", Pod: "slow-1", TimeoutsPS: f64(1)},
	}}
	h := BuildHealth(in)
	api := issueFor(t, h, "workload", "api")
	if api.Signals[0].Reason != "dns_failing" || api.Signals[0].Source != "network" || api.Signals[0].Severity != HealthWarning {
		t.Fatalf("api = %+v", api.Signals)
	}
	issueFor(t, h, "pod", "slow-1")
	if len(h.Issues) != 2 {
		t.Fatalf("a quiet pod and plain NXDOMAIN must not raise issues: %+v", h.Issues)
	}
	if s := sourceFor(t, h, "dns"); s.Status != "ok" || s.Checked != 4 || s.Found != 2 {
		t.Fatalf("dns source = %+v", s)
	}
	for _, source := range BuildHealth(healthInputs()).Sources {
		if source.Key == "dns" {
			t.Fatal("DNS is not a source until the agent sends it")
		}
	}
}

func TestNewMonitorTemplatesAreScopedToTheWorkspace(t *testing.T) {
	for _, key := range []string{"container_oom_kills", "dns_timeouts"} {
		tpl, ok := monitorTemplate(key)
		if !ok {
			t.Fatalf("%s is not a template", key)
		}
		expr := tpl.expr(demo, Monitor{})
		if !strings.Contains(expr, `artemis_pod_tags{cluster="shop-k3s",project="shop-platform"}`) {
			t.Errorf("%s is not limited to the workspace: %s", key, expr)
		}
	}
	oom, _ := monitorTemplate("container_oom_kills")
	if oom.DefaultCritical != 1 || oom.DefaultWarn != nil || oom.DefaultFor != 0 || !strings.Contains(oom.expr(demo, Monitor{}), "[5m]") {
		t.Errorf("container_oom_kills = %+v", oom)
	}
	dns, _ := monitorTemplate("dns_timeouts")
	if dns.DefaultWarn == nil || *dns.DefaultWarn != 0.2 || dns.DefaultCritical != 1 || dns.DefaultFor != 10 {
		t.Errorf("dns_timeouts = %+v", dns)
	}
}
