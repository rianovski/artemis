package artemis

import (
	"context"
	"fmt"
	"math"
	"net/url"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"time"
)

const maxRumLines = 2000

// maxRumEvents bounds the explorer's event list without a session filter.
const maxRumEvents = 500

type RumFilter struct {
	App     string
	Session string
	// Search is the Mobile routes' filter (ParseMobileSearch); other routes
	// leave it empty.
	Search string
	// Since and Until, when both set, say where the session lies; a replay
	// query reads only that stretch (padded) of the range, not all of it.
	Since, Until time.Time
}

var rumSessionPattern = regexp.MustCompile(`^[A-Za-z0-9_.:-]{1,128}$`)

func (f RumFilter) Validate() error {
	if (f.App != "" && !ValidLabel(f.App)) || (f.Session != "" && !rumSessionPattern.MatchString(f.Session)) {
		return ErrInvalidQuery
	}
	return nil
}

type RumSession struct {
	ID        string    `json:"id"`
	App       string    `json:"app"`
	FirstSeen time.Time `json:"first_seen"`
	LastSeen  time.Time `json:"last_seen"`
	Events    int       `json:"events"`
	Errors    int       `json:"errors"`
	Failed    int       `json:"failed_requests"`
	Pages     []string  `json:"pages"`
	Browser   string    `json:"browser"`
	OS        string    `json:"os"`
	TraceID   string    `json:"trace_id"`
}

type RumPage struct {
	URL      string  `json:"url"`
	App      string  `json:"app"`
	Events   int     `json:"events"`
	Sessions int     `json:"sessions"`
	Errors   int     `json:"errors"`
	Failed   int     `json:"failed_requests"`
	Vitals   []Vital `json:"vitals"`
}

type RumExplorer struct {
	Workspace      Workspace    `json:"workspace"`
	Range          string       `json:"range"`
	GeneratedAt    time.Time    `json:"generated_at"`
	Lines          int          `json:"lines"`
	Truncated      bool         `json:"truncated"`
	WithoutSession int          `json:"without_session"`
	Apps           []string     `json:"apps"`
	Sessions       []RumSession `json:"sessions"`
	Pages          []RumPage    `json:"pages"`
	Events         []RumEvent   `json:"events"`
	// EventCounts counts every line read per explorer tab (views, actions,
	// errors, resources); Events lists at most maxRumEvents of them.
	EventCounts  map[string]int `json:"event_counts"`
	EventsCapped bool           `json:"events_capped"`
}

// rumTab is the explorer tab a browser event is listed under, or "".
func rumTab(kind, message string) string {
	switch {
	case kind == "exception":
		return "errors"
	case message == "faro.performance.navigation" || message == "view_changed":
		return "views"
	case message == "faro.performance.resource" || strings.HasPrefix(message, "faro.tracing."):
		return "resources"
	case strings.HasPrefix(message, "faro.user.") || message == "click" || strings.HasPrefix(message, "action"):
		return "actions"
	}
	return ""
}

// rumPageURL keeps query parameters and fragments out of page groupings.
func rumPageURL(raw string) string {
	u, err := url.Parse(raw)
	if err != nil || (u.Scheme != "" && u.Scheme != "http" && u.Scheme != "https") {
		return ""
	}
	u.RawQuery, u.Fragment, u.User, u.ForceQuery = "", "", nil, false
	return u.String()
}

// rumEventDetail describes a browser event for the session view: the method
// and path a request went to (no host, query or fragment) with its duration,
// or the web vitals a measurement carried.
func rumEventDetail(text, kind string) (string, *float64) {
	if kind == "measurement" {
		parts := []string{}
		for _, vital := range vitals {
			value, err := strconv.ParseFloat(logfmtValue(text, vital.field), 64)
			if err != nil || value < 0 || math.IsInf(value, 0) || math.IsNaN(value) {
				continue
			}
			if vital.unit == "ms" {
				parts = append(parts, fmt.Sprintf("%s %.0f ms", vital.name, value))
			} else {
				parts = append(parts, fmt.Sprintf("%s %.3f", vital.name, value))
			}
		}
		return strings.Join(parts, " · "), nil
	}
	if kind != "event" {
		return "", nil
	}
	target := firstRumField(text, "event_data_url.full", "event_data_http.url", "event_data_name")
	path := ""
	if u, err := url.Parse(target); err == nil && (u.Scheme == "http" || u.Scheme == "https") {
		path = u.EscapedPath()
		if path == "" {
			path = "/"
		}
	}
	method := firstRumField(text, "event_data_http.request.method", "event_data_http_request_method")
	if method == "" && path != "" {
		method = logfmtValue(text, "event_data_initiatorType")
	}
	var duration *float64
	if ns, err := strconv.ParseFloat(logfmtValue(text, "event_data_duration_ns"), 64); err == nil && ns >= 0 {
		value := ns / 1e6
		duration = &value
	} else if msValue, err := strconv.ParseFloat(logfmtValue(text, "event_data_duration"), 64); err == nil && msValue >= 0 {
		duration = &msValue
	}
	return strings.TrimSpace(method + " " + path), duration
}

