package artemis

import (
	"fmt"
	"math"
	"sort"
	"strconv"
	"strings"
	"time"
)

// What the Artemis Mobile SDK sends besides the first six kinds
// (docs/mobile-monitoring.md): ANRs and freezes, startup phases, screen
// render times and frames, GraphQL outcomes, taps and frustration, network,
// device vitals, and the app's own attributes and custom events, which are
// read generically: nothing here names one app's business. Everything is
// computed from the same bounded sample of lines as the rest of the page.

// Thresholds behind "what needs attention" and release regressions.
const (
	mobileSlowTTIDMs        = 2000.0
	mobileSlowStartMs       = 5000.0
	mobileFrozenShare       = 0.01
	mobileSlowFrameShare    = 0.25
	mobileOpErrorShare      = 0.05
	mobileOpMinRequests     = 20
	mobileCustomFailShare   = 0.10
	mobileCustomMinRuns     = 5
	mobileMaxAttrKeys       = 20
	mobileMaxAttrValues     = 20
	mobileRageMin           = 3
	mobileANRShare          = 0.005
	mobileRegressionPoints  = 0.02
	mobileRegressionMinSess = 10
)

type MobileStartup struct {
	ColdCount    int      `json:"cold_count"`
	ColdP50      *float64 `json:"cold_p50_ms"`
	ColdP95      *float64 `json:"cold_p95_ms"`
	WarmCount    int      `json:"warm_count"`
	WarmP50      *float64 `json:"warm_p50_ms"`
	WarmP95      *float64 `json:"warm_p95_ms"`
	ProcessMs    *float64 `json:"process_ms"`
	ApplicationM *float64 `json:"application_ms"`
	FirstFrameMs *float64 `json:"first_frame_ms"`
}

// MobileScreenPerf is a screen's render times and smoothness.
type MobileScreenPerf struct {
	Name         string   `json:"name"`
	App          string   `json:"app"`
	Views        int      `json:"views"`
	TTIDP75      *float64 `json:"ttid_p75_ms"`
	TTFDP75      *float64 `json:"ttfd_p75_ms"`
	TimeSpentP50 *float64 `json:"time_spent_p50_ms"`
	SlowFrames   *float64 `json:"slow_frames"`
	FrozenFrames *float64 `json:"frozen_frames"`
	Errors       int      `json:"errors"`
	Crashes      int      `json:"crashes"`
	RageTaps     int      `json:"rage_taps"`
}

// MobileOperation is one GraphQL operation (or REST route) as the app saw it.
type MobileOperation struct {
	Name          string   `json:"name"`
	Type          string   `json:"type"`
	App           string   `json:"app"`
	Requests      int      `json:"requests"`
	Failed        int      `json:"failed"`
	GraphQLErrors int      `json:"graphql_errors"`
	ErrorRate     float64  `json:"error_rate"`
	P75Ms         *float64 `json:"p75_ms"`
	P95Ms         *float64 `json:"p95_ms"`
	TopError      string   `json:"top_error,omitempty"`
	SampleTrace   string   `json:"sample_trace,omitempty"`
}

type MobileNetwork struct {
	Type      string   `json:"type"`
	Requests  int      `json:"requests"`
	Failed    int      `json:"failed"`
	ErrorRate float64  `json:"error_rate"`
	P75Ms     *float64 `json:"p75_ms"`
}

// MobileAttributeValue is one value of one of the app's own attributes (what
// the SDK's setAttribute sent), with how the sessions carrying it went.
type MobileAttributeValue struct {
	Value          string   `json:"value"`
	Sessions       int      `json:"sessions"`
	Users          int      `json:"users"`
	Crashes        int      `json:"crashes"`
	CrashFree      *float64 `json:"crash_free"`
	ANRs           int      `json:"anrs"`
	Errors         int      `json:"errors"`
	FailedRequests int      `json:"failed_requests"`
}

// MobileAttribute is an attribute key and its busiest values.
type MobileAttribute struct {
	Key    string                 `json:"key"`
	Values []MobileAttributeValue `json:"values"`
}

// MobileCustomEvent is one of the app's own events (custom.<name>): how
// often it ran and failed, and which attribute values its failures carry.
type MobileCustomEvent struct {
	Name     string   `json:"name"`
	Count    int      `json:"count"`
	Failed   int      `json:"failed"`
	Sessions int      `json:"sessions"`
	P95Ms    *float64 `json:"p95_ms"`
	TopError string   `json:"top_error,omitempty"`
	// "key=value" pairs seen most often on its failures.
	FailingWith []MobileCount `json:"failing_with"`
}

type MobileCount struct {
	Name  string `json:"name"`
	Count int    `json:"count"`
}

type MobileFrustration struct {
	Kind     string `json:"kind"`
	Screen   string `json:"screen"`
	Target   string `json:"target"`
	Count    int    `json:"count"`
	Sessions int    `json:"sessions"`
}

type MobileDevice struct {
	MemoryWarnings  int           `json:"memory_warnings"`
	LowMemory       int           `json:"low_memory_sessions"`
	LowBattery      int           `json:"low_battery_sessions"`
	Hot             int           `json:"hot_sessions"`
	LowStorage      int           `json:"low_storage_sessions"`
	OfflineSessions int           `json:"offline_sessions"`
	OfflineP50Ms    *float64      `json:"offline_p50_ms"`
	Exits           []MobileCount `json:"exits"`
}

