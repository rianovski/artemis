package artemis

import (
	"net/url"
	"sort"
	"strconv"
	"strings"
	"time"
)

// What breaks for the people on a web app: the same error met a hundred times
// is one row, with how many visitors it hit, where, in which browser and when.

// RumProblem is one JavaScript error or one failing request.
type RumProblem struct {
	Kind string `json:"kind"` // exception, request
	App  string `json:"app"`
	Name string `json:"name"`
	// Status is the answer a request got.
	Status int     `json:"status,omitempty"`
	Count  float64 `json:"count"`
	// Sessions counts the visitors it hit; 0 when no line named a session.
	Sessions int       `json:"sessions"`
	First    time.Time `json:"first_seen"`
	Last     time.Time `json:"last_seen"`
	// Pages counts events per page, Browsers sessions per browser, most first.
	Pages    []NameCount `json:"pages"`
	Browsers []NameCount `json:"browsers"`
	Points   []Point     `json:"points"`
	// The newest trace and session with it.
	TraceID string `json:"trace_id,omitempty"`
	Session string `json:"session,omitempty"`
}

const (
	// rumProblemLines are read per kind, newest first.
	rumProblemLines  = 1000
	rumEventsListed  = 50
	rumProblemsShown = 20
	rumProblemPoints = 24
	rumProblemPlaces = 3
)

// rumRoute is a path without the ids in it: "/orders/8123" and "/orders/9"
// are one page.
func rumRoute(raw string) string {
	u, err := url.Parse(raw)
	if err != nil {
		return ""
	}
	parts := strings.Split(u.Path, "/")
	for i, part := range parts {
		if _, err := strconv.ParseUint(part, 10, 64); err == nil || (len(part) >= 8 && normalizeMobileMessage(part) == "<id>") {
			parts[i] = ":id"
		}
	}
	if path := strings.Join(parts, "/"); path != "" {
		return path
	}
	return "/"
}

// rumProblems groups the lines read, those that hit most visitors first, and
// says from when they were read: later than start when a kind had more lines
// than were read.
func rumProblems(exceptions, failed []LogStream, start, end time.Time) ([]RumProblem, time.Time) {
	type group struct {
		RumProblem
		sessions map[string]bool
		pages    map[string]float64
		browsers map[string]float64
		times    []time.Time
	}
	groups := map[string]*group{}
	since := start
	add := func(streams []LogStream, kind string) {
		lines, oldest := 0, end
		for _, stream := range streams {
			for _, entry := range stream.Lines {
				lines++
				if entry.Time.Before(oldest) {
					oldest = entry.Time
				}
				p := RumProblem{Kind: kind, App: rumApp(stream.Labels["service_name"], entry.Line)}
				if kind == "exception" {
					p.Name = normalizeMobileMessage(logfmtValue(entry.Line, "value"))
					if t := logfmtValue(entry.Line, "type"); t != "" {
						p.Name = strings.TrimSuffix(t+": "+p.Name, ": ")
					}
				} else {
					p.Status, _ = strconv.Atoi(firstRumField(entry.Line, "event_data_http.response.status_code", "event_data_http_response_status_code", "event_data_responseStatus"))
					method := firstRumField(entry.Line, "event_data_http.request.method", "event_data_http_request_method")
					target := firstRumField(entry.Line, "event_data_url.full", "event_data_http.url", "event_data_name")
					if target != "" {
						target = rumRoute(target)
					}
					p.Name = strings.TrimSpace(method + " " + target)
				}
				if p.Name == "" {
					p.Name = "Unknown"
				}
				key := kind + "\x00" + p.App + "\x00" + p.Name + "\x00" + strconv.Itoa(p.Status)
				g := groups[key]
				if g == nil {
					p.First, p.Last = entry.Time, entry.Time
					g = &group{RumProblem: p, sessions: map[string]bool{}, pages: map[string]float64{}, browsers: map[string]float64{}}
					groups[key] = g
				}
				newest := len(g.times) == 0 || entry.Time.After(g.Last)
				if entry.Time.Before(g.First) {
					g.First = entry.Time
				}
				if newest {
					g.Last = entry.Time
				}
				g.Count++
				g.times = append(g.times, entry.Time)
				if page := rumPageURL(firstRumField(entry.Line, "page_url")); page != "" {
					g.pages[rumRoute(page)]++
				}
				session := firstRumField(entry.Line, "session_id", "event_data_session.id")
				if session != "" && !g.sessions[session] {
					g.sessions[session] = true
					if browser := logfmtValue(entry.Line, "browser_name"); browser != "" {
						g.browsers[browser]++
					}
				}
				if trace := firstRumField(entry.Line, "traceID", "trace_id"); trace != "" && (newest || g.TraceID == "") {
					g.TraceID = trace
				}
				if session != "" && (newest || g.Session == "") {
					g.Session = session
				}
			}
		}
		if lines >= rumProblemLines && oldest.After(since) {
			since = oldest
		}
	}
	add(exceptions, "exception")
	add(failed, "request")

	most := func(counts map[string]float64) []NameCount {
		out := make([]NameCount, 0, len(counts))
		for name, n := range counts {
			out = append(out, NameCount{Name: name, Count: n})
		}
		sort.Slice(out, func(i, j int) bool {
			return out[i].Count > out[j].Count || (out[i].Count == out[j].Count && out[i].Name < out[j].Name)
		})
		return out[:min(len(out), rumProblemPlaces)]
	}
	out := make([]RumProblem, 0, len(groups))
	width := end.Sub(since) / rumProblemPoints
	for _, g := range groups {
		g.Sessions, g.Pages, g.Browsers = len(g.sessions), most(g.pages), most(g.browsers)
		g.Points = make([]Point, rumProblemPoints)
		for i := range g.Points {
			g.Points[i].T = since.Add(time.Duration(i) * width).Unix()
		}
		for _, at := range g.times {
			// A kind read further back than the other has lines before since.
			if width > 0 && !at.Before(since) {
				g.Points[min(int(at.Sub(since)/width), rumProblemPoints-1)].V++
			}
		}
		out = append(out, g.RumProblem)
	}
	sort.Slice(out, func(i, j int) bool {
		a, b := out[i], out[j]
		if a.Sessions != b.Sessions {
			return a.Sessions > b.Sessions
		}
		if a.Count != b.Count {
			return a.Count > b.Count
		}
		return a.Kind+a.App+a.Name+strconv.Itoa(a.Status) < b.Kind+b.App+b.Name+strconv.Itoa(b.Status)
	})
	return out[:min(len(out), rumProblemsShown)], since
}
