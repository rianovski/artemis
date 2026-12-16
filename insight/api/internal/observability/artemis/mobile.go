package artemis

import (
	"context"
	"fmt"
	"math"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Mobile apps send OpenTelemetry to the agent's mobile intake, which writes one
// logfmt line per event under source="mobile" with the app as service_name
// (docs/mobile-monitoring.md). A line's kind is one of app_start, screen, crash,
// error, request or session.
const (
	maxMobileLines   = 5000
	maxMobileRows    = 50
	maxMobileEvents  = 300
	maxMobileStackKB = 16
)

// A request answered at or above this status counts as failed.
const mobileFailedStatus = 400

type MobileBreakdown struct {
	Name      string   `json:"name"`
	Sessions  int      `json:"sessions"`
	Crashes   int      `json:"crashes"`
	CrashFree *float64 `json:"crash_free"`
}

type MobileScreen struct {
	Name   string   `json:"name"`
	App    string   `json:"app"`
	Views  int      `json:"views"`
	P75Ms  *float64 `json:"p75_ms"`
	Errors int      `json:"errors"`
}

type MobileCrash struct {
	Type     string    `json:"type"`
	Message  string    `json:"message"`
	App      string    `json:"app"`
	Version  string    `json:"version"`
	Count    int       `json:"count"`
	Sessions int       `json:"sessions"`
	LastSeen time.Time `json:"last_seen"`
	// The newest crash's stack, deobfuscated when the build's mapping is there.
	Stack        string `json:"stack,omitempty"`
	Deobfuscated string `json:"deobfuscated,omitempty"`
}

type MobileSession struct {
	ID        string    `json:"id"`
	App       string    `json:"app"`
	Version   string    `json:"version"`
	OS        string    `json:"os"`
	Device    string    `json:"device"`
	FirstSeen time.Time `json:"first_seen"`
	LastSeen  time.Time `json:"last_seen"`
	Events    int       `json:"events"`
	Crashes   int       `json:"crashes"`
	Errors    int       `json:"errors"`
	Failed    int       `json:"failed_requests"`
	// From the Artemis Mobile SDK: who and where, and what the session did.
	// The user is as the app sent it, or hashed when its project asks.
	User      string `json:"user,omitempty"`
	UserName  string `json:"user_name,omitempty"`
	UserEmail string `json:"user_email,omitempty"`
	// The app's own attributes (setAttribute), newest value per key.
	Attributes   map[string]string `json:"attributes,omitempty"`
	ANRs         int               `json:"anrs"`
	Replay       bool              `json:"replay"`
	Screens      int               `json:"screens"`
	Actions      int               `json:"actions"`
	Frustrations int               `json:"frustrations"`
	DurationMs   float64           `json:"duration_ms"`
	// Where and on what, from the SDK's device and surroundings fields; the
	// newest value wins. The city exists only where the app holds a location
	// permission, and no coordinate is ever sent.
	Manufacturer  string `json:"manufacturer,omitempty"`
	DeviceType    string `json:"device_type,omitempty"`
	Resolution    string `json:"resolution,omitempty"`
	Density       string `json:"density,omitempty"`
	CPU           string `json:"cpu,omitempty"`
	Locale        string `json:"locale,omitempty"`
	Timezone      string `json:"timezone,omitempty"`
	Country       string `json:"country,omitempty"`
	Region        string `json:"region,omitempty"`
	City          string `json:"city,omitempty"`
	Network       string `json:"network,omitempty"`
	Carrier       string `json:"carrier,omitempty"`
	InstallSource string `json:"install_source,omitempty"`
	// The first and last screen the session showed, and the UI framework its
	// views name (react-native when taps land on React Native views).
	FirstScreen string `json:"initial_screen,omitempty"`
	LastScreen  string `json:"last_screen,omitempty"`
	Framework   string `json:"framework,omitempty"`
	firstAt     time.Time
	lastAt      time.Time
}

// MobileAudience is where sessions come from and what they run on, each as
// sessions and crash-free sessions per value.
type MobileAudience struct {
	Countries      []MobileBreakdown `json:"countries"`
	Cities         []MobileBreakdown `json:"cities"`
	Locales        []MobileBreakdown `json:"locales"`
	Timezones      []MobileBreakdown `json:"timezones"`
	Resolutions    []MobileBreakdown `json:"resolutions"`
	DeviceTypes    []MobileBreakdown `json:"device_types"`
	Manufacturers  []MobileBreakdown `json:"manufacturers"`
	Carriers       []MobileBreakdown `json:"carriers"`
	Networks       []MobileBreakdown `json:"networks"`
	InstallSources []MobileBreakdown `json:"install_sources"`
}

type MobileEvent struct {
	Time       time.Time `json:"time"`
	App        string    `json:"app"`
	Kind       string    `json:"kind"`
	Session    string    `json:"session"`
	Screen     string    `json:"screen"`
	Message    string    `json:"message"`
	Detail     string    `json:"detail,omitempty"`
	Stack      string    `json:"stack,omitempty"`
	Status     int       `json:"status,omitempty"`
	DurationMs *float64  `json:"duration_ms,omitempty"`
	TraceID    string    `json:"trace_id"`
	// The kind's own fields worth showing (render times, the tapped element,
	// the GraphQL outcome, a custom event's own fields), as the line carries them.
	Fields       map[string]string `json:"fields,omitempty"`
	Deobfuscated string            `json:"deobfuscated,omitempty"`
}

type Mobile struct {
	Workspace   Workspace `json:"workspace"`
	Range       string    `json:"range"`
	GeneratedAt time.Time `json:"generated_at"`
	Lines       int       `json:"lines"`
	Truncated   bool      `json:"truncated"`
	Apps        []string  `json:"apps"`
	// RecentApps names the apps that reported in the past 30 days when this
	// range has none, so an empty range is not mistaken for an app without the
	// SDK. Read from the log index only.
	RecentApps  []string          `json:"recent_apps,omitempty"`
	Sessions    int               `json:"sessions"`
	Crashes     int               `json:"crashes"`
	Errors      int               `json:"errors"`
	Failed      int               `json:"failed_requests"`
	CrashFree   *float64          `json:"crash_free"`
	AppStartP50 *float64          `json:"app_start_p50_ms"`
	AppStartP95 *float64          `json:"app_start_p95_ms"`
	Versions    []MobileBreakdown `json:"versions"`
	Systems     []MobileBreakdown `json:"systems"`
	Devices     []MobileBreakdown `json:"devices"`
	Audience    MobileAudience    `json:"audience"`
	Screens     []MobileScreen    `json:"screens"`
	CrashGroups []MobileCrash     `json:"crash_groups"`
	SessionList []MobileSession   `json:"session_list"`
	Events      []MobileEvent     `json:"events"`

	ANRs          int                 `json:"anrs"`
	ANRFree       *float64            `json:"anr_free"`
	Freezes       int                 `json:"freezes"`
	GraphQLErrors int                 `json:"graphql_errors"`
	Startup       MobileStartup       `json:"startup"`
	ScreenPerf    []MobileScreenPerf  `json:"screen_perf"`
	Operations    []MobileOperation   `json:"operations"`
	Networks      []MobileNetwork     `json:"networks"`
	Attributes    []MobileAttribute   `json:"attributes"`
	CustomEvents  []MobileCustomEvent `json:"custom_events"`
	Frustrations  []MobileFrustration `json:"frustrations"`
	Device        MobileDevice        `json:"device"`
	Journeys      []MobileJourney     `json:"journeys"`
	Releases      []MobileRelease     `json:"releases"`
	Insights      []MobileInsight     `json:"insights"`
}

// mobileLegacyFields are bare business fields the first pilot app sent before
// the SDK and intake kept every app's own fields as custom_<key>. Lines still
// stored with them read as those custom fields, so nothing in the page names
// one app's business.
var mobileLegacyFields = []string{"dealer_code", "dealer_name", "printer_brand", "printer_language", "printer_transport", "printer_document", "printer_copies", "camera_feature"}

// mobileLegacyKinds are that app's own events, stored as kinds of their own
// before custom events had a name space.
var mobileLegacyKinds = map[string]string{"printer": "printer.job", "camera": "camera.error"}

// mobileLegacy reads a line stored before 2026-11-12 the way the intake now
// writes it: its own kinds become custom events and its bare fields custom_.
func mobileLegacy(kind, text string) (string, string) {
	if event, ok := mobileLegacyKinds[kind]; ok {
		text = strings.Replace(text, "kind="+kind, "kind=custom event="+event, 1)
		kind = "custom"
	}
	for _, key := range mobileLegacyFields {
		if strings.Contains(text, " "+key+"=") {
			text = strings.Replace(text, " "+key+"=", " custom_"+key+"=", 1)
		}
	}
	return kind, text
}

// mobilePercentile is the nearest-rank percentile of values, which it sorts.
func mobilePercentile(values []float64, p float64) *float64 {
	if len(values) == 0 {
		return nil
	}
	sort.Float64s(values)
	rank := int(math.Ceil(p*float64(len(values)))) - 1
	value := values[max(rank, 0)]
	return &value
}

func mobileDuration(line string) *float64 {
	value, err := strconv.ParseFloat(logfmtValue(line, "duration_ms"), 64)
	if err != nil || value < 0 || math.IsInf(value, 0) || math.IsNaN(value) {
		return nil
	}
	return &value
}

// crashFreeOf is the share of sessions without a crash, or nil with no sessions.
func crashFreeOf(sessions, crashed int) *float64 {
	if sessions == 0 {
		return nil
	}
	value := float64(sessions-crashed) / float64(sessions)
	return &value
}

// mobileTally counts sessions and crashed sessions under one breakdown value.
type mobileTally map[string]map[string]bool

func (t mobileTally) add(name, session string, crashed bool, crashes map[string]bool) {
	if name == "" {
		name = "Unknown"
	}
	if t[name] == nil {
		t[name] = map[string]bool{}
	}
	t[name][session] = true
	if crashed {
		crashes[name+"\x00"+session] = true
	}
}

func (t mobileTally) rows(crashes map[string]bool) []MobileBreakdown {
	out := make([]MobileBreakdown, 0, len(t))
	for name, sessions := range t {
		crashed := 0
		for session := range sessions {
			if crashes[name+"\x00"+session] {
				crashed++
			}
		}
		out = append(out, MobileBreakdown{Name: name, Sessions: len(sessions), Crashes: crashed, CrashFree: crashFreeOf(len(sessions), crashed)})
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Sessions != out[j].Sessions {
			return out[i].Sessions > out[j].Sessions
		}
		return out[i].Name < out[j].Name
	})
	if len(out) > maxMobileRows {
		out = out[:maxMobileRows]
	}
	return out
}

