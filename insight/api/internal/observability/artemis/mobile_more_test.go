package artemis

import (
	"archive/zip"
	"bytes"
	"compress/gzip"
	"context"
	"encoding/base64"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"testing"
	"time"
)

func TestMobileReadsTheSDKsRicherEvents(t *testing.T) {
	now := time.Date(2026, 11, 12, 10, 0, 0, 0, time.UTC)
	at := func(minutes int) time.Time { return now.Add(-time.Duration(minutes) * time.Minute) }
	who := ` app_version=2.0.0 dealer_code=D01 dealer_name="Dealer One" user_id=u1 network_type=cellular`
	f := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"service_name": "demo-workshop"}, Lines: []LogEntry{
		{Time: at(1), Line: `kind=anr session_id=s1 screen=Pkb anr_source=watchdog exception_type=ANR stack="at a.b.c(SourceFile:3)"` + who},
		{Time: at(2), Line: `kind=request session_id=s1 graphql_operation=UpdateBookingStatus graphql_type=mutation graphql_outcome=error graphql_error_code=FORBIDDEN status=200 duration_ms=300` + who},
		{Time: at(3), Line: `kind=request session_id=s1 graphql_operation=RequestBookAvailableSlotFromResourceMgmt graphql_type=query graphql_outcome=ok status=200 duration_ms=120` + who},
		{Time: at(4), Line: `kind=screen session_id=s1 screen=Pkb ttid_ms=2500 ttfd_ms=4000 time_spent_ms=60000 frames_total=1000 frames_slow=300 frames_frozen=20` + who},
		{Time: at(5), Line: `kind=action session_id=s1 screen=Pkb action_type=tap action_target=btn_save frustration=rage_tap` + who},
		{Time: at(6), Line: `kind=printer session_id=s1 printer_brand=ZEBRA printer_transport=bluetooth printer_language=ZPL outcome=error error_type=com.zebra.sdk.comm.ConnectionException duration_ms=9000` + who},
		{Time: at(7), Line: `kind=printer session_id=s1 printer_brand=ZEBRA printer_transport=bluetooth printer_language=ZPL outcome=ok duration_ms=4000` + who},
		{Time: at(8), Line: `kind=vitals session_id=s1 battery_level=8 thermal=severe` + who},
		{Time: at(9), Line: `kind=app_start session_id=s1 start_type=cold duration_ms=6000 phase_process_ms=500 phase_application_ms=4000 phase_first_frame_ms=1500` + who},
		{Time: at(10), Line: `kind=camera session_id=s2 camera_feature=ktp_capture error_type=ImageCaptureException app_version=2.0.0`},
		{Time: at(11), Line: `kind=session session_id=s2 replay=true app_version=2.0.0`},
	}}}}
	settings := fakeMobileSettings{"demo-workshop": {Journeys: []MobileJourneyDef{{Key: "booking", Name: "Booking", Steps: []MobileJourneyStepDef{
		{Name: "Find a slot", Operations: []string{"RequestBookAvailableSlotFromResourceMgmt"}},
		{Name: "Update booking", Operations: []string{"UpdateBookingStatus"}},
	}}}}}
	s := NewService(f).WithClock(func() time.Time { return now }).WithMobileSettings(settings)
	r, _ := ParseRange("1h")
	got, err := s.MobileOf(context.Background(), demo, r, RumFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(f.logQL[0], `| kind!="replay"`) {
		t.Fatalf("replay lines are not left out: %s", f.logQL[0])
	}
	if got.ANRs != 1 || got.ANRFree == nil || *got.ANRFree != .5 || got.GraphQLErrors != 1 {
		t.Fatalf("anr/graphql = %d %v %d", got.ANRs, got.ANRFree, got.GraphQLErrors)
	}
	if got.Startup.ColdCount != 1 || *got.Startup.ColdP50 != 6000 || *got.Startup.ApplicationM != 4000 {
		t.Fatalf("startup = %+v", got.Startup)
	}
	if len(got.ScreenPerf) != 1 || *got.ScreenPerf[0].TTIDP75 != 2500 || *got.ScreenPerf[0].FrozenFrames != .02 || got.ScreenPerf[0].RageTaps != 1 {
		t.Fatalf("screen perf = %+v", got.ScreenPerf)
	}
	if got.Operations[0].Name != "UpdateBookingStatus" || got.Operations[0].GraphQLErrors != 1 || got.Operations[0].TopError != "FORBIDDEN" {
		t.Fatalf("operations = %+v", got.Operations)
	}
	attr := func(key, value string) *MobileAttributeValue {
		for _, a := range got.Attributes {
			for i := range a.Values {
				if a.Key == key && a.Values[i].Value == value {
					return &a.Values[i]
				}
			}
		}
		return nil
	}
	if d := attr("dealer_code", "D01"); d == nil || d.Users != 1 || d.ANRs != 1 || d.Sessions != 1 {
		t.Fatalf("legacy fields are not attributes: %+v", got.Attributes)
	}
	events := map[string]MobileCustomEvent{}
	for _, e := range got.CustomEvents {
		events[e.Name] = e
	}
	job := events["printer.job"]
	if job.Count != 2 || job.Failed != 1 || job.TopError != "ConnectionException" || !hasCount(job.FailingWith, "printer_brand=ZEBRA") {
		t.Fatalf("legacy printer lines are not custom events: %+v", got.CustomEvents)
	}
	if events["camera.error"].Failed != 1 {
		t.Fatalf("legacy camera line is not a custom event: %+v", got.CustomEvents)
	}
	if got.Device.Hot != 1 || got.Device.LowBattery != 1 {
		t.Fatalf("device = %+v", got.Device)
	}
	var booking *MobileJourney
	for i := range got.Journeys {
		if got.Journeys[i].Key == "booking" {
			booking = &got.Journeys[i]
		}
	}
	if booking == nil || booking.Started != 1 || booking.Completed != 0 || booking.Steps[1].Failed != 1 {
		t.Fatalf("booking journey = %+v", booking)
	}
	kinds := map[string]bool{}
	for _, insight := range got.Insights {
		kinds[insight.Kind] = true
	}
	for _, want := range []string{"anr", "slow_start", "frozen_frames", "device"} {
		if !kinds[want] {
			t.Errorf("no %s insight in %+v", want, got.Insights)
		}
	}
	for _, session := range got.SessionList {
		if session.ID == "s1" && (session.Attributes["dealer_code"] != "D01" || session.ANRs != 1 || session.Screens != 1) {
			t.Fatalf("session = %+v", session)
		}
		if session.ID == "s2" && !session.Replay {
			t.Fatalf("replay flag lost: %+v", session)
		}
	}
	for _, event := range got.Events {
		if event.Kind == "anr" && event.Fields["anr_source"] != "watchdog" {
			t.Fatalf("anr fields = %+v", event)
		}
	}
}