func firstRumField(line string, keys ...string) string {
	for _, key := range keys {
		if value := logfmtValue(line, key); value != "" {
			return value
		}
	}
	return ""
}

// RUMExplorerOf summarizes a bounded sample of browser telemetry. It never
// treats a Faro session ID as an OpenReplay ID; replay links come from traces.
func (s *Service) RUMExplorerOf(ctx context.Context, w Workspace, r Range, f RumFilter) (*RumExplorer, error) {
	if err := f.Validate(); err != nil {
		return nil, err
	}
	if s.lt == nil {
		return nil, ErrLogsUnavailable
	}
	key := fmt.Sprintf("rum-explorer|%s|%s|%q|%q", w.Key(), r.Key, f.App, f.Session)
	// Shared and kept warm (shared.go): a 5 s cache made each beat of the
	// page a cold 2-9 s read on DemoShop (2026-12-10).
	if f.App == "" && f.Session == "" && r.Key != Live.Key {
		value, err := s.sharedLogStore(ctx, key, r, func(ctx context.Context) (any, error) { return s.rumExplorerRead(ctx, w, r, f, key, false) })
		if err != nil {
			return nil, err
		}
		return value.(*RumExplorer), nil
	}
	if value, ok := s.cached(key); ok {
		return value.(*RumExplorer), nil
	}
	return s.rumExplorerRead(ctx, w, r, f, key, true)
}

