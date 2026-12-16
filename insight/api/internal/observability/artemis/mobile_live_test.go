package artemis

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/http/httputil"
	"net/url"
	"os"
	"strings"
	"testing"
	"time"
)

// TestLiveMobileCounts runs mobile-counts and the filtered list against a
// port-forwarded Loki (`kubectl -n artemis-hub port-forward svc/artemis-loki-read
// 23100:3100`, ARTEMIS_LIVE_LOKI_URL=http://127.0.0.1:23100), adding the tenant
// header the query proxy sets in production. ARTEMIS_LIVE_CLUSTER/PROJECT pick
// the workspace (default mobile/console-android).
// TestLiveMobileIssues lists each demo workspace's issues and opens the first.
func TestLiveMobileIssues(t *testing.T) {
	svc := liveMobileService(t)
	ctx := context.Background()
	r, _ := ParseRange("7d")
	for _, project := range []string{"console-android", "artemis-sdk-demo", "artemis-ios-demo"} {
		w := Workspace{Cluster: "mobile", Project: project}
		started := time.Now()
		list, err := svc.MobileIssuesOf(ctx, w, r, RumFilter{})
		if err != nil {
			t.Fatalf("%s: %v", project, err)
		}
		t.Logf("%s: %d issues in %dms, truncated=%v", project, len(list.Issues), time.Since(started).Milliseconds(), list.Truncated)
		for _, i := range list.Issues {
			t.Logf("  %s %s %-30q %-60q frame=%q count=%d sessions=%d users=%v first=%s/%q new=%q status=%s",
				i.ID, i.Kind, i.Type, i.Message, i.Frame, i.Count, i.Sessions, derefI(i.Users), i.FirstSeen.Format(time.RFC3339), i.FirstVersion, i.NewIn, i.Status)
		}
		if len(list.Issues) == 0 {
			continue
		}
		detail, err := svc.MobileIssueOf(ctx, w, r, RumFilter{}, list.Issues[0].ID)
		if err != nil {
			t.Fatalf("%s detail: %v", project, err)
		}
		t.Logf("  detail: breakdowns=%v attributes=%v users=%v samples=%d breadcrumbs=%d (session %s)",
			detail.Breakdowns, detail.Attributes, detail.Users, len(detail.Samples), len(detail.Breadcrumbs), detail.BreadcrumbSession)
		for _, b := range detail.Breadcrumbs {
			t.Logf("    %s %-8s %-20s %s %s", b.Time.Format("15:04:05"), b.Kind, b.Screen, b.Detail, b.Message)
		}
	}
}

func liveMobileService(t *testing.T) *Service {
	t.Helper()
	raw := os.Getenv("ARTEMIS_LIVE_LOKI_URL")
	if raw == "" {
		t.Skip("ARTEMIS_LIVE_LOKI_URL not set")
	}
	target, err := url.Parse(raw)
	if err != nil {
		t.Fatal(err)
	}
	proxy := httputil.NewSingleHostReverseProxy(target)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		r.URL.Path = r.URL.Path[len("/loki"):]
		r.Header.Set("X-Scope-OrgID", "fake")
		r.Host = target.Host
		proxy.ServeHTTP(w, r)
	}))
	t.Cleanup(server.Close)
	return NewService(&Client{base: server.URL + "/prometheus", http: &http.Client{Timeout: 60 * time.Second}})
}