type fakeMobileSettings map[string]MobileSettings

func (f fakeMobileSettings) MobileSettingsByApp(context.Context) (map[string]MobileSettings, error) {
	return f, nil
}

func TestMobileSettingsAreChecked(t *testing.T) {
	half, two := .5, 2.0
	step := []MobileJourneyStepDef{{Name: "Pay", Operations: []string{"SubmitPayment"}}}
	good := MobileSettings{HashUserIDs: true, R8Project: "Team/Orders", Journeys: []MobileJourneyDef{{Key: "checkout", Name: " Checkout ", Steps: step}},
		Config: &MobileRemoteConfig{SessionSampleRate: &half, Endpoints: []string{"https://Intake.example.com/artemis/"}, FirstPartyHosts: []string{"*.example.com"}}}
	clean, err := CleanMobileSettings(ProjectMobile, good)
	if err != nil || clean.Journeys[0].Name != "Checkout" || clean.Config.Endpoints[0] != "https://intake.example.com/artemis" {
		t.Fatalf("clean = %+v %v", clean, err)
	}
	for name, bad := range map[string]MobileSettings{
		"rate":      {Config: &MobileRemoteConfig{SessionSampleRate: &two}},
		"http":      {Config: &MobileRemoteConfig{Endpoints: []string{"http://intake.example.com"}}},
		"query":     {Config: &MobileRemoteConfig{Endpoints: []string{"https://intake.example.com/?a=1"}}},
		"user":      {Config: &MobileRemoteConfig{Endpoints: []string{"https://u:p@intake.example.com"}}},
		"operation": {Journeys: []MobileJourneyDef{{Key: "x", Name: "X", Steps: []MobileJourneyStepDef{{Name: "A", Operations: []string{"a b"}}}}}},
		"key":       {Journeys: []MobileJourneyDef{{Key: "Bad Key", Name: "X", Steps: step}}},
		"duplicate": {Journeys: []MobileJourneyDef{{Key: "a", Name: "A", Steps: step}, {Key: "a", Name: "B", Steps: step}}},
		"r8":        {R8Project: "Team"},
	} {
		if _, err := CleanMobileSettings(ProjectMobile, bad); err == nil {
			t.Errorf("%s: accepted %+v", name, bad)
		}
	}
	if _, err := CleanMobileSettings(ProjectWeb, MobileSettings{R8Project: "Team/Orders"}); err == nil {
		t.Error("a web project took mobile settings")
	}
	if _, err := CleanMobileSettings(ProjectWeb, MobileSettings{HashUserIDs: true}); err != nil {
		t.Errorf("a web project cannot hash users: %v", err)
	}
}

