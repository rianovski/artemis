package artemis

import (
	"context"
	"strings"
	"testing"
	"time"
)

func TestMobileMessagesLoseWhatDiffersBetweenOccurrences(t *testing.T) {
	for in, want := range map[string]string{
		"Order 18342 not found":                                  "Order <n> not found",
		"timeout after 3.5s for user ab12cd34ef56":               "timeout after <n>s for user <id>",
		"bad id 123e4567-e89b-12d3-a456-426614174000":            "bad id <id>",
		"pointer 0x00007ffe at   frame":                          "pointer <hex> at frame",
		"mail budi@example.co.id refused":                        "mail <email> refused",
		"Unable to resolve host \"api.example.com\": No address": "Unable to resolve host \"api.example.com\": No address",
		"HTTP 503 on /orders/77":                                 "HTTP <n> on /orders/<n>",
	} {
		if got := normalizeMobileMessage(in); got != want {
			t.Errorf("%q → %q, want %q", in, got, want)
		}
	}
	if normalizeMobileMessage("Order 1 failed") != normalizeMobileMessage("Order 99231 failed") {
		t.Fatal("two orders are one issue")
	}
}

func TestTheTopFrameIsTheAppsOwnInnermostCode(t *testing.T) {
	java := "java.lang.IllegalStateException: boom\n\tat android.os.Handler.dispatch(Handler.java:1)\n\tat com.acme.orders.Cart.total(Cart.kt:42)\n\tat com.acme.orders.Main.onCreate(Main.kt:9)\n" +
		"Caused by: java.lang.NullPointerException\n\tat java.util.Objects.requireNonNull(Objects.java:1)\n\tat com.example.artemis.mobile.X.y(X.kt:1)\n\tat com.acme.orders.Price.of(Price.kt:7)"
	if got := mobileTopFrame(java); got != "com.acme.orders.Price.of" {
		t.Fatalf("java (deepest cause) = %q", got)
	}
	apple := "1   ArtemisDemo.debug.dylib              0x0000000100dc42ac $s11ArtemisDemo18HomeViewControllerC10loadOrders33_37D698E174ADC1356CD112D5B3B1F762LLyyF + 1296\n" +
		"3   UIKitCore                           0x0000000186314534 -[UIApplication sendAction:to:from:forEvent:] + 96"
	if got := mobileTopFrame(apple); got != "ArtemisDemo.HomeViewController.loadOrders" {
		t.Fatalf("apple = %q", got)
	}
	// A signal: the SDK's handler sits above the trampoline; the fault is below it.
	signal := "1   DemoShop.debug.dylib  0x00000001051bac90 $sSa30withUnsafeMutableBufferPointeryqd__qd__SryxGzqd_0_YKXEqd_0_YKs5ErrorRd_0_r0_lF + 232\n" +
		"2   DemoShop.debug.dylib  0x00000001051b3e64 $s13ArtemisMobile10CrashStateO8onSignalyys5Int32VFZ + 2384\n" +
		"5   libsystem_platform.dylib  0x00000001049c7700 _sigtramp + 52\n" +
		"6   DemoShop.debug.dylib  0x00000001051e48d8 $s13ArtemisMobile8CapturerC4walk33_701F656ABFDA85923E938A69C4D4A822LL_2in5scale + 3932\n" +
		"7   DemoShop.debug.dylib  0x00000001051e0000 $s8DemoShop13IncidentsViewV4bodyQrvg + 12\n"
	if got := mobileTopFrame(signal); got != "DemoShop.IncidentsView.body" {
		t.Fatalf("signal = %q", got)
	}
	// Symbolicated from the build's dSYMs: the inlined standard library above the
	// app's function is skipped, and the line is not part of the group.
	symbolicated := "2   ArtemisDemo  0x00000001008389fc _allocateUninitializedArray [inlined]\n" +
		"2   ArtemisDemo  0x00000001008389fc submit (AppDelegate.swift:41)\n" +
		"3   ArtemisDemo  0x00000001008357e8 $sIeg_IeyB_TR + 28\n"
	if got := mobileTopFrame(symbolicated); got != "submit" {
		t.Fatalf("symbolicated = %q", got)
	}
	inlinedApp := "0   Inline  0x00000001002004c0 checkout (standby-inline.c:3) [inlined]\n" +
		"0   Inline  0x00000001002004c0 submitOrder (standby-inline.c:6)\n"
	if got := mobileTopFrame(inlinedApp); got != "checkout" {
		t.Fatalf("inlined app function = %q", got)
	}
	// Only the SDK's own code (its replay capturer, on a timer): the SDK is named.
	sdkOnly := "5   libsystem_platform.dylib  0x00000001049c7700 _sigtramp + 52\n" +
		"6   DemoShop.debug.dylib  0x00000001051e48d8 $s13ArtemisMobile8CapturerC4walk33_701F656ABFDA85923E938A69C4D4A822LL_2in5scale + 3932\n" +
		"19  DemoShop.debug.dylib  0x00000001051c67bc $sSo7NSTimerCIeghg_ABIeyBhy_TR + 72\n" +
		"20  Foundation  0x000000018112ea9c __NSFireTimer + 56\n" +
		"40  DemoShop.debug.dylib  0x00000001051c0000 __debug_main_executable_dylib_entry_point + 64\n" +
		"41  dyld  0x0000000180000000 start + 6000\n" +
		"42  ???   0x0000000104a4cd54 0x0 + [number]"
	if got := mobileTopFrame(sdkOnly); got != "ArtemisMobile.Capturer.walk" {
		t.Fatalf("sdk only = %q", got)
	}
	if got := mobileTopFrame("x\n\tat com.example.artemis.mobile.Replay.capture(Replay.kt:3)\n\tat android.os.Looper.loop(Looper.java:1)"); got != "com.example.artemis.mobile.Replay.capture" {
		t.Fatalf("sdk only (java) = %q", got)
	}
	if got := mobileTopFrame("only system\n\tat java.lang.Thread.run(Thread.java:1)"); got != "" {
		t.Fatalf("no app frame = %q", got)
	}
	if swiftReadable("-[UIButton tap]") != "-[UIButton tap]" {
		t.Fatal("an Objective-C name stays as it is")
	}
}

