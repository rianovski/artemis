package artemis

import (
	"context"
	"crypto/sha1"
	"encoding/hex"
	"errors"
	"fmt"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Phase M4: error tracking for apps. Crashes, ANRs and handled errors are
// grouped into issues by kind, exception type, the message with its numbers
// and ids taken out, and the innermost application frame (after R8 on
// Android). An issue keeps its status in observability_issue_status under
// "mobile:<12 hex>", beside Error Tracking's ids.
//
// The lines of these three kinds are read whole (they are rare next to
// screens and calls), so counts are exact unless Truncated says the range
// held more than maxMobileIssueLines. History (first seen, the version it
// appeared in) is read over the store's whole retention without the page's
// filter, so a filter on a version never makes an old issue look new.

const (
	maxMobileIssueLines   = 5000
	maxMobileIssues       = 200
	maxMobileIssueSession = 400 // sessions looked up for their users
	mobileIssueUserChunk  = 80
	mobileIssueBuckets    = 30
	mobileBreadcrumbs     = 30
	mobileIssueSamples    = 10
	mobileIssuePrefix     = "mobile:"
)

// mobileIssueKinds are the kinds that make issues.
var mobileIssueKinds = []string{"crash", "anr", "error"}

// MobileIssue is one group of crashes, ANRs or handled errors.
type MobileIssue struct {
	ID      string `json:"id"`
	App     string `json:"app"`
	Kind    string `json:"kind"`
	Type    string `json:"type"`
	Message string `json:"message"`
	// Frame is the innermost frame of the app's own code, readable; empty
	// when the stack holds none (or there is no stack).
	Frame    string `json:"frame"`
	Count    int    `json:"count"`
	Sessions int    `json:"sessions"`
	// Users is the distinct people its sessions name; nil when none of them
	// names anyone (the app never says who is signed in).
	Users     *int      `json:"users"`
	FirstSeen time.Time `json:"first_seen"`
	LastSeen  time.Time `json:"last_seen"`
	// FirstVersion is the version it was first seen in within the store's
	// retention; LatestVersion the newest version it was seen in.
	FirstVersion  string `json:"first_version"`
	LatestVersion string `json:"latest_version"`
	// NewIn: it first appeared in this version, the app's newest. Never set
	// when the first sighting is the start of the kept history.
	NewIn string `json:"new_in,omitempty"`
	// RegressedIn: it was resolved and came back, first again in this version.
	RegressedIn string `json:"regressed_in,omitempty"`
	// SinceHistory: first seen when the kept history begins, so its real
	// first appearance is older than anything the store can say.
	SinceHistory bool      `json:"since_history,omitempty"`
	Status       string    `json:"status"`
	StatusBy     string    `json:"status_by,omitempty"`
	StatusAt     time.Time `json:"status_at,omitempty"`
	Points       []Point   `json:"points"`
	Deobfuscated string    `json:"deobfuscated,omitempty"`
}

// MobileIssues is what mobile-issues answers.
type MobileIssues struct {
	Workspace   Workspace     `json:"workspace"`
	Range       string        `json:"range"`
	GeneratedAt time.Time     `json:"generated_at"`
	Truncated   bool          `json:"truncated"`
	HistoryFrom time.Time     `json:"history_from"`
	Issues      []MobileIssue `json:"issues"`
}

// MobileIssueSample is one occurrence, newest first.
type MobileIssueSample struct {
	Time    time.Time `json:"time"`
	App     string    `json:"app"`
	Session string    `json:"session"`
	Version string    `json:"version"`
	Device  string    `json:"device"`
	OS      string    `json:"os"`
	Screen  string    `json:"screen"`
	Message string    `json:"message"`
	User    string    `json:"user,omitempty"`
}

// MobileIssueDetail is the issue panel.
type MobileIssueDetail struct {
	Workspace   Workspace           `json:"workspace"`
	Range       string              `json:"range"`
	GeneratedAt time.Time           `json:"generated_at"`
	Truncated   bool                `json:"truncated"`
	Issue       MobileIssue         `json:"issue"`
	Breakdowns  []IssueBreakdown    `json:"breakdowns"`
	Attributes  []IssueBreakdown    `json:"attributes"`
	Users       []NameCount         `json:"users"`
	Stack       string              `json:"stack"`
	Samples     []MobileIssueSample `json:"samples"`
	// Breadcrumbs are what the newest sample's session did before it, oldest
	// first, the occurrence itself last.
	Breadcrumbs       []MobileEvent `json:"breadcrumbs"`
	BreadcrumbSession string        `json:"breadcrumb_session,omitempty"`
}

// ErrMobileIssueNotFound is an id with no occurrence in the range.
var ErrMobileIssueNotFound = errors.New("artemis: mobile issue not found")

// IssueStatesSource reads stored issue statuses (SQLAdapter.IssueStates).
type IssueStatesSource func(ctx context.Context, w Workspace) (map[string]IssueState, error)

// WithIssueStates lets mobile issues carry their status and see regressions.
func (s *Service) WithIssueStates(src IssueStatesSource) *Service {
	s.issueStates = src
	return s
}

// ValidMobileIssueID says id is "mobile:" and 12 hex characters.
func ValidMobileIssueID(id string) bool {
	rest, ok := strings.CutPrefix(id, mobileIssuePrefix)
	return ok && validIssueID(rest)
}

func mobileIssueID(app, kind, typ, message, frame string) string {
	sum := sha1.Sum([]byte(app + "\x00" + kind + "\x00" + typ + "\x00" + message + "\x00" + frame))
	return mobileIssuePrefix + hex.EncodeToString(sum[:6])
}

var (
	mobileUUID   = regexp.MustCompile(`(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b`)
	mobileHexLit = regexp.MustCompile(`(?i)\b0x[0-9a-f]+\b`)
	mobileHexID  = regexp.MustCompile(`(?i)\b[0-9a-f]*[0-9][0-9a-f]*[a-f][0-9a-f]*\b|\b[0-9a-f]*[a-f][0-9a-f]*[0-9][0-9a-f]*\b`)
	mobileEmail  = regexp.MustCompile(`[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}`)
	mobileNumber = regexp.MustCompile(`\d+(?:[.,]\d+)*`)
	mobileSpaces = regexp.MustCompile(`\s+`)
)

// normalizeMobileMessage takes out what differs between occurrences of one
// cause: ids, addresses, e-mails and numbers.
func normalizeMobileMessage(message string) string {
	out := mobileUUID.ReplaceAllString(message, "<id>")
	out = mobileHexLit.ReplaceAllString(out, "<hex>")
	out = mobileEmail.ReplaceAllString(out, "<email>")
	out = mobileHexID.ReplaceAllStringFunc(out, func(m string) string {
		if len(m) >= 8 {
			return "<id>"
		}
		return m
	})
	out = mobileNumber.ReplaceAllString(out, "<n>")
	out = strings.TrimSpace(mobileSpaces.ReplaceAllString(out, " "))
	if len(out) > 300 {
		out = out[:300]
	}
	return out
}

var (
	javaFrame  = regexp.MustCompile(`^at\s+([\w$.<>-]+)\(`)
	appleFrame = regexp.MustCompile(`^\d+\s+(\S+)\s+0x[0-9a-fA-F]+\s+(.+?)(?:\s+\+\s+\d+)?$`)
)

// Frames that are never the app's own code: the platform, common libraries
// and the Artemis SDK itself (its crash handler sits on top of a signal's stack).
var (
	javaSystemPrefixes = []string{"java.", "javax.", "jdk.", "sun.", "android.", "androidx.", "com.android.", "dalvik.", "libcore.",
		"kotlin.", "kotlinx.", "com.google.android.", "com.google.common.", "okhttp3.", "okio.", "retrofit2.", "io.reactivex.",
		"com.squareup.", "com.facebook.react.", "io.flutter."}
	appleSystemModules = map[string]bool{"UIKitCore": true, "UIKit": true, "Foundation": true, "CoreFoundation": true, "SwiftUI": true,
		"SwiftUICore": true, "GraphicsServices": true, "QuartzCore": true, "CoreGraphics": true, "Combine": true, "FrontBoardServices": true,
		"BaseBoard": true, "RunningBoardServices": true, "WebKit": true, "JavaScriptCore": true, "AttributeGraph": true, "CFNetwork": true,
		"Network": true, "dyld": true, "CoreData": true, "AVFoundation": true, "MapKit": true, "UIKitServices": true}
)

// mobileTopFrame is the innermost frame of the app's own code in a stack:
// the deepest "Caused by" on the JVM, below the signal trampoline on Apple
// platforms. It is what an issue is about, without line numbers, so a new
// build of the same code stays one issue. Compiler-made Swift symbols
// (thunks, standard library specialisations) are nobody's code and are
// passed over. When no frame is the app's but the Artemis SDK's own code is
// there, the SDK's innermost frame names it: the fault is in the SDK.
func mobileTopFrame(stack string) string {
	if i := strings.LastIndex(stack, "Caused by:"); i >= 0 {
		stack = stack[i:]
	}
	lines := strings.Split(stack, "\n")
	for i, line := range lines {
		if m := appleFrame.FindStringSubmatch(strings.TrimSpace(line)); m != nil && m[2] == "_sigtramp" {
			lines = lines[i+1:]
			break
		}
	}
	sdk := ""
	for _, raw := range lines {
		line := strings.TrimSpace(raw)
		if m := javaFrame.FindStringSubmatch(line); m != nil {
			switch {
			case strings.HasPrefix(m[1], javaSDKPrefix):
				if sdk == "" {
					sdk = m[1]
				}
			case !hasAnyPrefix(m[1], javaSystemPrefixes):
				return m[1]
			}
			continue
		}
		if m := appleFrame.FindStringSubmatch(line); m != nil {
			module, symbol := m[1], m[2]
			// A frame named from the build's dSYMs: "fn (File.swift:41)", and
			// "[inlined]" above its caller. An inlined function with no source
			// file is the compiler's or the standard library's; the group is
			// the function alone, so a moved line keeps its issue.
			if inner, ok := strings.CutSuffix(symbol, " [inlined]"); ok {
				if !strings.HasSuffix(inner, ")") {
					continue
				}
				symbol = inner
			}
			if i := strings.LastIndex(symbol, " ("); i > 0 && strings.HasSuffix(symbol, ")") {
				symbol = symbol[:i]
			}
			if appleSystemModules[module] || strings.HasPrefix(module, "lib") || module == "???" || strings.HasPrefix(symbol, "0x") {
				continue // the platform, or an address nobody could name
			}
			name := swiftReadable(symbol)
			if strings.HasPrefix(symbol, "$s") && name == symbol {
				continue // compiler-made: a thunk or a specialisation
			}
			if strings.HasPrefix(symbol, "__") || appleEntryPoints[symbol] {
				continue // the process's entry or the runtime: under every stack
			}
			if strings.HasPrefix(name, "ArtemisMobile.") {
				if sdk == "" {
					sdk = name
				}
				continue
			}
			return name
		}
	}
	return sdk
}

const javaSDKPrefix = "com.example.artemis."

var appleEntryPoints = map[string]bool{"main": true, "start": true, "_main": true, "UIApplicationMain": true}

func hasAnyPrefix(s string, prefixes []string) bool {
	for _, p := range prefixes {
		if strings.HasPrefix(s, p) {
			return true
		}
	}
	return false
}

// swiftReadable turns a mangled Swift name into its dotted path
// ($s11ArtemisDemo18HomeViewControllerC10loadOrders… → ArtemisDemo.HomeViewController.loadOrders);
// anything it cannot read is returned as it is.
func swiftReadable(symbol string) string {
	rest, ok := strings.CutPrefix(symbol, "$s")
	if !ok {
		return symbol
	}
	parts := []string{}
	for len(rest) > 0 {
		switch {
		case rest[0] >= '0' && rest[0] <= '9':
			n := 0
			for n < len(rest) && rest[n] >= '0' && rest[n] <= '9' {
				n++
			}
			size, _ := strconv.Atoi(rest[:n])
			if size == 0 || n+size > len(rest) {
				rest = ""
				continue
			}
			if name := rest[n : n+size]; !strings.HasPrefix(name, "_") {
				parts = append(parts, name)
			}
			rest = rest[n+size:]
		case strings.ContainsRune("CVOE", rune(rest[0])) && len(rest) > 1 && rest[1] >= '0' && rest[1] <= '9':
			rest = rest[1:]
		default:
			rest = ""
		}
	}
	if len(parts) < 2 {
		return symbol
	}
	return strings.Join(parts, ".")
}

// mobileOccurrence is one parsed crash, ANR or error line.
type mobileOccurrence struct {
	id, app, kind, typ, message, rawMessage, frame, stack, state string
	session, version, device, os, screen, build, trace           string
	at                                                           time.Time
	text                                                         string
}

func (s *Service) mobileOccurrences(ctx context.Context, streams []LogStream) []mobileOccurrence {
	out := []mobileOccurrence{}
	for _, stream := range streams {
		app := stream.Labels["service_name"]
		for _, entry := range stream.Lines {
			kind, text := mobileLegacy(logfmtValue(entry.Line, "kind"), entry.Line)
			if !contains(mobileIssueKinds, kind) {
				continue
			}
			o := mobileOccurrence{app: app, kind: kind, at: entry.Time, text: text,
				rawMessage: logfmtValue(text, "message"), session: logfmtValue(text, "session_id"),
				version: logfmtValue(text, "app_version"), device: logfmtValue(text, "device_model"),
				os:     strings.TrimSpace(logfmtValue(text, "os_name") + " " + logfmtValue(text, "os_version")),
				screen: logfmtValue(text, "screen"), build: logfmtValue(text, "app_build"), trace: logfmtValue(text, "trace_id")}
			o.typ, o.stack, o.state = s.retrace(ctx, app, o.build, logfmtValue(text, "exception_type"), logfmtValue(text, "stack"))
			o.message = normalizeMobileMessage(o.rawMessage)
			o.frame = mobileTopFrame(o.stack)
			o.id = mobileIssueID(app, kind, o.typ, o.message, o.frame)
			out = append(out, o)
		}
	}
	sort.SliceStable(out, func(i, j int) bool { return out[i].at.After(out[j].at) })
	return out
}

// mobileIssueLines reads the issue kinds under a search (history passes none).
func (s *Service) mobileIssueLines(ctx context.Context, w Workspace, app string, search MobileSearch, from, to time.Time) ([]LogStream, bool, error) {
	query := mobileSelector(w, app) + ` | kind=~"^(?:crash|anr|error)$"` + search.pipeline()
	streams, err := s.lt.LokiStreams(ctx, query, from, to, maxMobileIssueLines)
	if err != nil {
		return nil, false, err
	}
	n := 0
	for _, st := range streams {
		n += len(st.Lines)
	}
	return streams, n >= maxMobileIssueLines, nil
}

// mobileIssueData is what the list and the panel are both built from.
type mobileIssueData struct {
	end, from, historyFrom time.Time
	truncated, histCut     bool
	inRange, history       []mobileOccurrence
	newest                 map[string]string // app → newest version seen in the kept history
	users                  map[string]string // app\0session → the person it names
	usersRead              bool
	states                 map[string]IssueState
}

func (s *Service) mobileIssueData(ctx context.Context, w Workspace, r Range, f RumFilter) (*mobileIssueData, error) {
	search, err := ParseMobileSearch(f.Search)
	if err != nil {
		return nil, err
	}
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	key := fmt.Sprintf("mobile-issue-data|%s|%s|%q|%q", w.Key(), r.Key, f.App, f.Search)
	// Reading a range's failures takes tens of seconds over 7 days: shared
	// keeps it and serves it while a newer read runs. The stored statuses are
	// read every time, so marking an issue shows at once.
	value, err := s.sharedLogStore(ctx, key, r, func(ctx context.Context) (any, error) { return s.mobileIssueDataRead(ctx, w, r, f, search) })
	if err != nil {
		return nil, err
	}
	d := *value.(*mobileIssueData)
	if s.issueStates != nil {
		if states, err := s.issueStates(ctx, w); err == nil {
			d.states = states
		}
	}
	return &d, nil
}

// mobileIssueDataRead reads a range's failures from the log store, without the stored statuses.
func (s *Service) mobileIssueDataRead(ctx context.Context, w Workspace, r Range, f RumFilter, search MobileSearch) (*mobileIssueData, error) {
	end := s.endOf(r)
	d := &mobileIssueData{end: end, from: end.Add(-r.Duration), historyFrom: s.now().Add(-mobileLogRetention), newest: map[string]string{}}
	search = s.MobileSessionScope(ctx, w, f.App, search, s.mobileScopeFrom(end, r.Duration), end)
	var rangeStreams, historyStreams []LogStream
	err := mobileJobs(ctx, []func(context.Context) error{
		func(ctx context.Context) (err error) {
			rangeStreams, d.truncated, err = s.mobileIssueLines(ctx, w, f.App, search, d.from, end)
			return
		},
		func(ctx context.Context) (err error) {
			historyStreams, d.histCut, err = s.mobileIssueLines(ctx, w, f.App, MobileSearch{}, d.historyFrom, s.now())
			return
		},
	})
	if err != nil {
		return nil, err
	}
	d.inRange = s.mobileOccurrences(ctx, rangeStreams)
	d.history = s.mobileOccurrences(ctx, historyStreams)
	for _, o := range d.history {
		if o.version != "" && (d.newest[o.app] == "" || compareVersions(o.version, d.newest[o.app]) > 0) {
			d.newest[o.app] = o.version
		}
	}
	// The newest version an app reports at all, not only in its failures.
	if versions, err := s.lt.LokiVector(ctx, `sum by (service_name, app_version) (count_over_time(`+mobileSelector(w, f.App)+
		` | kind="session" | logfmt app_version | app_version!="" [`+logqlDuration(r.Duration)+`]))`, end); err == nil {
		for _, v := range versions {
			app, version := v.Labels["service_name"], v.Labels["app_version"]
			if compareVersions(version, d.newest[app]) > 0 {
				d.newest[app] = version
			}
		}
	}
	d.users, d.usersRead = s.mobileSessionUsers(ctx, w, f.App, d.inRange, d.from, end)
	return d, nil
}

var mobileSessionID = regexp.MustCompile(`^[A-Za-z0-9_-]{1,64}$`)

// mobileSessionUsers names the person of each session that had an issue,
// from the session's other lines: a crash is written at the next start, from
// the crash report, and carries no user itself.
func (s *Service) mobileSessionUsers(ctx context.Context, w Workspace, app string, occurrences []mobileOccurrence, from, to time.Time) (map[string]string, bool) {
	seen := map[string]bool{}
	ids := []string{}
	for _, o := range occurrences {
		if o.session != "" && mobileSessionID.MatchString(o.session) && !seen[o.session] && len(ids) < maxMobileIssueSession {
			seen[o.session] = true
			ids = append(ids, o.session)
		}
	}
	out := map[string]string{}
	if len(ids) == 0 {
		return out, true
	}
	// A session can start before the range: look an hour further back.
	window := to.Sub(from) + time.Hour
	ok := true
	for i := 0; i < len(ids); i += mobileIssueUserChunk {
		chunk := ids[i:min(i+mobileIssueUserChunk, len(ids))]
		query := `sum by (service_name, session_id, user_id, user_email, user_name) (count_over_time(` + mobileSelector(w, app) +
			` | kind!="replay" | logfmt session_id, user_id, user_email, user_name | session_id=~` + quote("^(?:"+strings.Join(chunk, "|")+")$") +
			` | user_id!="" or user_email!="" or user_name!="" [` + logqlDuration(window) + `]))`
		rows, err := s.lt.LokiVector(ctx, query, to)
		if err != nil {
			ok = false
			continue
		}
		for _, row := range rows {
			who := firstNonEmpty(row.Labels["user_email"], row.Labels["user_name"], row.Labels["user_id"])
			out[row.Labels["service_name"]+"\x00"+row.Labels["session_id"]] = who
		}
	}
	return out, ok
}

func firstNonEmpty(values ...string) string {
	for _, v := range values {
		if v != "" {
			return v
		}
	}
	return ""
}

// issues groups the occurrences in range and adds history and status.
func (d *mobileIssueData) issues(r Range) []MobileIssue {
	type group struct {
		MobileIssue
		sessions map[string]bool
		users    map[string]bool
		named    bool
		latest   string
	}
	groups := map[string]*group{}
	step := r.Duration / mobileIssueBuckets
	if step <= 0 {
		step = time.Minute
	}
	for _, o := range d.inRange {
		g := groups[o.id]
		if g == nil {
			g = &group{MobileIssue: MobileIssue{ID: o.id, App: o.app, Kind: o.kind, Type: o.typ, Message: o.message, Frame: o.frame,
				FirstSeen: o.at, LastSeen: o.at, Deobfuscated: o.state, Points: make([]Point, mobileIssueBuckets)},
				sessions: map[string]bool{}, users: map[string]bool{}}
			for i := range g.Points {
				g.Points[i] = Point{T: d.from.Add(time.Duration(i) * step).Unix()}
			}
			groups[o.id] = g
		}
		g.Count++
		if o.at.Before(g.FirstSeen) {
			g.FirstSeen = o.at
		}
		if o.at.After(g.LastSeen) {
			g.LastSeen = o.at
		}
		if o.version != "" && (g.latest == "" || compareVersions(o.version, g.latest) > 0) {
			g.latest = o.version
		}
		if i := int(o.at.Sub(d.from) / step); i >= 0 && i < mobileIssueBuckets {
			g.Points[i].V++
		}
		if o.session != "" {
			g.sessions[o.session] = true
			if who := d.users[o.app+"\x00"+o.session]; who != "" {
				g.users[who] = true
				g.named = true
			}
		}
	}
	// History: the first sighting in the kept retention, and the version then.
	first := map[string]mobileOccurrence{}
	for _, o := range d.history {
		if prev, ok := first[o.id]; !ok || o.at.Before(prev.at) {
			first[o.id] = o
		}
	}
	out := make([]MobileIssue, 0, len(groups))
	for id, g := range groups {
		g.Sessions = len(g.sessions)
		if g.named {
			n := len(g.users)
			g.Users = &n
		}
		g.LatestVersion = g.latest
		if h, ok := first[id]; ok && h.at.Before(g.FirstSeen) {
			g.FirstSeen = h.at
			g.FirstVersion = h.version
		} else {
			g.FirstVersion = d.firstVersionInRange(id)
		}
		// The first hour of kept history (or a history cut short) cannot say
		// when something began.
		g.SinceHistory = d.histCut || g.FirstSeen.Before(d.historyFrom.Add(time.Hour))
		if !g.SinceHistory && g.FirstVersion != "" && g.FirstVersion == d.newest[g.App] {
			g.NewIn = g.FirstVersion
		}
		g.Status = "open"
		if st, ok := d.states[id]; ok {
			g.Status, g.StatusBy, g.StatusAt = st.Status, st.UpdatedBy, st.UpdatedAt
			// Resolved and seen again: a regression, in the first version after.
			if st.Status == "resolved" {
				if v, again := d.firstAfter(id, st.UpdatedAt); again {
					g.Status = "open"
					g.RegressedIn = orDefault(v, "an unknown version")
				}
			}
		}
		out = append(out, g.MobileIssue)
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Count != out[j].Count {
			return out[i].Count > out[j].Count
		}
		return out[i].ID < out[j].ID
	})
	if len(out) > maxMobileIssues {
		out = out[:maxMobileIssues]
	}
	return out
}