type MobileJourneyStep struct {
	Name     string   `json:"name"`
	Sessions int      `json:"sessions"`
	Failed   int      `json:"failed"`
	P75Ms    *float64 `json:"p75_ms"`
}

type MobileJourney struct {
	Key       string              `json:"key"`
	Name      string              `json:"name"`
	Started   int                 `json:"started"`
	Completed int                 `json:"completed"`
	Steps     []MobileJourneyStep `json:"steps"`
}

type MobileRelease struct {
	Version     string   `json:"version"`
	Sessions    int      `json:"sessions"`
	FirstSeen   string   `json:"first_seen"`
	CrashFree   *float64 `json:"crash_free"`
	ANRFree     *float64 `json:"anr_free"`
	ErrorRate   *float64 `json:"failed_request_rate"`
	TTIDP75     *float64 `json:"ttid_p75_ms"`
	ColdStart   *float64 `json:"cold_start_p50_ms"`
	Regressions []string `json:"regressions"`
}

// MobileInsight is one thing that needs attention, worst first.
type MobileInsight struct {
	Severity string `json:"severity"`
	Kind     string `json:"kind"`
	Title    string `json:"title"`
	Detail   string `json:"detail"`
	// Where it points: a tab of the page and a name on it.
	Tab    string `json:"tab"`
	Target string `json:"target,omitempty"`
}

// mobileExtra collects the richer kinds while MobileOf walks its lines.
type mobileExtra struct {
	cold, warm                []float64
	phaseProcess, phaseApp    []float64
	phaseFirst                []float64
	screens                   map[string]*screenPerf
	ops                       map[string]*opSummary
	networks                  map[string]*netSummary
	attrs                     map[string]map[string]*attrSummary
	customs                   map[string]*customSummary
	frustration               map[string]*frustrationSummary
	exits                     map[string]int
	offline                   []float64
	memoryWarnings            int
	lowMemory, lowBattery     map[string]bool
	hot, lowStorage           map[string]bool
	offlineSessions           map[string]bool
	sessionAttrs              map[string]map[string]string
	sessionUser               map[string]string
	sessionUserName           map[string]string
	sessionUserEmail          map[string]string
	sessionANR                map[string]int
	sessionReplay             map[string]bool
	sessionScreens            map[string]int
	sessionActions            map[string]int
	sessionFrustration        map[string]int
	sessionOps                map[string]map[string]opHit
	versionTTID, versionStart map[string][]float64
	versionFirst              map[string]time.Time
	versionRequests           map[string][2]int
	anrs, freezes             int
	graphQLErrors             int
}

type opHit struct {
	ok      bool
	failed  bool
	ms      *float64
	firstAt time.Time
}

type screenPerf struct {
	MobileScreenPerf
	ttid, ttfd, spent    []float64
	frames, slow, frozen float64
}

type opSummary struct {
	MobileOperation
	durations []float64
	errors    map[string]int
}

type netSummary struct {
	MobileNetwork
	durations []float64
}

type attrSummary struct {
	MobileAttributeValue
	sessions, users, crashed map[string]bool
}

type customSummary struct {
	MobileCustomEvent
	durations []float64
	errors    map[string]int
	sessions  map[string]bool
	with      map[string]int
}

type frustrationSummary struct {
	MobileFrustration
	sessions map[string]bool
}

func newMobileExtra() *mobileExtra {
	return &mobileExtra{screens: map[string]*screenPerf{}, ops: map[string]*opSummary{}, networks: map[string]*netSummary{},
		attrs: map[string]map[string]*attrSummary{}, customs: map[string]*customSummary{},
		frustration: map[string]*frustrationSummary{}, exits: map[string]int{},
		lowMemory: map[string]bool{}, lowBattery: map[string]bool{}, hot: map[string]bool{}, lowStorage: map[string]bool{},
		offlineSessions: map[string]bool{}, sessionAttrs: map[string]map[string]string{}, sessionUser: map[string]string{},
		sessionUserName: map[string]string{}, sessionUserEmail: map[string]string{},
		sessionANR: map[string]int{}, sessionReplay: map[string]bool{}, sessionScreens: map[string]int{},
		sessionActions: map[string]int{}, sessionFrustration: map[string]int{}, sessionOps: map[string]map[string]opHit{},
		versionTTID: map[string][]float64{}, versionStart: map[string][]float64{}, versionFirst: map[string]time.Time{},
		versionRequests: map[string][2]int{}}
}

func logfmtFloat(line, key string) *float64 {
	value, err := strconv.ParseFloat(logfmtValue(line, key), 64)
	if err != nil || math.IsInf(value, 0) || math.IsNaN(value) {
		return nil
	}
	return &value
}

func appendFloat(values []float64, v *float64) []float64 {
	if v != nil && *v >= 0 {
		return append(values, *v)
	}
	return values
}

// operationName is the GraphQL operation, else the method and route.
func operationName(line string) (name, kind string) {
	if op := logfmtValue(line, "graphql_operation"); op != "" {
		kind = logfmtValue(line, "graphql_type")
		if kind == "" {
			kind = "graphql"
		}
		return op, kind
	}
	return strings.TrimSpace(logfmtValue(line, "http_method") + " " + logfmtValue(line, "http_route")), "http"
}

