package artemis

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

const (
	imgA = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
	imgB = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
)

func priorityQuerier() *fakeQuerier {
	vuln := func(image, id, pkg, version, fixed, severity string) Sample {
		return Sample{Labels: map[string]string{"image_id": image, "vuln": id, "package": pkg, "version": version, "fixed": fixed, "severity": severity}, Value: 1}
	}
	return &fakeQuerier{instant: []rule{
		// Most specific first: the vulnerability queries also name the image info they join.
		{contains: "artemis_image_vulnerability[", samples: []Sample{
			vuln(imgA, "CVE-2024-0001", "openssl", "3.0.1", "3.0.9", "high"),
			vuln(imgA, "CVE-2024-0002", "openssl", "3.0.1", "3.0.12", "critical"),
			vuln(imgA, "GHSA-xxxx-yyyy-zzzz", "lodash", "4.17.0", "", "critical"),
			vuln(imgB, "CVE-2024-0001", "openssl", "3.0.4", "3.0.9", "high"),
			vuln(imgB, "DEBIAN-CVE-2024-0003", "zlib", "1.2", "1.3", "high"),
		}},
		{contains: "artemis_image_vulnerabilities[", samples: []Sample{
			{Labels: map[string]string{"image_id": imgA, "severity": "critical"}, Value: 2},
			{Labels: map[string]string{"image_id": imgA, "severity": "high"}, Value: 1},
			{Labels: map[string]string{"image_id": imgA, "severity": "low"}, Value: 7},
			{Labels: map[string]string{"image_id": imgB, "severity": "high"}, Value: 2},
		}},
		{contains: "artemis_container_image_info", samples: []Sample{
			{Labels: map[string]string{"namespace": "apps", "workload": "orders", "workload_kind": "Deployment", "container": "app", "image_id": imgA, "image_tag": "1.4.2"}, Value: 1},
			{Labels: map[string]string{"namespace": "apps", "workload": "billing", "workload_kind": "Deployment", "container": "app", "image_id": imgA, "image_tag": "1.4.2"}, Value: 1},
			{Labels: map[string]string{"namespace": "apps", "workload": "web", "workload_kind": "Deployment", "container": "nginx", "image_id": imgB, "image_tag": "1.25"}, Value: 1},
		}},
	}}
}