func (d *mobileIssueData) firstVersionInRange(id string) string {
	version := ""
	var at time.Time
	for _, o := range d.inRange {
		if o.id == id && (version == "" || o.at.Before(at)) {
			version, at = o.version, o.at
		}
	}
	return version
}

// firstAfter is the version of the first occurrence after a resolve.
func (d *mobileIssueData) firstAfter(id string, resolved time.Time) (string, bool) {
	found := false
	version := ""
	var at time.Time
	for _, list := range [][]mobileOccurrence{d.history, d.inRange} {
		for _, o := range list {
			if o.id == id && o.at.After(resolved) && (!found || o.at.Before(at)) {
				found, version, at = true, o.version, o.at
			}
		}
	}
	return version, found
}

// MobileIssuesOf lists a workspace's mobile issues under the page's filter.
func (s *Service) MobileIssuesOf(ctx context.Context, w Workspace, r Range, f RumFilter) (*MobileIssues, error) {
	if err := f.Validate(); err != nil {
		return nil, err
	}
	d, err := s.mobileIssueData(ctx, w, r, f)
	if err != nil {
		return nil, err
	}
	return &MobileIssues{Workspace: w, Range: r.Key, GeneratedAt: d.end.UTC(), Truncated: d.truncated, HistoryFrom: d.historyFrom.UTC(), Issues: d.issues(r)}, nil
}

