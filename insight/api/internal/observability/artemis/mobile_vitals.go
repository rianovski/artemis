package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Phases M2 and M5: the app's vitals, counted over the whole range like
// mobile-counts, each against good / poor bands, and investigated per screen
// and per version. One table (mobileVitals) defines what each vital reads, so
// the summary's tiles and the investigate page never disagree.
//
// Bands start from Google Play's Android vitals where it has one (cold start
// 5 s, warm start 2 s, user-perceived ANR rate 0.47 %); the rest are starting
// points, said so on the page. Higher is worse for every vital.

// MobileVitalDef is one vital: what it measures and its bands.
type MobileVitalDef struct {
	Key   string   `json:"key"`
	Label string   `json:"label"`
	Unit  string   `json:"unit"` // ms, percent, s_per_hour, mb
	About string   `json:"about"`
	Good  *float64 `json:"good,omitempty"`
	Poor  *float64 `json:"poor,omitempty"`
	// PoorEvent says what one poor event is (M5's poor sessions).
	PoorEvent string `json:"poor_event,omitempty"`
	// Custom says the app's settings replaced a default band.
	Custom bool `json:"custom,omitempty"`

	// A quantile of one field, or a ratio of two summed fields.
	kind, field, filter string
	ratio               *vitalRatio
	sessions            string // a share of sessions with this kind (ANR rate)
	poorFilter          string // LogQL label filter for one poor event
	poorEventf          string // PoorEvent with the poor threshold as %s
}

type vitalRatio struct {
	numKind, numField, denKind, denField string
	scale                                float64
}

var mobileVitals = []MobileVitalDef{
	{Key: "ttid_cold", Label: "Cold start (TTID) p75", Unit: "ms", Good: floatPtr(2000), Poor: floatPtr(5000),
		About: "From the process starting to the first frame of the first screen.", PoorEvent: "a cold start of 5 s or more", poorEventf: "a cold start of %s or more",
		kind: "app_start", field: "duration_ms", filter: `start_type="cold"`, poorFilter: `duration_ms >= 5000`},
	{Key: "ttid_warm", Label: "Warm start (TTID) p75", Unit: "ms", Good: floatPtr(1000), Poor: floatPtr(2000),
		About: "From coming back to the foreground to the first frame.", PoorEvent: "a warm start of 2 s or more", poorEventf: "a warm start of %s or more",
		kind: "app_start", field: "duration_ms", filter: `start_type="warm"`, poorFilter: `duration_ms >= 2000`},
	{Key: "ttfd", Label: "Time to full display p75", Unit: "ms", Good: floatPtr(2000), Poor: floatPtr(5000),
		About: "From opening a screen until it said its content is shown (reportFullyDrawn, or the SDK's own guess).", PoorEvent: "a screen fully shown after 5 s or more", poorEventf: "a screen fully shown after %s or more",
		kind: "screen", field: "ttfd_ms", poorFilter: `ttfd_ms >= 5000`},
	{Key: "screen_render", Label: "Screen render p75", Unit: "ms", Good: floatPtr(1000), Poor: floatPtr(2000),
		About: "From opening a screen to its first frame (time to initial display).", PoorEvent: "a screen whose first frame took 2 s or more", poorEventf: "a screen whose first frame took %s or more",
		kind: "screen", field: "ttid_ms", poorFilter: `ttid_ms >= 2000`},
	{Key: "slow_frames", Label: "Slow frames", Unit: "percent", Good: floatPtr(5), Poor: floatPtr(20),
		About: "Frames that missed the display's refresh, of all frames drawn.", PoorEvent: "a screen view with 30 or more slow frames",
		ratio: &vitalRatio{"screen", "frames_slow", "screen", "frames_total", 100}, kind: "screen", field: "frames_slow", poorFilter: `frames_slow >= 30`},
	{Key: "frozen_frames", Label: "Frozen frames", Unit: "percent", Good: floatPtr(0.1), Poor: floatPtr(1),
		About: "Frames that took 700 ms or more, of all frames drawn.", PoorEvent: "a screen view with a frozen frame",
		ratio: &vitalRatio{"screen", "frames_frozen", "screen", "frames_total", 100}, kind: "screen", field: "frames_frozen", poorFilter: `frames_frozen > 0`},
	{Key: "anr_rate", Label: "ANR rate", Unit: "percent", Good: floatPtr(0.24), Poor: floatPtr(0.47),
		About: "Sessions in which the main thread stopped answering for 5 s or more.", PoorEvent: "an ANR",
		sessions: "anr", kind: "anr"},
	{Key: "hang_rate", Label: "Hang rate", Unit: "s_per_hour", Good: floatPtr(1), Poor: floatPtr(5),
		About: "Seconds the main thread stayed blocked (5 s or more at a time) per hour people spent on screens.", PoorEvent: "a hang (freeze)",
		ratio: &vitalRatio{"freeze", "duration_ms", "screen", "time_spent_ms", 3600}, kind: "freeze", field: "duration_ms"},
	{Key: "memory", Label: "Memory p75", Unit: "mb",
		About: "The app's memory when a screen closes.", kind: "screen", field: "memory_mb"},
}

