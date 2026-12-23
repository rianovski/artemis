package artemis

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

const oneKEV = `{"vulnerabilities":[{"cveID":"CVE-2024-0002","dateAdded":"2026-01-02","dueDate":"2026-01-23","knownRansomwareCampaignUse":"Unknown"},{"cveID":"CVE-2099-0002","dateAdded":"2026-01-02"}]}`

// kevFeeds serves the catalogue through kev and answers for nothing else.
func kevFeeds(t *testing.T, store *SQLAdapter, kev http.HandlerFunc) *AdvisoryReader {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.URL.Path == "/kev":
			kev(w, r)
		case r.URL.Path == "/epss":
			_, _ = w.Write([]byte(`{"data":[]}`))
		default:
			_, _ = w.Write([]byte(`{"id":"CVE-2024-0002","summary":"s"}`))
		}
	}))
	t.Cleanup(srv.Close)
	r := NewAdvisoryReader(srv.Client(), store)
	r.osvURL, r.epssURL, r.kevURL = srv.URL+"/osv/", srv.URL+"/epss", srv.URL+"/kev"
	return r
}

// A page waits a second and a half for the feeds. Its end must not end the
// download, nor leave the callers after it without the list.
func TestKEVOutlivesTheCallerThatAsked(t *testing.T) {
	var reads atomic.Int32
	release := make(chan struct{})
	r := kevFeeds(t, nil, func(w http.ResponseWriter, _ *http.Request) {
		reads.Add(1)
		<-release
		_, _ = w.Write([]byte(oneKEV))
	})
	ids := []string{"CVE-2024-0002"}
	short, cancel := context.WithTimeout(context.Background(), 30*time.Millisecond)
	defer cancel()
	_, sources := r.Exploits(short, ids)
	close(release)
	if sources["kev"] != "unavailable" {
		t.Fatalf("the list was not there yet, sources = %v", sources)
	}
	got, sources := r.Exploits(context.Background(), ids)
	if sources["kev"] != "ok" || sources["epss"] != "ok" || got["CVE-2024-0002"].KEV == nil {
		t.Fatalf("the next caller got %v from %v", got, sources)
	}
	if reads.Load() != 1 {
		t.Fatalf("the catalogue was read %d times", reads.Load())
	}
}

func TestKEVTriesAgainAfterAFailedDownload(t *testing.T) {
	var reads atomic.Int32
	var down atomic.Bool
	down.Store(true)
	r := kevFeeds(t, nil, func(w http.ResponseWriter, _ *http.Request) {
		reads.Add(1)
		if down.Load() {
			w.WriteHeader(http.StatusServiceUnavailable)
			return
		}
		_, _ = w.Write([]byte(oneKEV))
	})
	status := func() string {
		_, sources := r.Exploits(context.Background(), []string{"CVE-2024-0002"})
		return sources["kev"]
	}
	back := func(d time.Duration, at *time.Time) {
		r.kevMu.Lock()
		defer r.kevMu.Unlock()
		*at = time.Now().Add(-d)
	}
	if got := status(); got != "unavailable" {
		t.Fatalf("a failed download reads as %q", got)
	}
	down.Store(false)
	if got := status(); got != "unavailable" || reads.Load() != 1 {
		t.Fatalf("tries are not spaced: %q after %d reads", got, reads.Load())
	}
	back(kevRetry+time.Second, &r.kevTried)
	if got := status(); got != "ok" || reads.Load() != 2 {
		t.Fatalf("not tried again: %q after %d reads", got, reads.Load())
	}
	// A day-old list serves while a new one cannot be read.
	down.Store(true)
	back(25*time.Hour, &r.kevAt)
	back(kevRetry+time.Second, &r.kevTried)
	if got := status(); got != "ok" {
		t.Fatalf("the day-old list was dropped: %q", got)
	}
}

// A record made while a feed was down is not kept for the day.
func TestIntegrationAdvisoryIsReadAgainWhenAFeedWasDown(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	t.Cleanup(func() { db.Close() })
	const id = "CVE-2099-0002"
	t.Cleanup(func() {
		_, _ = db.ExecContext(context.Background(), "DELETE FROM observability.observability_cve_details WHERE id = $1", id)
	})
	var down atomic.Bool
	down.Store(true)
	r := kevFeeds(t, NewSQLAdapter(db), func(w http.ResponseWriter, _ *http.Request) {
		if down.Load() {
			w.WriteHeader(http.StatusServiceUnavailable)
			return
		}
		_, _ = w.Write([]byte(oneKEV))
	})
	ctx := context.Background()
	a, err := r.Advisory(ctx, id)
	if err != nil || a.Sources["kev"] != "unavailable" || a.KEV != nil {
		t.Fatalf("while the feed is down: %+v, %v", a, err)
	}
	down.Store(false)
	r.kevMu.Lock()
	r.kevTried = time.Time{}
	r.kevMu.Unlock()
	if a, err = r.Advisory(ctx, id); err != nil || a.Sources["kev"] != "ok" || a.KEV == nil {
		t.Fatalf("once it answers: %+v, %v", a, err)
	}
	first := a.FetchedAt
	if a, err = r.Advisory(ctx, id); err != nil || !a.FetchedAt.Equal(first) {
		t.Fatalf("a complete record is kept: %v then %v, %v", first, a.FetchedAt, err)
	}
}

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