func TestSecurityInventoryOf(t *testing.T) {
	f := priorityQuerier()
	r, _ := ParseRange("1h")
	inv, err := NewService(f).SecurityInventoryOf(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	if len(inv.Placements) != 3 || len(inv.Vulns) != 5 || inv.Counts[imgA].Critical != 2 || inv.Counts[imgA].Low != 7 {
		t.Fatalf("inventory = %+v", inv)
	}
	if inv.Placements[0].Tag == "" {
		t.Errorf("tag not read: %+v", inv.Placements[0])
	}
	for _, expr := range f.asked {
		if !strings.Contains(expr, "artemis_pod_tags") {
			t.Errorf("query not joined to the workspace's namespaces: %s", expr)
		}
	}
	if got := strings.Join(inv.VulnIDs(), ","); got != "CVE-2024-0001,CVE-2024-0002,DEBIAN-CVE-2024-0003,GHSA-xxxx-yyyy-zzzz" {
		t.Errorf("ids = %s", got)
	}
}

func TestRankSecurityPutsKnownExploitedFirst(t *testing.T) {
	r, _ := ParseRange("1h")
	inv, err := NewService(priorityQuerier()).SecurityInventoryOf(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	exploits := map[string]Exploitability{
		// A high in KEV outranks a critical nobody exploits.
		"CVE-2024-0001": {KEV: &KEV{Ransomware: "Known"}, EPSS: &EPSS{Probability: 0.4}},
		"CVE-2024-0003": {EPSS: &EPSS{Probability: 0.02}},
	}
	got := RankSecurity(inv, "1h", exploits, map[string]string{"kev": "ok", "epss": "ok"}, nil)
	if got.Total != 4 || len(got.FixFirst) != 4 {
		t.Fatalf("fix first = %+v", got.FixFirst)
	}
	first := got.FixFirst[0]
	if first.ID != "CVE-2024-0001" || first.KEV == nil || first.Images != 2 || len(first.Workloads) != 3 {
		t.Fatalf("first = %+v", first)
	}
	// Image A runs in two workloads, B in one: A's own pair, not a mix.
	if first.Package != "openssl" || first.Version != "3.0.1" || first.Fixed != "3.0.9" || first.OtherVersions != 1 {
		t.Errorf("versions = %s %s -> %s (+%d)", first.Package, first.Version, first.Fixed, first.OtherVersions)
	}
	for _, want := range []string{"Known exploited (CISA KEV)", "Used by ransomware", "EPSS 40%", "Fix available", "3 workloads"} {
		if !contains(first.Reasons, want) {
			t.Errorf("reasons %v miss %q", first.Reasons, want)
		}
	}
	// A distribution id finds its CVE's scores.
	for _, row := range got.FixFirst {
		if row.ID == "DEBIAN-CVE-2024-0003" && row.EPSS == nil {
			t.Errorf("DEBIAN-CVE id lost its EPSS: %+v", row)
		}
		if row.ID == "GHSA-xxxx-yyyy-zzzz" && !contains(row.Reasons, "No fix yet") {
			t.Errorf("unfixed reasons = %v", row.Reasons)
		}
	}
	// Fixable critical beats unfixable critical when neither is exploited.
	if idx(got.FixFirst, "CVE-2024-0002") > idx(got.FixFirst, "GHSA-xxxx-yyyy-zzzz") {
		t.Errorf("order = %v", ids(got.FixFirst))
	}

	if len(got.Images) != 2 || got.Images[0].ImageID != imgA {
		t.Fatalf("images = %+v", got.Images)
	}
	a := got.Images[0]
	if a.Tag != "1.4.2" || a.Fixable != 2 || a.Exploits != 1 || len(a.Workloads) != 2 || a.Counts.Low != 7 {
		t.Fatalf("image A = %+v", a)
	}
	if len(a.Upgrades) != 1 || a.Upgrades[0].Package != "openssl" || a.Upgrades[0].To != "3.0.12" || a.Upgrades[0].Fixes != 2 || a.Upgrades[0].Severity != "critical" {
		t.Fatalf("upgrades = %+v", a.Upgrades)
	}
}

func TestRankSecurityLeavesDecidedFindingsOut(t *testing.T) {
	r, _ := ParseRange("1h")
	inv, err := NewService(priorityQuerier()).SecurityInventoryOf(context.Background(), demo, r)
	if err != nil {
		t.Fatal(err)
	}
	accepted := FindingState{Status: "accepted", Reason: "behind the WAF"}
	states := map[string]FindingState{
		FindingKey("vuln", "apps", "orders", "GHSA-xxxx-yyyy-zzzz"):  accepted,
		FindingKey("vuln", "apps", "billing", "GHSA-xxxx-yyyy-zzzz"): accepted,
		// One of three workloads: the CVE stays, in two.
		FindingKey("vuln", "apps", "web", "CVE-2024-0001"): {Status: "false_positive", Reason: "not loaded"},
	}
	got := RankSecurity(inv, "1h", nil, nil, states)
	if got.Total != 3 || got.Suppressed != 1 || idx(got.FixFirst, "GHSA-xxxx-yyyy-zzzz") >= 0 {
		t.Fatalf("total %d suppressed %d rows %v", got.Total, got.Suppressed, ids(got.FixFirst))
	}
	if row := got.FixFirst[idx(got.FixFirst, "CVE-2024-0001")]; len(row.Workloads) != 2 || row.Images != 1 {
		t.Fatalf("partly decided row = %+v", row)
	}
}

func TestCVEOf(t *testing.T) {
	for id, want := range map[string]string{"CVE-2024-12345": "CVE-2024-12345", "DEBIAN-CVE-2023-4911": "CVE-2023-4911", "GHSA-abcd-efgh-ijkl": "", "GO-2024-1": ""} {
		if got := CVEOf(id); got != want {
			t.Errorf("CVEOf(%s) = %q", id, got)
		}
	}
}

func TestExploitsBatchesAndCachesEPSS(t *testing.T) {
	var calls atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/epss":
			calls.Add(1)
			if got := r.URL.Query().Get("cve"); got != "CVE-2024-0001,CVE-2024-0002" {
				t.Errorf("epss asked for %q", got)
			}
			_, _ = w.Write([]byte(`{"data":[{"cve":"CVE-2024-0001","epss":"0.51","percentile":"0.98","date":"2026-12-06"}]}`))
		case "/kev":
			_, _ = w.Write([]byte(`{"vulnerabilities":[{"cveID":"CVE-2024-0002","dateAdded":"2026-01-02","knownRansomwareCampaignUse":"Unknown"}]}`))
		default:
			http.NotFound(w, r)
		}
	}))
	defer srv.Close()
	reader := NewAdvisoryReader(srv.Client(), nil)
	reader.epssURL, reader.kevURL = srv.URL+"/epss", srv.URL+"/kev"
	ids := []string{"CVE-2024-0002", "DEBIAN-CVE-2024-0001", "GHSA-xxxx-yyyy-zzzz"}
	got, sources := reader.Exploits(context.Background(), ids)
	if sources["epss"] != "ok" || sources["kev"] != "ok" {
		t.Fatalf("sources = %v", sources)
	}
	if got["CVE-2024-0001"].EPSS == nil || got["CVE-2024-0001"].EPSS.Probability != 0.51 || got["CVE-2024-0002"].KEV == nil || got["CVE-2024-0002"].EPSS != nil {
		t.Fatalf("exploits = %+v", got)
	}
	// Scored and unscored CVEs are both kept a day.
	if _, _ = reader.Exploits(context.Background(), ids); calls.Load() != 1 {
		t.Fatalf("FIRST asked %d times", calls.Load())
	}
}

func TestExploitsWithoutFeedsSaysUnavailable(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.WriteHeader(http.StatusBadGateway) }))
	defer srv.Close()
	reader := NewAdvisoryReader(srv.Client(), nil)
	reader.epssURL, reader.kevURL = srv.URL+"/epss", srv.URL+"/kev"
	got, sources := reader.Exploits(context.Background(), []string{"CVE-2024-0001"})
	if len(got) != 0 || sources["epss"] != "unavailable" || sources["kev"] != "unavailable" {
		t.Fatalf("got %v sources %v", got, sources)
	}
	// The next load does not wait on FIRST again for a while.
	start := time.Now()
	if _, sources = reader.Exploits(context.Background(), []string{"CVE-2024-0009"}); sources["epss"] != "unavailable" || time.Since(start) > time.Second {
		t.Fatalf("retry not spaced: %v", sources)
	}
}

func idx(rows []PriorityVuln, id string) int {
	for i, r := range rows {
		if r.ID == id {
			return i
		}
	}
	return -1
}

func ids(rows []PriorityVuln) []string {
	out := []string{}
	for _, r := range rows {
		out = append(out, r.ID)
	}
	return out
}