// issueLoki answers the issue line reads by time window, the session user
// join and the version list, and the breadcrumbs for one session.
type issueLoki struct {
	countsLoki
	lines       []LogEntry
	breadcrumbs []LogEntry
	queries     []string
}

func (f *issueLoki) LokiStreams(_ context.Context, q string, start, end time.Time, _ int) ([]LogStream, error) {
	f.mu.Lock()
	f.queries = append(f.queries, q)
	f.mu.Unlock()
	if strings.Contains(q, "session_id=\"") {
		return []LogStream{{Labels: map[string]string{"service_name": "orders"}, Lines: f.breadcrumbs}}, nil
	}
	in := []LogEntry{}
	for _, l := range f.lines {
		if !l.Time.Before(start) && !l.Time.After(end) {
			in = append(in, l)
		}
	}
	return []LogStream{{Labels: map[string]string{"service_name": "orders"}, Lines: in}}, nil
}

func TestMobileIssuesGroupCountPeopleAndKnowWhatIsNew(t *testing.T) {
	now := time.Date(2026, 11, 12, 10, 0, 0, 0, time.UTC)
	crash := func(at time.Time, session, version, message string) LogEntry {
		return LogEntry{Time: at, Line: `kind=crash session_id=` + session + ` app_version=` + version + ` device_model=Pixel os_name=Android os_version=15 screen=Cart custom_region=north exception_type=java.lang.IllegalStateException message="` + message + `" stack="java.lang.IllegalStateException\n\tat com.acme.Cart.total(Cart.kt:4)"`}
	}
	f := &issueLoki{}
	f.lines = []LogEntry{
		crash(now.Add(-time.Hour), "s1", "2.1", "Order 7 empty"),
		crash(now.Add(-2*time.Hour), "s2", "2.1", "Order 99 empty"),
		crash(now.Add(-3*time.Hour), "s3", "2.1", "Order 5 empty"),
		// An old issue, seen three days ago in 2.0 and again today.
		{Time: now.Add(-72 * time.Hour), Line: `kind=error session_id=s0 app_version=2.0 exception_type=IOException message="offline"`},
		{Time: now.Add(-30 * time.Minute), Line: `kind=error session_id=s4 app_version=2.1 exception_type=IOException message="offline"`},
	}
	f.breadcrumbs = []LogEntry{
		{Time: now.Add(-time.Hour - 20*time.Second), Line: `kind=screen session_id=s1 screen=Cart`},
		{Time: now.Add(-time.Hour - 5*time.Second), Line: `kind=request session_id=s1 http_method=GET http_route=/cart status=500 duration_ms=120 trace_id=0af7651916cd43dd8448eb211c80319c`},
		{Time: now.Add(-time.Hour), Line: `kind=crash session_id=s1 exception_type=java.lang.IllegalStateException`},
		{Time: now.Add(-time.Hour + time.Minute), Line: `kind=session session_id=s1`},
	}
	f.answer = func(q string) ([]Sample, error) {
		switch {
		case strings.Contains(q, "user_email"):
			// s1 and s2 are the same person; s3 never says who it is.
			return []Sample{
				{Labels: map[string]string{"service_name": "orders", "session_id": "s1", "user_email": "budi@example.com"}, Value: 3},
				{Labels: map[string]string{"service_name": "orders", "session_id": "s2", "user_id": "u-1", "user_email": "budi@example.com"}, Value: 3},
			}, nil
		case strings.Contains(q, "app_version"):
			return []Sample{{Labels: map[string]string{"service_name": "orders", "app_version": "2.1"}, Value: 9}}, nil
		}
		return nil, nil
	}
	resolvedAt := now.Add(-2 * time.Hour)
	stored := map[string]IssueState{mobileIssueID("orders", "error", "IOException", "offline", ""): {Status: "resolved", UpdatedBy: "a", UpdatedAt: resolvedAt}}
	states := func(context.Context, Workspace) (map[string]IssueState, error) {
		out := map[string]IssueState{}
		for k, v := range stored {
			out[k] = v
		}
		return out, nil
	}
	s := NewService(f).WithClock(func() time.Time { return now }).WithIssueStates(states)
	r, _ := ParseRange("24h")
	got, err := s.MobileIssuesOf(context.Background(), demo, r, RumFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Issues) != 2 {
		t.Fatalf("issues = %+v", got.Issues)
	}
	cart := got.Issues[0]
	if cart.Count != 3 || cart.Sessions != 3 || cart.Message != "Order <n> empty" || cart.Frame != "com.acme.Cart.total" || !ValidMobileIssueID(cart.ID) {
		t.Fatalf("cart = %+v", cart)
	}
	if cart.Users == nil || *cart.Users != 1 {
		t.Fatalf("one person behind two sessions: %+v", cart.Users)
	}
	if cart.NewIn != "2.1" || cart.FirstVersion != "2.1" || cart.Status != "open" {
		t.Fatalf("new in the newest version: %+v", cart)
	}
	offline := got.Issues[1]
	if offline.NewIn != "" || offline.FirstVersion != "2.0" || !offline.FirstSeen.Equal(now.Add(-72*time.Hour)) {
		t.Fatalf("an old issue is not new: %+v", offline)
	}
	if offline.RegressedIn != "2.1" || offline.Status != "open" {
		t.Fatalf("resolved, then seen again: %+v", offline)
	}
	if offline.Users != nil {
		t.Fatalf("no session names anyone: %+v", offline.Users)
	}

	// The failures are kept a while (shared); a status set meanwhile shows at once.
	f.mu.Lock()
	reads := len(f.queries)
	f.mu.Unlock()
	stored[cart.ID] = IssueState{Status: "ignored", UpdatedBy: "b", UpdatedAt: now}
	again, err := s.MobileIssuesOf(context.Background(), demo, r, RumFilter{})
	if err != nil {
		t.Fatal(err)
	}
	f.mu.Lock()
	after := len(f.queries)
	f.mu.Unlock()
	if after != reads {
		t.Fatalf("the failures were read again: %d → %d store reads", reads, after)
	}
	if again.Issues[0].ID != cart.ID || again.Issues[0].Status != "ignored" {
		t.Fatalf("status set after the read = %+v", again.Issues[0])
	}
	delete(stored, cart.ID)

	detail, err := s.MobileIssueOf(context.Background(), demo, r, RumFilter{}, cart.ID)
	if err != nil {
		t.Fatal(err)
	}
	if detail.BreadcrumbSession != "s1" || len(detail.Breadcrumbs) != 3 || detail.Breadcrumbs[1].TraceID == "" || detail.Breadcrumbs[2].Kind != "crash" {
		t.Fatalf("breadcrumbs up to the crash, not after: %+v", detail.Breadcrumbs)
	}
	if len(detail.Users) != 1 || detail.Users[0].Name != "budi@example.com" || detail.Users[0].Count != 2 {
		t.Fatalf("users = %+v", detail.Users)
	}
	if len(detail.Attributes) != 1 || detail.Attributes[0].Key != "custom.region" || len(detail.Samples) != 3 || !strings.Contains(detail.Stack, "Cart.kt") {
		t.Fatalf("detail = %+v", detail)
	}
	if _, err := s.MobileIssueOf(context.Background(), demo, r, RumFilter{}, "mobile:000000000000"); err != ErrMobileIssueNotFound {
		t.Fatalf("unknown = %v", err)
	}
	if _, err := s.MobileIssueOf(context.Background(), demo, r, RumFilter{}, "abc"); err == nil {
		t.Fatal("a malformed id is refused")
	}

	// Monitors: one new issue, one person at most.
	for key, want := range map[string]float64{"mobile_new_issue": 1, "mobile_issue_users": 1} {
		for _, tpl := range MonitorTemplates {
			if tpl.Key != key {
				continue
			}
			samples, err := tpl.eval(context.Background(), s, demo, Monitor{})
			if err != nil || len(samples) != 1 || samples[0].Value != want || samples[0].Labels["service_name"] != "orders" {
				t.Fatalf("%s = %+v %v", key, samples, err)
			}
		}
	}
}

func TestMobileIssueIDsAreStoredBesideErrorTrackingOnes(t *testing.T) {
	if !ValidMobileIssueID("mobile:0123456789ab") || ValidMobileIssueID("0123456789ab") || ValidMobileIssueID("mobile:xyz") {
		t.Fatal("mobile ids")
	}
	if mobileIssueID("a", "crash", "T", "m", "f") == mobileIssueID("b", "crash", "T", "m", "f") {
		t.Fatal("each app has its own issues")
	}
}