func (s *Service) rumExplorerRead(ctx context.Context, w Workspace, r Range, f RumFilter, key string, keep bool) (*RumExplorer, error) { // An application is the frontend a line names (app_component, when one key serves several
	// frontends) or else its app (service_name), so f.App is matched on each line below, not in
	// the stream selector.
	query := fmt.Sprintf(`{cluster=%s,project=%s,source="rum"} | kind!="replay"`, quote(w.Cluster), quote(w.Project))
	if f.App != "" {
		// Narrowed in Loki too, so a small frontend is not crowded out by maxRumLines.
		query += " |~ " + quote(`app_(component|name)=`+regexp.QuoteMeta(f.App)+`( |$)`)
	}
	if f.Session != "" {
		query += ` | logfmt | session_id=` + quote(f.Session)
	}
	end := s.endOf(r)
	streams, err := s.lt.LokiStreams(ctx, query, end.Add(-r.Duration), end, maxRumLines)
	if err != nil {
		return nil, err
	}
	type browserLine struct {
		LogEntry
		app, kind string
	}
	lines := []browserLine{}
	for _, stream := range streams {
		for _, entry := range stream.Lines {
			lines = append(lines, browserLine{LogEntry: entry, app: stream.Labels["service_name"], kind: stream.Labels["kind"]})
		}
	}
	sort.SliceStable(lines, func(i, j int) bool { return lines[i].Time.After(lines[j].Time) })
	truncated := len(lines) >= maxRumLines
	if len(lines) > maxRumLines {
		lines = lines[:maxRumLines]
	}
	out := &RumExplorer{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Lines: len(lines), Truncated: truncated,
		Apps: []string{}, Sessions: []RumSession{}, Pages: []RumPage{}, Events: []RumEvent{}, EventCounts: map[string]int{}}
	type pageSummary struct {
		RumPage
		sessions map[string]bool
		values   map[string][]float64
	}
	sessions := map[string]*RumSession{}
	pages := map[string]*pageSummary{}
	apps := map[string]bool{}
	for _, line := range lines {
		text := line.Line
		app := rumApp(line.app, text)
		session := firstRumField(text, "session_id", "event_data_session.id")
		// Also enforce filters on returned rows, not just in the upstream query.
		if (f.App != "" && app != f.App) || (f.Session != "" && session != f.Session) {
			continue
		}
		apps[app] = true
		kind := line.kind
		if kind == "" {
			kind = logfmtValue(text, "kind")
		}
		pageURL := rumPageURL(logfmtValue(text, "page_url"))
		errorCount, failed := 0, 0
		if kind == "exception" {
			errorCount = 1
		}
		status, _ := strconv.Atoi(firstRumField(text, "event_data_http.response.status_code", "event_data_http_response_status_code", "event_data_responseStatus"))
		if kind == "event" && status >= 400 {
			failed = 1
		}
		trace := firstRumField(text, "traceID", "trace_id")
		if !traceIDPattern.MatchString(trace) {
			trace = ""
		}
		if session != "" {
			key := app + "\x00" + session
			entry := sessions[key]
			if entry == nil {
				entry = &RumSession{ID: session, App: app, FirstSeen: line.Time, LastSeen: line.Time, Pages: []string{},
					Browser: logfmtValue(text, "browser_name"), OS: logfmtValue(text, "browser_os")}
				sessions[key] = entry
			}
			if line.Time.Before(entry.FirstSeen) {
				entry.FirstSeen = line.Time
			}
			if line.Time.After(entry.LastSeen) {
				entry.LastSeen = line.Time
			}
			entry.Events++
			entry.Errors += errorCount
			entry.Failed += failed
			if entry.TraceID == "" && trace != "" {
				entry.TraceID = trace
			}
			if pageURL != "" && !contains(entry.Pages, pageURL) && len(entry.Pages) < 40 {
				entry.Pages = append(entry.Pages, pageURL)
			}
		} else {
			out.WithoutSession++
		}
		if pageURL != "" {
			key := app + "\x00" + pageURL
			p := pages[key]
			if p == nil {
				p = &pageSummary{RumPage: RumPage{URL: pageURL, App: app}, sessions: map[string]bool{}, values: map[string][]float64{}}
				pages[key] = p
			}
			p.Events++
			p.Errors += errorCount
			p.Failed += failed
			if session != "" {
				p.sessions[session] = true
			}
			if kind == "measurement" && logfmtValue(text, "type") == "web-vitals" {
				for _, vital := range vitals {
					value, parseErr := strconv.ParseFloat(logfmtValue(text, vital.field), 64)
					if parseErr == nil && value >= 0 && !math.IsInf(value, 0) && !math.IsNaN(value) {
						p.values[vital.name] = append(p.values[vital.name], value)
					}
				}
			}
		}
		// The session view lists its activity; the RUM explorer lists every
		// kind of event (views, actions, errors, resources) for the sample.
		message := firstRumField(text, "event_name", "type")
		if kind == "exception" {
			message = firstRumField(text, "value", "type")
		}
		if tab := rumTab(kind, message); tab != "" {
			out.EventCounts[tab]++
		}
		if (f.Session != "" && len(out.Events) >= 300) || (f.Session == "" && len(out.Events) >= maxRumEvents) {
			out.EventsCapped = true
		} else {
			event := RumEvent{Time: line.Time, App: app, Kind: kind, Page: pageURL, Session: session, TraceID: trace, Message: message, Status: status,
				Browser: logfmtValue(text, "browser_name"), OS: logfmtValue(text, "browser_os")}
			event.Detail, event.DurationMs = rumEventDetail(text, kind)
			out.Events = append(out.Events, event)
		}
	}
	for app := range apps {
		if app != "" {
			out.Apps = append(out.Apps, app)
		}
	}
	sort.Strings(out.Apps)
	for _, session := range sessions {
		sort.Strings(session.Pages)
		out.Sessions = append(out.Sessions, *session)
	}
	sort.Slice(out.Sessions, func(i, j int) bool {
		if !out.Sessions[i].LastSeen.Equal(out.Sessions[j].LastSeen) {
			return out.Sessions[i].LastSeen.After(out.Sessions[j].LastSeen)
		}
		return out.Sessions[i].App+out.Sessions[i].ID < out.Sessions[j].App+out.Sessions[j].ID
	})
	for _, page := range pages {
		page.Sessions = len(page.sessions)
		page.Vitals = []Vital{}
		for _, definition := range vitals {
			vital := Vital{Name: definition.name, Unit: definition.unit}
			values := page.values[definition.name]
			if len(values) > 0 {
				sort.Float64s(values)
				value := values[int(math.Ceil(.75*float64(len(values))))-1]
				vital.P75, vital.Rating = &value, rating(value, definition.good, definition.poor)
			}
			page.Vitals = append(page.Vitals, vital)
		}
		out.Pages = append(out.Pages, page.RumPage)
	}
	sort.Slice(out.Pages, func(i, j int) bool {
		if out.Pages[i].Events != out.Pages[j].Events {
			return out.Pages[i].Events > out.Pages[j].Events
		}
		return out.Pages[i].App+out.Pages[i].URL < out.Pages[j].App+out.Pages[j].URL
	})
	if keep {
		s.remember(key, out)
	}
	return out, nil
}

// rumApp is the application a browser line belongs to: the frontend it names (app_component, set by
// the hub when one key serves several frontends), else its stream's service_name, else app_name.
func rumApp(service, line string) string {
	if c := logfmtValue(line, "app_component"); c != "" && ValidLabel(c) {
		return c
	}
	if service != "" {
		return service
	}
	return logfmtValue(line, "app_name")
}