func hasCount(counts []MobileCount, name string) bool {
	for _, c := range counts {
		if c.Name == name {
			return true
		}
	}
	return false
}

func TestMobileAttributesUsersAndCustomEvents(t *testing.T) {
	now := time.Date(2026, 11, 12, 10, 0, 0, 0, time.UTC)
	at := func(minutes int) time.Time { return now.Add(-time.Duration(minutes) * time.Minute) }
	ann := ` app_version=1.0.0 user_id=u1 user_name="Ann Lee" user_email=ann@example.com custom_region=north custom_plan=gold`
	bob := ` app_version=1.0.0 user_id=u2 user_name=Bob user_email=bob@example.com custom_region=south`
	var lines []LogEntry
	for i := 0; i < 6; i++ {
		outcome := "ok"
		if i < 3 {
			outcome = "failure error_type=java.net.SocketTimeoutException"
		}
		lines = append(lines, LogEntry{Time: at(i + 1), Line: fmt.Sprintf(`kind=custom session_id=s1 event=checkout.submit outcome=%s duration_ms=%d custom_cart_size=3`, outcome, 100*(i+1)) + ann})
	}
	lines = append(lines,
		LogEntry{Time: at(10), Line: `kind=screen session_id=s1 screen=Home ttid_ms=300` + ann},
		LogEntry{Time: at(11), Line: `kind=crash session_id=s2 exception_type=IllegalStateException` + bob},
		LogEntry{Time: at(12), Line: `kind=custom session_id=s2 event=checkout.submit outcome=cancelled` + bob},
	)
	f := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"service_name": "orders-android"}, Lines: lines}}}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	got, err := s.MobileOf(context.Background(), demo, r, RumFilter{})
	if err != nil {
		t.Fatal(err)
	}
	var region *MobileAttribute
	for i := range got.Attributes {
		if got.Attributes[i].Key == "region" {
			region = &got.Attributes[i]
		}
	}
	if region == nil || len(region.Values) != 2 {
		t.Fatalf("region attribute = %+v", got.Attributes)
	}
	for _, v := range region.Values {
		if v.Value == "south" && v.Crashes != 1 {
			t.Fatalf("south = %+v", v)
		}
	}
	if len(got.CustomEvents) != 1 {
		t.Fatalf("custom events = %+v", got.CustomEvents)
	}
	checkout := got.CustomEvents[0]
	if checkout.Name != "checkout.submit" || checkout.Count != 6 || checkout.Failed != 3 || checkout.TopError != "SocketTimeoutException" || !hasCount(checkout.FailingWith, "cart_size=3") {
		t.Fatalf("checkout = %+v", checkout)
	}
	found := false
	for _, insight := range got.Insights {
		found = found || insight.Kind == "custom_event"
	}
	if !found {
		t.Fatalf("no custom_event insight in %+v", got.Insights)
	}
	for _, session := range got.SessionList {
		if session.ID == "s1" && (session.UserName != "Ann Lee" || session.UserEmail != "ann@example.com" || session.Attributes["plan"] != "gold") {
			t.Fatalf("session = %+v", session)
		}
	}
}