// MobileIssueOf is one issue's panel.
func (s *Service) MobileIssueOf(ctx context.Context, w Workspace, r Range, f RumFilter, id string) (*MobileIssueDetail, error) {
	if !ValidMobileIssueID(id) {
		return nil, ErrInvalidIssueStatus
	}
	if err := f.Validate(); err != nil {
		return nil, err
	}
	d, err := s.mobileIssueData(ctx, w, r, f)
	if err != nil {
		return nil, err
	}
	var issue *MobileIssue
	for _, i := range d.issues(r) {
		if i.ID == id {
			i := i
			issue = &i
			break
		}
	}
	if issue == nil {
		return nil, ErrMobileIssueNotFound
	}
	out := &MobileIssueDetail{Workspace: w, Range: r.Key, GeneratedAt: d.end.UTC(), Truncated: d.truncated, Issue: *issue,
		Breakdowns: []IssueBreakdown{}, Attributes: []IssueBreakdown{}, Users: []NameCount{}, Samples: []MobileIssueSample{}, Breadcrumbs: []MobileEvent{}}
	tallies := map[string]map[string]float64{}
	add := func(key, value string) {
		if value == "" {
			return
		}
		if tallies[key] == nil {
			tallies[key] = map[string]float64{}
		}
		tallies[key][value]++
	}
	users := map[string]float64{}
	var newest *mobileOccurrence
	for i := range d.inRange {
		o := &d.inRange[i]
		if o.id != id {
			continue
		}
		if newest == nil {
			newest = o
			out.Stack = capStack(o.stack)
		}
		add("version", o.version)
		add("os", o.os)
		add("device", o.device)
		add("screen", o.screen)
		add("country", logfmtValue(o.text, "geo_country"))
		for _, field := range strings.Fields(o.text) {
			if k, v, ok := strings.Cut(field, "="); ok && strings.HasPrefix(k, "custom_flag_") {
				add("flag."+strings.TrimPrefix(k, "custom_flag_"), strings.Trim(v, `"`))
			} else if ok && strings.HasPrefix(k, "custom_") {
				add("custom."+strings.TrimPrefix(k, "custom_"), strings.Trim(v, `"`))
			} else if ok && strings.HasPrefix(k, "flag_") {
				add("flag."+strings.TrimPrefix(k, "flag_"), strings.Trim(v, `"`))
			}
		}
		who := d.users[o.app+"\x00"+o.session]
		if who != "" {
			users[who]++
		}
		if len(out.Samples) < mobileIssueSamples {
			out.Samples = append(out.Samples, MobileIssueSample{Time: o.at, App: o.app, Session: o.session, Version: o.version,
				Device: o.device, OS: o.os, Screen: o.screen, Message: o.rawMessage, User: who})
		}
	}
	keys := make([]string, 0, len(tallies))
	for k := range tallies {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	for _, k := range keys {
		b := IssueBreakdown{Key: k, Values: topNameCounts(tallies[k], 8)}
		if strings.HasPrefix(k, "custom.") || strings.HasPrefix(k, "flag.") {
			out.Attributes = append(out.Attributes, b)
		} else {
			out.Breakdowns = append(out.Breakdowns, b)
		}
	}
	out.Users = topNameCounts(users, 10)
	// Breadcrumbs: the newest occurrence that has a session.
	for i := range d.inRange {
		o := &d.inRange[i]
		if o.id == id && o.session != "" && mobileSessionID.MatchString(o.session) {
			out.BreadcrumbSession = o.session
			out.Breadcrumbs = s.mobileBreadcrumbs(ctx, w, *o)
			break
		}
	}
	return out, nil
}

func topNameCounts(m map[string]float64, n int) []NameCount {
	out := make([]NameCount, 0, len(m))
	for name, count := range m {
		out = append(out, NameCount{Name: name, Count: count})
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Count != out[j].Count {
			return out[i].Count > out[j].Count
		}
		return out[i].Name < out[j].Name
	})
	if len(out) > n {
		out = out[:n]
	}
	return out
}