// add takes one line; sid is app + NUL + session id ("" without a session).
func (x *mobileExtra) add(app, kind, sid, text, screen string, at time.Time, duration *float64, failed bool) {
	version := logfmtValue(text, "app_version")
	if version != "" && sid != "" {
		if first, ok := x.versionFirst[version]; !ok || at.Before(first) {
			x.versionFirst[version] = at
		}
	}
	if sid != "" {
		// Lines come newest first, so the first value seen is the newest.
		for key, dst := range map[string]map[string]string{"user_id": x.sessionUser, "user_name": x.sessionUserName, "user_email": x.sessionUserEmail} {
			if v := logfmtValue(text, key); v != "" && dst[sid] == "" {
				dst[sid] = v
			}
		}
		if logfmtValue(text, "replay") == "true" {
			x.sessionReplay[sid] = true
		}
	}
	attrs := x.attributesOf(kind, sid, text)
	x.countAttrs(attrs, sid, logfmtValue(text, "user_id"), kind, failed)
	switch kind {
	case "app_start":
		switch logfmtValue(text, "start_type") {
		case "cold":
			x.cold = appendFloat(x.cold, duration)
			if version != "" && duration != nil {
				x.versionStart[version] = append(x.versionStart[version], *duration)
			}
		case "warm":
			x.warm = appendFloat(x.warm, duration)
		}
		x.phaseProcess = appendFloat(x.phaseProcess, logfmtFloat(text, "phase_process_ms"))
		x.phaseApp = appendFloat(x.phaseApp, logfmtFloat(text, "phase_application_ms"))
		x.phaseFirst = appendFloat(x.phaseFirst, logfmtFloat(text, "phase_first_frame_ms"))
	case "screen":
		if sid != "" {
			x.sessionScreens[sid]++
		}
		p := x.screen(app, screen)
		p.Views++
		ttid := logfmtFloat(text, "ttid_ms")
		p.ttid = appendFloat(p.ttid, ttid)
		if version != "" && ttid != nil {
			x.versionTTID[version] = append(x.versionTTID[version], *ttid)
		}
		p.ttfd = appendFloat(p.ttfd, logfmtFloat(text, "ttfd_ms"))
		p.spent = appendFloat(p.spent, logfmtFloat(text, "time_spent_ms"))
		if total := logfmtFloat(text, "frames_total"); total != nil && *total > 0 {
			p.frames += *total
			if slow := logfmtFloat(text, "frames_slow"); slow != nil {
				p.slow += *slow
			}
			if frozen := logfmtFloat(text, "frames_frozen"); frozen != nil {
				p.frozen += *frozen
			}
		}
	case "anr", "freeze":
		if kind == "anr" {
			x.anrs++
			if sid != "" {
				x.sessionANR[sid]++
			}
		} else {
			x.freezes++
		}
		if screen != "" {
			x.screen(app, screen).Errors++
		}
	case "crash", "error":
		if screen != "" {
			p := x.screen(app, screen)
			if kind == "crash" {
				p.Crashes++
			} else {
				p.Errors++
			}
		}
	case "exit":
		x.exits[orDefault(logfmtValue(text, "exit_reason"), "unknown")]++
	case "memory_warning":
		x.memoryWarnings++
	case "vitals":
		if sid == "" {
			break
		}
		if v := logfmtFloat(text, "battery_level"); v != nil && *v <= 15 && logfmtValue(text, "battery_charging") != "true" {
			x.lowBattery[sid] = true
		}
		switch logfmtValue(text, "thermal") {
		case "severe", "critical", "emergency", "shutdown":
			x.hot[sid] = true
		}
		if v := logfmtFloat(text, "storage_free_mb"); v != nil && *v < 500 {
			x.lowStorage[sid] = true
		}
		if logfmtValue(text, "memory_low") == "true" {
			x.lowMemory[sid] = true
		}
	case "network":
		if v := logfmtFloat(text, "offline_ms"); v != nil && *v > 0 {
			x.offline = append(x.offline, *v)
			if sid != "" {
				x.offlineSessions[sid] = true
			}
		}
	case "action":
		if sid != "" {
			x.sessionActions[sid]++
		}
		if frustration := logfmtValue(text, "frustration"); frustration != "" {
			if sid != "" {
				x.sessionFrustration[sid]++
			}
			target := orDefault(logfmtValue(text, "action_target"), logfmtValue(text, "action_target_type"))
			id := app + "\x00" + frustration + "\x00" + screen + "\x00" + target
			f := x.frustration[id]
			if f == nil {
				f = &frustrationSummary{MobileFrustration: MobileFrustration{Kind: frustration, Screen: screen, Target: target}, sessions: map[string]bool{}}
				x.frustration[id] = f
			}
			f.Count++
			if sid != "" {
				f.sessions[sid] = true
			}
			if frustration == "rage_tap" && screen != "" {
				x.screen(app, screen).RageTaps++
			}
		}
	case "request":
		name, opType := operationName(text)
		outcome := logfmtValue(text, "graphql_outcome")
		gqlFailed := outcome == "error"
		bad := failed || gqlFailed || logfmtValue(text, "error_type") != ""
		if gqlFailed || outcome == "partial" {
			x.graphQLErrors++
		}
		id := app + "\x00" + name
		op := x.ops[id]
		if op == nil {
			op = &opSummary{MobileOperation: MobileOperation{Name: name, Type: opType, App: app}, errors: map[string]int{}}
			x.ops[id] = op
		}
		op.Requests++
		if bad {
			op.Failed++
			reason := orDefault(logfmtValue(text, "graphql_error_code"), orDefault(logfmtValue(text, "error_type"), logfmtValue(text, "status")))
			if reason != "" {
				op.errors[reason]++
			}
			if op.SampleTrace == "" {
				if trace := logfmtValue(text, "trace_id"); traceIDPattern.MatchString(trace) {
					op.SampleTrace = trace
				}
			}
		}
		if gqlFailed || outcome == "partial" {
			op.GraphQLErrors++
		}
		op.durations = appendFloat(op.durations, duration)
		net := orDefault(logfmtValue(text, "network_type"), "unknown")
		n := x.networks[net]
		if n == nil {
			n = &netSummary{MobileNetwork: MobileNetwork{Type: net}}
			x.networks[net] = n
		}
		n.Requests++
		if bad {
			n.Failed++
		}
		n.durations = appendFloat(n.durations, duration)
		if version != "" {
			counts := x.versionRequests[version]
			counts[0]++
			if bad {
				counts[1]++
			}
			x.versionRequests[version] = counts
		}
		if sid != "" && opType != "http" {
			hits := x.sessionOps[sid]
			if hits == nil {
				hits = map[string]opHit{}
				x.sessionOps[sid] = hits
			}
			hit := hits[name]
			if hit.firstAt.IsZero() || at.Before(hit.firstAt) {
				hit.firstAt = at
			}
			if bad {
				hit.failed = true
			} else {
				hit.ok = true
				hit.ms = duration
			}
			hits[name] = hit
		}
	case "custom":
		x.custom(sid, text, attrs, duration)
	}
}

