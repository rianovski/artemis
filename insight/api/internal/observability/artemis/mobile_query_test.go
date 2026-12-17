package artemis

import (
	"context"
	"errors"
	"fmt"
	"regexp"
	"strings"
	"sync"
	"testing"
	"time"
)

func TestMobileSearchBecomesFixedLogQL(t *testing.T) {
	for _, c := range []struct{ search, want string }{
		{``, ` | kind!="replay"`},
		{`version:2.4.1`, ` | kind!="replay" | logfmt app_version | app_version="2.4.1"`},
		{`version:2.4.1 version:2.4.2`, ` | kind!="replay" | logfmt app_version | (app_version="2.4.1" or app_version="2.4.2")`},
		{`-os:iOS -os:Android`, ` | kind!="replay" | logfmt os_name | (os_name!="iOS" and os_name!="Android")`},
		{`kind:crash -kind:error`, ` | kind!="replay" | kind=~"^(?:crash)$" | kind!~"^(?:error)$"`},
		{`user:budi*`, ` | kind!="replay" | logfmt user_email, user_id, user_name | (user_id=~"budi.*" or user_name=~"budi.*" or user_email=~"budi.*")`},
		{`user.email:a.b@example.com`, ` | kind!="replay" | logfmt user_email | user_email="a.b@example.com"`},
		// The app's own attributes: a key that is not a fixed one, or custom.<key>.
		{`team:north custom.team.code:7`, ` | kind!="replay" | logfmt custom_team, custom_team_code | custom_team="north" | custom_team_code="7"`},
		// A feature flag (SDK 0.3.0): flag.<name> reads flag_<name>.
		// An SDK before 0.3.0 sends a flag as attribute flag_<name>: both count.
		{`flag.new_checkout:on`, ` | kind!="replay" | logfmt custom_flag_new_checkout, flag_new_checkout | label_format flag_new_checkout="{{ or .flag_new_checkout .custom_flag_new_checkout }}" | flag_new_checkout="on"`},
		{`"time out"`, ` | kind!="replay" |~ "(?i)time out"`},
		{`"a.b(c"`, ` | kind!="replay" |~ "(?i)a\\.b\\(c"`},
		{`country:ID screen:Checkout`, ` | kind!="replay" | logfmt geo_country, screen | geo_country="ID" | screen="Checkout"`},
	} {
		q, err := ParseMobileSearch(c.search)
		if err != nil {
			t.Fatalf("%q: %v", c.search, err)
		}
		if got := q.pipeline(); got != c.want {
			t.Errorf("%q\n got  %s\n want %s", c.search, got, c.want)
		}
	}
}

func TestMobileSearchRefusesWhatItCannotQuote(t *testing.T) {
	for _, bad := range []string{
		`kind:replay`,   // never listed with the rest
		`kind:anything`, // not a kind
		`version:a*b`,   // a star only at the end
		`version:*`,     // a prefix of nothing
		"version:" + strings.Repeat("x", 129),
		"line\nbreak",
	} {
		if _, err := ParseMobileSearch(bad); err == nil {
			t.Errorf("%q was accepted", bad)
		}
	}
	// Whatever is typed, outside its quoted strings the pipeline holds only
	// the stages and operators the rules write: a value never becomes LogQL.
	quoted := regexp.MustCompile(`"(?:[^"\\]|\\.)*"`)
	allowed := regexp.MustCompile(`^(?: \|~ | \| kind(?:!=|=~|!~)| \| logfmt [a-z_, ]+| \| \(?[a-z_]+(?:=|!=|=~|!~)(?:(?: or | and )[a-z_]+(?:=|!=|=~|!~))*\)?)*$`)
	for _, input := range []string{
		`screen:"a\" | line_format \"x"`,
		`user.name:"x\" or user_id=~\".*"`,
		"version:1\"} | json | x=\"`\"",
		`"\" |= \"" -os:"\\"`,
		`team:"a) or (b"`,
		`user:"x" user:y*`,
	} {
		q, err := ParseMobileSearch(input)
		if err != nil {
			continue
		}
		rest := quoted.ReplaceAllString(q.pipeline(), "")
		if !allowed.MatchString(rest) {
			t.Errorf("%q left %q outside quotes", input, rest)
		}
	}
}

func TestMobileSearchAddsTheSessionAndExtraFieldsInOneParserStage(t *testing.T) {
	q, _ := ParseMobileSearch(`version:1`)
	got := q.withSession("s1").pipeline("duration_ms", "app_version")
	want := ` | kind!="replay" | logfmt app_version, duration_ms, session_id | app_version="1" | session_id="s1"`
	if got != want {
		t.Fatalf("got  %s\nwant %s", got, want)
	}
}

