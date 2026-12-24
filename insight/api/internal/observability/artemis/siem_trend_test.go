package artemis

import (
	"context"
	"errors"
	"reflect"
	"strconv"
	"sync"
	"testing"
	"time"
)

// trendLogs answers the agents' part of the Detections chart.
type trendLogs struct {
	fakeLogsTraces
	guard      sync.Mutex
	series     []Series
	err        error
	reads      int
	start, end time.Time
}

func (f *trendLogs) LokiMatrix(_ context.Context, _ string, start, end time.Time, _ time.Duration) ([]Series, error) {
	f.guard.Lock()
	defer f.guard.Unlock()
	f.reads++
	f.start, f.end = start, end
	return f.series, f.err
}

// ruleCounts answers the rules' part and keeps what it was asked.
type ruleCounts struct {
	SiemRuleCounts
	err          error
	reads        int
	cluster      string
	namespaces   []string
	after, until time.Time
	step         time.Duration
}

func (f *ruleCounts) SiemRuleTrend(_ context.Context, cluster string, namespaces []string, after, until time.Time, step time.Duration) (SiemRuleCounts, error) {
	f.reads++
	f.cluster, f.namespaces, f.after, f.until, f.step = cluster, namespaces, after, until, step
	return f.SiemRuleCounts, f.err
}

func utc(value string) time.Time {
	at, err := time.Parse("2006-01-02 15:04:05", "2026-"+value)
	if err != nil {
		panic(err)
	}
	return at
}

func found(severity string, points ...Point) Series {
	return Series{Labels: map[string]string{"severity": severity}, Points: points}
}

// detected are the points that are not 0, by when they are drawn.
func detected(one NamedSeries) map[string]float64 {
	out := map[string]float64{}
	for _, p := range one.Points {
		if p.V != 0 {
			out[time.Unix(p.T, 0).UTC().Format("02 15:04")] = p.V
		}
	}
	return out
}

func TestSiemTrendAddsWhatRulesFoundToWhatAgentsDetected(t *testing.T) {
	now := utc("12-23 11:05:00")
	r, _ := ParseRange("24h") // points every 24 minutes
	logs := &trendLogs{series: []Series{
		found("medium", Point{T: utc("12-22 10:48:00").Unix(), V: 7}, // before the range
			Point{T: utc("12-23 02:48:00").Unix(), V: 2}, Point{T: now.Unix(), V: 1}), // the step still filling, drawn now
	}}
	rules := &ruleCounts{SiemRuleCounts: SiemRuleCounts{Series: []NamedSeries{
		{Name: "high", Points: []Point{{T: utc("12-23 11:12:00").Unix(), V: 5}}},
		{Name: "medium", Points: []Point{{T: utc("12-23 02:48:00").Unix(), V: 1}}},
	}}}
	got := NewService(logs).WithClock(func() time.Time { return now }).SiemTrend(context.Background(), demo, r, []string{"shop"}, rules)
	if len(got.Series) != 2 || got.Series[0].Name != "high" || got.Series[1].Name != "medium" {
		t.Fatalf("series, the most severe first: %+v", got.Series)
	}
	if at := detected(got.Series[0]); !reflect.DeepEqual(at, map[string]float64{"23 11:05": 5}) {
		t.Fatalf("what a rule found: %v", at)
	}
	if at := detected(got.Series[1]); !reflect.DeepEqual(at, map[string]float64{"23 02:48": 3, "23 11:05": 1}) {
		t.Fatalf("both in one step are added up: %v", at)
	}
	for _, one := range got.Series {
		if len(one.Points) != 61 || one.Points[0].T != utc("12-22 11:12:00").Unix() || one.Points[60].T != now.Unix() {
			t.Fatalf("%s: a point at every step of the day, up to now: %d points", one.Name, len(one.Points))
		}
	}
	if len(got.Missing) != 0 || got.RulesUncounted {
		t.Fatalf("nothing is left out: %+v", got)
	}
	// Both are asked about the same steps, the first one whole.
	first := utc("12-22 10:48:00")
	if !logs.start.Equal(first) || !logs.end.Equal(now) || !rules.after.Equal(first) || !rules.until.Equal(now) || rules.step != 24*time.Minute {
		t.Fatalf("agents asked %s to %s, rules %s to %s by %s", logs.start, logs.end, rules.after, rules.until, rules.step)
	}
	if rules.cluster != demo.Cluster || !reflect.DeepEqual(rules.namespaces, []string{"shop"}) {
		t.Fatalf("rules asked about %s %v", rules.cluster, rules.namespaces)
	}
}