// customFields are a line's custom_<key> fields, the app's own, and its
// flag_<key> fields as flag.<key>.
func customFields(line string) map[string]string {
	out := map[string]string{}
	for _, part := range strings.Split(" "+line, " custom_")[1:] {
		key, _, ok := strings.Cut(part, "=")
		if ok && key != "" && len(key) <= 48 && !strings.ContainsAny(key, " \"=") {
			if v := logfmtValue(line, "custom_"+key); v != "" {
				if name, isFlag := strings.CutPrefix(key, "flag_"); isFlag && name != "" {
					// setAttribute("flag_x") on an SDK before 0.3.0: a flag.
					if _, set := out["flag."+name]; !set {
						out["flag."+name] = v
					}
					continue
				}
				out[key] = v
			}
		}
	}
	// Feature flags (SDK 0.3.0 setFeatureFlag, intake flag_<name>) are the
	// run's own values too, keyed flag.<name> so they never meet an attribute.
	for _, part := range strings.Split(" "+line, " flag_")[1:] {
		key, _, ok := strings.Cut(part, "=")
		if ok && key != "" && len(key) <= 48 && !strings.ContainsAny(key, " \"=") {
			if v := logfmtValue(line, "flag_"+key); v != "" {
				out["flag."+key] = v
			}
		}
	}
	return out
}

// attributesOf is the session's own attributes as of this line. The SDK puts
// them on every event, so a line of any kind but a custom event (whose
// custom fields are its own) refreshes them; a custom event uses the
// session's.
func (x *mobileExtra) attributesOf(kind, sid, text string) map[string]string {
	if kind == "custom" {
		return x.sessionAttrs[sid]
	}
	attrs := customFields(text)
	if sid != "" && len(attrs) > 0 {
		known := x.sessionAttrs[sid]
		if known == nil {
			known = map[string]string{}
			x.sessionAttrs[sid] = known
		}
		for k, v := range attrs {
			if _, ok := known[k]; !ok {
				known[k] = v
			}
		}
	}
	return attrs
}

func (x *mobileExtra) countAttrs(attrs map[string]string, sid, user, kind string, failed bool) {
	for key, value := range attrs {
		values := x.attrs[key]
		if values == nil {
			if len(x.attrs) >= mobileMaxAttrKeys*2 {
				continue
			}
			values = map[string]*attrSummary{}
			x.attrs[key] = values
		}
		a := values[value]
		if a == nil {
			a = &attrSummary{MobileAttributeValue: MobileAttributeValue{Value: value}, sessions: map[string]bool{}, users: map[string]bool{}, crashed: map[string]bool{}}
			values[value] = a
		}
		if sid != "" {
			a.sessions[sid] = true
		}
		if user != "" {
			a.users[user] = true
		}
		switch kind {
		case "crash":
			a.Crashes++
			if sid != "" {
				a.crashed[sid] = true
			}
		case "error":
			a.Errors++
		case "anr":
			a.ANRs++
		}
		if failed {
			a.FailedRequests++
		}
	}
}

// customFailed says whether a custom event reports a failure: an outcome of
// failure/error/failed, or an error type.
func customFailed(text string) bool {
	switch strings.ToLower(logfmtValue(text, "outcome")) {
	case "failure", "failed", "error":
		return true
	case "cancelled", "canceled", "success", "ok":
		return false
	}
	return logfmtValue(text, "error_type") != ""
}

func (x *mobileExtra) custom(sid, text string, session map[string]string, duration *float64) {
	name := logfmtValue(text, "event")
	if name == "" {
		return
	}
	c := x.customs[name]
	if c == nil {
		c = &customSummary{MobileCustomEvent: MobileCustomEvent{Name: name}, errors: map[string]int{}, sessions: map[string]bool{}, with: map[string]int{}}
		x.customs[name] = c
	}
	if o := strings.ToLower(logfmtValue(text, "outcome")); o == "cancelled" || o == "canceled" {
		return
	}
	c.Count++
	if sid != "" {
		c.sessions[sid] = true
	}
	c.durations = appendFloat(c.durations, duration)
	if !customFailed(text) {
		return
	}
	c.Failed++
	if reason := shortClass(logfmtValue(text, "error_type")); reason != "" {
		c.errors[reason]++
	}
	for k, v := range customFields(text) {
		c.with[k+"="+v]++
	}
	for k, v := range session {
		c.with[k+"="+v]++
	}
}

