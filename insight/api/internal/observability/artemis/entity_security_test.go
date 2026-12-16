package artemis

import (
	"context"
	"strings"
	"testing"
)

const testImage = "sha256:1111111111111111111111111111111111111111111111111111111111111111"

// The matcher writes its CVE series once per match: these fakes answer only a
// read through the matcher's window, as a bare read between matches finds none.

func TestVulnerabilityOf(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "artemis_container_image_info", samples: []Sample{
			{Labels: map[string]string{"namespace": "apps", "workload": "orders", "workload_kind": "Deployment", "container": "app", "image_id": testImage}, Value: 1},
			{Labels: map[string]string{"namespace": "apps", "workload": "web", "workload_kind": "Deployment", "container": "nginx", "image_id": "sha256:other"}, Value: 1},
		}},
		{contains: `last_over_time(artemis_image_vulnerability{vuln="CVE-2024-1"}[` + matcherWindow + `])`, samples: []Sample{
			{Labels: map[string]string{"image_id": testImage, "package": "openssl", "version": "3.0.1", "fixed": "3.0.2", "severity": "high"}, Value: 1},
			{Labels: map[string]string{"image_id": "sha256:elsewhere", "package": "openssl", "version": "3.0.1", "fixed": "3.0.2", "severity": "critical"}, Value: 1},
		}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).VulnerabilityOf(context.Background(), demo, r, "CVE-2024-1")
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Affected) != 1 || got.Affected[0].Workload != "orders" || got.Severity != "high" || len(got.Packages) != 1 {
		t.Fatalf("usage = %+v", got)
	}
	for _, expr := range f.asked {
		if strings.Contains(expr, "artemis_container_image_info") && !strings.Contains(expr, "artemis_pod_tags") {
			t.Errorf("images not joined to the workspace: %s", expr)
		}
	}
	if _, err := NewService(&fakeQuerier{}).VulnerabilityOf(context.Background(), demo, r, "CVE-2024-1"); err != ErrUnknownFinding {
		t.Fatalf("absent vulnerability err = %v", err)
	}
	if _, err := NewService(&fakeQuerier{}).VulnerabilityOf(context.Background(), demo, r, `CVE"}`); err != ErrUnknownFinding {
		t.Fatalf("bad id err = %v", err)
	}
}

func TestImageOf(t *testing.T) {
	f := &fakeQuerier{instant: []rule{
		{contains: "artemis_container_image_info", samples: []Sample{{Labels: map[string]string{"namespace": "apps", "workload": "orders", "container": "app", "image_id": testImage}, Value: 1}}},
		{contains: `last_over_time(artemis_image_vulnerability{image_id="` + testImage + `"}[` + matcherWindow + `])`, samples: []Sample{
			{Labels: map[string]string{"vuln": "CVE-1", "package": "zlib", "severity": "low"}, Value: 1},
			{Labels: map[string]string{"vuln": "CVE-2", "package": "openssl", "fixed": "3.0.2", "severity": "critical"}, Value: 1},
		}},
		{contains: `last_over_time(artemis_image_vulnerabilities{image_id="` + testImage + `"}[` + matcherWindow + `])`, samples: []Sample{{Labels: map[string]string{"severity": "critical"}, Value: 1}}},
	}}
	r, _ := ParseRange("1h")
	got, err := NewService(f).ImageOf(context.Background(), demo, r, testImage)
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Placements) != 1 || len(got.Vulnerabilities) != 2 || got.Vulnerabilities[0].ID != "CVE-2" || got.Counts.Critical != 1 {
		t.Fatalf("image = %+v", got)
	}
	if _, err := NewService(f).ImageOf(context.Background(), demo, r, "nginx:latest"); err != ErrUnknownFinding {
		t.Fatalf("bad image err = %v", err)
	}
}