func TestAReleaseThatCrashesMoreIsFlagged(t *testing.T) {
	now := time.Date(2026, 11, 12, 10, 0, 0, 0, time.UTC)
	lines := []LogEntry{}
	for i := 0; i < 20; i++ {
		lines = append(lines, LogEntry{Time: now.Add(-time.Duration(i) * time.Minute), Line: fmt.Sprintf("kind=session session_id=old%d app_version=1.9.0", i)})
		lines = append(lines, LogEntry{Time: now.Add(-time.Duration(i) * time.Minute), Line: fmt.Sprintf("kind=session session_id=new%d app_version=1.10.0", i)})
		if i < 5 {
			lines = append(lines, LogEntry{Time: now, Line: fmt.Sprintf("kind=crash session_id=new%d app_version=1.10.0 exception_type=NPE", i)})
		}
	}
	s := NewService(&fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"service_name": "app"}, Lines: lines}}}).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	got, err := s.MobileOf(context.Background(), demo, r, RumFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if len(got.Releases) != 2 || got.Releases[0].Version != "1.10.0" || len(got.Releases[0].Regressions) != 1 || len(got.Releases[1].Regressions) != 0 {
		t.Fatalf("releases = %+v", got.Releases)
	}
	if got.Insights[0].Kind != "crash_free" || got.Insights[0].Severity != "critical" {
		t.Fatalf("worst first: %+v", got.Insights)
	}
}

func TestVersionsOrderNumerically(t *testing.T) {
	if compareVersions("1.10.0", "1.9.3") <= 0 || compareVersions("2.0", "2.0.1") >= 0 || compareVersions("1.2.0", "1.2.0") != 0 {
		t.Fatal("versions compared as text")
	}
}

const sampleMapping = `# compiler: R8
com.example.app.OrderScreen -> a.b:
# {"id":"sourceFile","fileName":"OrderScreen.kt"}
    int count -> a
    1:3:void submit(int):40:42 -> c
    4:4:void com.example.app.Validator.check():12:12 -> d
    4:4:void save():55 -> d
    void reset() -> e
    void reset(int) -> e
com.example.app.Unused -> a.z:
    void x() -> a
com.example.app.OrderFailed -> a.f:
`

func TestR8FramesComeBackWithTheirNames(t *testing.T) {
	classes, err := parseMapping(strings.NewReader(sampleMapping), map[string]bool{"a.b": true, "a.f": true})
	if err != nil || len(classes) != 2 || classes["a.b"].file != "OrderScreen.kt" {
		t.Fatalf("parsed %+v %v", classes, err)
	}
	stack := strings.Join([]string{
		"a.f: order failed",
		"\tat a.b.c(SourceFile:2)",
		"\tat a.b.d(SourceFile:4)",
		"\tat a.b.e(Unknown Source)",
		"\tat android.os.Looper.loop(Looper.java:100)",
		"Caused by: a.f: inner",
	}, "\n")
	got := retraceStack(stack, classes)
	want := strings.Join([]string{
		"com.example.app.OrderFailed: order failed",
		"\tat com.example.app.OrderScreen.submit(OrderScreen.kt:41)",
		"\tat com.example.app.Validator.check(Validator.java:12)",
		"\tat com.example.app.OrderScreen.save(OrderScreen.kt:55)",
		"\tat com.example.app.OrderScreen.reset(OrderScreen.kt)",
		"\tat android.os.Looper.loop(Looper.java:100)",
		"Caused by: com.example.app.OrderFailed: inner",
	}, "\n")
	if got != want {
		t.Fatalf("retraced:\n%s\nwant:\n%s", got, want)
	}
	if in := classesIn("a.f", stack); !in["a.b"] || !in["a.f"] || in["android.os.Looper"] != true {
		t.Fatalf("classes = %v", in)
	}
}

type fixedMappings struct {
	path string
	err  error
}

func (m fixedMappings) MappingFile(context.Context, string, string) (string, error) {
	return m.path, m.err
}