func (x *mobileExtra) screen(app, name string) *screenPerf {
	id := app + "\x00" + name
	p := x.screens[id]
	if p == nil {
		p = &screenPerf{MobileScreenPerf: MobileScreenPerf{Name: name, App: app}}
		x.screens[id] = p
	}
	return p
}

func orDefault(value, fallback string) string {
	if value == "" {
		return fallback
	}
	return value
}

// shortClass is a class name without its package: what a table can show.
func shortClass(name string) string {
	if i := strings.LastIndexByte(name, '.'); i >= 0 && i < len(name)-1 {
		return name[i+1:]
	}
	return name
}

func mean(values []float64) *float64 {
	if len(values) == 0 {
		return nil
	}
	sum := 0.0
	for _, v := range values {
		sum += v
	}
	value := sum / float64(len(values))
	return &value
}

func topReason(counts map[string]int) string {
	best, bestN := "", 0
	for name, n := range counts {
		if n > bestN || (n == bestN && name < best) {
			best, bestN = name, n
		}
	}
	return best
}

func share(part, whole float64) *float64 {
	if whole <= 0 {
		return nil
	}
	value := part / whole
	return &value
}

// finish fills the page's new sections from what add collected.
func (x *mobileExtra) finish(out *Mobile, sessions map[string]*MobileSession, app string, defsOf func(app string) []MobileJourneyDef) {
	out.ANRs, out.Freezes, out.GraphQLErrors = x.anrs, x.freezes, x.graphQLErrors
	anrSessions := 0
	for id := range sessions {
		if x.sessionANR[id] > 0 {
			anrSessions++
		}
	}
	out.ANRFree = crashFreeOf(len(sessions), anrSessions)
	out.Startup = MobileStartup{ColdCount: len(x.cold), WarmCount: len(x.warm),
		ColdP50: mobilePercentile(append([]float64{}, x.cold...), .5), ColdP95: mobilePercentile(append([]float64{}, x.cold...), .95),
		WarmP50: mobilePercentile(append([]float64{}, x.warm...), .5), WarmP95: mobilePercentile(append([]float64{}, x.warm...), .95),
		ProcessMs: mean(x.phaseProcess), ApplicationM: mean(x.phaseApp), FirstFrameMs: mean(x.phaseFirst)}

	out.ScreenPerf = []MobileScreenPerf{}
	for _, p := range x.screens {
		p.TTIDP75 = mobilePercentile(p.ttid, .75)
		p.TTFDP75 = mobilePercentile(p.ttfd, .75)
		p.TimeSpentP50 = mobilePercentile(p.spent, .5)
		p.SlowFrames = share(p.slow, p.frames)
		p.FrozenFrames = share(p.frozen, p.frames)
		out.ScreenPerf = append(out.ScreenPerf, p.MobileScreenPerf)
	}
	sort.Slice(out.ScreenPerf, func(i, j int) bool {
		a, b := out.ScreenPerf[i], out.ScreenPerf[j]
		if (a.TTIDP75 == nil) != (b.TTIDP75 == nil) {
			return a.TTIDP75 != nil
		}
		if a.TTIDP75 != nil && *a.TTIDP75 != *b.TTIDP75 {
			return *a.TTIDP75 > *b.TTIDP75
		}
		if a.Views != b.Views {
			return a.Views > b.Views
		}
		return a.App+a.Name < b.App+b.Name
	})
	out.ScreenPerf = capRows(out.ScreenPerf)

	out.Operations = []MobileOperation{}
	for _, op := range x.ops {
		op.P75Ms = mobilePercentile(op.durations, .75)
		op.P95Ms = mobilePercentile(op.durations, .95)
		op.ErrorRate = float64(op.Failed) / float64(op.Requests)
		op.TopError = topReason(op.errors)
		out.Operations = append(out.Operations, op.MobileOperation)
	}
	sort.Slice(out.Operations, func(i, j int) bool {
		a, b := out.Operations[i], out.Operations[j]
		if a.Failed != b.Failed {
			return a.Failed > b.Failed
		}
		if a.Requests != b.Requests {
			return a.Requests > b.Requests
		}
		return a.App+a.Name < b.App+b.Name
	})
	out.Operations = capRows(out.Operations)

	out.Networks = []MobileNetwork{}
	for _, n := range x.networks {
		n.P75Ms = mobilePercentile(n.durations, .75)
		n.ErrorRate = float64(n.Failed) / float64(n.Requests)
		out.Networks = append(out.Networks, n.MobileNetwork)
	}
	sort.Slice(out.Networks, func(i, j int) bool {
		if out.Networks[i].Requests != out.Networks[j].Requests {
			return out.Networks[i].Requests > out.Networks[j].Requests
		}
		return out.Networks[i].Type < out.Networks[j].Type
	})

	out.Attributes = []MobileAttribute{}
	for key, values := range x.attrs {
		attr := MobileAttribute{Key: key, Values: []MobileAttributeValue{}}
		for _, a := range values {
			a.Sessions, a.Users = len(a.sessions), len(a.users)
			a.CrashFree = crashFreeOf(a.Sessions, len(a.crashed))
			attr.Values = append(attr.Values, a.MobileAttributeValue)
		}
		sort.Slice(attr.Values, func(i, j int) bool {
			a, b := attr.Values[i], attr.Values[j]
			if a.Sessions != b.Sessions {
				return a.Sessions > b.Sessions
			}
			return a.Value < b.Value
		})
		if len(attr.Values) > mobileMaxAttrValues {
			attr.Values = attr.Values[:mobileMaxAttrValues]
		}
		out.Attributes = append(out.Attributes, attr)
	}
	sort.Slice(out.Attributes, func(i, j int) bool { return out.Attributes[i].Key < out.Attributes[j].Key })
	if len(out.Attributes) > mobileMaxAttrKeys {
		out.Attributes = out.Attributes[:mobileMaxAttrKeys]
	}

	out.CustomEvents = []MobileCustomEvent{}
	for _, c := range x.customs {
		if c.Count == 0 {
			continue
		}
		c.Sessions = len(c.sessions)
		c.P95Ms = mobilePercentile(c.durations, .95)
		c.TopError = topReason(c.errors)
		c.FailingWith = countRows(c.with)
		if len(c.FailingWith) > 5 {
			c.FailingWith = c.FailingWith[:5]
		}
		out.CustomEvents = append(out.CustomEvents, c.MobileCustomEvent)
	}
	sort.Slice(out.CustomEvents, func(i, j int) bool {
		a, b := out.CustomEvents[i], out.CustomEvents[j]
		if a.Count != b.Count {
			return a.Count > b.Count
		}
		return a.Name < b.Name
	})
	out.CustomEvents = capRows(out.CustomEvents)

	out.Frustrations = []MobileFrustration{}
	for _, f := range x.frustration {
		f.Sessions = len(f.sessions)
		out.Frustrations = append(out.Frustrations, f.MobileFrustration)
	}
	sort.Slice(out.Frustrations, func(i, j int) bool {
		a, b := out.Frustrations[i], out.Frustrations[j]
		if a.Count != b.Count {
			return a.Count > b.Count
		}
		return a.Kind+a.Screen+a.Target < b.Kind+b.Screen+b.Target
	})
	out.Frustrations = capRows(out.Frustrations)

	out.Device = MobileDevice{MemoryWarnings: x.memoryWarnings, LowMemory: len(x.lowMemory), LowBattery: len(x.lowBattery),
		Hot: len(x.hot), LowStorage: len(x.lowStorage), OfflineSessions: len(x.offlineSessions),
		OfflineP50Ms: mobilePercentile(x.offline, .5), Exits: countRows(x.exits)}

	for i := range out.SessionList {
		s := &out.SessionList[i]
		id := s.App + "\x00" + s.ID
		s.User, s.UserName, s.UserEmail, s.ANRs = x.sessionUser[id], x.sessionUserName[id], x.sessionUserEmail[id], x.sessionANR[id]
		if attrs := x.sessionAttrs[id]; len(attrs) > 0 {
			s.Attributes = attrs
		}
		s.Replay, s.Screens, s.Actions, s.Frustrations = x.sessionReplay[id], x.sessionScreens[id], x.sessionActions[id], x.sessionFrustration[id]
		s.DurationMs = float64(s.LastSeen.Sub(s.FirstSeen).Milliseconds())
	}

	out.Journeys = x.journeys(app, out.Apps, defsOf)
	out.Releases = x.releases(sessions)
	out.Insights = mobileInsights(out)
}

