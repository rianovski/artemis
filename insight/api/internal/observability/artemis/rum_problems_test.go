package artemis

import (
	"fmt"
	"testing"
	"time"
)

func TestRumProblemsCountsOneErrorOnce(t *testing.T) {
	end := time.Date(2026, 12, 24, 12, 0, 0, 0, time.UTC)
	start := end.Add(-time.Hour)
	line := func(ago time.Duration, text string) LogEntry { return LogEntry{Time: end.Add(-ago), Line: text} }
	exceptions := []LogStream{{Labels: map[string]string{"service_name": "shop"}, Lines: []LogEntry{
		line(time.Minute, `kind=exception type=TypeError value="order 81 is undefined" page_url="https://shop.example/orders/81?token=x" session_id=a browser_name=Safari traceID=t1`),
		line(2*time.Minute, `kind=exception type=TypeError value="order 9 is undefined" page_url="https://shop.example/orders/9" session_id=a browser_name=Safari traceID=t2`),
		line(50*time.Minute, `kind=exception type=TypeError value="order 9 is undefined" page_url="https://shop.example/cart" session_id=b browser_name=Safari`),
	}}}
	failed := []LogStream{{Labels: map[string]string{"service_name": "shop"}, Lines: []LogEntry{
		line(3*time.Minute, `kind=event event_data_http.request.method=POST event_data_url.full="https://shop.example/api/pay/550e8400-e29b-41d4-a716-446655440000?card=1" event_data_http.response.status_code=502 session_id=c`),
		line(4*time.Minute, `kind=event event_data_name="https://shop.example/logo.png" event_data_responseStatus=404`),
	}}}
	got, since := rumProblems(exceptions, failed, start, end)
	if len(got) != 3 || !since.Equal(start) {
		t.Fatalf("got %d problems since %s: %+v", len(got), since, got)
	}
	first := got[0]
	if first.Name != "TypeError: order <n> is undefined" || first.Count != 3 || first.Sessions != 2 || first.TraceID != "t1" || first.Session != "a" {
		t.Errorf("first = %+v", first)
	}
	if fmt.Sprint(first.Pages) != "[{/orders/:id 2} {/cart 1}]" || fmt.Sprint(first.Browsers) != "[{Safari 2}]" {
		t.Errorf("pages %v, browsers %v", first.Pages, first.Browsers)
	}
	if first.Points[4].V != 1 || first.Points[23].V != 2 || !first.First.Equal(end.Add(-50*time.Minute)) {
		t.Errorf("points %v, first seen %s", first.Points, first.First)
	}
	if got[1].Name != "POST /api/pay/:id" || got[1].Status != 502 || got[2].Name != "/logo.png" || got[2].Sessions != 0 {
		t.Errorf("requests = %+v, %+v", got[1], got[2])
	}
}

func TestRumProblemsSaysFromWhenItRead(t *testing.T) {
	end := time.Date(2026, 12, 24, 12, 0, 0, 0, time.UTC)
	lines := make([]LogEntry, rumProblemLines)
	for i := range lines {
		lines[i] = LogEntry{Time: end.Add(-time.Duration(i) * time.Second), Line: "kind=exception value=broken"}
	}
	old := LogEntry{Time: end.Add(-50 * time.Minute), Line: "kind=event event_data_responseStatus=500"}
	got, since := rumProblems([]LogStream{{Lines: lines}}, []LogStream{{Lines: []LogEntry{old}}}, end.Add(-time.Hour), end)
	if !since.Equal(end.Add(-999 * time.Second)) {
		t.Errorf("since = %s", since)
	}
	sum := 0.0
	for _, p := range got[0].Points {
		sum += p.V
	}
	if sum != rumProblemLines || got[1].Count != 1 {
		t.Errorf("%v points, %+v", sum, got[1])
	}
}