// countsLoki answers mobile-counts queries by what they ask for.
type countsLoki struct {
	fakeLogsTraces
	mu      sync.Mutex
	vectors []string
	at      []time.Time
	answer  func(q string) ([]Sample, error)
}

func (f *countsLoki) LokiVector(_ context.Context, q string, at time.Time) ([]Sample, error) {
	f.mu.Lock()
	f.vectors = append(f.vectors, q)
	f.at = append(f.at, at)
	f.mu.Unlock()
	return f.answer(q)
}

func (f *countsLoki) LokiMatrix(_ context.Context, q string, _, _ time.Time, _ time.Duration) ([]Series, error) {
	if strings.HasPrefix(q, "sum by (kind)") {
		return []Series{{Labels: map[string]string{"kind": "crash"}, Points: []Point{{T: 1, V: 2}}}}, nil
	}
	return nil, nil
}

func countsAnswer(q string) ([]Sample, error) {
	one := func(v float64, labels ...string) []Sample {
		l := map[string]string{}
		for i := 0; i+1 < len(labels); i += 2 {
			l[labels[i]] = labels[i+1]
		}
		return []Sample{{Labels: l, Value: v}}
	}
	switch {
	case strings.HasPrefix(q, "sum by (kind)"):
		return []Sample{{Labels: map[string]string{"kind": "crash"}, Value: 3}, {Labels: map[string]string{"kind": "request"}, Value: 40},
			{Labels: map[string]string{"kind": "replay"}, Value: 999}}, nil
	case strings.Contains(q, mobileFailedCall):
		return one(4), nil
	case strings.HasPrefix(q, "count by (app_version)") && strings.Contains(q, `kind="crash"`):
		return one(1, "app_version", "2.0"), nil
	case strings.HasPrefix(q, "count by (app_version)"):
		return append(one(8, "app_version", "2.0"), one(2, "app_version", "1.9")...), nil
	case strings.HasPrefix(q, "sum by (app_version)"):
		return one(3, "app_version", "2.0"), nil
	case strings.HasPrefix(q, "count(") && strings.Contains(q, "user_id"):
		return one(6), nil
	case strings.HasPrefix(q, "count(") && strings.Contains(q, `kind="crash"`):
		return one(1), nil
	case strings.HasPrefix(q, "count(") && strings.Contains(q, `kind="anr"`):
		return nil, errors.New("maximum of series (10000) reached for a single query")
	case strings.HasPrefix(q, "count("):
		return one(10), nil
	case strings.HasPrefix(q, "quantile_over_time(0.75") && strings.Contains(q, "start_type"):
		return append(one(1800, "start_type", "cold"), one(400, "start_type", "warm")...), nil
	case strings.HasPrefix(q, "quantile_over_time(0.5,") && strings.Contains(q, `kind="request"`):
		return one(250, "kind", "request"), nil
	}
	return nil, nil
}

func TestMobileCountsAreCountedOverTheRangeWithTheFilter(t *testing.T) {
	now := time.Date(2026, 11, 12, 10, 0, 0, 0, time.UTC)
	f := &countsLoki{answer: countsAnswer}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, ok := ParseRange("24h")
	if !ok {
		t.Fatal("no 24h range")
	}
	got, err := s.MobileCountsOf(context.Background(), demo, r, RumFilter{App: "orders", Search: "country:ID"})
	if err != nil {
		t.Fatal(err)
	}
	c := got.Current
	if c.Sessions == nil || *c.Sessions != 10 || *c.Users != 6 || *c.CrashedSessions != 1 || *c.CrashFree != .9 {
		t.Fatalf("sessions = %+v", c)
	}
	// A distinct count over too many values is "not counted", never zero.
	if c.ANRSessions != nil || c.ANRFree != nil || !got.DistinctCapped {
		t.Fatalf("anr = %v %v capped %v", c.ANRSessions, c.ANRFree, got.DistinctCapped)
	}
	if c.Crashes != 3 || c.Requests != 40 || c.FailedRequests != 4 || c.Events["replay"] != 0 {
		t.Fatalf("events = %+v", c)
	}
	if *c.AppStartCold.P75 != 1800 || *c.AppStartWarm.P75 != 400 || *c.RequestDuration.P50 != 250 {
		t.Fatalf("quantiles = %+v %+v %+v", c.AppStartCold, c.AppStartWarm, c.RequestDuration)
	}
	if got.Previous == nil || !got.Previous.To.Equal(now.Add(-24*time.Hour)) {
		t.Fatalf("previous = %+v", got.Previous)
	}
	if len(got.Versions) != 2 || got.Versions[0].Version != "2.0" || *got.Versions[0].Sessions != 8 || got.Versions[0].Crashes != 3 || *got.Versions[0].CrashFree != .875 {
		t.Fatalf("versions = %+v", got.Versions)
	}
	// 1.9 has no row in the crash query: none of its sessions crashed.
	if v := got.Versions[1]; v.CrashedSessions == nil || *v.CrashedSessions != 0 || v.CrashFree == nil || *v.CrashFree != 1 {
		t.Fatalf("crash-free version = %+v", v)
	}
	if len(got.Series.Events["crash"]) != 1 {
		t.Fatalf("series = %+v", got.Series)
	}
	// Every query is scoped to the workspace and app and carries the filter.
	for _, q := range f.vectors {
		if !strings.Contains(q, `{cluster="shop-k3s",project="shop-platform",source="mobile",service_name="orders"}`) || !strings.Contains(q, `geo_country="ID"`) {
			t.Fatalf("unscoped or unfiltered: %s", q)
		}
	}
}