func TestLiveMobileCounts(t *testing.T) {
	raw := os.Getenv("ARTEMIS_LIVE_LOKI_URL")
	if raw == "" {
		t.Skip("ARTEMIS_LIVE_LOKI_URL not set")
	}
	target, err := url.Parse(raw)
	if err != nil {
		t.Fatal(err)
	}
	proxy := httputil.NewSingleHostReverseProxy(target)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		r.URL.Path = r.URL.Path[len("/loki"):]
		r.Header.Set("X-Scope-OrgID", "fake")
		r.Host = target.Host
		proxy.ServeHTTP(w, r)
	}))
	defer server.Close()
	client := &Client{base: server.URL + "/prometheus", http: &http.Client{Timeout: 60 * time.Second}}
	svc := NewService(client)
	w := Workspace{Cluster: os.Getenv("ARTEMIS_LIVE_CLUSTER"), Project: os.Getenv("ARTEMIS_LIVE_PROJECT")}
	if w.Cluster == "" {
		w = Workspace{Cluster: "mobile", Project: "console-android"}
	}
	ctx := context.Background()
	for _, key := range []string{"24h", "7d", "30d"} {
		r, _ := ParseRange(key)
		for _, search := range []string{"", "os:Android", "kind:request", "user:624b*", "version:0.1.0 -os:iOS"} {
			started := time.Now()
			got, err := svc.MobileCountsOf(ctx, w, r, RumFilter{Search: search})
			if err != nil {
				t.Fatalf("%s %q: %v", key, search, err)
			}
			c := got.Current
			t.Logf("%s %-24q %5dms sessions=%v users=%v crashed=%v crash_free=%v anr_free=%v events=%v failed=%d cold=%v warm=%v req=%v prev=%v versions=%d covered=%v capped=%v",
				key, search, time.Since(started).Milliseconds(), derefI(c.Sessions), derefI(c.Users), derefI(c.CrashedSessions), derefF(c.CrashFree), derefF(c.ANRFree), c.Events, c.FailedRequests,
				derefF(c.AppStartCold.P75), derefF(c.AppStartWarm.P75), derefF(c.RequestDuration.P50), got.Previous != nil, len(got.Versions), got.CoveredFrom, got.DistinctCapped)
		}
		list, err := svc.MobileOf(ctx, w, r, RumFilter{Search: "os:Android"})
		if err != nil {
			t.Fatalf("%s list: %v", key, err)
		}
		for _, s := range list.SessionList {
			if s.OS != "" && !strings.HasPrefix(s.OS, "Android") {
				t.Fatalf("os:Android listed %q", s.OS)
			}
		}
		t.Logf("%s list os:Android: %d sessions, %d lines", key, list.Sessions, list.Lines)
		facets, err := svc.MobileFacetsOf(ctx, w, r, RumFilter{Search: "os:Android"})
		if err != nil {
			t.Fatalf("%s facets: %v", key, err)
		}
		for _, facet := range facets.Facets {
			t.Logf("%s facet %-16s %-8s %v", key, facet.Key, facet.Measure, facet.Values)
		}
	}
}

func derefI(p *int) any {
	if p == nil {
		return nil
	}
	return *p
}

func derefF(p *float64) any {
	if p == nil {
		return nil
	}
	return *p
}

func TestLiveMobileSummary(t *testing.T) {
	svc := liveMobileService(t)
	ctx := context.Background()
	for _, project := range []string{"console-android", "artemis-sdk-demo", "artemis-ios-demo"} {
		w := Workspace{Cluster: "mobile", Project: project}
		for _, key := range []string{"24h", "7d"} {
			r, _ := ParseRange(key)
			started := time.Now()
			sum, err := svc.MobileSummaryOf(ctx, w, r, RumFilter{})
			if err != nil {
				t.Fatalf("%s %s: %v", project, key, err)
			}
			t.Logf("%s %s: %dms capped=%v versions=%d traffic=%d failing=%d slowest=%d", project, key, time.Since(started).Milliseconds(), sum.Capped, len(sum.Versions), len(sum.ScreenViews), len(sum.Failing), len(sum.Slowest))
			for _, v := range sum.Vitals {
				t.Logf("  %-14s %v prev=%v %s points=%d", v.Key, derefF(v.Value), derefF(v.Previous), v.Rating, len(v.Points))
			}
			for _, v := range sum.Versions {
				t.Logf("  version %-10s views=%d cold=%v warm=%v ttfd=%v", v.Version, v.ScreenViews, derefF(v.TTIDCold), derefF(v.TTIDWarm), derefF(v.TTFD))
			}
			for _, res := range sum.Failing {
				t.Logf("  failing %-8s %-40q %d/%d rate=%v prev=%v sessions=%v", res.Type, res.Name, res.Failed, res.Calls, derefF(res.ErrorRate), derefF(res.PrevErrorRate), derefI(res.Sessions))
			}
			for _, res := range sum.Slowest {
				t.Logf("  slow %-8s %-40q avg=%v bytes=%v", res.Type, res.Name, derefF(res.AvgMs), derefF(res.AvgBytes))
			}
		}
		r, _ := ParseRange("7d")
		for _, def := range MobileVitalDefs() {
			d, err := svc.MobileVitalOf(ctx, w, r, RumFilter{}, def.Key)
			if err != nil {
				t.Fatalf("%s vital %s: %v", project, def.Key, err)
			}
			top := ""
			if len(d.Screens) > 0 {
				top = fmt.Sprintf("%s=%v (%d/%d)", d.Screens[0].Name, derefF(d.Screens[0].Value), d.Screens[0].PoorCount, d.Screens[0].Events)
			}
			t.Logf("  vital %-14s events=%d poor=%d share=%v screens=%d versions=%d poor_sessions=%d top=%s", def.Key, d.Events, d.PoorCount, derefF(d.PoorShare), len(d.Screens), len(d.Versions), len(d.PoorSessions), top)
		}
	}
}