// MobileOf summarises the mobile events of a workspace. It reads a bounded
// sample of the latest lines, and Truncated says when that cut anything off.
func (s *Service) MobileOf(ctx context.Context, w Workspace, r Range, f RumFilter) (*Mobile, error) {
	if err := f.Validate(); err != nil {
		return nil, err
	}
	search, err := ParseMobileSearch(f.Search)
	if err != nil {
		return nil, err
	}
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	// The last answer is served at once while a newer one is read (a week
	// of lines takes seconds to read); a log-store read, never kept warm.
	key := fmt.Sprintf("mobile|%s|%s|%q|%q|%q", w.Key(), r.Key, f.App, f.Session, f.Search)
	value, err := s.sharedLogStore(ctx, key, r, func(ctx context.Context) (any, error) { return s.mobileRead(ctx, w, r, f, search) })
	if err != nil {
		return nil, err
	}
	return value.(*Mobile), nil
}

func (s *Service) mobileRead(ctx context.Context, w Workspace, r Range, f RumFilter, search MobileSearch) (*Mobile, error) {
	// Replay segments are read on their own (mobile_replay.go): they are large;
	// the pipeline leaves them out. The lines keep their full text: only the
	// filtered fields are parsed, and a parsed line is not rewritten.
	end := s.endOf(r)
	if f.Session == "" {
		search = s.MobileSessionScope(ctx, w, f.App, search, s.mobileScopeFrom(end, r.Duration), end)
	}
	query := mobileSelector(w, f.App) + search.withSession(f.Session).pipeline()
	streams, err := s.lt.LokiStreams(ctx, query, end.Add(-r.Duration), end, maxMobileLines)
	if err != nil {
		return nil, err
	}
	type mobileLine struct {
		LogEntry
		app string
	}
	lines := []mobileLine{}
	for _, stream := range streams {
		for _, entry := range stream.Lines {
			lines = append(lines, mobileLine{LogEntry: entry, app: stream.Labels["service_name"]})
		}
	}
	sort.SliceStable(lines, func(i, j int) bool { return lines[i].Time.After(lines[j].Time) })
	truncated := len(lines) >= maxMobileLines
	if len(lines) > maxMobileLines {
		lines = lines[:maxMobileLines]
	}
	out := &Mobile{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Lines: len(lines), Truncated: truncated, Apps: []string{},
		Versions: []MobileBreakdown{}, Systems: []MobileBreakdown{}, Devices: []MobileBreakdown{}, Screens: []MobileScreen{},
		CrashGroups: []MobileCrash{}, SessionList: []MobileSession{}, Events: []MobileEvent{}}
	if len(lines) == 0 && f.App == "" && f.Search == "" && f.Session == "" {
		out.RecentApps = s.recentMobileApps(ctx, w, end)
	}

	type screenSummary struct {
		MobileScreen
		durations []float64
	}
	type crashSummary struct {
		MobileCrash
		sessions map[string]bool
	}
	apps := map[string]bool{}
	sessions := map[string]*MobileSession{}
	screens := map[string]*screenSummary{}
	crashGroups := map[string]*crashSummary{}
	starts := []float64{}
	extra := newMobileExtra()
	for _, line := range lines {
		text := line.Line
		app := line.app
		session := logfmtValue(text, "session_id")
		// Also enforce filters on returned rows, not just in the upstream query.
		if (f.App != "" && app != f.App) || (f.Session != "" && session != f.Session) {
			continue
		}
		apps[app] = true
		kind := logfmtValue(text, "kind")
		kind, text = mobileLegacy(kind, text)
		screen := logfmtValue(text, "screen")
		status, _ := strconv.Atoi(logfmtValue(text, "status"))
		failed := kind == "request" && status >= mobileFailedStatus
		duration := mobileDuration(text)
		switch kind {
		case "crash":
			out.Crashes++
		case "error":
			out.Errors++
		case "app_start":
			if duration != nil {
				starts = append(starts, *duration)
			}
		}
		if failed {
			out.Failed++
		}
		sid := ""
		if session != "" {
			sid = app + "\x00" + session
		}
		extra.add(app, kind, sid, text, screen, line.Time, duration, failed)
		if session != "" {
			id := sid
			entry := sessions[id]
			if entry == nil {
				entry = &MobileSession{ID: session, App: app, FirstSeen: line.Time, LastSeen: line.Time,
					Version: logfmtValue(text, "app_version"), Device: logfmtValue(text, "device_model"),
					OS: strings.TrimSpace(logfmtValue(text, "os_name") + " " + logfmtValue(text, "os_version"))}
				sessions[id] = entry
			}
			if line.Time.Before(entry.FirstSeen) {
				entry.FirstSeen = line.Time
			}
			if line.Time.After(entry.LastSeen) {
				entry.LastSeen = line.Time
			}
			entry.fillPlace(text)
			entry.Events++
			switch {
			case kind == "crash":
				entry.Crashes++
			case kind == "error":
				entry.Errors++
			case failed:
				entry.Failed++
			}
			entry.noteScreen(screen, line.Time)
			if entry.Framework == "" && kind == "action" {
				entry.Framework = frameworkOf(text)
			}
		}
		if screen != "" {
			id := app + "\x00" + screen
			summary := screens[id]
			if summary == nil {
				summary = &screenSummary{MobileScreen: MobileScreen{Name: screen, App: app}}
				screens[id] = summary
			}
			if kind == "screen" {
				summary.Views++
				if duration != nil {
					summary.durations = append(summary.durations, *duration)
				}
			}
			if kind == "crash" || kind == "error" {
				summary.Errors++
			}
		}
		if kind == "crash" {
			kindName, message := logfmtValue(text, "exception_type"), logfmtValue(text, "message")
			id := app + "\x00" + kindName + "\x00" + message
			group := crashGroups[id]
			if group == nil {
				typ, stack, state := s.retrace(ctx, app, logfmtValue(text, "app_build"), kindName, logfmtValue(text, "stack"))
				group = &crashSummary{MobileCrash: MobileCrash{Type: typ, Message: message, App: app, Version: logfmtValue(text, "app_version"), LastSeen: line.Time,
					Stack: capStack(stack), Deobfuscated: state}, sessions: map[string]bool{}}
				crashGroups[id] = group
			}
			group.Count++
			if session != "" {
				group.sessions[session] = true
			}
		}
		// Without a session filter only what went wrong is listed.
		if len(out.Events) < maxMobileEvents && (f.Session != "" || kind == "crash" || kind == "error" || kind == "anr" || failed) {
			trace := logfmtValue(text, "trace_id")
			if !traceIDPattern.MatchString(trace) {
				trace = ""
			}
			event := MobileEvent{Time: line.Time, App: app, Kind: kind, Session: session, Screen: screen, Message: logfmtValue(text, "message"), Status: status, DurationMs: duration, TraceID: trace}
			if kind == "request" {
				event.Detail = strings.TrimSpace(logfmtValue(text, "http_method") + " " + logfmtValue(text, "http_route"))
			}
			event.Fields = mobileFields(kind, text)
			if kind == "request" {
				if name, opType := operationName(text); opType != "http" {
					event.Detail = opType + " " + name
				}
			}
			if kind == "crash" || kind == "error" || kind == "anr" {
				event.Detail, event.Stack, event.Deobfuscated = s.retrace(ctx, app, logfmtValue(text, "app_build"), logfmtValue(text, "exception_type"), logfmtValue(text, "stack"))
				event.Stack = capStack(event.Stack)
			}
			out.Events = append(out.Events, event)
		}
	}
	for app := range apps {
		if app != "" {
			out.Apps = append(out.Apps, app)
		}
	}
	sort.Strings(out.Apps)

	versions, systems, devices := mobileTally{}, mobileTally{}, mobileTally{}
	versionCrashes, systemCrashes, deviceCrashes := map[string]bool{}, map[string]bool{}, map[string]bool{}
	crashed := 0
	for _, session := range sessions {
		out.SessionList = append(out.SessionList, *session)
		hit := session.Crashes > 0
		if hit {
			crashed++
		}
		id := session.App + "\x00" + session.ID
		versions.add(session.Version, id, hit, versionCrashes)
		systems.add(session.OS, id, hit, systemCrashes)
		devices.add(session.Device, id, hit, deviceCrashes)
	}
	out.Sessions = len(sessions)
	out.CrashFree = crashFreeOf(len(sessions), crashed)
	out.Versions, out.Systems, out.Devices = versions.rows(versionCrashes), systems.rows(systemCrashes), devices.rows(deviceCrashes)
	out.Audience = audienceOf(out.SessionList)
	sort.Slice(out.SessionList, func(i, j int) bool {
		if !out.SessionList[i].LastSeen.Equal(out.SessionList[j].LastSeen) {
			return out.SessionList[i].LastSeen.After(out.SessionList[j].LastSeen)
		}
		return out.SessionList[i].App+out.SessionList[i].ID < out.SessionList[j].App+out.SessionList[j].ID
	})
	if len(out.SessionList) > maxMobileRows {
		out.SessionList = out.SessionList[:maxMobileRows]
	}
	extra.finish(out, sessions, f.App, func(app string) []MobileJourneyDef { return s.MobileSettingsOf(ctx, app).Journeys })
	out.AppStartP50 = mobilePercentile(starts, .5)
	out.AppStartP95 = mobilePercentile(starts, .95)
	for _, summary := range screens {
		summary.P75Ms = mobilePercentile(summary.durations, .75)
		out.Screens = append(out.Screens, summary.MobileScreen)
	}
	// Slowest first; screens without a duration follow, busiest first.
	sort.Slice(out.Screens, func(i, j int) bool {
		a, b := out.Screens[i], out.Screens[j]
		if (a.P75Ms == nil) != (b.P75Ms == nil) {
			return a.P75Ms != nil
		}
		if a.P75Ms != nil && *a.P75Ms != *b.P75Ms {
			return *a.P75Ms > *b.P75Ms
		}
		if a.Views != b.Views {
			return a.Views > b.Views
		}
		return a.App+a.Name < b.App+b.Name
	})
	if len(out.Screens) > maxMobileRows {
		out.Screens = out.Screens[:maxMobileRows]
	}
	for _, group := range crashGroups {
		group.Sessions = len(group.sessions)
		out.CrashGroups = append(out.CrashGroups, group.MobileCrash)
	}
	sort.Slice(out.CrashGroups, func(i, j int) bool {
		a, b := out.CrashGroups[i], out.CrashGroups[j]
		if a.Count != b.Count {
			return a.Count > b.Count
		}
		return a.App+a.Type+a.Message < b.App+b.Type+b.Message
	})
	if len(out.CrashGroups) > maxMobileRows {
		out.CrashGroups = out.CrashGroups[:maxMobileRows]
	}
	return out, nil
}