func TestMobileCountsStopAtTheStoresRetention(t *testing.T) {
	now := time.Date(2026, 11, 12, 10, 0, 0, 0, time.UTC)
	f := &countsLoki{answer: countsAnswer}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, _ := ParseRange("30d")
	got, err := s.MobileCountsOf(context.Background(), demo, r, RumFilter{})
	if err != nil {
		t.Fatal(err)
	}
	if got.CoveredFrom == nil || !got.CoveredFrom.Equal(now.Add(-mobileLogRetention)) || got.Previous != nil {
		t.Fatalf("covered %v previous %v", got.CoveredFrom, got.Previous)
	}
	for _, q := range f.vectors {
		if !strings.Contains(q, "[15d]") {
			t.Fatalf("window past retention: %s", q)
		}
	}
	// A week still has the week before it.
	r, _ = ParseRange("7d")
	if got, _ := s.MobileCountsOf(context.Background(), demo, r, RumFilter{}); got.Previous == nil || got.CoveredFrom != nil {
		t.Fatalf("7d: previous %v covered %v", got.Previous, got.CoveredFrom)
	}
}

func TestMobileListFollowsTheSameFilter(t *testing.T) {
	f := &fakeLogsTraces{}
	s := NewService(f)
	r, _ := ParseRange("1h")
	if _, err := s.MobileOf(context.Background(), demo, r, RumFilter{Session: "s1", Search: "user.email:a@b.co"}); err != nil {
		t.Fatal(err)
	}
	want := `{cluster="shop-k3s",project="shop-platform",source="mobile"} | kind!="replay" | logfmt session_id, user_email | session_id="s1" | user_email="a@b.co"`
	if len(f.logQL) != 1 || f.logQL[0] != want {
		t.Fatalf("got %v", f.logQL)
	}
	if _, err := s.MobileOf(context.Background(), demo, r, RumFilter{Search: "kind:nope"}); !errors.Is(err, ErrInvalidSearch) {
		t.Fatalf("bad search = %v", err)
	}
}

func TestMobileFacetsCountSessionsPerValueAndFindTheAppsAttributes(t *testing.T) {
	now := time.Date(2026, 11, 12, 10, 0, 0, 0, time.UTC)
	f := &countsLoki{answer: func(q string) ([]Sample, error) {
		switch {
		case strings.Contains(q, "count by (app_version)"):
			return []Sample{{Labels: map[string]string{"app_version": "2.0"}, Value: 7}, {Labels: map[string]string{"app_version": "2.1"}, Value: 9}}, nil
		case strings.Contains(q, "count by (custom_team_code)"):
			// Too many sessions to count per value: the facet counts events.
			return nil, errors.New("maximum of series (10000) reached for a single query")
		case strings.Contains(q, "count by (flag_new_checkout)"):
			return []Sample{{Labels: map[string]string{"flag_new_checkout": "on"}, Value: 4}}, nil
		case strings.Contains(q, "sum by (custom_team_code)"):
			return []Sample{{Labels: map[string]string{"custom_team_code": "T7"}, Value: 120}}, nil
		}
		return nil, nil
	}}
	f.streams = []LogStream{{Labels: map[string]string{"service_name": "orders"}, Lines: []LogEntry{
		{Time: now, Line: `kind=custom event=custom.checkout.submit session_id=s1 custom_team_code=T7 custom_region=north flag_new_checkout=on`},
	}}}
	s := NewService(f).WithClock(func() time.Time { return now })
	r, _ := ParseRange("24h")
	got, err := s.MobileFacetsOf(context.Background(), demo, r, RumFilter{Search: "os:Android"})
	if err != nil {
		t.Fatal(err)
	}
	byKey := map[string]MobileFacet{}
	for _, facet := range got.Facets {
		byKey[facet.Key] = facet
	}
	if v := byKey["version"]; v.Measure != "sessions" || len(v.Values) != 2 || v.Values[0].Value != "2.1" || v.Values[0].Count != 9 {
		t.Fatalf("version = %+v", v)
	}
	if c := byKey["custom.team_code"]; !c.Custom || c.Label != "Team code" || c.Measure != "events" || c.Values[0].Count != 120 {
		t.Fatalf("custom = %+v", c)
	}
	if fl := byKey["flag.new_checkout"]; !fl.Flag || fl.Custom || fl.Label != "Flag new_checkout" {
		t.Fatalf("flag = %+v", fl)
	}
	// Facets no line carries are left out, but version and OS keep their place.
	if _, ok := byKey["carrier"]; ok {
		t.Fatal("an empty facet was listed")
	}
	if _, ok := byKey["os"]; !ok {
		t.Fatal("os facet missing")
	}
	for _, q := range f.vectors {
		if !strings.Contains(q, `os_name="Android"`) {
			t.Fatalf("facet ignored the filter: %s", q)
		}
	}
}