func TestSiemTrendSaysWhatItLeavesOut(t *testing.T) {
	now := utc("12-23 11:05:00")
	r, _ := ParseRange("24h")
	point := []Point{{T: utc("12-23 02:48:00").Unix(), V: 1}}
	long, late := utc("12-01 00:00:00"), utc("12-23 09:30:00")
	high := []NamedSeries{{Name: "high", Points: point}}
	busy := errors.New("busy")
	for _, c := range []struct {
		name      string
		agentsErr error
		rules     *ruleCounts
		series    []string
		missing   []string
		uncounted bool
		from      *time.Time
	}{
		{"both read", nil, &ruleCounts{SiemRuleCounts: SiemRuleCounts{Series: high, Since: &long}}, []string{"high", "low"}, []string{}, false, nil},
		{"agents unread", busy, &ruleCounts{SiemRuleCounts: SiemRuleCounts{Series: high, Since: &long}}, []string{"high"}, []string{"agents"}, false, nil},
		{"rules unread", nil, &ruleCounts{err: busy}, []string{"low"}, []string{"rules"}, false, nil},
		{"neither read", busy, &ruleCounts{err: busy}, []string{}, []string{"agents", "rules"}, false, nil},
		{"counted since this morning, found something before", nil, &ruleCounts{SiemRuleCounts: SiemRuleCounts{Since: &late, Uncounted: true}}, []string{"low"}, []string{}, true, &late},
		{"counted since this morning, found nothing before", nil, &ruleCounts{SiemRuleCounts: SiemRuleCounts{Since: &late}}, []string{"low"}, []string{}, false, nil},
		{"found something before the chart begins", nil, &ruleCounts{SiemRuleCounts: SiemRuleCounts{Since: &long, Uncounted: true}}, []string{"low"}, []string{}, false, nil},
		{"never counted", nil, &ruleCounts{SiemRuleCounts: SiemRuleCounts{Uncounted: true}}, []string{"low"}, []string{}, true, nil},
	} {
		logs := &trendLogs{series: []Series{found("low", point...)}, err: c.agentsErr}
		got := NewService(logs).WithClock(func() time.Time { return now }).SiemTrend(context.Background(), demo, r, []string{"shop"}, c.rules)
		names := []string{}
		for _, one := range got.Series {
			names = append(names, one.Name)
		}
		if !reflect.DeepEqual(names, c.series) || !reflect.DeepEqual(got.Missing, c.missing) {
			t.Errorf("%s: series %v, missing %v", c.name, names, got.Missing)
		}
		if got.RulesUncounted != c.uncounted || got.RulesFrom != c.from {
			t.Errorf("%s: uncounted %t from %v, want %t from %v", c.name, got.RulesUncounted, got.RulesFrom, c.uncounted, c.from)
		}
	}
}

