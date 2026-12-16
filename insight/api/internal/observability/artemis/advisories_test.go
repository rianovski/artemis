package artemis

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
)

func TestAdvisoryLookup(t *testing.T) {
	var kevReads atomic.Int32
	// The reader asks OSV, EPSS and KEV at the same time.
	var askedMu sync.Mutex
	var asked []string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		askedMu.Lock()
		asked = append(asked, r.URL.String())
		askedMu.Unlock()
		switch {
		case strings.HasPrefix(r.URL.Path, "/osv/GHSA-"):
			w.Write([]byte(`{"id":"GHSA-qppj-fm5r-hxr3","aliases":["CVE-2023-44487"],"summary":"HTTP/2 rapid reset","details":"d",
				"severity":[{"type":"CVSS_V3","score":"CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H"}],
				"affected":[{"package":{"ecosystem":"Go","name":"golang.org/x/net"},"ranges":[{"events":[{"introduced":"0"},{"fixed":"0.17.0"}]}]},
				            {"package":{"ecosystem":"Go","name":"golang.org/x/net"},"ranges":[{"events":[{"fixed":"0.17.0"}]}]}],
				"references":[{"type":"FIX","url":"https://example.org/fix"},{"type":"WEB","url":"javascript:alert(1)"}],
				"database_specific":{"cwe_ids":["CWE-400"]}}`))
		case strings.HasPrefix(r.URL.Path, "/osv/"):
			w.WriteHeader(http.StatusNotFound)
		case r.URL.Path == "/epss":
			w.Write([]byte(`{"data":[{"cve":"CVE-2023-44487","epss":"0.94","percentile":"0.999","date":"2026-11-09"}]}`))
		case r.URL.Path == "/kev":
			kevReads.Add(1)
			w.Write([]byte(`{"vulnerabilities":[{"cveID":"CVE-2023-44487","vulnerabilityName":"HTTP/2 Rapid Reset","dateAdded":"2023-10-10","dueDate":"2023-10-31","requiredAction":"Apply mitigations","knownRansomwareCampaignUse":"Unknown"}]}`))
		}
	}))
	defer srv.Close()
	r := NewAdvisoryReader(srv.Client(), nil)
	r.osvURL, r.epssURL, r.kevURL = srv.URL+"/osv/", srv.URL+"/epss", srv.URL+"/kev"

	a, err := r.Advisory(context.Background(), "GHSA-qppj-fm5r-hxr3")
	if err != nil {
		t.Fatal(err)
	}
	if a.CVSSVector == "" || a.EPSS == nil || a.EPSS.Probability != 0.94 || a.KEV == nil || a.KEV.DueDate != "2023-10-31" {
		t.Fatalf("advisory = %+v", a)
	}
	if len(a.Affected) != 1 || len(a.Affected[0].Fixed) != 1 || a.Affected[0].Fixed[0] != "0.17.0" {
		t.Fatalf("affected packages merge and dedupe fixes: %+v", a.Affected)
	}
	if len(a.References) != 1 {
		t.Fatalf("only http(s) references are kept: %+v", a.References)
	}
	askedMu.Lock()
	seen := append([]string(nil), asked...)
	askedMu.Unlock()
	for _, q := range seen {
		if strings.Contains(q, "/epss") && !strings.Contains(q, "cve=CVE-2023-44487") {
			t.Fatalf("EPSS was asked by something other than the CVE alias: %s", q)
		}
	}
	if _, err := r.Advisory(context.Background(), "CVE-2099-0001"); err != nil {
		t.Fatal(err)
	}
	if kevReads.Load() != 1 {
		t.Fatalf("the KEV catalogue was read %d times, want once a day", kevReads.Load())
	}
	unknown, _ := r.Advisory(context.Background(), "CVE-2099-0002")
	if unknown.Sources["osv"] != "none" || unknown.Sources["kev"] != "none" {
		t.Fatalf("an unknown id = %+v", unknown.Sources)
	}
	for _, bad := range []string{"", "../etc/passwd", "CVE-2023-1 OR 1=1", "cve-2023-44487x?"} {
		if _, err := r.Advisory(context.Background(), bad); err == nil {
			t.Errorf("%q was looked up", bad)
		}
	}
}