func capRows[T any](rows []T) []T {
	if len(rows) > maxMobileRows {
		return rows[:maxMobileRows]
	}
	return rows
}

func countRows(counts map[string]int) []MobileCount {
	out := []MobileCount{}
	for name, n := range counts {
		out = append(out, MobileCount{Name: name, Count: n})
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Count != out[j].Count {
			return out[i].Count > out[j].Count
		}
		return out[i].Name < out[j].Name
	})
	return out
}

// journeys are business flows derived from the GraphQL operations a session
// ran, in order: a session counts at a step when it ran one of the step's
// operations successfully after reaching the step before.
func (x *mobileExtra) journeys(filterApp string, apps []string, defsOf func(app string) []MobileJourneyDef) []MobileJourney {
	out := []MobileJourney{}
	for _, app := range apps {
		if filterApp != "" && app != filterApp {
			continue
		}
		for _, def := range defsOf(app) {
			j := MobileJourney{Key: def.Key, Name: def.Name, Steps: make([]MobileJourneyStep, len(def.Steps))}
			durations := make([][]float64, len(def.Steps))
			for i, step := range def.Steps {
				j.Steps[i].Name = step.Name
			}
			for sid, hits := range x.sessionOps {
				if !strings.HasPrefix(sid, app+"\x00") {
					continue
				}
				var last time.Time
				for i, step := range def.Steps {
					reached, failedHere := false, false
					var at time.Time
					var ms *float64
					for _, op := range step.Operations {
						hit, ok := hits[op]
						if !ok || (i > 0 && hit.firstAt.Before(last)) {
							continue
						}
						failedHere = failedHere || hit.failed
						if hit.ok && (!reached || hit.firstAt.Before(at)) {
							reached, at, ms = true, hit.firstAt, hit.ms
						}
					}
					if failedHere {
						j.Steps[i].Failed++
					}
					if !reached {
						break
					}
					j.Steps[i].Sessions++
					durations[i] = appendFloat(durations[i], ms)
					last = at
				}
			}
			for i := range j.Steps {
				j.Steps[i].P75Ms = mobilePercentile(durations[i], .75)
			}
			if len(j.Steps) > 0 {
				j.Started, j.Completed = j.Steps[0].Sessions, j.Steps[len(j.Steps)-1].Sessions
			}
			out = append(out, j)
		}
	}
	return out
}

