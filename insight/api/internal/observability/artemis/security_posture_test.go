package artemis

import (
	"context"
	"strings"
	"testing"
)

func TestKubernetesDefaultsAreMatchedByKindNameAndControl(t *testing.T) {
	for _, c := range []struct {
		kind, name, control string
		want                bool
	}{
		{"ClusterRoleBinding", "system:public-info-viewer", "AE-202", true},
		{"ClusterRoleBinding", "system:discovery", "AE-202", true},
		{"ClusterRole", "admin", "AE-204", true},
		{"ClusterRole", "edit", "AE-204", true},
		// Another control on a default object is still a finding.
		{"ClusterRole", "admin", "AE-203", false},
		// Same name, other kind: someone's binding called "admin".
		{"ClusterRoleBinding", "admin", "AE-204", false},
		// Anonymous access bound by anyone else stays critical.
		{"ClusterRoleBinding", "anon-read", "AE-202", false},
		{"ClusterRoleBinding", "rbac-lab-users", "AE-201", false},
	} {
		if got := KubernetesDefault(c.kind, c.name, c.control); got != c.want {
			t.Errorf("KubernetesDefault(%s, %s, %s) = %v, want %v", c.kind, c.name, c.control, got, c.want)
		}
	}
}

func TestClusterFindingsShowKubernetesDefaultsLastAsInfo(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "artemis_posture_control_failed", samples: []Sample{
			{Labels: map[string]string{"workload": "system:public-info-viewer", "workload_kind": "ClusterRoleBinding", "control": "AE-202", "severity": "critical"}, Value: 1},
			{Labels: map[string]string{"workload": "ops-all", "workload_kind": "ClusterRole", "control": "AE-204", "severity": "medium"}, Value: 1},
		}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).ClusterFindingsOf(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 2 || got[0].Object != "ops-all" || got[0].Default {
		t.Fatalf("findings = %+v", got)
	}
	if d := got[1]; !d.Default || d.Severity != "info" || d.Key != "control||system:public-info-viewer|AE-202" {
		t.Fatalf("default = %+v", d)
	}
}

func posture(ns, workload, control, severity string) PostureFailure {
	return PostureFailure{Namespace: ns, Workload: workload, Kind: "Deployment", Control: control, Severity: severity}
}

func TestSecurityChecksGroupWorkloadsByControl(t *testing.T) {
	p := &PostureFailures{Titles: map[string]string{"AE-001": "Privileged container", "AE-017": "Service account token mounted automatically"}, Failures: []PostureFailure{
		posture("shop", "web", "AE-017", "low"),
		posture("shop", "api", "AE-017", "low"),
		posture("pay", "api", "AE-017", "low"),
		posture("shop", "web", "AE-014", "low"),
		posture("pay", "api", "AE-001", "critical"),
		posture("shop", "web", "AE-010", "medium"),
	}}
	states := map[string]FindingState{
		posture("pay", "api", "AE-017", "low").Key(): {Status: "accepted"},
		// "open" is no decision.
		posture("shop", "api", "AE-017", "low").Key(): {Status: "open"},
	}
	got := SecurityChecksFrom(p, states)
	order := []string{}
	for _, c := range got.Checks {
		order = append(order, c.Control)
	}
	// Worst first, then the widest.
	if strings.Join(order, ",") != "AE-001,AE-010,AE-017,AE-014" {
		t.Fatalf("order = %v", order)
	}
	var token SecurityCheck
	for _, c := range got.Checks {
		if c.Control == "AE-017" {
			token = c
		}
	}
	if token.Workloads != 2 || token.Namespaces != 1 || token.Decided != 1 || token.Title == "" || token.Remediation == "" || !strings.Contains(token.Snippet, "automountServiceAccountToken: false") {
		t.Fatalf("AE-017 = %+v", token)
	}
	if got.Workloads != 3 || got.Findings != 5 {
		t.Fatalf("workloads %d findings %d", got.Workloads, got.Findings)
	}
	// AE-014 and AE-017 on shop/web and shop/api: one securityContext clears them.
	if h := got.Hardening; h == nil || h.Workloads != 2 || h.Findings != 3 || !strings.Contains(h.Snippet, "readOnlyRootFilesystem: true") {
		t.Fatalf("hardening = %+v", got.Hardening)
	}
}

func TestSecurityChecksWithOnlyDecidedFindingsSortLast(t *testing.T) {
	p := &PostureFailures{Failures: []PostureFailure{posture("shop", "web", "AE-001", "critical"), posture("shop", "web", "AE-016", "low")}}
	got := SecurityChecksFrom(p, map[string]FindingState{posture("shop", "web", "AE-001", "critical").Key(): {Status: "false_positive"}})
	if got.Checks[0].Control != "AE-016" || got.Checks[1].Workloads != 0 || got.Checks[1].Decided != 1 || got.Hardening != nil {
		t.Fatalf("checks = %+v hardening %+v", got.Checks, got.Hardening)
	}
}

func TestSecurityCheckListsOpenWorkloadsFirst(t *testing.T) {
	p := &PostureFailures{Failures: []PostureFailure{
		posture("shop", "web", "AE-017", "low"), posture("pay", "api", "AE-017", "low"), posture("shop", "web", "AE-010", "medium"),
	}}
	decided := posture("pay", "api", "AE-017", "low").Key()
	got := SecurityCheckFrom(p, "AE-017", map[string]FindingState{decided: {Status: "accepted"}})
	if got == nil || len(got.Workloads) != 2 || got.Workloads[0].Workload != "web" || got.Workloads[1].State == nil || got.Check.Decided != 1 {
		t.Fatalf("detail = %+v", got)
	}
	if SecurityCheckFrom(p, "AE-999", nil) != nil {
		t.Fatal("a control no workload fails has no detail")
	}
}

func TestPostureFailuresStayInTheWorkspace(t *testing.T) {
	f := &fakeQuerier{instant: []rule{{contains: "artemis_posture_control_failed", samples: []Sample{
		{Labels: map[string]string{"cluster": demo.Cluster, "namespace": "shop", "workload": "web", "workload_kind": "Deployment", "control": "AE-017", "severity": "low"}, Value: 1},
		// The same finding from a second agent pod is one finding.
		{Labels: map[string]string{"cluster": demo.Cluster, "namespace": "shop", "workload": "web", "workload_kind": "Deployment", "control": "AE-017", "severity": "low"}, Value: 1},
	}}}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).PostureFailuresOf(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Failures) != 1 {
		t.Fatalf("failures = %+v", got.Failures)
	}
	for _, expr := range f.asked {
		if !strings.Contains(expr, `artemis_pod_tags{cluster="shop-k3s",project="shop-platform"}`) {
			t.Errorf("query not limited to the workspace: %s", expr)
		}
		if strings.Contains(expr, "artemis_posture_control_failed") && !strings.Contains(expr, `namespace!=""`) {
			t.Errorf("cluster-wide objects read as workloads: %s", expr)
		}
	}
}