// MobileVitalDefs lists the vitals (for the page's legends and M5's picker).
func MobileVitalDefs() []MobileVitalDef { return mobileVitals }

func mobileVitalByKey(key string) (MobileVitalDef, bool) {
	for _, v := range mobileVitals {
		if v.Key == key {
			return v, true
		}
	}
	return MobileVitalDef{}, false
}

// vitalsFor is the vital table under an app's own bands.
func vitalsFor(bands map[string]MobileVitalBand) []MobileVitalDef {
	if len(bands) == 0 {
		return mobileVitals
	}
	out := make([]MobileVitalDef, len(mobileVitals))
	for i, v := range mobileVitals {
		if band, ok := bands[v.Key]; ok {
			v = v.withBand(band)
		}
		out[i] = v
	}
	return out
}

func vitalIn(defs []MobileVitalDef, key string) (MobileVitalDef, bool) {
	for _, v := range defs {
		if v.Key == key {
			return v, true
		}
	}
	return MobileVitalDef{}, false
}

// withBand applies one app's band. A duration vital's poor events follow its
// poor threshold; a ratio's or a session share's events stay what they are
// (one screen view with 30 slow frames is poor whatever the app's share).
func (v MobileVitalDef) withBand(b MobileVitalBand) MobileVitalDef {
	if b.Good != nil {
		v.Good, v.Custom = floatPtr(*b.Good), true
	}
	if b.Poor != nil {
		v.Poor, v.Custom = floatPtr(*b.Poor), true
		if v.poorEventf != "" {
			v.poorFilter = v.field + " >= " + strconv.FormatFloat(*b.Poor, 'f', -1, 64)
			v.PoorEvent = fmt.Sprintf(v.poorEventf, durationText(*b.Poor))
		}
	}
	return v
}

// durationText is "5 s", "1.5 s" or "800 ms".
func durationText(ms float64) string {
	if ms < 1000 {
		return strconv.FormatFloat(ms, 'f', -1, 64) + " ms"
	}
	return strconv.FormatFloat(ms/1000, 'f', -1, 64) + " s"
}

// vitalsOf is the vital table for the filtered app, and a key that changes
// with its bands (for the answer cache).
func (s *Service) vitalsOf(ctx context.Context, app string) ([]MobileVitalDef, string) {
	if app == "" || s.mobileSettings == nil {
		return mobileVitals, ""
	}
	bands := s.MobileSettingsOf(ctx, app).VitalBands
	if len(bands) == 0 {
		return mobileVitals, ""
	}
	encoded, _ := json.Marshal(bands)
	return vitalsFor(bands), string(encoded)
}

// hasPoor says whether the vital names poor events (memory has no band).
func (v MobileVitalDef) hasPoor() bool { return v.Poor != nil && v.PoorEvent != "" }

// rate says good, needs_work or poor for a value ("" with no bands).
func (v MobileVitalDef) rate(value *float64) string {
	if value == nil || v.Poor == nil {
		return ""
	}
	switch {
	case *value >= *v.Poor:
		return "poor"
	case v.Good != nil && *value > *v.Good:
		return "needs_work"
	}
	return "good"
}

// MobileVital is one vital measured over the range.
type MobileVital struct {
	MobileVitalDef
	Value    *float64 `json:"value"`
	Previous *float64 `json:"previous"`
	Rating   string   `json:"rating"`
	Points   []Point  `json:"points"`
}

// vitalQueries renders a vital's LogQL for one window, optionally grouped.
type vitalQueries struct {
	m mobileQueries
}

func (q vitalQueries) quantile(v MobileVitalDef, by, win string) string {
	extra := ` | kind=` + quote(v.kind)
	fields := []string{v.field}
	cond := ""
	if v.filter != "" {
		name, _, _ := strings.Cut(v.filter, "=")
		fields = append(fields, name)
		cond = ` | ` + v.filter
	}
	group := "kind"
	if by != "" {
		fields = append(fields, by)
		group = by
	}
	return fmt.Sprintf(`quantile_over_time(0.75, %s%s | unwrap %s | __error__="" [%s]) by (%s)`, q.m.lines(extra, fields...), cond, v.field, win, group)
}

func (q vitalQueries) sum(kind, field, by, win string) string {
	fields := []string{field}
	outer := "sum"
	if by != "" {
		fields = append(fields, by)
		outer = "sum by (" + by + ")"
	}
	return fmt.Sprintf(`%s (sum_over_time(%s | unwrap %s | __error__="" [%s]))`, outer, q.m.lines(` | kind=`+quote(kind), fields...), field, win)
}

// vitalReader runs a vital's queries for an instant or a range.
type vitalReader struct {
	s   *Service
	q   vitalQueries
	mu  *sync.Mutex
	cap func()
}