func TestLiveMobileExplorer(t *testing.T) {
	svc := liveMobileService(t)
	ctx := context.Background()
	r, _ := ParseRange("7d")
	w := Workspace{Cluster: "mobile", Project: "console-android"}
	for _, q := range []MobileExplorerQuery{
		{}, {With: []string{"crash"}}, {Type: "views"}, {Type: "resources", Viz: "timeseries", Group: "status"},
		{Type: "views", Viz: "toplist", Group: "screen"}, {Type: "resources", Viz: "table", Group: "route"},
		{Type: "sessions", Viz: "geomap"}, {Type: "resources", Viz: "distribution"}, {Type: "views", Viz: "funnel"},
		{Type: "errors", Viz: "timeseries", Measure: "sessions", Group: "kind"}, {Type: "long_tasks", Viz: "toplist", Measure: "p75", Group: "screen"},
	} {
		started := time.Now()
		got, err := svc.MobileExplorerOf(ctx, w, r, RumFilter{}, q)
		if err != nil {
			t.Fatalf("%+v: %v", q, err)
		}
		t.Logf("%-10s %-12s %-8s %-8s %4dms sampled=%v lines=%d series=%d rows=%d sessions=%d events=%d buckets=%v funnel=%v capped=%v",
			got.Type, got.Viz, got.Group, got.Measure, time.Since(started).Milliseconds(), got.Sampled, got.Lines, len(got.Series), len(got.Rows), len(got.Sessions), len(got.Events), got.Buckets, got.Funnel, got.Capped)
		for i, row := range got.Rows {
			if i < 4 {
				t.Logf("    row %-30q value=%v count=%d sessions=%v p75=%v", row.Name, derefF(row.Value), row.Count, derefI(row.Sessions), derefF(row.P75))
			}
		}
		if len(got.Sessions) > 0 {
			s := got.Sessions[0]
			t.Logf("    session %s views=%d actions=%d errors=%d frustr=%d %s→%s %s %s user=%q replay=%v traced=%v", s.ID[:8], s.Views, s.Actions, s.Errors, s.Frustrations, s.FirstScreen, s.LastScreen, s.Device, s.Network, s.User, s.Replay, s.Traced)
		}
	}
}

// TestLiveMobileSessionScope runs a run filter (user, the app's attributes)
// against a port-forwarded Loki: the session lookup and the joined filter
// must be LogQL Loki accepts, and a crash in a matching session must count.
func TestLiveMobileSessionScope(t *testing.T) {
	raw := os.Getenv("ARTEMIS_LIVE_LOKI_URL")
	if raw == "" {
		t.Skip("ARTEMIS_LIVE_LOKI_URL not set")
	}
	target, err := url.Parse(raw)
	if err != nil {
		t.Fatal(err)
	}
	proxy := httputil.NewSingleHostReverseProxy(target)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		r.URL.Path = r.URL.Path[len("/loki"):]
		r.Header.Set("X-Scope-OrgID", "fake")
		r.Host = target.Host
		proxy.ServeHTTP(w, r)
	}))
	defer server.Close()
	svc := NewService(&Client{base: server.URL + "/prometheus", http: &http.Client{Timeout: 60 * time.Second}})
	w := Workspace{Cluster: os.Getenv("ARTEMIS_LIVE_CLUSTER"), Project: os.Getenv("ARTEMIS_LIVE_PROJECT")}
	search := os.Getenv("ARTEMIS_LIVE_RUN_SEARCH")
	if w.Cluster == "" || search == "" {
		t.Skip("ARTEMIS_LIVE_CLUSTER, ARTEMIS_LIVE_PROJECT and ARTEMIS_LIVE_RUN_SEARCH name the data")
	}
	ctx := context.Background()
	r, _ := ParseRange("24h")
	q, err := ParseMobileSearch(search)
	if err != nil {
		t.Fatal(err)
	}
	end := svc.endOf(r)
	scoped := svc.MobileSessionScope(ctx, w, "", q, end.Add(-r.Duration), end)
	t.Logf("sessions %v cut %v", scoped.sessions, scoped.sessionsCut)
	counts, err := svc.MobileCountsOf(ctx, w, r, RumFilter{Search: search})
	if err != nil {
		t.Fatal(err)
	}
	issues, err := svc.MobileIssuesOf(ctx, w, r, RumFilter{Search: search})
	if err != nil {
		t.Fatal(err)
	}
	t.Logf("counts: sessions=%v crashed=%v crashes=%d; issues=%d", derefI(counts.Current.Sessions), derefI(counts.Current.CrashedSessions), counts.Current.Crashes, len(issues.Issues))
	explorer, err := svc.MobileExplorerOf(ctx, w, r, RumFilter{Search: search}, MobileExplorerQuery{Type: "errors", Viz: "toplist", Group: "kind"})
	if err != nil {
		t.Fatal(err)
	}
	t.Logf("explorer errors by kind: %+v", explorer.Rows)
}