// mobileBreadcrumbs is the session's last events up to the occurrence.
func (s *Service) mobileBreadcrumbs(ctx context.Context, w Workspace, o mobileOccurrence) []MobileEvent {
	query := mobileSelector(w, o.app) + ` | kind!="replay" | logfmt session_id | session_id=` + quote(o.session)
	streams, err := s.lt.LokiStreams(ctx, query, o.at.Add(-2*time.Hour), o.at.Add(time.Second), 300)
	if err != nil {
		return []MobileEvent{}
	}
	type line struct {
		LogEntry
		app string
	}
	lines := []line{}
	for _, st := range streams {
		for _, e := range st.Lines {
			if !e.Time.After(o.at) {
				lines = append(lines, line{e, st.Labels["service_name"]})
			}
		}
	}
	sort.SliceStable(lines, func(i, j int) bool { return lines[i].Time.Before(lines[j].Time) })
	if len(lines) > mobileBreadcrumbs {
		lines = lines[len(lines)-mobileBreadcrumbs:]
	}
	out := make([]MobileEvent, 0, len(lines))
	for _, l := range lines {
		kind, text := mobileLegacy(logfmtValue(l.Line, "kind"), l.Line)
		status, _ := strconv.Atoi(logfmtValue(text, "status"))
		trace := logfmtValue(text, "trace_id")
		if !traceIDPattern.MatchString(trace) {
			trace = ""
		}
		e := MobileEvent{Time: l.Time, App: l.app, Kind: kind, Session: o.session, Screen: logfmtValue(text, "screen"),
			Message: logfmtValue(text, "message"), Status: status, DurationMs: mobileDuration(text), TraceID: trace, Fields: mobileFields(kind, text)}
		if kind == "request" {
			e.Detail = strings.TrimSpace(logfmtValue(text, "http_method") + " " + logfmtValue(text, "http_route"))
			if name, opType := operationName(text); opType != "http" {
				e.Detail = opType + " " + name
			}
		}
		out = append(out, e)
	}
	return out
}
