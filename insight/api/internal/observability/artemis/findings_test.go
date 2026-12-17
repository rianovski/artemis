package artemis

import (
	"context"
	"strings"
	"testing"
)

func labelled(v float64, kv ...string) Sample {
	l := map[string]string{}
	for i := 0; i+1 < len(kv); i += 2 {
		l[kv[i]] = kv[i+1]
	}
	return Sample{Labels: l, Value: v}
}

func TestKubernetesReadsInitContainersAndDisruptionBudgets(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "kube_pod_init_container_status_waiting_reason", samples: []Sample{labelled(1, "namespace", "shop", "pod", "api-1", "container", "init-config", "reason", "ImagePullBackOff")}},
		{contains: "kube_poddisruptionbudget_status_pod_disruptions_allowed", samples: []Sample{labelled(0, "namespace", "shop", "poddisruptionbudget", "api"), labelled(1, "namespace", "shop", "poddisruptionbudget", "web")}},
		{contains: "kube_poddisruptionbudget_status_expected_pods", samples: []Sample{labelled(2, "namespace", "shop", "poddisruptionbudget", "api"), labelled(3, "namespace", "shop", "poddisruptionbudget", "web")}},
		{contains: "kube_poddisruptionbudget_status_current_healthy", samples: []Sample{labelled(1, "namespace", "shop", "poddisruptionbudget", "api"), labelled(3, "namespace", "shop", "poddisruptionbudget", "web")}},
		{contains: "kube_poddisruptionbudget_status_desired_healthy", samples: []Sample{labelled(2, "namespace", "shop", "poddisruptionbudget", "api"), labelled(2, "namespace", "shop", "poddisruptionbudget", "web")}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).Kubernetes(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Issues) != 1 || !got.Issues[0].Init || got.Issues[0].State != "waiting" || got.Issues[0].Reason != "ImagePullBackOff" || got.Issues[0].Container != "init-config" {
		t.Fatalf("issues = %+v", got.Issues)
	}
	want := PDBRow{Namespace: "shop", Name: "api", Expected: 2, CurrentHealthy: 1, DesiredHealthy: 2, DisruptionsAllowed: 0}
	if len(got.PDBs) != 2 || got.PDBs[0] != want || !got.PDBs[0].Blocking() || got.PDBs[1].Blocking() {
		t.Fatalf("pdbs = %+v", got.PDBs)
	}
	for _, expr := range f.asked {
		if (strings.Contains(expr, "poddisruptionbudget") || strings.Contains(expr, "init_container")) && !strings.Contains(expr, `artemis_pod_tags{cluster="shop-k3s",project="shop-platform"}`) {
			t.Errorf("query is not limited to the workspace: %s", expr)
		}
	}
}