func gzipFile(t *testing.T, text string) string {
	t.Helper()
	var b bytes.Buffer
	zw := gzip.NewWriter(&b)
	zw.Write([]byte(text))
	zw.Close()
	path := t.TempDir() + "/m.txt.gz"
	if err := os.WriteFile(path, b.Bytes(), 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestMobileCrashesAreDeobfuscatedForTheirBuild(t *testing.T) {
	now := time.Date(2026, 11, 12, 10, 0, 0, 0, time.UTC)
	f := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"service_name": "demo-workshop"}, Lines: []LogEntry{
		{Time: now, Line: `kind=crash session_id=s1 app_build=1620500 exception_type=a.f message=boom stack="a.f: boom\n\tat a.b.c(SourceFile:3)"`},
	}}}}
	r, _ := ParseRange("1h")
	s := NewService(f).WithClock(func() time.Time { return now }).WithMobileMappings(fixedMappings{path: gzipFile(t, sampleMapping)})
	got, err := s.MobileOf(context.Background(), demo, r, RumFilter{})
	if err != nil {
		t.Fatal(err)
	}
	group := got.CrashGroups[0]
	if group.Type != "com.example.app.OrderFailed" || group.Deobfuscated != R8Done || !strings.Contains(group.Stack, "OrderScreen.submit(OrderScreen.kt:42)") {
		t.Fatalf("group = %+v", group)
	}
	pending := NewService(f).WithClock(func() time.Time { return now }).WithMobileMappings(fixedMappings{err: ErrMappingPending})
	got, _ = pending.MobileOf(context.Background(), demo, r, RumFilter{})
	if got.CrashGroups[0].Type != "a.f" || got.CrashGroups[0].Deobfuscated != R8Pending {
		t.Fatalf("pending = %+v", got.CrashGroups[0])
	}
}

func TestTFSMappingsFetchOnceInTheBackground(t *testing.T) {
	var zipped bytes.Buffer
	zw := zip.NewWriter(&zipped)
	w, _ := zw.Create("artemis-r8-mapping/developmentReleaseChuck/mapping.txt")
	w.Write([]byte(sampleMapping))
	zw.Close()
	calls := 0
	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls++
		if _, pass, _ := r.BasicAuth(); pass != "pat" {
			w.WriteHeader(http.StatusUnauthorized)
			return
		}
		switch r.URL.Path {
		case "/tfs/Team/STAR/_apis/build/builds/42/artifacts":
			fmt.Fprintf(w, `{"resource":{"downloadUrl":%q}}`, srv.URL+"/tfs/zip")
		case "/tfs/zip":
			w.Write(zipped.Bytes())
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer srv.Close()
	m := NewTFSMappings(srv.URL+"/tfs", "demo-workshop=Team/STAR", func() string { return "pat" }, srv.Client())
	m.dir = t.TempDir()
	if _, err := m.MappingFile(context.Background(), "other-app", "42"); !errors.Is(err, ErrNoMapping) {
		t.Fatalf("unknown app = %v", err)
	}
	if _, err := m.MappingFile(context.Background(), "demo-workshop", "42/../1"); !errors.Is(err, ErrNoMapping) {
		t.Fatalf("bad build = %v", err)
	}
	if _, err := m.MappingFile(context.Background(), "demo-workshop", "42"); !errors.Is(err, ErrMappingPending) {
		t.Fatalf("first read = %v", err)
	}
	var path string
	for i := 0; i < 100; i++ {
		if p, err := m.MappingFile(context.Background(), "demo-workshop", "42"); err == nil {
			path = p
			break
		}
		time.Sleep(20 * time.Millisecond)
	}
	if path == "" {
		t.Fatal("mapping never arrived")
	}
	classes, err := readMapping(path, map[string]bool{"a.b": true})
	if err != nil || classes["a.b"].name != "com.example.app.OrderScreen" {
		t.Fatalf("stored mapping = %+v, %v", classes, err)
	}
	if calls != 2 {
		t.Fatalf("git called %d times", calls)
	}
}

func segmentLine(t *testing.T, session string, seq int, body string) string {
	t.Helper()
	var b bytes.Buffer
	zw := gzip.NewWriter(&b)
	zw.Write([]byte(body))
	zw.Close()
	return fmt.Sprintf(`kind=replay session_id=%s view_id=v1 screen="Home screen" seq=%d start=1000 end=2000 records=2 touches=1 full=true resources=0 bytes=10 data="%s"`,
		session, seq, base64.StdEncoding.EncodeToString(b.Bytes()))
}

func TestAReplayIsListedThenReadAFewSegmentsAtATime(t *testing.T) {
	now := time.Date(2026, 11, 12, 10, 0, 0, 0, time.UTC)
	r, _ := ParseRange("1h")
	index := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"service_name": "demo-workshop"}, Lines: []LogEntry{
		{Time: now, Line: "1 2000 3000 5 0 false v1 Home screen"},
		{Time: now, Line: "0 1000 2000 7 1 true v1 Home screen"},
		{Time: now, Line: "0 1000 2000 7 1 true v1 Home screen"},
		{Time: now, Line: "garbage"},
	}}}}
	s := NewService(index).WithClock(func() time.Time { return now })
	got, err := s.MobileReplayIndexOf(context.Background(), demo, r, RumFilter{App: "demo-workshop", Session: "abc"})
	if err != nil || len(got.Segments) != 2 || got.Segments[0].Seq != 0 || got.Segments[1].Screen != "Home screen" || !got.Segments[0].Full {
		t.Fatalf("index = %+v, %v", got, err)
	}
	q := index.logQL[0]
	for _, want := range []string{`cluster="shop-k3s"`, `service_name="demo-workshop"`, `kind="replay"`, `session_id="abc"`, `line_format`} {
		if !strings.Contains(q, want) {
			t.Fatalf("query %s lacks %s", q, want)
		}
	}
	if _, err := s.MobileReplayIndexOf(context.Background(), demo, r, RumFilter{App: "demo-workshop"}); !errors.Is(err, ErrInvalidReplayRequest) {
		t.Fatalf("no session = %v", err)
	}

	data := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"service_name": "demo-workshop"}, Lines: []LogEntry{
		{Time: now, Line: segmentLine(t, "abc", 0, `{"records":[{"t":1,"k":"full"}]}`)},
		{Time: now, Line: segmentLine(t, "other", 1, `{"records":[]}`)},
		{Time: now, Line: segmentLine(t, "abc", 2, `not json`)},
		{Time: now, Line: segmentLine(t, "abc", 40, `{"records":[]}`)},
	}}}}
	s = NewService(data).WithClock(func() time.Time { return now })
	got, err = s.MobileReplaySegmentsOf(context.Background(), demo, r, RumFilter{App: "demo-workshop", Session: "abc"}, 0, 100)
	if err != nil || len(got.Segments) != 1 || string(got.Segments[0].Data) != `{"records":[{"t":1,"k":"full"}]}` || got.Segments[0].Screen != "Home screen" {
		t.Fatalf("segments = %+v, %v", got, err)
	}
	if !strings.Contains(data.logQL[0], "seq >= 0 | seq <= 11") {
		t.Fatalf("a fetch is not bounded to %d segments: %s", maxReplayFetch, data.logQL[0])
	}
}

