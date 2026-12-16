package artemis

import (
	"context"
	"errors"
	"fmt"
	"math"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Phase M3 of docs/OBSERVABILITY_MOBILE_RUM_PLAN.md: the Mobile RUM Explorer.
// One event type (sessions, views, actions, errors, resources, long tasks,
// vitals, journeys) shown one way. Charts that add up (timeseries, top list,
// table, countries) are LogQL metric queries over the whole range; what needs
// each line (the list, a distribution, a funnel) reads the newest lines and
// says so. The page sends names, never LogQL.

// MobileExplorerType is one event type: the kinds it reads and its duration.
type MobileExplorerType struct {
	Key      string   `json:"key"`
	Label    string   `json:"label"`
	Kinds    []string `json:"kinds,omitempty"`
	Duration string   `json:"duration,omitempty"` // the field a p75 and a distribution read
}

var mobileExplorerTypes = []MobileExplorerType{
	{Key: "sessions", Label: "Sessions"},
	{Key: "views", Label: "Views", Kinds: []string{"screen"}, Duration: "time_spent_ms"},
	{Key: "actions", Label: "Actions", Kinds: []string{"action"}},
	{Key: "errors", Label: "Errors", Kinds: []string{"crash", "error", "anr"}},
	{Key: "resources", Label: "Resources", Kinds: []string{"request"}, Duration: "duration_ms"},
	{Key: "long_tasks", Label: "Long tasks", Kinds: []string{"freeze", "anr"}, Duration: "duration_ms"},
	{Key: "vitals", Label: "Vitals", Kinds: []string{"vitals"}},
	{Key: "journeys", Label: "Journeys", Kinds: []string{"journey"}, Duration: "duration_ms"},
}

// MobileExplorerTypes lists the event types.
func MobileExplorerTypes() []MobileExplorerType { return mobileExplorerTypes }

// mobileExplorerGroups are group-by keys the search does not have: what one
// event type carries (the call, its status, the tapped element), and kind.
var mobileExplorerGroups = map[string]string{
	"route": "http_route", "method": "http_method", "status": "status", "operation": "graphql_operation",
	"graphql": "graphql_outcome", "error_type": "error_type", "exception": "exception_type",
	"action": "action_target", "action.type": "action_type", "frustration": "frustration",
	"start": "start_type", "thermal": "thermal", "journey": "journey", "step": "step",
}

var (
	ErrInvalidMobileExplorer = errors.New("invalid explorer request")
	mobileExplorerVizs       = map[string]bool{"list": true, "timeseries": true, "toplist": true, "table": true, "distribution": true, "geomap": true, "funnel": true}
	mobileExplorerMeasures   = map[string]bool{"count": true, "sessions": true, "users": true, "p75": true, "p95": true}
)

const (
	mobileExplorerLines   = 5000
	mobileExplorerList    = 500
	mobileExplorerGroupsN = 8
	mobileExplorerRows    = 50
	mobileFunnelSteps     = 6
)

// MobileExplorerQuery is what the page asks for.
type MobileExplorerQuery struct {
	Type, Viz, Group, Measure string
	Steps                     []string // funnel: screens in order
	With                      []string // sessions: replay, trace, crash
}

// MobileExplorerRow is one group of a top list, table or the countries.
type MobileExplorerRow struct {
	Name     string   `json:"name"`
	Value    *float64 `json:"value"`
	Count    int      `json:"count"`
	Sessions *int     `json:"sessions"`
	P75      *float64 `json:"p75"`
}

// MobileExplorerSession is a session row, as Datadog's session list has it.
type MobileExplorerSession struct {
	ID           string            `json:"id"`
	App          string            `json:"app"`
	Start        time.Time         `json:"start"`
	End          time.Time         `json:"end"`
	TimeSpentMs  float64           `json:"time_spent_ms"`
	Views        int               `json:"views"`
	Errors       int               `json:"errors"`
	Crashes      int               `json:"crashes"`
	Actions      int               `json:"actions"`
	Frustrations int               `json:"frustrations"`
	FirstScreen  string            `json:"initial_screen"`
	LastScreen   string            `json:"last_screen"`
	Device       string            `json:"device"`
	OS           string            `json:"os"`
	Network      string            `json:"network"`
	Version      string            `json:"version"`
	Country      string            `json:"country"`
	User         string            `json:"user,omitempty"`
	Replay       bool              `json:"replay"`
	Traced       bool              `json:"traced"`
	Attributes   map[string]string `json:"attributes,omitempty"`
}

// MobileBucket is one bar of a distribution.
type MobileBucket struct {
	From  float64  `json:"from"`
	To    *float64 `json:"to"`
	Count int      `json:"count"`
}

// MobileFunnelStep is how many sampled sessions reached a step in order.
type MobileFunnelStep struct {
	Name     string `json:"name"`
	Sessions int    `json:"sessions"`
}

// MobileExplorer is what mobile-explorer answers.
type MobileExplorer struct {
	Workspace   Workspace               `json:"workspace"`
	Range       string                  `json:"range"`
	GeneratedAt time.Time               `json:"generated_at"`
	Type        string                  `json:"type"`
	Viz         string                  `json:"viz"`
	Group       string                  `json:"group"`
	Measure     string                  `json:"measure"`
	StepSeconds int64                   `json:"step_seconds"`
	CoveredFrom *time.Time              `json:"covered_from,omitempty"`
	Capped      bool                    `json:"distinct_capped"`
	Sampled     bool                    `json:"sampled"` // from the newest lines, not counted
	Lines       int                     `json:"lines"`
	Truncated   bool                    `json:"truncated"`
	Types       []MobileExplorerType    `json:"types"`
	Series      []NamedSeries           `json:"series"`
	Rows        []MobileExplorerRow     `json:"rows"`
	Sessions    []MobileExplorerSession `json:"sessions"`
	Events      []MobileEvent           `json:"events"`
	Buckets     []MobileBucket          `json:"buckets"`
	Funnel      []MobileFunnelStep      `json:"funnel"`
}

func mobileExplorerTypeOf(key string) (MobileExplorerType, bool) {
	for _, t := range mobileExplorerTypes {
		if t.Key == key {
			return t, true
		}
	}
	return MobileExplorerType{}, false
}

// mobileGroupField is the line field a group-by key reads ("" = none).
func mobileGroupField(key string) (string, bool) {
	switch {
	case key == "":
		return "", true
	case key == "kind":
		return "kind", true
	case strings.HasPrefix(key, "custom."):
		name := strings.TrimPrefix(key, "custom.")
		if !mobileCustomValid.MatchString(name) {
			return "", false
		}
		return "custom_" + name, true
	case strings.HasPrefix(key, "flag."):
		name := strings.TrimPrefix(key, "flag.")
		if !mobileCustomValid.MatchString(name) {
			return "", false
		}
		return "flag_" + name, true
	}
	if f, ok := mobileSearchKeys[key]; ok {
		return f, true
	}
	if f, ok := mobileExplorerGroups[key]; ok {
		return f, true
	}
	return "", false
}

// normalize fills defaults and checks every name.
func (q *MobileExplorerQuery) normalize() (MobileExplorerType, string, error) {
	if q.Type == "" {
		q.Type = "sessions"
	}
	if q.Viz == "" {
		q.Viz = "list"
	}
	if q.Measure == "" {
		q.Measure = "count"
	}
	if q.Viz == "geomap" {
		q.Group = "country"
	}
	t, ok := mobileExplorerTypeOf(q.Type)
	if !ok || !mobileExplorerVizs[q.Viz] || !mobileExplorerMeasures[q.Measure] {
		return t, "", ErrInvalidMobileExplorer
	}
	if (q.Measure == "p75" || q.Measure == "p95") && t.Duration == "" {
		return t, "", ErrInvalidMobileExplorer
	}
	if q.Viz == "distribution" && t.Duration == "" {
		return t, "", ErrInvalidMobileExplorer
	}
	field, ok := mobileGroupField(q.Group)
	if !ok {
		return t, "", ErrInvalidMobileExplorer
	}
	if len(q.Steps) > mobileFunnelSteps {
		return t, "", ErrInvalidMobileExplorer
	}
	for _, step := range q.Steps {
		if step == "" || len(step) > maxMobileSearchValue || strings.ContainsAny(step, "\n\r") {
			return t, "", ErrInvalidMobileExplorer
		}
	}
	for _, w := range q.With {
		if w != "replay" && w != "trace" && w != "crash" {
			return t, "", ErrInvalidMobileExplorer
		}
	}
	return t, field, nil
}

// kindFilter narrows lines to the type's kinds (stream metadata, no parsing).
func (t MobileExplorerType) kindFilter() string {
	if len(t.Kinds) == 0 {
		return ""
	}
	if len(t.Kinds) == 1 {
		return ` | kind=` + quote(t.Kinds[0])
	}
	return ` | kind=~` + quote("^(?:"+strings.Join(t.Kinds, "|")+")$")
}

// metric renders the measure for a window, grouped by field.
func (t MobileExplorerType) metric(m mobileQueries, measure, field, win string) string {
	fields := []string{}
	by, inner := "", ""
	if field != "" && field != "kind" {
		fields = append(fields, field)
	}
	if field != "" {
		by = " by (" + field + ")"
		inner = field + ", "
	}
	switch measure {
	case "sessions", "users":
		id := "session_id"
		if measure == "users" {
			id = "user_id"
		}
		lines := m.lines(t.kindFilter(), append(fields, id)...) + ` | ` + id + `!=""`
		return `count` + by + ` (sum by (` + inner + id + `) (count_over_time(` + lines + ` [` + win + `])))`
	case "p75", "p95":
		q := "0.75"
		if measure == "p95" {
			q = "0.95"
		}
		group := by
		if group == "" {
			group = " by (source)" // one answer: every mobile stream carries source="mobile"
		}
		return `quantile_over_time(` + q + `, ` + m.lines(t.kindFilter(), append(fields, t.Duration)...) + ` | unwrap ` + t.Duration + ` | __error__="" [` + win + `])` + group
	}
	return `sum` + by + ` (count_over_time(` + m.lines(t.kindFilter(), fields...) + ` [` + win + `]))`
}

// MobileExplorerOf answers one explorer request.
func (s *Service) MobileExplorerOf(ctx context.Context, w Workspace, r Range, f RumFilter, q MobileExplorerQuery) (*MobileExplorer, error) {
	t, field, err := q.normalize()
	if err != nil {
		return nil, err
	}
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
	key := fmt.Sprintf("mobile-explorer|%s|%s|%q|%q|%s|%s|%s|%s|%q|%q", w.Key(), r.Key, f.App, f.Search, q.Type, q.Viz, q.Group, q.Measure, q.Steps, q.With)
	if value, ok := s.cached(key); ok {
		return value.(*MobileExplorer), nil
	}
	end, span, covered, _ := s.mobileWindow(r)
	search = s.MobileSessionScope(ctx, w, f.App, search, s.mobileScopeFrom(end, span), end)
	step := r.Step
	if step <= 0 || covered != nil {
		step = capStep(span)
	}
	out := &MobileExplorer{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), Type: q.Type, Viz: q.Viz, Group: q.Group, Measure: q.Measure,
		StepSeconds: int64(step / time.Second), CoveredFrom: covered, Types: mobileExplorerTypes,
		Series: []NamedSeries{}, Rows: []MobileExplorerRow{}, Sessions: []MobileExplorerSession{}, Events: []MobileEvent{}, Buckets: []MobileBucket{}, Funnel: []MobileFunnelStep{}}
	m := mobileQueries{sel: mobileSelector(w, f.App), q: search}
	measure := q.Measure
	if t.Key == "sessions" && measure == "count" {
		measure = "sessions" // a session is counted once, not per line
	}
	capped := func(err error) error {
		if err != nil && isSeriesLimit(err) {
			out.Capped = true
			return nil
		}
		return err
	}
	switch q.Viz {
	case "timeseries":
		rows, err := s.lt.LokiMatrix(ctx, t.metric(m, measure, field, logqlDuration(step)), end.Add(-span), end, step)
		if err = capped(err); err != nil {
			return nil, err
		}
		out.Series = mobileTopSeries(rows, field, mobileExplorerGroupsN)
	case "toplist", "table", "geomap":
		win := logqlDuration(span)
		var mu sync.Mutex
		rows := map[string]*MobileExplorerRow{}
		row := func(name string) *MobileExplorerRow {
			r := rows[name]
			if r == nil {
				r = &MobileExplorerRow{Name: name}
				rows[name] = r
			}
			return r
		}
		read := func(measure string, set func(*MobileExplorerRow, float64)) func(context.Context) error {
			return func(ctx context.Context) error {
				got, err := s.lt.LokiVector(ctx, t.metric(m, measure, field, win), end)
				if err != nil {
					return capped(err)
				}
				mu.Lock()
				defer mu.Unlock()
				for _, sample := range got {
					name := "All"
					if field != "" {
						name = orDefault(sample.Labels[field], "unknown")
					}
					set(row(name), sample.Value)
				}
				return nil
			}
		}
		jobs := []func(context.Context) error{read(measure, func(r *MobileExplorerRow, v float64) { r.Value = &v })}
		if q.Viz == "table" {
			jobs = append(jobs,
				read("count", func(r *MobileExplorerRow, v float64) { r.Count = int(v) }),
				read("sessions", func(r *MobileExplorerRow, v float64) { n := int(v); r.Sessions = &n }))
			if t.Duration != "" {
				jobs = append(jobs, read("p75", func(r *MobileExplorerRow, v float64) { r.P75 = &v }))
			}
		}
		if err := mobileJobs(ctx, jobs); err != nil {
			return nil, err
		}
		for _, r := range rows {
			if r.Value != nil {
				out.Rows = append(out.Rows, *r)
			}
		}
		sort.Slice(out.Rows, func(i, j int) bool {
			if *out.Rows[i].Value != *out.Rows[j].Value {
				return *out.Rows[i].Value > *out.Rows[j].Value
			}
			return out.Rows[i].Name < out.Rows[j].Name
		})
		if len(out.Rows) > mobileExplorerRows {
			out.Rows = out.Rows[:mobileExplorerRows]
		}
	default: // list, distribution, funnel: the newest lines
		out.Sampled = true
		kinds := t.kindFilter()
		if q.Viz == "funnel" {
			kinds = ` | kind="screen"`
		}
		streams, err := s.lt.LokiStreams(ctx, m.sel+kinds+search.pipeline(), end.Add(-span), end, mobileExplorerLines)
		if err != nil {
			return nil, err
		}
		lines := mobileLinesOf(streams, f.App)
		out.Lines, out.Truncated = len(lines), len(lines) >= mobileExplorerLines
		switch {
		case q.Viz == "distribution":
			out.Buckets = mobileDistribution(lines, t.Duration)
		case q.Viz == "funnel":
			out.Funnel = mobileFunnel(lines, q.Steps)
		case t.Key == "sessions":
			out.Sessions = mobileSessionRows(lines, q.With)
		default:
			out.Events = mobileEventRows(lines)
		}
	}
	s.remember(key, out)
	return out, nil
}

