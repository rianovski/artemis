package artemis

import (
	"context"
	"strings"
	"testing"
)

func TestSecurityAndNetworkStayInTheWorkspace(t *testing.T) {
	f := &fakeQuerier{}
	r, _ := ParseRange("1h")
	s := NewService(f)
	if _, err := s.Security(context.Background(), demo, r); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Network(context.Background(), demo, r); err != nil {
		t.Fatal(err)
	}
	scoped := []string{
		`artemis_pod_tags{cluster="shop-k3s",project="shop-platform"}`,
		`node_boot_time_seconds{cluster="shop-k3s",project="shop-platform"}`,
	}
	// Agent series carry the cluster only; cluster-wide answers are gated on
	// the workspace having pods there (artemis_pod_tags).
	// The hub's one vulnerability matcher: when its feeds and last match
	// were, the same for every workspace and naming none.
	hubStatus := []string{"min(last_over_time(artemis_vulndb_updated_timestamp_seconds[25m]))", "max(last_over_time(artemis_vulns_match_timestamp_seconds[25m]))", lastMatchExpr}
	for _, expr := range f.asked {
		ok := strings.Contains(expr, `project="shop-platform"`) || contains(hubStatus, expr)
		for _, s := range scoped {
			ok = ok || strings.Contains(expr, s)
		}
		if !ok {
			t.Errorf("query is not limited to the workspace: %s", expr)
		}
		// Host processes count only on hosts the workspace owns.
		if strings.Contains(expr, `namespace=""`) && strings.Contains(expr, "tetragon") && !strings.Contains(expr, "node_boot_time_seconds") {
			t.Errorf("host events not limited to the workspace's own hosts: %s", expr)
		}
		// Namespaced detail goes through the workspace's namespaces.
		if strings.Contains(expr, `namespace!=""`) && !strings.Contains(expr, "artemis_pod_tags") {
			t.Errorf("namespaced query not joined to the workspace's namespaces: %s", expr)
		}
	}
}

func TestSecurityTotals(t *testing.T) {
	vuln := func(workload, container string, v float64) Sample {
		return Sample{Labels: map[string]string{"namespace": "artemis-demo", "workload": workload, "workload_kind": "deployment", "workload_container_name": container}, Value: v}
	}
	f := &fakeQuerier{instant: []rule{
		{contains: "kubescape_vulnerabilities_total_workload_critical", samples: []Sample{vuln("orders", "app", 3), vuln("orders", "sidecar", 1), vuln("redis", "redis", 2)}},
		{contains: "kubescape_vulnerabilities_total_workload_high", samples: []Sample{vuln("redis", "redis", 9)}},
		// Cluster-wide objects one by one: Kubernetes' own defaults count out.
		{contains: `artemis_posture_control_failed{cluster="shop-k3s",namespace=""}`, samples: []Sample{
			{Labels: map[string]string{"workload": "ops-all", "workload_kind": "ClusterRole", "control": "AE-203", "severity": "high"}, Value: 1},
			{Labels: map[string]string{"workload": "ops-all", "workload_kind": "ClusterRole", "control": "AE-204", "severity": "medium"}, Value: 1},
			{Labels: map[string]string{"workload": "rbac-users", "workload_kind": "ClusterRoleBinding", "control": "AE-201", "severity": "high"}, Value: 1},
			{Labels: map[string]string{"workload": "system:public-info-viewer", "workload_kind": "ClusterRoleBinding", "control": "AE-202", "severity": "critical"}, Value: 1},
			{Labels: map[string]string{"workload": "edit", "workload_kind": "ClusterRole", "control": "AE-204", "severity": "medium"}, Value: 1},
		}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).Security(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if got.Vulnerabilities.Critical != 6 || got.Vulnerabilities.High != 9 || got.ClusterFindings != (SeverityCounts{High: 2, Medium: 1}) {
		t.Fatalf("totals = %+v cluster %+v", got.Vulnerabilities, got.ClusterFindings)
	}
	if len(got.Workloads) != 2 || got.Workloads[0].Workload != "orders" || strings.Join(got.Workloads[0].Containers, ",") != "app,sidecar" {
		t.Fatalf("workloads = %+v", got.Workloads)
	}
}