func TestFeatureFlagsAreTheRunsOwnValuesBesideAttributes(t *testing.T) {
	got := customFields(`kind=view custom_region=north flag_new_checkout=on flag_beta="b 2"`)
	if got["region"] != "north" || got["flag.new_checkout"] != "on" || got["flag.beta"] != "b 2" || len(got) != 3 {
		t.Fatalf("fields = %v", got)
	}
	if f, ok := mobileGroupField("flag.new_checkout"); !ok || f != "flag_new_checkout" {
		t.Fatalf("group = %q %v", f, ok)
	}
	if _, ok := mobileGroupField("flag.bad-name"); ok {
		t.Fatal("a flag name outside [A-Za-z0-9_] was accepted")
	}
}

func TestARunFilterKeepsTheLinesOfItsSessions(t *testing.T) {
	now := time.Date(2026, 11, 12, 10, 0, 0, 0, time.UTC)
	var asked []string
	sessions := []Sample{{Labels: map[string]string{"session_id": "s2"}}, {Labels: map[string]string{"session_id": "s1"}}, {Labels: map[string]string{"session_id": `x"y`}}}
	f := &countsLoki{answer: func(q string) ([]Sample, error) {
		asked = append(asked, q)
		return sessions, nil
	}}
	s := NewService(f).WithClock(func() time.Time { return now })
	q, _ := ParseMobileSearch(`user:budi team:north os:iOS`)
	scoped := s.MobileSessionScope(context.Background(), demo, "orders", q, now.Add(-time.Hour), now)
	if len(asked) != 1 || !strings.Contains(asked[0], `sum by (session_id)`) || strings.Contains(asked[0], "os_name") {
		t.Fatalf("lookup = %v (only the run's own fields pick sessions)", asked)
	}
	got := scoped.pipeline()
	// A crash an older SDK sent the next launch has no user or team: it
	// counts through its session. The device's OS still filters every line.
	want := `os_name="iOS" | (((user_id="budi" or user_name="budi" or user_email="budi") and custom_team="north") or session_id=~"^(?:s1|s2)$")`
	if !strings.Contains(got, want) {
		t.Fatalf("pipeline = %s\nwant it to end with %s", got, want)
	}
	if !strings.Contains(got, "session_id") || strings.Contains(got, `x"y`) {
		t.Fatalf("session ids are checked before they enter LogQL: %s", got)
	}

	// An exclusion already keeps a line without the field; nothing to join.
	asked = nil
	q, _ = ParseMobileSearch(`-user:budi os:iOS`)
	if out := s.MobileSessionScope(context.Background(), demo, "", q, now.Add(-time.Hour), now); len(asked) != 0 || out.pipeline() != q.pipeline() {
		t.Fatalf("an exclusion was joined: %v", asked)
	}

	// Too many sessions: the filter reads the lines' own fields, as before.
	sessions = nil
	for i := 0; i <= mobileSessionMax; i++ {
		sessions = append(sessions, Sample{Labels: map[string]string{"session_id": fmt.Sprintf("s%d", i)}})
	}
	q, _ = ParseMobileSearch(`user:budi`)
	if out := s.MobileSessionScope(context.Background(), demo, "", q, now.Add(-time.Hour), now); out.pipeline() != q.pipeline() {
		t.Fatalf("past the cap: %s", out.pipeline())
	}
}

func TestAFlagSentAsAnAttributeIsAFlag(t *testing.T) {
	got := customFields(`kind=view custom_region=north custom_flag_new_checkout=on custom_flag_beta=b flag_beta=a`)
	if got["region"] != "north" || got["flag.new_checkout"] != "on" || got["flag.beta"] != "a" || got["flag_new_checkout"] != "" || len(got) != 3 {
		t.Fatalf("fields = %v (the 0.3.0 flag wins over the attribute)", got)
	}
}