// Dragging across the chart asks for a window that has ended: the chart
// showed the hours before now instead.
func TestSiemTrendCoversTheRangeAskedFor(t *testing.T) {
	now := utc("12-23 11:05:00")
	clock := func() time.Time { return now }
	at := func(from, to string) Range {
		key := "abs:" + strconv.FormatInt(utc(from).Unix(), 10) + "-" + strconv.FormatInt(utc(to).Unix(), 10)
		r, ok := parseRangeAt(key, now)
		if !ok {
			t.Fatalf("range %s refused", key)
		}
		return r
	}
	logs, rules := &trendLogs{}, &ruleCounts{}
	NewService(logs).WithClock(clock).SiemTrend(context.Background(), demo, at("12-22 06:00:00", "12-22 16:00:00"), []string{"shop"}, rules)
	if from, to := utc("12-22 06:00:00"), utc("12-22 16:00:00"); !logs.end.Equal(to) || !rules.until.Equal(to) || !logs.start.Equal(from) || !rules.after.Equal(from) {
		t.Fatalf("a window that ended: agents %s to %s, rules %s to %s", logs.start, logs.end, rules.after, rules.until)
	}
	// Without the agents' lines the chart would be the rules' alone, so it
	// goes no further back than the log store does.
	logs, rules = &trendLogs{}, &ruleCounts{}
	NewService(logs).WithClock(clock).SiemTrend(context.Background(), demo, at("10-24 00:00:00", "12-23 00:00:00"), []string{"shop"}, rules)
	if kept := now.Add(-eventRetention); logs.start.Before(kept.Add(-24*time.Hour)) || rules.after.Before(kept.Add(-24*time.Hour)) {
		t.Fatalf("60 days: agents from %s, rules from %s", logs.start, rules.after)
	}
	logs, rules = &trendLogs{}, &ruleCounts{SiemRuleCounts: SiemRuleCounts{Series: []NamedSeries{{Name: "high", Points: []Point{{T: utc("10-05 00:00:00").Unix(), V: 1}}}}}}
	got := NewService(logs).WithClock(clock).SiemTrend(context.Background(), demo, at("10-01 00:00:00", "10-08 00:00:00"), []string{"shop"}, rules)
	if len(got.Series) != 0 || len(got.Missing) != 0 || logs.reads != 0 || rules.reads != 0 {
		t.Fatalf("a week in October: %+v, %d and %d reads", got, logs.reads, rules.reads)
	}
	// An hour has a point a minute; the last ones wait for lines on their way.
	r, _ := ParseRange("1h")
	logs = &trendLogs{series: []Series{found("low", Point{T: utc("12-23 11:03:00").Unix(), V: 1})}}
	got = NewService(logs).WithClock(clock).SiemTrend(context.Background(), demo, r, []string{"shop"}, nil)
	if points := got.Series[0].Points; points[0].T != utc("12-23 10:06:00").Unix() || points[len(points)-1].T != utc("12-23 11:04:00").Unix() {
		t.Fatalf("an hour: %d points", len(points))
	}
}

// A page opened again gets the agents' last answer while a new one is read.
// Its chart ends when that answer was read: later steps are unknown, not 0.
func TestSiemTrendDrawsAnEarlierAnswerAsItWas(t *testing.T) {
	var guard sync.Mutex
	now := utc("12-23 11:05:00")
	clock := func() time.Time { guard.Lock(); defer guard.Unlock(); return now }
	r, _ := ParseRange("24h")
	logs := &trendLogs{series: []Series{found("low", Point{T: now.Unix(), V: 2})}}
	s, rules := NewService(logs).WithClock(clock), &ruleCounts{}
	s.SiemTrend(context.Background(), demo, r, []string{"shop"}, rules)
	read := now
	guard.Lock()
	now = utc("12-23 14:00:00")
	guard.Unlock()
	got := s.SiemTrend(context.Background(), demo, r, []string{"shop"}, rules)
	points := got.Series[0].Points
	if last := points[len(points)-1]; last.T != read.Unix() || last.V != 2 {
		t.Fatalf("the last point: %s %v", time.Unix(last.T, 0).UTC(), last.V)
	}
	if !rules.until.Equal(read) {
		t.Fatalf("rules counted up to %s", rules.until)
	}
}

// Cluster-wide objects and hosts have signals too: a workspace without pods
// reads the detections of the cluster's hosts alone, and what rules found.
func TestSiemTrendWithoutNamespacesHasHostsAndRules(t *testing.T) {
	now := utc("12-23 11:05:00")
	r, _ := ParseRange("24h")
	logs := &trendLogs{}
	rules := &ruleCounts{SiemRuleCounts: SiemRuleCounts{Series: []NamedSeries{{Name: "high", Points: []Point{{T: utc("12-23 02:48:00").Unix(), V: 1}}}}}}
	got := NewService(logs).WithClock(func() time.Time { return now }).SiemTrend(context.Background(), demo, r, nil, rules)
	if logs.reads != 1 || len(got.Series) != 1 || len(got.Missing) != 0 {
		t.Fatalf("%d reads, %+v", logs.reads, got)
	}
}