// at measures v at one moment over win, grouped by `by` ("" = one value).
func (r vitalReader) at(ctx context.Context, v MobileVitalDef, by, win string, at time.Time) (map[string]float64, error) {
	key := func(s Sample) string {
		if by == "" {
			return ""
		}
		return s.Labels[by]
	}
	out := map[string]float64{}
	switch {
	case v.ratio != nil:
		num, err := r.s.lt.LokiVector(ctx, r.q.sum(v.ratio.numKind, v.ratio.numField, by, win), at)
		if err != nil {
			return nil, err
		}
		den, err := r.s.lt.LokiVector(ctx, r.q.sum(v.ratio.denKind, v.ratio.denField, by, win), at)
		if err != nil {
			return nil, err
		}
		nums := map[string]float64{}
		for _, s := range num {
			nums[key(s)] += s.Value
		}
		for _, s := range den {
			if s.Value > 0 {
				// A hang rate is ms frozen over ms on screen: × 3600 is s per hour.
				out[key(s)] = nums[key(s)] / s.Value * v.ratio.scale
			}
		}
	case v.sessions != "":
		hit, err := r.s.lt.LokiVector(ctx, r.q.m.distinct("session_id", v.sessions, by, win), at)
		if err != nil {
			if isSeriesLimit(err) {
				r.cap()
				return out, nil
			}
			return nil, err
		}
		all, err := r.s.lt.LokiVector(ctx, r.q.m.distinct("session_id", "", by, win), at)
		if err != nil {
			if isSeriesLimit(err) {
				r.cap()
				return out, nil
			}
			return nil, err
		}
		hits := map[string]float64{}
		for _, s := range hit {
			hits[key(s)] += s.Value
		}
		for _, s := range all {
			if s.Value > 0 {
				out[key(s)] = hits[key(s)] / s.Value * 100
			}
		}
	default:
		rows, err := r.s.lt.LokiVector(ctx, r.q.quantile(v, by, win), at)
		if err != nil {
			return nil, err
		}
		for _, s := range rows {
			out[key(s)] = s.Value
		}
	}
	return out, nil
}

// series measures v per step.
func (r vitalReader) series(ctx context.Context, v MobileVitalDef, start, end time.Time, step time.Duration) ([]Point, error) {
	win := logqlDuration(step)
	matrix := func(q string) (map[int64]float64, error) {
		rows, err := r.s.lt.LokiMatrix(ctx, q, start, end, step)
		if err != nil {
			return nil, err
		}
		out := map[int64]float64{}
		for _, one := range rows {
			for _, p := range one.Points {
				out[p.T] += p.V
			}
		}
		return out, nil
	}
	var values map[int64]float64
	switch {
	case v.ratio != nil, v.sessions != "":
		var numQ, denQ string
		scale := 100.0
		if v.ratio != nil {
			numQ, denQ, scale = r.q.sum(v.ratio.numKind, v.ratio.numField, "", win), r.q.sum(v.ratio.denKind, v.ratio.denField, "", win), v.ratio.scale
		} else {
			numQ, denQ = r.q.m.distinct("session_id", v.sessions, "", win), r.q.m.distinct("session_id", "", "", win)
		}
		num, err := matrix(numQ)
		if err != nil {
			if isSeriesLimit(err) {
				r.cap()
				return []Point{}, nil
			}
			return nil, err
		}
		den, err := matrix(denQ)
		if err != nil {
			if isSeriesLimit(err) {
				r.cap()
				return []Point{}, nil
			}
			return nil, err
		}
		values = map[int64]float64{}
		for t, d := range den {
			if d > 0 {
				values[t] = num[t] / d * scale
			}
		}
	default:
		var err error
		values, err = matrix(r.q.quantile(v, "", win))
		if err != nil {
			return nil, err
		}
	}
	out := make([]Point, 0, len(values))
	for t, value := range values {
		out = append(out, Point{T: t, V: value})
	}
	sort.Slice(out, func(i, j int) bool { return out[i].T < out[j].T })
	return out, nil
}

// MobileVersionPerf is one version's speed (the Deployments table).
type MobileVersionPerf struct {
	Version     string   `json:"version"`
	ScreenViews int      `json:"screen_views"`
	TTIDCold    *float64 `json:"ttid_cold"`
	TTIDWarm    *float64 `json:"ttid_warm"`
	TTFD        *float64 `json:"ttfd"`
}

// MobileResource is one call group: an HTTP route or a GraphQL operation.
type MobileResource struct {
	Name          string   `json:"name"`
	Type          string   `json:"type"` // http, query, mutation, subscription, graphql
	Calls         int      `json:"calls"`
	Failed        int      `json:"failed"`
	ErrorRate     *float64 `json:"error_rate"`
	PrevErrorRate *float64 `json:"prev_error_rate"`
	Sessions      *int     `json:"sessions"` // sessions with a failed call to it
	AvgMs         *float64 `json:"avg_ms"`
	PrevAvgMs     *float64 `json:"prev_avg_ms"`
	AvgBytes      *float64 `json:"avg_bytes"`
}