// capStack keeps a stack within what the page shows (a retraced stack can be
// longer than the line it came from).
func capStack(stack string) string {
	if len(stack) > maxMobileStackKB<<10 {
		return stack[:maxMobileStackKB<<10]
	}
	return stack
}

// noteScreen keeps the oldest and newest screen the session showed.
func (m *MobileSession) noteScreen(screen string, at time.Time) {
	if screen == "" {
		return
	}
	if m.FirstScreen == "" || at.Before(m.firstAt) {
		m.FirstScreen, m.firstAt = screen, at
	}
	if m.LastScreen == "" || !at.Before(m.lastAt) {
		m.LastScreen, m.lastAt = screen, at
	}
}

// frameworkOf names the UI framework from the view a tap landed on: React
// Native's views are RCT* on iOS and com.facebook.react.* / React* on Android.
func frameworkOf(text string) string {
	for _, key := range []string{"action_target_type", "action_target"} {
		v := logfmtValue(text, key)
		if strings.HasPrefix(v, "RCT") || strings.HasPrefix(v, "com.facebook.react") || strings.HasPrefix(v, "ReactView") || strings.HasPrefix(v, "ReactText") {
			return "react-native"
		}
	}
	return ""
}

// fillPlace keeps the first value each field shows. Lines arrive newest
// first, so a session that moved or changed language shows where it is now.
func (m *MobileSession) fillPlace(text string) {
	set := func(field *string, key string) {
		if *field == "" {
			*field = logfmtValue(text, key)
		}
	}
	set(&m.Manufacturer, "device_manufacturer")
	set(&m.DeviceType, "device_type")
	set(&m.Resolution, "screen_resolution")
	set(&m.Density, "screen_density")
	set(&m.CPU, "cpu_abi")
	set(&m.Locale, "locale")
	set(&m.Timezone, "timezone")
	set(&m.Country, "geo_country")
	set(&m.Region, "geo_region")
	set(&m.City, "geo_city")
	set(&m.Network, "network_type")
	set(&m.Carrier, "network_carrier")
	set(&m.InstallSource, "install_source")
}