// releases compares each version with the one released before it.
func (x *mobileExtra) releases(sessions map[string]*MobileSession) []MobileRelease {
	type tally struct{ sessions, crashed, anr int }
	byVersion := map[string]*tally{}
	for id, s := range sessions {
		if s.Version == "" {
			continue
		}
		t := byVersion[s.Version]
		if t == nil {
			t = &tally{}
			byVersion[s.Version] = t
		}
		t.sessions++
		if s.Crashes > 0 {
			t.crashed++
		}
		if x.sessionANR[id] > 0 {
			t.anr++
		}
	}
	out := []MobileRelease{}
	for version, t := range byVersion {
		r := MobileRelease{Version: version, Sessions: t.sessions, CrashFree: crashFreeOf(t.sessions, t.crashed), ANRFree: crashFreeOf(t.sessions, t.anr),
			TTIDP75: mobilePercentile(x.versionTTID[version], .75), ColdStart: mobilePercentile(x.versionStart[version], .5), Regressions: []string{}}
		if first, ok := x.versionFirst[version]; ok {
			r.FirstSeen = first.UTC().Format(time.RFC3339)
		}
		if counts := x.versionRequests[version]; counts[0] > 0 {
			r.ErrorRate = share(float64(counts[1]), float64(counts[0]))
		}
		out = append(out, r)
	}
	sort.Slice(out, func(i, j int) bool { return compareVersions(out[i].Version, out[j].Version) > 0 })
	for i := 0; i+1 < len(out); i++ {
		cur, prev := &out[i], out[i+1]
		if cur.Sessions < mobileRegressionMinSess || prev.Sessions < mobileRegressionMinSess {
			continue
		}
		worse := func(a, b *float64) bool { return a != nil && b != nil && *b-*a >= mobileRegressionPoints }
		if worse(cur.CrashFree, prev.CrashFree) {
			cur.Regressions = append(cur.Regressions, fmt.Sprintf("crash-free %.1f%% vs %.1f%% in %s", *cur.CrashFree*100, *prev.CrashFree*100, prev.Version))
		}
		if worse(cur.ANRFree, prev.ANRFree) {
			cur.Regressions = append(cur.Regressions, fmt.Sprintf("ANR-free %.1f%% vs %.1f%% in %s", *cur.ANRFree*100, *prev.ANRFree*100, prev.Version))
		}
		if cur.ErrorRate != nil && prev.ErrorRate != nil && *cur.ErrorRate-*prev.ErrorRate >= mobileRegressionPoints && *cur.ErrorRate >= 2**prev.ErrorRate {
			cur.Regressions = append(cur.Regressions, fmt.Sprintf("failed requests %.1f%% vs %.1f%% in %s", *cur.ErrorRate*100, *prev.ErrorRate*100, prev.Version))
		}
		slower := func(a, b *float64) bool { return a != nil && b != nil && *a >= 1.5**b && *a-*b >= 300 }
		if slower(cur.TTIDP75, prev.TTIDP75) {
			cur.Regressions = append(cur.Regressions, fmt.Sprintf("screens render in %.0f ms (p75) vs %.0f ms in %s", *cur.TTIDP75, *prev.TTIDP75, prev.Version))
		}
		if slower(cur.ColdStart, prev.ColdStart) {
			cur.Regressions = append(cur.Regressions, fmt.Sprintf("cold start %.0f ms (median) vs %.0f ms in %s", *cur.ColdStart, *prev.ColdStart, prev.Version))
		}
	}
	return out
}

// compareVersions orders dotted versions numerically where it can.
func compareVersions(a, b string) int {
	pa, pb := strings.FieldsFunc(a, func(r rune) bool { return r == '.' || r == '-' }), strings.FieldsFunc(b, func(r rune) bool { return r == '.' || r == '-' })
	for i := 0; i < len(pa) && i < len(pb); i++ {
		na, ea := strconv.Atoi(pa[i])
		nb, eb := strconv.Atoi(pb[i])
		switch {
		case ea == nil && eb == nil && na != nb:
			if na < nb {
				return -1
			}
			return 1
		case (ea != nil || eb != nil) && pa[i] != pb[i]:
			return strings.Compare(pa[i], pb[i])
		}
	}
	return len(pa) - len(pb)
}