// MobileSummary is what mobile-summary answers.
type MobileSummary struct {
	Workspace   Workspace           `json:"workspace"`
	Range       string              `json:"range"`
	GeneratedAt time.Time           `json:"generated_at"`
	StepSeconds int64               `json:"step_seconds"`
	CoveredFrom *time.Time          `json:"covered_from,omitempty"`
	Capped      bool                `json:"distinct_capped"`
	Vitals      []MobileVital       `json:"vitals"`
	ScreenViews map[string][]Point  `json:"screen_views"` // per app version
	Versions    []MobileVersionPerf `json:"versions"`
	Failing     []MobileResource    `json:"failing"`
	Slowest     []MobileResource    `json:"slowest"`
}

const (
	mobileResourceTop     = 10
	mobileResourceMinCall = 5
	mobileResourceKeys    = "http_method, http_route, graphql_operation, graphql_type"
)

// mobileWindow is the range the store can answer: capped at retention, and
// whether the period before it is still kept.
func (s *Service) mobileWindow(r Range) (end time.Time, span time.Duration, covered *time.Time, previous bool) {
	end = s.endOf(r)
	span = r.Duration
	if span > mobileLogRetention {
		span = mobileLogRetention
		from := end.Add(-span).UTC()
		covered = &from
	}
	previous = s.now().Sub(end.Add(-2*span)) <= mobileLogRetention
	return
}

