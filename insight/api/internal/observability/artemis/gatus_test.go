package artemis

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
)

func TestTargetPolicyKeepsChecksOffTheInternalNetwork(t *testing.T) {
	p := NewTargetPolicy("", "")
	for raw, viaProxy := range map[string]bool{
		"https://console.example.com":              false,
		"https://SIT-shop.example.net/api/health":  true,
		"http://app.example.com:8080/ready?deep=1": false,
	} {
		got, proxy, err := p.Check(raw)
		if err != nil || proxy != viaProxy || strings.ToLower(raw) != strings.ToLower(got) {
			t.Errorf("%s: %q proxy=%v err=%v", raw, got, proxy, err)
		}
	}
	for _, raw := range []string{
		"https://10.0.0.1/",                // an address
		"https://[::1]/",                   // an address
		"https://kubernetes.default.svc/",  // not under an allowed domain
		"https://evil.com/?x=.example.com", // not under an allowed domain
		"https://example.com.evil.com/",    // suffix trick
		"https://u:p@app.example.com/",     // credentials
		"https://app.example.com:22/",      // not a web port
		"ftp://app.example.com/",           // scheme
		"https://app.example.com/a b",      // path characters
		"https://app.example.com/#frag",    // fragment
		"gopher://app.example.com/",        // scheme
		"https://app.example.com/" + strings.Repeat("a", 300),
	} {
		if _, _, err := p.Check(raw); !errors.Is(err, ErrInvalidSynthetic) {
			t.Errorf("%s accepted", raw)
		}
	}
	if _, _, err := (TargetPolicy{Allowed: []string{"example.org"}}).Check("https://example.org/"); err != nil {
		t.Errorf("an exact host is allowed: %v", err)
	}
	if _, _, err := (TargetPolicy{Allowed: []string{"example.org"}}).Check("https://a.example.org/"); err == nil {
		t.Error("an exact host does not allow its subdomains")
	}
}

func TestSyntheticCheckValidFillsProxyAndDropsCertForHTTP(t *testing.T) {
	p := NewTargetPolicy("", "")
	c := SyntheticCheck{Cluster: "demo-shop-dev", Project: "demo-shop-dev", Name: "Demo Shop SIT", URL: "https://sit.shop.example.net",
		IntervalSeconds: 60, MaxResponseMs: 5000, StatusBelow: 400, CertMinDays: 7}
	if err := c.Valid(p); err != nil || !c.ViaProxy {
		t.Fatalf("%v %+v", err, c)
	}
	plain := c
	plain.URL = "http://app.example.com"
	if err := plain.Valid(p); err != nil || plain.CertMinDays != 0 || plain.ViaProxy {
		t.Fatalf("%v %+v", err, plain)
	}
	for _, bad := range []func(*SyntheticCheck){
		func(c *SyntheticCheck) { c.Name = "a | b" },
		func(c *SyntheticCheck) { c.Name = "" },
		func(c *SyntheticCheck) { c.Cluster = "a/b" },
		func(c *SyntheticCheck) { c.IntervalSeconds = 5 },
		func(c *SyntheticCheck) { c.MaxResponseMs = 0 },
		func(c *SyntheticCheck) { c.StatusBelow = 404 },
		func(c *SyntheticCheck) { c.CertMinDays = 365 },
		func(c *SyntheticCheck) { c.URL = "https://127.0.0.1" },
	} {
		check := c
		bad(&check)
		if err := check.Valid(p); !errors.Is(err, ErrInvalidSynthetic) {
			t.Errorf("accepted %+v", check)
		}
	}
}

func TestImportDraftReadsGatusConditions(t *testing.T) {
	draft, ok := importDraft("🔀 API Gateway | x", "https://apigateway-int.example.com", []gatusCondition{
		{Condition: "[STATUS] (200) == 200", Success: true},
		{Condition: "[RESPONSE_TIME] (231) < 3000", Success: true},
		{Condition: "[CERTIFICATE_EXPIRATION] (2000h) > 240h", Success: true},
		{Condition: "[BODY].status == UP", Success: true},
	})
	if !ok || draft.Name != "API Gateway x" || draft.StatusBelow != 300 || draft.MaxResponseMs != 3000 || draft.CertMinDays != 10 {
		t.Fatalf("%v %+v", ok, draft)
	}
	if _, ok := importDraft("SSL", "example.com", nil); ok {
		t.Error("a target without a scheme cannot be imported")
	}
}

const gatusStatuses = `[
 {"name":"Artemis Insight web | https://console.example.com","group":"console-k3s","key":"a","results":[
   {"status":200,"hostname":"console.example.com","duration":45000000,"conditionResults":[{"condition":"[STATUS] (200) < 400","success":true}],"success":true,"timestamp":"2026-11-16T11:00:00Z"}]},
 {"name":"Core API ready | http://console-api.console:8081/health/ready","group":"console-k3s","key":"b","results":[
   {"status":503,"duration":1000000,"errors":["boom"],"conditionResults":[{"condition":"[STATUS] (503) == 200","success":false},{"condition":"[RESPONSE_TIME] (1) < 2000","success":true}],"success":false,"timestamp":"2026-11-16T11:00:00Z"}]},
 {"name":"Other","group":"elsewhere","key":"c","results":[{"success":false,"conditionResults":[{"condition":"[CONNECTED] == true","success":false}],"timestamp":"2026-11-16T11:00:00Z"}]}
]`