func TestKubernetesReadsAutoscalers(t *testing.T) {
	hpa := func(v float64, name string, kv ...string) Sample {
		return labelled(v, append([]string{"namespace", "shop", "horizontalpodautoscaler", name}, kv...)...)
	}
	f := &fakeQuerier{instant: []rule{
		{contains: "kube_horizontalpodautoscaler_info", samples: []Sample{
			hpa(1, "web", "scaletargetref_kind", "Deployment", "scaletargetref_name", "web"),
			hpa(1, "api", "scaletargetref_kind", "Deployment", "scaletargetref_name", "api")}},
		{contains: "kube_horizontalpodautoscaler_spec_min_replicas", samples: []Sample{hpa(2, "web"), hpa(1, "api")}},
		{contains: "kube_horizontalpodautoscaler_spec_max_replicas", samples: []Sample{hpa(5, "web"), hpa(4, "api")}},
		{contains: "kube_horizontalpodautoscaler_status_current_replicas", samples: []Sample{hpa(3, "web"), hpa(4, "api")}},
		{contains: "kube_horizontalpodautoscaler_status_desired_replicas", samples: []Sample{hpa(3, "web"), hpa(6, "api")}},
		{contains: "kube_horizontalpodautoscaler_status_condition", samples: []Sample{
			hpa(1, "web", "condition", "AbleToScale", "status", "true"), hpa(1, "web", "condition", "ScalingActive", "status", "false"),
			hpa(1, "api", "condition", "ScalingLimited", "status", "true"), hpa(1, "api", "condition", "ScalingActive", "status", "unknown")}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).Kubernetes(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.HPAs) != 2 {
		t.Fatalf("hpas = %+v", got.HPAs)
	}
	api, web := got.HPAs[0], got.HPAs[1]
	if api.Name != "api" || api.TargetKind != "Deployment" || api.Min != 1 || api.Max != 4 || api.Current != 4 || api.Desired != 6 || !api.AtMaximum() ||
		api.ScalingLimited == nil || !*api.ScalingLimited || api.ScalingActive != nil || api.MetricsUnavailable() {
		t.Errorf("api = %+v", api)
	}
	if web.Name != "web" || web.AtMaximum() || !web.MetricsUnavailable() || web.CannotScale() || web.AbleToScale == nil || !*web.AbleToScale {
		t.Errorf("web = %+v", web)
	}
	for _, expr := range f.asked {
		if strings.Contains(expr, "horizontalpodautoscaler") && !strings.Contains(expr, `artemis_pod_tags{cluster="shop-k3s",project="shop-platform"}`) {
			t.Errorf("query is not limited to the workspace: %s", expr)
		}
	}
}

func TestHostsReadPressureConntrackAndBusyDisk(t *testing.T) {
	node := func(v float64) []Sample { return []Sample{labelled(v, "node", "n1")} }
	f := &fakeQuerier{instant: []rule{
		{contains: "node_pressure_memory_waiting_seconds_total", samples: node(12)},
		{contains: "node_pressure_io_waiting_seconds_total", samples: node(30)},
		{contains: "node_nf_conntrack_entries", samples: node(80)},
		{contains: "node_disk_io_time_seconds_total", samples: node(97)},
		{contains: "group by (cluster, node) (artemis_pod_tags", samples: node(1)},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).Hosts(context.Background(), demo, r)
	if err != nil || len(got.Hosts) != 1 {
		t.Fatalf("hosts = %+v, %v", got, err)
	}
	h := got.Hosts[0]
	if h.MemoryPressurePct == nil || *h.MemoryPressurePct != 12 || *h.IOPressurePct != 30 || *h.ConntrackPct != 80 || *h.DiskBusyPct != 97 {
		t.Fatalf("host = %+v", h)
	}
	for _, expr := range f.asked {
		if strings.Contains(expr, "node_pressure_") || strings.Contains(expr, "conntrack") || strings.Contains(expr, "node_disk_io_time") {
			if !strings.Contains(expr, `artemis_pod_tags{cluster="shop-k3s",project="shop-platform"}`) || !strings.Contains(expr, `cluster="shop-k3s"`) {
				t.Errorf("host query not joined to the workspace's hosts: %s", expr)
			}
		}
	}
}

func TestHostDetailReadsPressureAndConntrack(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "node_pressure_memory_waiting_seconds_total", samples: []Sample{{Value: 11}}},
		{contains: "node_pressure_io_waiting_seconds_total", samples: []Sample{{Value: 22}}},
		{contains: "node_nf_conntrack_entries", samples: []Sample{{Value: 33}}},
		{contains: "node_boot_time_seconds", samples: []Sample{labelled(1, "node", "n1")}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).HostDetailOf(context.Background(), demo, r, "n1")
	if err != nil {
		t.Fatal(err)
	}
	if got.MemoryPressurePct == nil || *got.MemoryPressurePct != 11 || *got.IOPressurePct != 22 || *got.ConntrackPct != 33 {
		t.Fatalf("detail = %+v", got)
	}
	for _, expr := range f.asked {
		if (strings.Contains(expr, "conntrack") || strings.Contains(expr, "node_pressure_memory") || strings.Contains(expr, "node_pressure_io")) && !strings.Contains(expr, `node="n1"`) {
			t.Errorf("query is not pinned to the node: %s", expr)
		}
	}
}

func TestFlowsCarryRetransmitsOnlyWhenSent(t *testing.T) {
	sample := func(src string, v float64) Sample {
		return Sample{Labels: map[string]string{"src_pod": src, "remote_pod": "", "remote_service": "shop/inventory", "role": "client"}, Value: v}
	}
	f := &fakeQuerier{instant: []rule{
		{contains: "max(unified_pixie_flows_query_success", samples: []Sample{{Value: 1}}},
		{contains: `unified_pixie_conn_retransmits_30s{cluster="shop-k3s"}[5m]), "namespace", "$1", "src_namespace"`, samples: []Sample{sample("shop/orders-1", 90)}},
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
			if fl.RetransmitsPerSec == nil || *fl.RetransmitsPerSec != 3 {
				t.Errorf("orders retransmits = %v", fl.RetransmitsPerSec)
			}
		case "shop/billing-1":
			if fl.RetransmitsPerSec != nil {
				t.Errorf("billing has no series, got %v", *fl.RetransmitsPerSec)
			}
		}
	}
}