// MobileSummaryOf measures the app's vitals, traffic per version and calls.
func (s *Service) MobileSummaryOf(ctx context.Context, w Workspace, r Range, f RumFilter) (*MobileSummary, error) {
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
	defs, bandsKey := s.vitalsOf(ctx, f.App)
	key := fmt.Sprintf("mobile-summary|%s|%s|%q|%q|%s", w.Key(), r.Key, f.App, f.Search, bandsKey)
	if value, ok := s.cached(key); ok {
		return value.(*MobileSummary), nil
	}
	end, span, covered, previous := s.mobileWindow(r)
	search = s.MobileSessionScope(ctx, w, f.App, search, s.mobileScopeFrom(end, 2*span), end)
	step := r.Step
	if step <= 0 || covered != nil {
		step = capStep(span)
	}
	start := end.Add(-span)
	win := logqlDuration(span)
	out := &MobileSummary{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), StepSeconds: int64(step / time.Second), CoveredFrom: covered,
		Vitals: make([]MobileVital, len(defs)), ScreenViews: map[string][]Point{}, Versions: []MobileVersionPerf{},
		Failing: []MobileResource{}, Slowest: []MobileResource{}}
	m := mobileQueries{sel: mobileSelector(w, f.App), q: search}
	var mu sync.Mutex
	reader := vitalReader{s: s, q: vitalQueries{m: m}, mu: &mu, cap: func() { mu.Lock(); out.Capped = true; mu.Unlock() }}
	jobs := []func(context.Context) error{}
	for i, def := range defs {
		i, def := i, def
		out.Vitals[i] = MobileVital{MobileVitalDef: def, Points: []Point{}}
		jobs = append(jobs,
			func(ctx context.Context) error {
				got, err := reader.at(ctx, def, "", win, end)
				if err != nil {
					return err
				}
				if v, ok := got[""]; ok {
					mu.Lock()
					out.Vitals[i].Value = &v
					mu.Unlock()
				}
				return nil
			},
			func(ctx context.Context) error {
				points, err := reader.series(ctx, def, start, end, step)
				if err != nil {
					return err
				}
				mu.Lock()
				out.Vitals[i].Points = points
				mu.Unlock()
				return nil
			})
		if previous {
			jobs = append(jobs, func(ctx context.Context) error {
				got, err := reader.at(ctx, def, "", win, end.Add(-span))
				if err != nil {
					return err
				}
				if v, ok := got[""]; ok {
					mu.Lock()
					out.Vitals[i].Previous = &v
					mu.Unlock()
				}
				return nil
			})
		}
	}
	// Traffic: screen views per version per step.
	jobs = append(jobs, func(ctx context.Context) error {
		rows, err := s.lt.LokiMatrix(ctx, `sum by (app_version) (count_over_time(`+m.lines(` | kind="screen"`, "app_version")+` [`+logqlDuration(step)+`]))`, start, end, step)
		if err != nil {
			return err
		}
		mu.Lock()
		defer mu.Unlock()
		for _, one := range rows {
			out.ScreenViews[orDefault(one.Labels["app_version"], "unknown")] = one.Points
		}
		return nil
	})
	// Per version: screen views and start-up.
	versions := map[string]*MobileVersionPerf{}
	version := func(name string) *MobileVersionPerf {
		v := versions[name]
		if v == nil {
			v = &MobileVersionPerf{Version: name}
			versions[name] = v
		}
		return v
	}
	jobs = append(jobs, func(ctx context.Context) error {
		rows, err := s.lt.LokiVector(ctx, `sum by (app_version) (count_over_time(`+m.lines(` | kind="screen"`, "app_version")+` [`+win+`]))`, end)
		if err != nil {
			return err
		}
		mu.Lock()
		defer mu.Unlock()
		for _, row := range rows {
			version(row.Labels["app_version"]).ScreenViews = int(row.Value)
		}
		return nil
	})
	for _, d := range []struct {
		key string
		set func(*MobileVersionPerf, float64)
	}{
		{"ttid_cold", func(v *MobileVersionPerf, x float64) { v.TTIDCold = &x }},
		{"ttid_warm", func(v *MobileVersionPerf, x float64) { v.TTIDWarm = &x }},
		{"ttfd", func(v *MobileVersionPerf, x float64) { v.TTFD = &x }},
	} {
		d := d
		def, _ := vitalIn(defs, d.key)
		jobs = append(jobs, func(ctx context.Context) error {
			got, err := reader.at(ctx, def, "app_version", win, end)
			if err != nil {
				return err
			}
			mu.Lock()
			defer mu.Unlock()
			for name, x := range got {
				d.set(version(name), x)
			}
			return nil
		})
	}
	// Calls.
	resources := map[string]*MobileResource{}
	resource := func(l map[string]string) *MobileResource {
		name, typ := l["graphql_operation"], l["graphql_type"]
		if name == "" {
			name, typ = strings.TrimSpace(l["http_method"]+" "+l["http_route"]), "http"
		} else if typ == "" {
			typ = "graphql"
		}
		if name == "" {
			return nil
		}
		k := typ + "\x00" + name
		res := resources[k]
		if res == nil {
			res = &MobileResource{Name: name, Type: typ}
			resources[k] = res
		}
		return res
	}
	type prevCalls struct{ calls, failed, durSum float64 }
	prev := map[string]*prevCalls{}
	prevOf := func(l map[string]string) *prevCalls {
		res := resource(l)
		if res == nil {
			return nil
		}
		k := res.Type + "\x00" + res.Name
		p := prev[k]
		if p == nil {
			p = &prevCalls{}
			prev[k] = p
		}
		return p
	}
	keys := strings.Split(strings.ReplaceAll(mobileResourceKeys, " ", ""), ",")
	request := func(cond string, extra ...string) string {
		return m.lines(` | kind="request"`, append(append([]string{}, keys...), extra...)...) + cond
	}
	// A failed call is answered 4xx/5xx or never answered (error_type: DNS,
	// timeout, offline), the same rule the Summary's attention list uses. A
	// GraphQL error is counted by its own query, so it is left out here.
	failedCall := func(extra ...string) string {
		return request(` | graphql_outcome!="error"`+mobileFailedCall, append([]string{"status", "error_type", "graphql_outcome"}, extra...)...)
	}
	callQueries := func(at time.Time, into func(l map[string]string) (calls, failed, durSum *float64)) []func(context.Context) error {
		read := func(q string, pick func(calls, failed, durSum *float64) *float64) func(context.Context) error {
			return func(ctx context.Context) error {
				rows, err := s.lt.LokiVector(ctx, q, at)
				if err != nil {
					return err
				}
				mu.Lock()
				defer mu.Unlock()
				for _, row := range rows {
					if target := pick(into(row.Labels)); target != nil {
						*target += row.Value
					}
				}
				return nil
			}
		}
		by := "sum by (" + mobileResourceKeys + ")"
		return []func(context.Context) error{
			read(by+` (count_over_time(`+request("")+` [`+win+`]))`, func(c, _, _ *float64) *float64 { return c }),
			read(by+` (count_over_time(`+failedCall()+` [`+win+`]))`, func(_, f, _ *float64) *float64 { return f }),
			read(by+` (count_over_time(`+request(` | graphql_outcome="error"`, "graphql_outcome")+` [`+win+`]))`, func(_, f, _ *float64) *float64 { return f }),
			read(by+` (sum_over_time(`+request("", "duration_ms")+` | unwrap duration_ms | __error__="" [`+win+`]))`, func(_, _, d *float64) *float64 { return d }),
		}
	}
	type cur struct{ calls, failed, durSum, sizeSum, sized float64 }
	current := map[*MobileResource]*cur{}
	curOf := func(l map[string]string) *cur {
		res := resource(l)
		if res == nil {
			return nil
		}
		c := current[res]
		if c == nil {
			c = &cur{}
			current[res] = c
		}
		return c
	}
	jobs = append(jobs, callQueries(end, func(l map[string]string) (*float64, *float64, *float64) {
		c := curOf(l)
		if c == nil {
			return nil, nil, nil
		}
		return &c.calls, &c.failed, &c.durSum
	})...)
	jobs = append(jobs, func(ctx context.Context) error {
		by := "sum by (" + mobileResourceKeys + ")"
		sums, err := s.lt.LokiVector(ctx, by+` (sum_over_time(`+request("", "response_size")+` | unwrap response_size | __error__="" [`+win+`]))`, end)
		if err != nil {
			return err
		}
		counts, err := s.lt.LokiVector(ctx, by+` (count_over_time(`+request(` | response_size!=""`, "response_size")+` [`+win+`]))`, end)
		if err != nil {
			return err
		}
		mu.Lock()
		defer mu.Unlock()
		for _, row := range sums {
			if c := curOf(row.Labels); c != nil {
				c.sizeSum += row.Value
			}
		}
		for _, row := range counts {
			if c := curOf(row.Labels); c != nil {
				c.sized += row.Value
			}
		}
		return nil
	})
	jobs = append(jobs, func(ctx context.Context) error {
		q := fmt.Sprintf(`count by (%s) (sum by (%s, session_id) (count_over_time(%s [%s])))`,
			mobileResourceKeys, mobileResourceKeys, failedCall("session_id"), win)
		rows, err := s.lt.LokiVector(ctx, q, end)
		if err != nil {
			if isSeriesLimit(err) {
				reader.cap()
				return nil
			}
			return err
		}
		mu.Lock()
		defer mu.Unlock()
		for _, row := range rows {
			if res := resource(row.Labels); res != nil {
				n := int(row.Value)
				if res.Sessions != nil {
					n += *res.Sessions
				}
				res.Sessions = &n
			}
		}
		return nil
	})
	if previous {
		jobs = append(jobs, callQueries(end.Add(-span), func(l map[string]string) (*float64, *float64, *float64) {
			p := prevOf(l)
			if p == nil {
				return nil, nil, nil
			}
			return &p.calls, &p.failed, &p.durSum
		})...)
	}
	if err := mobileJobs(ctx, jobs); err != nil {
		return nil, err
	}
	for i := range out.Vitals {
		out.Vitals[i].Rating = out.Vitals[i].rate(out.Vitals[i].Value)
	}
	for _, v := range versions {
		out.Versions = append(out.Versions, *v)
	}
	sort.Slice(out.Versions, func(i, j int) bool {
		if c := compareVersions(out.Versions[i].Version, out.Versions[j].Version); c != 0 {
			return c > 0
		}
		return out.Versions[i].ScreenViews > out.Versions[j].ScreenViews
	})
	all := []MobileResource{}
	for res, c := range current {
		res.Calls, res.Failed = int(c.calls), int(c.failed)
		if c.calls > 0 {
			rate := c.failed / c.calls
			avg := c.durSum / c.calls
			res.ErrorRate, res.AvgMs = &rate, &avg
		}
		if c.sized > 0 {
			size := c.sizeSum / c.sized
			res.AvgBytes = &size
		}
		if p := prev[res.Type+"\x00"+res.Name]; p != nil && p.calls > 0 {
			rate, avg := p.failed/p.calls, p.durSum/p.calls
			res.PrevErrorRate, res.PrevAvgMs = &rate, &avg
		}
		all = append(all, *res)
	}
	for _, res := range all {
		if res.Failed > 0 {
			out.Failing = append(out.Failing, res)
		}
		if res.Calls >= mobileResourceMinCall && res.AvgMs != nil {
			out.Slowest = append(out.Slowest, res)
		}
	}
	sort.Slice(out.Failing, func(i, j int) bool {
		if out.Failing[i].Failed != out.Failing[j].Failed {
			return out.Failing[i].Failed > out.Failing[j].Failed
		}
		return out.Failing[i].Name < out.Failing[j].Name
	})
	sort.Slice(out.Slowest, func(i, j int) bool {
		if *out.Slowest[i].AvgMs != *out.Slowest[j].AvgMs {
			return *out.Slowest[i].AvgMs > *out.Slowest[j].AvgMs
		}
		return out.Slowest[i].Name < out.Slowest[j].Name
	})
	if len(out.Failing) > mobileResourceTop {
		out.Failing = out.Failing[:mobileResourceTop]
	}
	if len(out.Slowest) > mobileResourceTop {
		out.Slowest = out.Slowest[:mobileResourceTop]
	}
	s.remember(key, out)
	return out, nil
}