// mobileTopSeries keeps the groups with the most in total, named by their value.
func mobileTopSeries(rows []Series, field string, n int) []NamedSeries {
	type total struct {
		s   NamedSeries
		sum float64
	}
	all := []total{}
	for _, row := range rows {
		name := "All"
		if field != "" {
			name = orDefault(row.Labels[field], "unknown")
		}
		sum := 0.0
		for _, p := range row.Points {
			if !math.IsNaN(p.V) {
				sum += p.V
			}
		}
		all = append(all, total{NamedSeries{Name: name, Points: row.Points}, sum})
	}
	sort.Slice(all, func(i, j int) bool {
		if all[i].sum != all[j].sum {
			return all[i].sum > all[j].sum
		}
		return all[i].s.Name < all[j].s.Name
	})
	out := []NamedSeries{}
	for i, a := range all {
		if i >= n {
			break
		}
		out = append(out, a.s)
	}
	return out
}

type mobileSampleLine struct {
	LogEntry
	app string
}

// mobileLinesOf flattens streams newest first, one app's when app is set.
func mobileLinesOf(streams []LogStream, app string) []mobileSampleLine {
	out := []mobileSampleLine{}
	for _, st := range streams {
		name := st.Labels["service_name"]
		if app != "" && name != app {
			continue
		}
		for _, line := range st.Lines {
			out = append(out, mobileSampleLine{LogEntry: line, app: name})
		}
	}
	sort.SliceStable(out, func(i, j int) bool { return out[i].Time.After(out[j].Time) })
	if len(out) > mobileExplorerLines {
		out = out[:mobileExplorerLines]
	}
	return out
}

