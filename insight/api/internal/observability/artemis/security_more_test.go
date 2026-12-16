package artemis

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"
)

func TestExposureMapsPodsToWorkloads(t *testing.T) {
	owner := func(ns, kind, name string) Sample {
		return Sample{Labels: map[string]string{"cluster": demo.Cluster, "namespace": ns, "owner_kind": kind, "owner_name": name}, Value: 1}
	}
	f := &fakeQuerier{instant: []rule{
		{contains: `remote_service="external"`, samples: []Sample{owner("apps", "ReplicaSet", "web-7d9f8c6b5")}},
		{contains: `remote_pod=~`, samples: []Sample{
			owner("apps", "ReplicaSet", "web-7d9f8c6b5"),
			owner("apps", "StatefulSet", "orders"),
			owner("apps", "", ""),
		}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).SecurityExposureOf(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if got["apps/web"] != ExposedInternet || got["apps/orders"] != ExposedIngress || len(got) != 2 {
		t.Fatalf("exposure = %v", got)
	}
	for _, expr := range f.asked {
		if !strings.Contains(expr, "artemis_pod_tags") || !strings.Contains(expr, `role="server"`) {
			t.Errorf("not scoped to the workspace's servers: %s", expr)
		}
	}
}

func TestExposureRaisesTheRank(t *testing.T) {
	r, _ := ParseRange("1h")
	inv, err := NewService(priorityQuerier()).SecurityInventoryOf(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	// Without exposure DEBIAN-CVE-2024-0003 (high, web) sits under the criticals.
	plain := RankSecurity(inv, "1h", nil, nil, nil)
	exposed := RankSecurityExposed(inv, "1h", nil, nil, nil, map[string]string{"apps/web": ExposedInternet})
	if idx(plain.FixFirst, "DEBIAN-CVE-2024-0003") <= idx(exposed.FixFirst, "DEBIAN-CVE-2024-0003") {
		t.Fatalf("exposure did not raise it: %v vs %v", ids(plain.FixFirst), ids(exposed.FixFirst))
	}
	row := exposed.FixFirst[idx(exposed.FixFirst, "DEBIAN-CVE-2024-0003")]
	if row.Exposed != ExposedInternet || !contains(row.Reasons, "Reachable from the internet") {
		t.Fatalf("row = %+v", row)
	}
	for _, img := range exposed.Images {
		if img.ImageID == imgB && img.Exposed != ExposedInternet {
			t.Fatalf("image B exposure = %q", img.Exposed)
		}
	}
	if _, reasons := VulnScoreExposed("high", "", 1, Exploitability{}, ExposedIngress); !contains(reasons, "Behind an ingress") {
		t.Fatalf("reasons = %v", reasons)
	}
}

func TestClusterFindingsWorstFirst(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "artemis_posture_control_info", samples: []Sample{{Labels: map[string]string{"control": "C-0035", "title": "Administrative roles"}, Value: 1}}},
		{contains: "artemis_posture_control_failed", samples: []Sample{
			{Labels: map[string]string{"workload": "view-all", "workload_kind": "ClusterRole", "control": "C-0015", "severity": "high"}, Value: 1},
			{Labels: map[string]string{"workload": "admin-binding", "workload_kind": "ClusterRoleBinding", "control": "C-0035", "severity": "critical"}, Value: 1},
		}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).ClusterFindingsOf(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != 2 || got[0].Control != "C-0035" || got[0].Title != "Administrative roles" || got[0].Key != "control||admin-binding|C-0035" {
		t.Fatalf("findings = %+v", got)
	}
	marked := ApplyClusterStates(got, map[string]FindingState{got[1].Key: {Status: "accepted"}})
	if marked[1].State == nil || got[1].State != nil {
		t.Fatalf("states not applied to a copy: %+v / %+v", marked[1], got[1])
	}
}

func TestRuntimeMarksNewBinaries(t *testing.T) {
	row := func(ns, workload, binary string, v float64) Sample {
		return Sample{Labels: map[string]string{"cluster": demo.Cluster, "namespace": ns, "workload": workload, "binary": binary}, Value: v}
	}
	f := &fakeQuerier{instant: []rule{
		// Most specific first: the new-binaries query also holds the runtime one.
		{contains: "unless on (cluster, namespace, node, workload, binary)", samples: []Sample{row("apps", "web", "/bin/sh", 2), row("apps", "web", "/tmp/x", 1)}},
		{contains: `type="PROCESS_EXEC"`, samples: []Sample{row("apps", "web", "/usr/bin/node", 900), row("apps", "web", "/bin/sh", 2)}},
	}}
	r, _ := ParseRange("1h")
	sec, err := NewService(f).Security(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if len(sec.Runtime) != 3 || !sec.Runtime[0].New || !sec.Runtime[1].New || sec.Runtime[2].New || sec.Runtime[2].Binary != "/usr/bin/node" {
		t.Fatalf("runtime = %+v", sec.Runtime)
	}
	var baseline string
	for _, q := range f.asked {
		if strings.Contains(q, "unless on") {
			baseline = q
		}
	}
	if !strings.Contains(baseline, "[168h] offset 1h") || !strings.Contains(baseline, "group by (cluster, node, workload, binary)") {
		t.Fatalf("baseline = %s", baseline)
	}
}

type fakeExploits map[string]Exploitability

func (f fakeExploits) Exploits(_ context.Context, ids []string) (map[string]Exploitability, map[string]string) {
	out := map[string]Exploitability{}
	for _, id := range ids {
		if x, ok := f[CVEOf(id)]; ok {
			out[CVEOf(id)] = x
		}
	}
	return out, map[string]string{"kev": "ok", "epss": "ok"}
}

func TestKnownExploitedMonitor(t *testing.T) {
	s := NewService(priorityQuerier())
	m := Monitor{Template: "security_known_exploited", Critical: 1}
	if _, err := s.EvaluateMonitor(context.Background(), demo, m); err == nil {
		t.Fatal("no KEV reader, yet no error")
	}
	s.WithExploits(fakeExploits{"CVE-2024-0001": {KEV: &KEV{}}})
	got, err := s.EvaluateMonitor(context.Background(), demo, m)
	if err != nil {
		t.Fatal(err)
	}
	// CVE-2024-0001 runs in orders and billing (image A) and web (image B).
	if len(got) != 1 || got[0].Group != "CVE-2024-0001" || got[0].Value != 3 {
		t.Fatalf("readings = %+v", got)
	}
}

func TestSecurityMonitorExpressions(t *testing.T) {
	threat := threatSignalsExpr(demo, Monitor{})
	if !strings.Contains(threat, `severity=~"critical|high"`) || !strings.Contains(threat, "artemis_pod_tags") {
		t.Fatalf("threat = %s", threat)
	}
	age := vulnDBAgeExpr(demo, Monitor{})
	if !strings.Contains(age, "artemis_vulndb_updated_timestamp_seconds") || !strings.Contains(age, "by (source)") {
		t.Fatalf("age = %s", age)
	}
	for _, key := range []string{"security_known_exploited", "security_threat_signals", "security_vulndb_age"} {
		if _, ok := monitorTemplate(key); !ok {
			t.Errorf("template %s missing", key)
		}
	}
}

func TestBulkDecisionsAreValidatedFirst(t *testing.T) {
	a := &SQLAdapter{}
	future := time.Now().Add(24 * time.Hour)
	ok := FindingKey("vuln", "apps", "web", "CVE-2024-0001")
	for name, call := range map[string]func() error{
		"no keys": func() error { return a.SetFindingStates(context.Background(), demo, nil, "resolved", "", nil, "me") },
		"bad key": func() error {
			return a.SetFindingStates(context.Background(), demo, []string{ok, "nope"}, "resolved", "", nil, "me")
		},
		"accept no reason": func() error {
			return a.SetFindingStates(context.Background(), demo, []string{ok}, "accepted", " ", &future, "me")
		},
		"accept no expiry": func() error {
			return a.SetFindingStates(context.Background(), demo, []string{ok}, "accepted", "waf", nil, "me")
		},
		"too many": func() error {
			keys := make([]string, maxBulkFindings+1)
			for i := range keys {
				keys[i] = ok
			}
			return a.SetFindingStates(context.Background(), demo, keys, "resolved", "", nil, "me")
		},
	} {
		if err := call(); !errors.Is(err, ErrInvalidFindingState) {
			t.Errorf("%s: %v", name, err)
		}
	}
}