// --- M5: one vital, investigated ---

// MobileVitalRow is the vital for one screen or one version.
type MobileVitalRow struct {
	Name      string   `json:"name"`
	Value     *float64 `json:"value"`
	Previous  *float64 `json:"previous"`
	Rating    string   `json:"rating"`
	Events    int      `json:"events"`
	PoorCount int      `json:"poor"`
	PoorShare *float64 `json:"poor_share"`
}

// MobilePoorSession is a session that had poor events.
type MobilePoorSession struct {
	Session string    `json:"session"`
	App     string    `json:"app"`
	Version string    `json:"version"`
	Screen  string    `json:"screen"`
	Device  string    `json:"device"`
	Worst   float64   `json:"worst"`
	Count   int       `json:"count"`
	Last    time.Time `json:"last"`
}

// MobileVitalDetail is what mobile-vital answers.
type MobileVitalDetail struct {
	Workspace    Workspace           `json:"workspace"`
	Range        string              `json:"range"`
	GeneratedAt  time.Time           `json:"generated_at"`
	CoveredFrom  *time.Time          `json:"covered_from,omitempty"`
	Vital        MobileVital         `json:"vital"`
	Events       int                 `json:"events"`
	PoorCount    int                 `json:"poor"`
	PoorShare    *float64            `json:"poor_share"`
	Screens      []MobileVitalRow    `json:"screens"`
	Versions     []MobileVitalRow    `json:"versions"`
	PoorSessions []MobilePoorSession `json:"poor_sessions"`
	Capped       bool                `json:"distinct_capped"`
}