func TestManagedFailuresNameTheConditionPerSite(t *testing.T) {
	var asked atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		asked.Add(1)
		if r.URL.Path != "/api/v1/endpoints/statuses" || r.URL.Query().Get("pageSize") != "1" {
			http.NotFound(w, r)
			return
		}
		_, _ = w.Write([]byte(gatusStatuses))
	}))
	defer server.Close()
	g := NewGatusReader("pdc="+server.URL+",drc=http://127.0.0.1:1", nil)
	got := g.managedFailures(context.Background(), Workspace{Cluster: "console-k3s"})
	if len(got) != 1 || len(got["Core API ready"]) != 1 {
		t.Fatalf("%+v", got)
	}
	f := got["Core API ready"][0]
	if f.Location != "pdc" || len(f.Conditions) != 1 || f.Conditions[0] != "[STATUS] (503) == 200" || f.Errors[0] != "boom" {
		t.Fatalf("%+v", f)
	}
	g.managedFailures(context.Background(), Workspace{Cluster: "console-k3s"})
	if asked.Load() != 1 {
		t.Errorf("statuses are kept a minute, asked %d times", asked.Load())
	}
}

func TestGatusReaderDoesNotFollowRedirects(t *testing.T) {
	inner := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { _, _ = w.Write([]byte(gatusStatuses)) }))
	defer inner.Close()
	outer := httptest.NewServer(http.RedirectHandler(inner.URL+"/api/v1/endpoints/statuses", http.StatusFound))
	defer outer.Close()
	g := NewGatusReader("-", nil)
	if _, err := g.statuses(context.Background(), GatusSource{Name: "x", URL: outer.URL}, 1); err == nil {
		t.Fatal("a redirect was followed")
	}
}

func TestExternalRowsKeepTheirWorkspaceAndGroups(t *testing.T) {
	var auth atomic.Value
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		auth.Store(r.Header.Get("Authorization"))
		_, _ = w.Write([]byte(gatusStatuses))
	}))
	defer server.Close()
	sources := []GatusSource{
		{Name: "team", URL: server.URL, Cluster: "c1", Groups: []string{"console-k3s"}, token: "t0k"},
		{Name: "other", URL: server.URL + "/x", Cluster: "c2"},
	}
	g := NewGatusReader("-", func(context.Context) ([]GatusSource, error) { return sources, nil })
	if len(g.managed) != 0 {
		t.Fatalf("managed %+v", g.managed)
	}
	rows, problems := g.externalRows(context.Background(), Workspace{Cluster: "c1"})
	if len(problems) != 0 || len(rows) != 2 || auth.Load() != "Bearer t0k" {
		t.Fatalf("%v %+v %v", problems, rows, auth.Load())
	}
	web, api := rows[0], rows[1]
	if web.Name != "Artemis Insight web" || web.Target != "https://console.example.com" || !*web.Up || *web.UptimePct != 100 || *web.DurationMs != 45 ||
		web.Source != "external" || web.SourceName != "team" || web.Import == nil || len(web.Failing) != 0 {
		t.Fatalf("%+v", web)
	}
	if len(web.History) != 1 || !web.History[0].OK || web.History[0].DurationMs != 45 || web.History[0].At.Hour() != 11 {
		t.Fatalf("history %+v", web.History)
	}
	if *api.Up || *api.HTTPStatus != 503 || len(api.Failing) != 1 || api.Import.StatusBelow != 300 {
		t.Fatalf("%+v", api)
	}
}

func TestSyntheticsShowsSitesCodesAndGatusCertificates(t *testing.T) {
	labels := func(extra ...string) map[string]string {
		l := map[string]string{"probe": "Core API ready", "probe_module": "http", "probe_target": "http://api", "source": "gatus"}
		for i := 0; i+1 < len(extra); i += 2 {
			l[extra[i]] = extra[i+1]
		}
		return l
	}
	f := &fakeQuerier{instant: []rule{
		{contains: "min by (probe, probe_module, probe_target, source) (probe_success", samples: []Sample{{Labels: labels(), Value: 0}}},
		{contains: "max by (probe, location) (probe_success", samples: []Sample{
			{Labels: labels("location", "pdc"), Value: 0}, {Labels: labels("location", "drc"), Value: 1}}},
		{contains: "max by (probe, location) (probe_duration_seconds", samples: []Sample{{Labels: labels("location", "drc"), Value: 0.02}}},
		{contains: "probe_http_responses_total", samples: []Sample{
			{Labels: labels("code", "200"), Value: 3}, {Labels: labels("code", "503"), Value: 7}}},
		{contains: "probe_ssl_cert_expires_in_seconds", samples: []Sample{{Labels: labels(), Value: 30}}},
	}}
	r, _ := ParseRange("1h")
	page, err := NewService(f).Synthetics(context.Background(), Workspace{Cluster: "console-k3s"}, r)
	if err != nil || len(page.Probes) != 1 {
		t.Fatal(err, page)
	}
	row := page.Probes[0]
	if *row.Up || row.Source != "gatus" || row.Group != "console-k3s" || *row.HTTPStatus != 503 || *row.CertExpiresIn != 30 {
		t.Fatalf("%+v", row)
	}
	if len(row.Locations) != 2 || row.Locations[0].Location != "drc" || !row.Locations[0].Up || *row.Locations[0].DurationMs != 20 || row.Locations[1].Up {
		t.Fatalf("%+v", row.Locations)
	}
}