// mobileBucketEdges are a distribution's bars in milliseconds.
var mobileBucketEdges = []float64{0, 100, 250, 500, 1000, 2500, 5000, 10000}

func mobileDistribution(lines []mobileSampleLine, field string) []MobileBucket {
	out := make([]MobileBucket, len(mobileBucketEdges))
	for i, from := range mobileBucketEdges {
		out[i].From = from
		if i+1 < len(mobileBucketEdges) {
			to := mobileBucketEdges[i+1]
			out[i].To = &to
		}
	}
	for _, line := range lines {
		v, err := strconv.ParseFloat(logfmtValue(line.Line, field), 64)
		if err != nil || v < 0 || math.IsNaN(v) || math.IsInf(v, 0) {
			continue
		}
		i := sort.SearchFloat64s(mobileBucketEdges, v)
		if i == len(mobileBucketEdges) || mobileBucketEdges[i] > v {
			i--
		}
		out[i].Count++
	}
	return out
}

// mobileFunnel counts sampled sessions that opened each screen after the
// steps before it. Without steps it follows the three busiest screens in the
// order sessions usually reach them.
func mobileFunnel(lines []mobileSampleLine, steps []string) []MobileFunnelStep {
	visits := map[string][]mobileSampleLine{}
	for _, line := range lines {
		sid := logfmtValue(line.Line, "session_id")
		if sid != "" {
			visits[line.app+"\x00"+sid] = append(visits[line.app+"\x00"+sid], line)
		}
	}
	for _, v := range visits {
		sort.SliceStable(v, func(i, j int) bool { return v[i].Time.Before(v[j].Time) })
	}
	if len(steps) == 0 {
		steps = defaultFunnel(visits)
	}
	out := make([]MobileFunnelStep, len(steps))
	for i, step := range steps {
		out[i].Name = step
	}
	for _, v := range visits {
		at := 0
		for _, line := range v {
			if at < len(steps) && logfmtValue(line.Line, "screen") == steps[at] {
				out[at].Sessions++
				at++
			}
		}
	}
	return out
}

