package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

func TestMobileSummarisesCrashesScreensAndVersionsWithinTheWorkspace(t *testing.T) {
	now := time.Date(2026, 10, 30, 10, 0, 0, 0, time.UTC)
	meta := `app_version=1.2.0 os_name=iOS os_version=18.1 device_model=iPhone16,1`
	f := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"service_name": "orders"}, Lines: []LogEntry{
		{Time: now, Line: `kind=crash session_id=s1 screen=Checkout exception_type=SIGABRT message="index out of range" stack="main.swift:12" ` + meta},
		{Time: now.Add(-time.Minute), Line: `kind=request session_id=s1 screen=Checkout http_method=POST http_route=/api/orders status=500 duration_ms=800 trace_id=2c64f1fd89f3f98569713872584f5ba6 ` + meta},
		{Time: now.Add(-2 * time.Minute), Line: `kind=screen session_id=s1 screen=Checkout duration_ms=900 ` + meta},
		{Time: now.Add(-3 * time.Minute), Line: `kind=app_start session_id=s1 duration_ms=1000 ` + meta},
		{Time: now.Add(-4 * time.Minute), Line: `kind=app_start session_id=s2 duration_ms=3000 app_version=1.1.0 os_name=Android os_version=15 device_model=Pixel8`},
		{Time: now.Add(-5 * time.Minute), Line: `kind=screen session_id=s2 screen=Home duration_ms=100 app_version=1.1.0 os_name=Android os_version=15 device_model=Pixel8`},
		{Time: now.Add(-6 * time.Minute), Line: `kind=request session_id=s2 status=200 trace_id=bad`},
	}}}}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	got, err := s.MobileOf(context.Background(), demo, r, RumFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if got.Sessions != 2 || got.Crashes != 1 || got.Failed != 1 || got.CrashFree == nil || *got.CrashFree != .5 {
		t.Fatalf("summary = %+v", got)
	}
	if *got.AppStartP50 != 1000 || *got.AppStartP95 != 3000 {
		t.Fatalf("app start = %v, %v", *got.AppStartP50, *got.AppStartP95)
	}
	if len(got.Screens) != 2 || got.Screens[0].Name != "Checkout" || got.Screens[0].Errors != 1 || *got.Screens[0].P75Ms != 900 {
		t.Fatalf("screens = %+v", got.Screens)
	}
	if len(got.CrashGroups) != 1 || got.CrashGroups[0].Type != "SIGABRT" || got.CrashGroups[0].Sessions != 1 {
		t.Fatalf("crashes = %+v", got.CrashGroups)
	}
	if len(got.Versions) != 2 || got.Systems[0].Sessions != 1 {
		t.Fatalf("breakdowns = %+v, %+v", got.Versions, got.Systems)
	}
	for _, version := range got.Versions {
		if version.Name == "1.2.0" && (version.Crashes != 1 || *version.CrashFree != 0) {
			t.Fatalf("version = %+v", version)
		}
	}
	if len(got.Events) != 2 {
		t.Fatalf("without a session only failures are listed: %+v", got.Events)
	}
	for _, query := range f.logQL {
		if !strings.Contains(query, `cluster="shop-k3s"`) || !strings.Contains(query, `project="shop-platform"`) || !strings.Contains(query, `source="mobile"`) {
			t.Fatalf("unscoped query: %s", query)
		}
	}
	detail, err := s.MobileOf(context.Background(), demo, r, RumFilter{App: "orders", Session: "s2"})
	if err != nil || detail.Sessions != 1 || len(detail.Events) != 3 {
		t.Fatalf("detail = %+v, %v", detail, err)
	}
	for _, event := range detail.Events {
		if event.TraceID != "" {
			t.Fatalf("a bad trace id was kept: %+v", event)
		}
	}
	if _, err := s.MobileOf(context.Background(), demo, r, RumFilter{Session: `s" or true`}); err != ErrInvalidQuery {
		t.Errorf("bad session = %v", err)
	}
}
