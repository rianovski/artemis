package artemis

import (
	"strings"
	"testing"
	"time"
)

func TestMobileExplorerQueryChecksEveryName(t *testing.T) {
	for _, q := range []MobileExplorerQuery{
		{Type: "nope"}, {Viz: "pie"}, {Measure: "sum"},
		{Type: "actions", Measure: "p75"},        // actions have no duration
		{Type: "vitals", Viz: "distribution"},    // nor vitals
		{Group: "custom.a b"}, {Group: "secret"}, // not a field
		{Viz: "funnel", Steps: []string{"a", "b", "c", "d", "e", "f", "g"}},
		{With: []string{"everything"}},
	} {
		if _, _, err := q.normalize(); err == nil {
			t.Errorf("%+v was accepted", q)
		}
	}
	q := MobileExplorerQuery{Viz: "geomap", Group: "version"}
	_, field, err := q.normalize()
	if err != nil || q.Type != "sessions" || q.Group != "country" || field != "geo_country" {
		t.Errorf("geomap groups by country: %+v %q %v", q, field, err)
	}
	if _, field, _ := (&MobileExplorerQuery{Group: "custom.region"}).normalize(); field != "custom_region" {
		t.Errorf("custom attribute = %q", field)
	}
}

func TestMobileExplorerMetrics(t *testing.T) {
	m := mobileQueries{sel: `{cluster="c",project="p",source="mobile"}`}
	errorsType, _ := mobileExplorerTypeOf("errors")
	got := errorsType.metric(m, "sessions", "app_version", "1h")
	want := `count by (app_version) (sum by (app_version, session_id) (count_over_time({cluster="c",project="p",source="mobile"} | kind=~"^(?:crash|error|anr)$" | kind!="replay" | logfmt app_version, session_id | session_id!="" [1h])))`
	if got != want {
		t.Errorf("sessions:\n got %s\nwant %s", got, want)
	}
	res, _ := mobileExplorerTypeOf("resources")
	if got := res.metric(m, "p75", "", "1h"); !strings.HasSuffix(got, `| unwrap duration_ms | __error__="" [1h]) by (source)`) {
		t.Errorf("an ungrouped p75 is one answer: %s", got)
	}
	if got := res.metric(m, "count", "kind", "5m"); got != `sum by (kind) (count_over_time({cluster="c",project="p",source="mobile"} | kind="request" | kind!="replay" [5m]))` {
		t.Errorf("by kind needs no parsing: %s", got)
	}
}

func sampleLine(at time.Time, app, text string) mobileSampleLine {
	return mobileSampleLine{LogEntry: LogEntry{Time: at, Line: text}, app: app}
}

func TestMobileSessionRowsFunnelAndDistribution(t *testing.T) {
	t0 := time.Date(2026, 11, 12, 8, 0, 0, 0, time.UTC)
	lines := []mobileSampleLine{
		sampleLine(t0.Add(3*time.Minute), "a", `kind=crash session_id=s1 exception_type=X`),
		sampleLine(t0.Add(2*time.Minute), "a", `kind=screen session_id=s1 screen=Cart time_spent_ms=900 trace_id=0af7651916cd43dd8448eb211c80319c`),
		sampleLine(t0.Add(time.Minute), "a", `kind=action session_id=s1 action_target=pay frustration=rage`),
		sampleLine(t0, "a", `kind=screen session_id=s1 screen=Home app_version=2.1 user_email=budi@example.com custom_region=north time_spent_ms=120`),
		sampleLine(t0.Add(time.Minute), "a", `kind=screen session_id=s2 screen=Home time_spent_ms=6000`),
		sampleLine(t0, "a", `kind=session session_id=s2 replay=true`),
	}
	rows := mobileSessionRows(lines, nil)
	if len(rows) != 2 {
		t.Fatalf("rows = %+v", rows)
	}
	s1 := rows[0]
	if s1.ID != "s1" {
		s1 = rows[1]
	}
	if s1.Views != 2 || s1.Actions != 1 || s1.Frustrations != 1 || s1.Crashes != 1 || s1.FirstScreen != "Home" || s1.LastScreen != "Cart" ||
		s1.TimeSpentMs != 180000 || !s1.Traced || s1.User != "budi@example.com" || s1.Version != "2.1" || s1.Attributes["region"] != "north" {
		t.Errorf("s1 = %+v", s1)
	}
	if got := mobileSessionRows(lines, []string{"replay"}); len(got) != 1 || got[0].ID != "s2" {
		t.Errorf("with replay = %+v", got)
	}
	if got := mobileSessionRows(lines, []string{"crash", "trace"}); len(got) != 1 || got[0].ID != "s1" {
		t.Errorf("with crash and trace = %+v", got)
	}
	funnel := mobileFunnel(lines, []string{"Home", "Cart"})
	if funnel[0].Sessions != 2 || funnel[1].Sessions != 1 {
		t.Errorf("funnel = %+v", funnel)
	}
	if got := mobileFunnel(lines, []string{"Cart", "Home"}); got[1].Sessions != 0 {
		t.Errorf("a step reached before the one ahead of it does not count: %+v", got)
	}
	if got := mobileFunnel(lines, nil); len(got) != 2 || got[0].Name != "Home" || got[1].Name != "Cart" {
		t.Errorf("default funnel = %+v", got)
	}
	buckets := mobileDistribution(lines, "time_spent_ms")
	counts := map[float64]int{}
	for _, b := range buckets {
		counts[b.From] = b.Count
	}
	if counts[100] != 1 || counts[500] != 1 || counts[5000] != 1 || buckets[len(buckets)-1].To != nil {
		t.Errorf("buckets = %+v", buckets)
	}
}