func defaultFunnel(visits map[string][]mobileSampleLine) []string {
	type seen struct {
		sessions int
		position float64
	}
	screens := map[string]*seen{}
	for _, v := range visits {
		first := map[string]int{}
		for i, line := range v {
			name := logfmtValue(line.Line, "screen")
			if _, ok := first[name]; name != "" && !ok {
				first[name] = i
			}
		}
		for name, i := range first {
			x := screens[name]
			if x == nil {
				x = &seen{}
				screens[name] = x
			}
			x.sessions++
			x.position += float64(i)
		}
	}
	names := make([]string, 0, len(screens))
	for name := range screens {
		names = append(names, name)
	}
	sort.Slice(names, func(i, j int) bool {
		if screens[names[i]].sessions != screens[names[j]].sessions {
			return screens[names[i]].sessions > screens[names[j]].sessions
		}
		return names[i] < names[j]
	})
	if len(names) > 3 {
		names = names[:3]
	}
	sort.SliceStable(names, func(i, j int) bool {
		return screens[names[i]].position/float64(screens[names[i]].sessions) < screens[names[j]].position/float64(screens[names[j]].sessions)
	})
	return names
}

func mobileSessionRows(lines []mobileSampleLine, with []string) []MobileExplorerSession {
	sessions := map[string]*MobileExplorerSession{}
	firstScreen, lastScreen := map[string]time.Time{}, map[string]time.Time{}
	for _, line := range lines {
		text := line.Line
		sid := logfmtValue(text, "session_id")
		if sid == "" {
			continue
		}
		id := line.app + "\x00" + sid
		row := sessions[id]
		if row == nil {
			row = &MobileExplorerSession{ID: sid, App: line.app, Start: line.Time, End: line.Time}
			sessions[id] = row
		}
		if line.Time.Before(row.Start) {
			row.Start = line.Time
		}
		if line.Time.After(row.End) {
			row.End = line.Time
		}
		set := func(target *string, key string) {
			if *target == "" {
				*target = logfmtValue(text, key)
			}
		}
		set(&row.Version, "app_version")
		set(&row.Device, "device_model")
		set(&row.Network, "network_type")
		set(&row.Country, "geo_country")
		if row.OS == "" {
			row.OS = strings.TrimSpace(logfmtValue(text, "os_name") + " " + logfmtValue(text, "os_version"))
		}
		if row.User == "" {
			row.User = orDefault(logfmtValue(text, "user_email"), orDefault(logfmtValue(text, "user_name"), logfmtValue(text, "user_id")))
		}
		for k, v := range customFields(text) {
			if row.Attributes == nil {
				row.Attributes = map[string]string{}
			}
			if _, ok := row.Attributes[k]; !ok {
				row.Attributes[k] = v
			}
		}
		if traceIDPattern.MatchString(logfmtValue(text, "trace_id")) {
			row.Traced = true
		}
		kind, _ := mobileLegacy(logfmtValue(text, "kind"), text)
		switch kind {
		case "screen":
			row.Views++
			screen := logfmtValue(text, "screen")
			if t, ok := firstScreen[id]; !ok || line.Time.Before(t) {
				firstScreen[id], row.FirstScreen = line.Time, screen
			}
			if t, ok := lastScreen[id]; !ok || line.Time.After(t) {
				lastScreen[id], row.LastScreen = line.Time, screen
			}
		case "action":
			row.Actions++
			if logfmtValue(text, "frustration") != "" {
				row.Frustrations++
			}
		case "crash", "anr":
			row.Crashes++
			row.Errors++
		case "error":
			row.Errors++
		case "session":
			if logfmtValue(text, "replay") == "true" {
				row.Replay = true
			}
		}
	}
	out := []MobileExplorerSession{}
	for _, row := range sessions {
		row.TimeSpentMs = float64(row.End.Sub(row.Start).Milliseconds())
		keep := true
		for _, w := range with {
			keep = keep && ((w == "replay" && row.Replay) || (w == "trace" && row.Traced) || (w == "crash" && row.Crashes > 0))
		}
		if keep {
			out = append(out, *row)
		}
	}
	sort.Slice(out, func(i, j int) bool {
		if !out[i].Start.Equal(out[j].Start) {
			return out[i].Start.After(out[j].Start)
		}
		return out[i].ID < out[j].ID
	})
	if len(out) > mobileExplorerList {
		out = out[:mobileExplorerList]
	}
	return out
}