// ErrInvalidMobileVital is a vital key the page does not know.
var ErrInvalidMobileVital = errors.New("unknown vital")

const (
	mobileVitalRows     = 30
	mobilePoorLines     = 500
	mobilePoorSessionsN = 50
)

// MobileVitalOf investigates one vital: by screen, by version, and the
// sessions that had its poor events (newest first).
func (s *Service) MobileVitalOf(ctx context.Context, w Workspace, r Range, f RumFilter, key string) (*MobileVitalDetail, error) {
	defs, bandsKey := s.vitalsOf(ctx, f.App)
	def, ok := vitalIn(defs, key)
	if !ok {
		return nil, ErrInvalidMobileVital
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
	cacheKey := fmt.Sprintf("mobile-vital|%s|%s|%q|%q|%s|%s", w.Key(), r.Key, f.App, f.Search, key, bandsKey)
	if value, ok := s.cached(cacheKey); ok {
		return value.(*MobileVitalDetail), nil
	}
	summary, err := s.MobileSummaryOf(ctx, w, r, f)
	if err != nil {
		return nil, err
	}
	end, span, covered, previous := s.mobileWindow(r)
	search = s.MobileSessionScope(ctx, w, f.App, search, s.mobileScopeFrom(end, 2*span), end)
	win := logqlDuration(span)
	out := &MobileVitalDetail{Workspace: w, Range: r.Key, GeneratedAt: end.UTC(), CoveredFrom: covered,
		Screens: []MobileVitalRow{}, Versions: []MobileVitalRow{}, PoorSessions: []MobilePoorSession{}}
	for _, v := range summary.Vitals {
		if v.Key == key {
			out.Vital = v
		}
	}
	m := mobileQueries{sel: mobileSelector(w, f.App), q: search}
	var mu sync.Mutex
	reader := vitalReader{s: s, q: vitalQueries{m: m}, mu: &mu, cap: func() { mu.Lock(); out.Capped = true; mu.Unlock() }}
	type rows struct {
		value, prev, events, poor map[string]float64
	}
	groups := map[string]*rows{"screen": {}, "app_version": {}}
	jobs := []func(context.Context) error{}
	// What one event is: a session for a session share, a screen view for a
	// frame or hang ratio, else a line carrying the measured field.
	filterField := ""
	if def.filter != "" {
		filterField, _, _ = strings.Cut(def.filter, "=")
	}
	count := func(kind, by, cond string, fields ...string) string {
		fields = append([]string{by}, fields...)
		return `sum by (` + by + `) (count_over_time(` + m.lines(` | kind=`+quote(kind), fields...) + cond + ` [` + win + `]))`
	}
	eventsQuery := func(by string) string {
		switch {
		case def.sessions != "":
			return m.distinct("session_id", "", by, win)
		case def.ratio != nil:
			return count(def.ratio.denKind, by, ` | `+def.ratio.denField+`!=""`, def.ratio.denField)
		case def.filter != "":
			return count(def.kind, by, ` | `+def.field+`!="" | `+def.filter, def.field, filterField)
		}
		return count(def.kind, by, ` | `+def.field+`!=""`, def.field)
	}
	poorQuery := func(by string) string {
		switch {
		case def.sessions != "":
			return m.distinct("session_id", def.sessions, by, win)
		case def.poorFilter == "": // every line of the kind is poor (a freeze)
			return count(def.kind, by, "")
		case def.filter != "":
			return count(def.kind, by, ` | `+def.filter+` | `+def.poorFilter+` | __error__=""`, def.field, filterField)
		}
		return count(def.kind, by, ` | `+def.poorFilter+` | __error__=""`, def.field)
	}
	vector := func(ctx context.Context, q, by string, into *map[string]float64) error {
		rows, err := s.lt.LokiVector(ctx, q, end)
		if err != nil {
			if isSeriesLimit(err) {
				reader.cap()
				return nil
			}
			return err
		}
		mu.Lock()
		*into = sampleMap(rows, by)
		mu.Unlock()
		return nil
	}
	for by, g := range groups {
		by, g := by, g
		jobs = append(jobs,
			func(ctx context.Context) error {
				got, err := reader.at(ctx, def, by, win, end)
				mu.Lock()
				g.value = got
				mu.Unlock()
				return err
			},
			func(ctx context.Context) error { return vector(ctx, eventsQuery(by), by, &g.events) },
		)
		if def.hasPoor() {
			jobs = append(jobs, func(ctx context.Context) error { return vector(ctx, poorQuery(by), by, &g.poor) })
		}
		if previous {
			jobs = append(jobs, func(ctx context.Context) error {
				got, err := reader.at(ctx, def, by, win, end.Add(-span))
				mu.Lock()
				g.prev = got
				mu.Unlock()
				return err
			})
		}
	}
	// Poor sessions: the newest poor lines.
	if def.hasPoor() {
		jobs = append(jobs, func(ctx context.Context) error {
			fields := []string{"session_id"}
			cond := ""
			if def.poorFilter != "" {
				fields = append(fields, def.field)
				cond = ` | ` + def.poorFilter + ` | __error__=""`
			}
			if def.filter != "" {
				name, _, _ := strings.Cut(def.filter, "=")
				fields = append(fields, name)
				cond = ` | ` + def.filter + cond
			}
			streams, err := s.lt.LokiStreams(ctx, m.lines(` | kind=`+quote(def.kind), fields...)+cond, end.Add(-span), end, mobilePoorLines)
			if err != nil {
				return err
			}
			sessions := map[string]*MobilePoorSession{}
			for _, st := range streams {
				app := st.Labels["service_name"]
				for _, line := range st.Lines {
					sid := logfmtValue(line.Line, "session_id")
					if sid == "" {
						continue
					}
					value, _ := strconv.ParseFloat(logfmtValue(line.Line, def.field), 64)
					k := app + "\x00" + sid
					p := sessions[k]
					if p == nil {
						p = &MobilePoorSession{Session: sid, App: app, Version: logfmtValue(line.Line, "app_version"),
							Screen: logfmtValue(line.Line, "screen"), Device: logfmtValue(line.Line, "device_model"), Last: line.Time, Worst: value}
						sessions[k] = p
					}
					p.Count++
					if line.Time.After(p.Last) {
						p.Last = line.Time
					}
					if value > p.Worst {
						p.Worst, p.Screen = value, logfmtValue(line.Line, "screen")
					}
				}
			}
			list := make([]MobilePoorSession, 0, len(sessions))
			for _, p := range sessions {
				list = append(list, *p)
			}
			sort.Slice(list, func(i, j int) bool {
				if !list[i].Last.Equal(list[j].Last) {
					return list[i].Last.After(list[j].Last)
				}
				return list[i].Session < list[j].Session
			})
			if len(list) > mobilePoorSessionsN {
				list = list[:mobilePoorSessionsN]
			}
			mu.Lock()
			out.PoorSessions = list
			mu.Unlock()
			return nil
		})
	}
	if err := mobileJobs(ctx, jobs); err != nil {
		return nil, err
	}
	build := func(g *rows) []MobileVitalRow {
		names := map[string]bool{}
		for _, src := range []map[string]float64{g.value, g.events} {
			for n := range src {
				names[n] = true
			}
		}
		list := []MobileVitalRow{}
		for name := range names {
			row := MobileVitalRow{Name: orDefault(name, "unknown"), Events: int(g.events[name]), PoorCount: int(g.poor[name])}
			if v, ok := g.value[name]; ok {
				row.Value = &v
			}
			if v, ok := g.prev[name]; ok {
				row.Previous = &v
			}
			if row.Events > 0 && def.hasPoor() {
				share := float64(row.PoorCount) / float64(row.Events)
				row.PoorShare = &share
			}
			row.Rating = def.rate(row.Value)
			list = append(list, row)
		}
		sort.Slice(list, func(i, j int) bool {
			if list[i].PoorCount != list[j].PoorCount {
				return list[i].PoorCount > list[j].PoorCount
			}
			if list[i].Events != list[j].Events {
				return list[i].Events > list[j].Events
			}
			return list[i].Name < list[j].Name
		})
		if len(list) > mobileVitalRows {
			list = list[:mobileVitalRows]
		}
		return list
	}
	out.Screens, out.Versions = build(groups["screen"]), build(groups["app_version"])
	for _, row := range out.Versions {
		out.Events += row.Events
		out.PoorCount += row.PoorCount
	}
	if out.Events > 0 && def.hasPoor() {
		share := float64(out.PoorCount) / float64(out.Events)
		out.PoorShare = &share
	}
	s.remember(cacheKey, out)
	return out, nil
}

func sampleMap(rows []Sample, by string) map[string]float64 {
	out := map[string]float64{}
	for _, row := range rows {
		out[row.Labels[by]] += row.Value
	}
	return out
}