// mobileInsights is the page's "what needs attention": deterministic rules
// over the page's own numbers, worst first.
func mobileInsights(m *Mobile) []MobileInsight {
	out := []MobileInsight{}
	add := func(severity, kind, title, detail, tab, target string) {
		out = append(out, MobileInsight{Severity: severity, Kind: kind, Title: title, Detail: detail, Tab: tab, Target: target})
	}
	if m.CrashFree != nil && *m.CrashFree < .99 {
		severity := "warning"
		if *m.CrashFree < .95 {
			severity = "critical"
		}
		detail := fmt.Sprintf("%d of %d sessions crashed.", m.Sessions-int(math.Round(*m.CrashFree*float64(m.Sessions))), m.Sessions)
		if len(m.CrashGroups) > 0 {
			detail += fmt.Sprintf(" Most often: %s (%d times).", orDefault(m.CrashGroups[0].Type, "unknown"), m.CrashGroups[0].Count)
		}
		add(severity, "crash_free", fmt.Sprintf("Crash-free sessions at %.1f%%", *m.CrashFree*100), detail, "crashes", "")
	}
	if m.ANRFree != nil && 1-*m.ANRFree >= mobileANRShare {
		add("warning", "anr", fmt.Sprintf("%d ANRs: the app stopped responding", m.ANRs),
			fmt.Sprintf("%.1f%% of sessions had the main thread blocked for 5 seconds or more. The stack shows what it was doing.", (1-*m.ANRFree)*100), "crashes", "")
	}
	for _, r := range m.Releases {
		if len(r.Regressions) > 0 {
			add("critical", "release_regression", "Version "+r.Version+" is worse than the one before", strings.Join(r.Regressions, "; ")+".", "releases", r.Version)
		}
	}
	if m.Startup.ColdP50 != nil && *m.Startup.ColdP50 >= mobileSlowStartMs {
		add("warning", "slow_start", fmt.Sprintf("Cold start takes %.1f s (median)", *m.Startup.ColdP50/1000),
			"Users wait this long between tapping the icon and the first screen. The startup breakdown shows which phase takes the time.", "performance", "")
	}
	for _, s := range m.ScreenPerf {
		switch {
		case s.TTIDP75 != nil && *s.TTIDP75 >= mobileSlowTTIDMs && s.Views >= 5:
			add("warning", "slow_screen", fmt.Sprintf("%s takes %.1f s to show (p75)", s.Name, *s.TTIDP75/1000), "Time from opening the screen to its first frame.", "performance", s.Name)
		case s.FrozenFrames != nil && *s.FrozenFrames >= mobileFrozenShare:
			add("warning", "frozen_frames", fmt.Sprintf("%s freezes", s.Name), fmt.Sprintf("%.1f%% of its frames took over 700 ms.", *s.FrozenFrames*100), "performance", s.Name)
		case s.SlowFrames != nil && *s.SlowFrames >= mobileSlowFrameShare:
			add("info", "jank", s.Name+" scrolls and animates unevenly", fmt.Sprintf("%.0f%% of its frames were slow.", *s.SlowFrames*100), "performance", s.Name)
		}
	}
	for _, op := range m.Operations {
		if op.Requests >= mobileOpMinRequests && op.ErrorRate >= mobileOpErrorShare {
			detail := fmt.Sprintf("%d of %d calls failed", op.Failed, op.Requests)
			if op.GraphQLErrors > 0 {
				detail += fmt.Sprintf(", %d of them with GraphQL errors behind HTTP 200", op.GraphQLErrors)
			}
			if op.TopError != "" {
				detail += ". Most common: " + op.TopError
			}
			add("warning", "operation_errors", fmt.Sprintf("%s fails %.0f%% of the time", op.Name, op.ErrorRate*100), detail+".", "network", op.Name)
		}
	}
	for _, j := range m.Journeys {
		for i := 1; i < len(j.Steps); i++ {
			if j.Steps[i].Failed >= 3 && j.Steps[i].Failed*5 >= j.Steps[i-1].Sessions {
				add("warning", "journey_step", fmt.Sprintf("%s: %s fails", j.Name, j.Steps[i].Name),
					fmt.Sprintf("%d sessions hit an error at this step after reaching %s.", j.Steps[i].Failed, j.Steps[i-1].Name), "journeys", j.Key)
				break
			}
		}
	}
	for _, f := range m.Frustrations {
		if f.Kind == "rage_tap" && f.Count >= mobileRageMin {
			add("info", "rage_tap", fmt.Sprintf("Users tap %s repeatedly on %s", orDefault(f.Target, "an element"), orDefault(f.Screen, "a screen")),
				fmt.Sprintf("%d rage taps in %d sessions: it looks tappable but does not respond fast enough.", f.Count, f.Sessions), "sessions", f.Screen)
			break
		}
	}
	for _, c := range m.CustomEvents {
		if c.Count >= mobileCustomMinRuns && float64(c.Failed) >= mobileCustomFailShare*float64(c.Count) {
			detail := fmt.Sprintf("%d of %d runs failed in %d sessions", c.Failed, c.Count, c.Sessions)
			if c.TopError != "" {
				detail += ", mostly " + c.TopError
			}
			if len(c.FailingWith) > 0 && c.FailingWith[0].Count*2 >= c.Failed {
				detail += fmt.Sprintf("; %d of the failures carry %s", c.FailingWith[0].Count, c.FailingWith[0].Name)
			}
			add("warning", "custom_event", fmt.Sprintf("%s fails %.0f%% of the time", c.Name, 100*float64(c.Failed)/float64(c.Count)), detail+".", "devices", c.Name)
		}
	}
	for _, n := range m.Networks {
		if n.Requests >= mobileOpMinRequests && n.ErrorRate >= .1 && n.Type != "unknown" {
			add("info", "network", fmt.Sprintf("%.0f%% of calls fail on %s", n.ErrorRate*100, n.Type), "Compare with other connection types in Network.", "network", n.Type)
		}
	}
	if m.Device.Hot > 0 || m.Device.LowMemory > 0 {
		add("info", "device", "Devices running hot or out of memory",
			fmt.Sprintf("%d sessions on overheating devices, %d with the system low on memory.", m.Device.Hot, m.Device.LowMemory), "devices", "")
	}
	rank := map[string]int{"critical": 0, "warning": 1, "info": 2}
	sort.SliceStable(out, func(i, j int) bool { return rank[out[i].Severity] < rank[out[j].Severity] })
	return out
}
