package artemis

import (
	"context"
	"regexp"
	"strings"
	"testing"
)

func TestSecurityScannersAndSignals(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "artemis_posture_scan_timestamp_seconds", samples: []Sample{{Labels: map[string]string{}, Value: 1793790000}}},
		{contains: "artemis_posture_scan_complete", samples: []Sample{{Labels: map[string]string{}, Value: 1}}},
		{contains: "artemis_threat_workloads", samples: []Sample{{Labels: map[string]string{"state": "learning"}, Value: 4}, {Labels: map[string]string{"state": "watching"}, Value: 2}}},
		{contains: "artemis_threat_signals_total", samples: []Sample{
			{Labels: map[string]string{"namespace": "artemis-demo", "workload": "orders", "rule": "TD-004", "severity": "medium"}, Value: 3},
			{Labels: map[string]string{"namespace": "artemis-demo", "workload": "orders", "rule": "TD-003", "severity": "high"}, Value: 1},
			{Labels: map[string]string{"namespace": "artemis-demo", "workload": "redis", "rule": "TD-006", "severity": "low"}, Value: 0.2},
		}},
		{contains: "artemis_threat_rule_info", samples: []Sample{{Labels: map[string]string{"rule": "TD-003", "title": "Program run from a temporary directory"}, Value: 1}}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).Security(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	st := got.Scanners
	if st.PostureAt == nil || !st.PostureComplete || !st.Threat || st.ThreatLearning != 4 || st.ThreatWatching != 2 || st.VulnDBAt != nil {
		t.Fatalf("scanners = %+v", st)
	}
	if len(got.Signals) != 2 || got.Signals[0].Rule != "TD-003" || got.Signals[0].Title == "" || got.Signals[0].Key != "signal|artemis-demo|orders|TD-003" {
		t.Fatalf("signals = %+v", got.Signals)
	}
}

func TestSecurityWorkloadDetail(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "artemis_posture_control_failed", samples: []Sample{
			{Labels: map[string]string{"control": "AE-015", "severity": "low"}, Value: 1},
			{Labels: map[string]string{"control": "AE-001", "severity": "critical"}, Value: 1},
		}},
		{contains: "max by (control, title) (artemis_posture_control_info", samples: []Sample{{Labels: map[string]string{"control": "AE-001", "title": "Privileged container"}, Value: 1}}},
		{contains: "artemis_image_vulnerability[25m]) *", samples: []Sample{
			{Labels: map[string]string{"container": "app", "vuln": "CVE-2024-1", "package": "openssl", "version": "3.0.1", "fixed": "", "severity": "high"}, Value: 1},
			{Labels: map[string]string{"container": "app", "vuln": "CVE-2024-2", "package": "zlib", "version": "1.2", "fixed": "1.3", "severity": "high"}, Value: 1},
		}},
		{contains: "artemis_image_vulnerabilities[25m]) *", samples: []Sample{{Labels: map[string]string{"image_id": "sha256:a", "severity": "medium"}, Value: 7}}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).SecurityWorkloadOf(context.Background(), demo, r, "artemis-demo", "orders", "Deployment")
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Controls) != 2 || got.Controls[0].Control != "AE-001" || got.Controls[0].Remediation == "" || got.Controls[0].Title != "Privileged container" {
		t.Fatalf("controls = %+v", got.Controls)
	}
	if len(got.Vulnerabilities) != 2 || got.Vulnerabilities[0].ID != "CVE-2024-2" || got.Counts.Medium != 7 {
		t.Fatalf("vulns = %+v counts %+v", got.Vulnerabilities, got.Counts)
	}
	for _, expr := range f.asked {
		if !strings.Contains(expr, `project="shop-platform"`) {
			t.Errorf("query is not limited to the workspace: %s", expr)
		}
		if strings.Contains(expr, "artemis_container_image_info") && !strings.Contains(expr, "artemis_pod_tags") {
			t.Errorf("images not joined to the workspace's namespaces: %s", expr)
		}
	}
	if _, err := NewService(&fakeQuerier{}).SecurityWorkloadOf(context.Background(), demo, r, "artemis-demo", "nothing", ""); err != ErrUnknownWorkload {
		t.Fatalf("empty workload err = %v", err)
	}
	if _, err := NewService(&fakeQuerier{}).SecurityWorkloadOf(context.Background(), demo, r, "a\"b", "x", ""); err != ErrUnknownWorkload {
		t.Fatalf("bad namespace err = %v", err)
	}
}

func TestFindingKeys(t *testing.T) {
	for key, want := range map[string]bool{
		"control|artemis-demo|orders|AE-001": true,
		"control||cluster-admin-x|AE-201":    true,
		"vuln|ns|w|CVE-2024-1":               true,
		"signal|ns|w|TD-003":                 true,
		"issue|ns|w|x":                       false,
		"vuln|ns|w":                          false,
		"vuln|ns|w|CVE\"":                    false,
	} {
		if validFindingKey(key) != want {
			t.Errorf("validFindingKey(%q) = %v", key, !want)
		}
	}
}

// The matcher writes every 10 minutes and an instant query only looks back 5: every read of a
// matcher series must carry a window, or CVE rows and "Not scanned yet" flip every five minutes.
func TestMatcherSeriesAreReadWithAWindow(t *testing.T) {
	// One finding so the workload exists and its detail is queried.
	f := &fakeQuerier{instant: []rule{{contains: "artemis_posture_control_failed", samples: []Sample{
		{Labels: map[string]string{"control": "AE-001", "severity": "critical"}, Value: 1}}}}}
	s := NewService(f)
	r, _ := ParseRange("1h")
	if _, err := s.Security(context.Background(), demo, r); err != nil {
		t.Fatal(err)
	}
	if _, err := s.SecurityWorkloadOf(context.Background(), demo, r, "artemis-demo", "orders", "Deployment"); err != nil {
		t.Fatal(err)
	}
	matcher := regexp.MustCompile(`(kubescape_vulnerabilities_total_workload_\w+|artemis_image_vulnerabilit(y|ies)|artemis_vulns_\w+|artemis_vulndb_\w+)(\{[^}]*\})?`)
	seen := 0
	for _, expr := range f.asked {
		if expr == lastMatchExpr {
			// The one long read: when a stopped matcher last matched.
			continue
		}
		for _, loc := range matcher.FindAllStringIndex(expr, -1) {
			seen++
			if !strings.HasPrefix(expr[loc[1]:], "[25m])") || !strings.HasSuffix(expr[:loc[0]], "last_over_time(") {
				t.Errorf("matcher series read without last_over_time[25m]: %s", expr)
			}
		}
	}
	if seen == 0 {
		t.Fatal("no matcher series queried; the check found nothing to check")
	}
}