// audienceOf tallies every session by each place and device field.
func audienceOf(sessions []MobileSession) MobileAudience {
	fields := []func(MobileSession) string{
		func(s MobileSession) string { return s.Country },
		func(s MobileSession) string {
			if s.City == "" {
				return ""
			}
			return strings.Join(nonEmpty(s.City, s.Region, s.Country), ", ")
		},
		func(s MobileSession) string { return s.Locale },
		func(s MobileSession) string { return s.Timezone },
		func(s MobileSession) string { return s.Resolution },
		func(s MobileSession) string { return s.DeviceType },
		func(s MobileSession) string { return s.Manufacturer },
		func(s MobileSession) string { return s.Carrier },
		func(s MobileSession) string { return s.Network },
		func(s MobileSession) string { return s.InstallSource },
	}
	rows := make([][]MobileBreakdown, len(fields))
	for i, value := range fields {
		tally, crashes := mobileTally{}, map[string]bool{}
		for _, s := range sessions {
			tally.add(value(s), s.App+"\x00"+s.ID, s.Crashes > 0, crashes)
		}
		rows[i] = tally.rows(crashes)
	}
	return MobileAudience{Countries: rows[0], Cities: rows[1], Locales: rows[2], Timezones: rows[3], Resolutions: rows[4],
		DeviceTypes: rows[5], Manufacturers: rows[6], Carriers: rows[7], Networks: rows[8], InstallSources: rows[9]}
}

// mobileRecentWindow is how far back an empty range looks for an app that reported.
const mobileRecentWindow = 30 * 24 * time.Hour

// recentMobileApps lists the apps with mobile events in the past 30 days. The
// label index answers it without reading any line; a slow or failed answer is
// none, since it only chooses between two empty-page messages.
func (s *Service) recentMobileApps(ctx context.Context, w Workspace, end time.Time) []string {
	ctx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	apps, err := s.lt.LokiLabelValues(ctx, "service_name", mobileSelector(w, ""), end.Add(-mobileRecentWindow), end)
	if err != nil {
		return nil
	}
	sort.Strings(apps)
	return apps
}