func TestSessionsSayWhereAndOnWhatTheyRan(t *testing.T) {
	now := time.Date(2026, 11, 12, 10, 0, 0, 0, time.UTC)
	at := func(minutes int) time.Time { return now.Add(-time.Duration(minutes) * time.Minute) }
	device := ` device_manufacturer=Samsung device_type=tablet screen_resolution=1200x1920 screen_density=xhdpi cpu_abi=arm64-v8a install_source=sideload`
	f := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"service_name": "demo-workshop"}, Lines: []LogEntry{
		// Newest first: the session moved from Bekasi to Jakarta, so Jakarta is where it is now.
		{Time: at(1), Line: `kind=crash session_id=s1 exception_type=X locale=id-ID timezone=Asia/Jakarta geo_country=ID geo_region=Jakarta geo_city="South Jakarta" network_type=cellular network_carrier=Telkomsel` + device},
		{Time: at(5), Line: `kind=screen session_id=s1 screen=Pkb locale=id-ID timezone=Asia/Jakarta geo_country=ID geo_region="West Java" geo_city=Bekasi network_type=wifi` + device},
		{Time: at(6), Line: `kind=screen session_id=s2 screen=Pkb locale=en-US timezone=Asia/Makassar geo_country=ID network_type=wifi device_type=phone screen_resolution=1080x2400`},
	}}}}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	got, err := s.MobileOf(context.Background(), demo, r, RumFilter{})
	if err != nil {
		t.Fatal(err)
	}
	var s1 MobileSession
	for _, session := range got.SessionList {
		if session.ID == "s1" {
			s1 = session
		}
	}
	if s1.City != "South Jakarta" || s1.Region != "Jakarta" || s1.Country != "ID" || s1.Network != "cellular" || s1.Carrier != "Telkomsel" ||
		s1.Locale != "id-ID" || s1.Timezone != "Asia/Jakarta" || s1.Resolution != "1200x1920" || s1.DeviceType != "tablet" ||
		s1.Manufacturer != "Samsung" || s1.Density != "xhdpi" || s1.CPU != "arm64-v8a" || s1.InstallSource != "sideload" {
		t.Fatalf("session = %+v", s1)
	}
	a := got.Audience
	if len(a.Countries) != 1 || a.Countries[0].Name != "ID" || a.Countries[0].Sessions != 2 || *a.Countries[0].CrashFree != .5 {
		t.Fatalf("countries = %+v", a.Countries)
	}
	cities := map[string]int{}
	for _, c := range a.Cities {
		cities[c.Name] = c.Sessions
	}
	if cities["South Jakarta, Jakarta, ID"] != 1 || cities["Unknown"] != 1 {
		t.Fatalf("cities = %+v", a.Cities)
	}
	if len(a.DeviceTypes) != 2 || len(a.Resolutions) != 2 || len(a.Timezones) != 2 || len(a.Locales) != 2 || len(a.InstallSources) != 2 {
		t.Fatalf("audience = %+v", a)
	}
}

