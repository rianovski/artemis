package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

func TestRumExplorerGroupsPagesAndSessionsWithinTheWorkspace(t *testing.T) {
	now := time.Date(2026, 10, 23, 10, 0, 0, 0, time.UTC)
	f := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"service_name": "web"}, Lines: []LogEntry{
		{Time: now, Line: `kind=measurement type=web-vitals lcp=100 page_url="https://example.test/orders?token=secret#part" session_id=s1 browser_name=Firefox browser_os=Linux`},
		{Time: now.Add(-time.Minute), Line: `kind=measurement type=web-vitals lcp=400 page_url=https://example.test/orders session_id=s1`},
		{Time: now.Add(-2 * time.Minute), Line: `kind=event event_name=faro.tracing.fetch event_data_http.response.status_code=500 session_id=s1 page_url=https://example.test/orders traceID=2c64f1fd89f3f98569713872584f5ba6`},
		{Time: now.Add(-3 * time.Minute), Line: `kind=exception value="failed request" session_id=s2 page_url=https://example.test/orders`},
		{Time: now.Add(-4 * time.Minute), Line: `kind=event event_name=loaded page_url=javascript:alert(1)`},
	}}}}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	got, err := s.RUMExplorerOf(context.Background(), demo, r, RumFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Sessions) != 2 || len(got.Pages) != 1 || got.WithoutSession != 1 {
		t.Fatalf("summary = %+v", got)
	}
	session := got.Sessions[0]
	if session.ID != "s1" || session.Events != 3 || session.Failed != 1 || session.Browser != "Firefox" || session.TraceID == "" {
		t.Fatalf("session = %+v", session)
	}
	page := got.Pages[0]
	if page.URL != "https://example.test/orders" || page.Sessions != 2 || page.Errors != 1 || page.Failed != 1 || page.Vitals[0].P75 == nil || *page.Vitals[0].P75 != 400 {
		t.Fatalf("page = %+v", page)
	}
	for _, query := range f.logQL {
		if !strings.Contains(query, `cluster="shop-k3s"`) || !strings.Contains(query, `project="shop-platform"`) {
			t.Fatalf("unscoped query: %s", query)
		}
	}
	detail, err := s.RUMExplorerOf(context.Background(), demo, r, RumFilter{App: "web", Session: "s1"})
	if err != nil || len(detail.Sessions) != 1 || len(detail.Events) != 3 {
		t.Fatalf("detail = %+v, %v", detail, err)
	}
	for _, bad := range []RumFilter{{Session: `s" or true`}, {Session: "s\n1"}, {App: "x\ny"}} {
		if _, err := s.RUMExplorerOf(context.Background(), demo, r, bad); err != ErrInvalidQuery {
			t.Errorf("%+v = %v", bad, err)
		}
	}
}

func TestRumEventDetailNamesTheRequestWithoutItsQuery(t *testing.T) {
	detail, duration := rumEventDetail(`kind=event event_name=faro.tracing.fetch event_data_duration_ns=112999936 event_data_http.request.method=GET event_data_url.full="https://example.test/shop/orders/1?token=secret#x"`, "event")
	if detail != "GET /shop/orders/1" || duration == nil || *duration < 112.9 || *duration > 113.1 {
		t.Fatalf("detail = %q, %v", detail, duration)
	}
	detail, duration = rumEventDetail(`kind=event event_name=faro.performance.resource event_data_duration=113 event_data_initiatorType=fetch event_data_name="https://example.test/a?b=c"`, "event")
	if detail != "fetch /a" || duration == nil || *duration != 113 {
		t.Fatalf("resource detail = %q, %v", detail, duration)
	}
	if detail, _ := rumEventDetail(`kind=measurement type=web-vitals lcp=1200 cls=0.05`, "measurement"); detail != "LCP 1200 ms · CLS 0.050" {
		t.Fatalf("vitals detail = %q", detail)
	}
	if detail, _ := rumEventDetail(`kind=event event_name=session_start`, "event"); detail != "" {
		t.Fatalf("plain event detail = %q", detail)
	}
}

func TestTrimSeriesDropsBucketsPastTheEnd(t *testing.T) {
	got := trimSeries([]Series{{Points: []Point{{T: 60, V: 1}, {T: 120, V: 2}, {T: 180, V: 0}}}}, 150)
	if len(got[0].Points) != 2 || got[0].Points[1].T != 120 {
		t.Fatalf("points = %+v", got[0].Points)
	}
}

func TestRumExplorerSplitsFrontendsThatShareOneKey(t *testing.T) {
	now := time.Date(2026, 11, 17, 6, 0, 0, 0, time.UTC)
	f := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"service_name": "demo-shop-web"}, Lines: []LogEntry{
		{Time: now, Line: `kind=event event_name=loaded app_name=demo-shop-web app_component=demo-shopv2-fe-promo session_id=s1 page_url=https://x.test/promosi`},
		{Time: now.Add(-time.Minute), Line: `kind=event event_name=loaded app_name=demo-shop-web app_component=demo-shopv2-fe-web session_id=s2 page_url=https://x.test/`},
		{Time: now.Add(-2 * time.Minute), Line: `kind=event event_name=loaded app_name=demo-shop-web session_id=s3 page_url=https://x.test/old`},
	}}}}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	all, err := s.RUMExplorerOf(context.Background(), demo, r, RumFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if strings.Join(all.Apps, ",") != "demo-shop-web,demo-shopv2-fe-promo,demo-shopv2-fe-web" {
		t.Fatalf("apps = %v", all.Apps)
	}
	promo, err := s.RUMExplorerOf(context.Background(), demo, r, RumFilter{App: "demo-shopv2-fe-promo"})
	if err != nil || len(promo.Sessions) != 1 || promo.Sessions[0].ID != "s1" {
		t.Fatalf("promo = %+v, %v", promo, err)
	}
	q := f.logQL[len(f.logQL)-1]
	if !strings.Contains(q, `|~ "app_(component|name)=demo-shopv2-fe-promo( |$)"`) || strings.Contains(q, "service_name=") {
		t.Fatalf("query = %s", q)
	}
}