func mobileEventRows(lines []mobileSampleLine) []MobileEvent {
	out := []MobileEvent{}
	for _, line := range lines {
		if len(out) >= mobileExplorerList {
			break
		}
		text := line.Line
		kind, text := mobileLegacy(logfmtValue(text, "kind"), text)
		trace := logfmtValue(text, "trace_id")
		if !traceIDPattern.MatchString(trace) {
			trace = ""
		}
		status, _ := strconv.Atoi(logfmtValue(text, "status"))
		event := MobileEvent{Time: line.Time, App: line.app, Kind: kind, Session: logfmtValue(text, "session_id"), Screen: logfmtValue(text, "screen"),
			Message: logfmtValue(text, "message"), Status: status, DurationMs: mobileDuration(text), TraceID: trace}
		switch kind {
		case "request":
			name, _ := operationName(text)
			event.Detail = name
		case "action":
			event.Detail = strings.TrimSpace(logfmtValue(text, "action_type") + " " + logfmtValue(text, "action_target"))
		case "crash", "error", "anr":
			event.Detail = logfmtValue(text, "exception_type")
		case "journey":
			event.Detail = strings.TrimSpace(logfmtValue(text, "journey") + " " + logfmtValue(text, "step"))
		}
		out = append(out, event)
	}
	return out
}