func TestMobileSessionNamesItsScreensAndFramework(t *testing.T) {
	now := time.Date(2026, 11, 13, 10, 0, 0, 0, time.UTC)
	at := func(minutes int) time.Time { return now.Add(-time.Duration(minutes) * time.Minute) }
	f := &fakeLogsTraces{streams: []LogStream{{Labels: map[string]string{"service_name": "sam"}, Lines: []LogEntry{
		{Time: at(1), Line: `kind=screen session_id=rn screen=ApplicationLaunch`},
		{Time: at(2), Line: `kind=action session_id=rn screen=Sales action_type=tap action_target=RCTView`},
		{Time: at(3), Line: `kind=screen session_id=rn screen=Sales`},
		{Time: at(4), Line: `kind=screen session_id=rn screen=Home`},
		{Time: at(5), Line: `kind=action session_id=native screen=Pkb action_type=tap action_target=btn_save`},
	}}}}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	got, err := s.MobileOf(context.Background(), demo, r, RumFilter{})
	if err != nil {
		t.Fatal(err)
	}
	by := map[string]MobileSession{}
	for _, s := range got.SessionList {
		by[s.ID] = s
	}
	if rn := by["rn"]; rn.FirstScreen != "Home" || rn.LastScreen != "ApplicationLaunch" || rn.Framework != "react-native" {
		t.Fatalf("react native session = %+v", rn)
	}
	if native := by["native"]; native.FirstScreen != "Pkb" || native.LastScreen != "Pkb" || native.Framework != "" {
		t.Fatalf("native session = %+v", native)
	}
}

func TestAnEmptyMobileRangeNamesTheAppsThatReportedRecently(t *testing.T) {
	now := time.Date(2026, 11, 12, 10, 0, 0, 0, time.UTC)
	f := &fakeLogsTraces{labels: []string{"demo-workshop", "artemis-demo"}}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, _ := ParseRange("1h")
	got, err := s.MobileOf(context.Background(), demo, r, RumFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if got.Lines != 0 || strings.Join(got.RecentApps, ",") != "artemis-demo,demo-workshop" {
		t.Fatalf("lines %d, recent %v", got.Lines, got.RecentApps)
	}
	if last := f.logQL[len(f.logQL)-1]; !strings.Contains(last, `source="mobile"`) || strings.Contains(last, "|") {
		t.Fatalf("recent apps come from the label index of the mobile streams, got %s", last)
	}
	// A search or an app narrows the question: no hint for those.
	s2 := NewService(&fakeLogsTraces{labels: []string{"demo-workshop"}}).WithClock(func() time.Time { return now })
	got, err = s2.MobileOf(context.Background(), demo, r, RumFilter{App: "demo-workshop"})
	if err != nil {
		t.Fatal(err)
	}
	if got.RecentApps != nil {
		t.Fatalf("an app's empty range still listed recent apps: %v", got.RecentApps)
	}
}
