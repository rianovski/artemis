package artemis

import (
	"context"
	"testing"
	"time"
)

var coverageNow = time.Date(2026, 11, 11, 12, 0, 0, 0, time.UTC)

// coverageStore is a trace store whose metrics begin at `since`: the probe
// answers a dense series from there on, as the real store does.
func coverageStore(since time.Time, metrics ...Series) *fakeLogsTraces {
	var probe []Series
	points := []Point{}
	for at := since; at.Before(coverageNow); at = at.Add(time.Hour) {
		points = append(points, Point{T: at.Unix(), V: 3})
	}
	probe = append(probe, Series{Points: points})
	return &fakeLogsTraces{metrics: metrics, probe: probe}
}

func errorSeries(service string, since time.Time, count int) Series {
	points := []Point{{T: coverageNow.Add(-168 * time.Hour).Unix(), V: 0}}
	for i := 0; i < count; i++ {
		points = append(points, Point{T: since.Add(time.Duration(i) * time.Hour).Unix(), V: 1})
	}
	return Series{Labels: map[string]string{issueService: service, issueOperation: "GET /", issueMessage: "boom", issueStatus: "500"}, Points: points}
}

func serviceAt(f *fakeLogsTraces) *Service {
	s := NewService(f)
	s.now = func() time.Time { return coverageNow }
	return s
}

func TestSevenDayErrorsAreNotCappedAndReportWhereTheDataBegins(t *testing.T) {
	began := coverageNow.Add(-22 * time.Hour)
	f := coverageStore(began, errorSeries("orders", began.Add(5*time.Hour), 3), errorSeries("old", began, 2))
	week, _ := ParseRange("7d")
	got, err := serviceAt(f).Errors(context.Background(), demo, week)
	if err != nil {
		t.Fatal(err)
	}
	if got.Capped || f.spans[0] != 7*24*time.Hour {
		t.Fatalf("7d must be asked whole: capped=%t spans=%v", got.Capped, f.spans)
	}
	if got.CoveredFrom == nil || !got.CoveredFrom.Equal(began) {
		t.Fatalf("covered_from = %v, want %v", got.CoveredFrom, began)
	}
	for _, issue := range got.Issues {
		for _, p := range issue.Points {
			if p.T < began.Unix() {
				t.Fatalf("%s keeps a point before the data began: %v", issue.Service, p)
			}
		}
	}
	byService := map[string]Issue{}
	for _, issue := range got.Issues {
		byService[issue.Service] = issue
	}
	if !byService["old"].SinceCoverage {
		t.Errorf("an issue first counted when the data began says nothing about when it appeared: %+v", byService["old"])
	}
	if byService["orders"].SinceCoverage {
		t.Errorf("an issue that appeared later inside the measured data is genuinely new: %+v", byService["orders"])
	}
}

func TestFullyMeasuredRangeHasNoCoveredFrom(t *testing.T) {
	f := coverageStore(coverageNow.Add(-48 * time.Hour))
	day, _ := ParseRange("24h")
	got, err := serviceAt(f).Errors(context.Background(), demo, day)
	if err != nil {
		t.Fatal(err)
	}
	if got.CoveredFrom != nil || !got.measured {
		t.Fatalf("covered_from = %v measured = %t", got.CoveredFrom, got.measured)
	}
}

func TestIssueDetailAndFacetsReportCoverage(t *testing.T) {
	began := coverageNow.Add(-30 * time.Hour)
	f := coverageStore(began, errorSeries("orders", began, 4))
	s := serviceAt(f)
	week, _ := ParseRange("7d")
	detail, err := s.IssueDetailOf(context.Background(), demo, week, IssueRef{Service: "orders", Operation: "GET /", Message: "boom", HTTPStatus: "500"})
	if err != nil {
		t.Fatal(err)
	}
	if detail.CoveredFrom == nil || !detail.CoveredFrom.Equal(began) {
		t.Fatalf("issue covered_from = %v", detail.CoveredFrom)
	}
	for _, p := range detail.Issue.Points {
		if p.T < began.Unix() {
			t.Fatalf("timeline keeps a point before the data began: %v", p)
		}
	}
	if !detail.Issue.SinceCoverage || detail.Issue.Count != 4 {
		t.Errorf("issue = %+v", detail.Issue)
	}
	// With a search: the facets and analytics then come from the trace store
	// (an unfiltered one reads the span metrics, spanmetrics_fast.go).
	facets, err := s.TraceFacetsOf(context.Background(), demo, week, "service:orders")
	if err != nil {
		t.Fatal(err)
	}
	if facets.CoveredFrom == nil || !facets.CoveredFrom.Equal(began) || facets.Capped {
		t.Fatalf("facets covered_from = %v capped = %t", facets.CoveredFrom, facets.Capped)
	}
	analytics, err := s.TraceAnalyticsOf(context.Background(), demo, week, TraceAnalyticsQuery{GroupBy: "resource.service.name", Measure: "count", Query: "service:orders"})
	if err != nil {
		t.Fatal(err)
	}
	if analytics.CoveredFrom == nil || !analytics.CoveredFrom.Equal(began) {
		t.Fatalf("analytics covered_from = %v", analytics.CoveredFrom)
	}
}

func TestCoverageIsProbedOnceOnceFound(t *testing.T) {
	began := coverageNow.Add(-30 * time.Hour)
	f := coverageStore(began)
	probes := 0
	s := serviceAt(f)
	probe := func(step time.Duration) ([]Series, error) { probes++; return f.probe, nil }
	week := coverageNow.Add(-7 * 24 * time.Hour)
	for i := 0; i < 3; i++ {
		if at, _ := s.coverage("k", week, coverageNow, probe); at == nil || !at.Equal(began) {
			t.Fatalf("coverage = %v", at)
		}
	}
	// A range wholly before the data is unmeasured, not empty.
	earlier, measured := s.coverage("k", week.Add(-7*24*time.Hour), week, probe)
	if earlier == nil || measured {
		t.Fatalf("earlier window: from=%v measured=%t", earlier, measured)
	}
	// It looked further back than the first probe, so it was probed itself.
	if probes != 2 {
		t.Fatalf("probes = %d, want 2", probes)
	}
	// Nothing at all in a window is "unknown", never "covered".
	if at, measured := serviceAt(&fakeLogsTraces{}).coverage("x", week, coverageNow, func(time.Duration) ([]Series, error) { return nil, nil }); at != nil || measured {
		t.Fatalf("empty probe: %v %t", at, measured)
	}
}

func TestAnIssueSeenSinceCoverageIsNotNew(t *testing.T) {
	start, end := coverageNow.Add(-7*24*time.Hour), coverageNow
	began := end.Add(-20 * time.Hour)
	issues := []Issue{
		{ID: "since", Service: "orders", Operation: "GET /", Count: 9, FirstSeen: began, LastSeen: end.Add(-time.Hour), SinceCoverage: true},
		{ID: "fresh", Service: "orders", Operation: "POST /", Count: 9, FirstSeen: end.Add(-3 * time.Hour), LastSeen: end.Add(-time.Hour)},
	}
	got := issueFindings("orders", false, issues, nil, false, start, end)
	if len(got) != 1 || got[0].Target.ID != "fresh" {
		t.Fatalf("findings = %+v", got)
	}
}

func TestHealthDoesNotCallTheFirstMeasuredErrorNew(t *testing.T) {
	in := healthInputs()
	day, _ := ParseRange("7d")
	in.Range = day
	began := healthNow.Add(-20 * time.Hour)
	in.Errors = &Errors{CoveredFrom: &began, Issues: []Issue{
		{ID: "a", Service: "orders", Operation: "GET /", Count: 5, FirstSeen: began, SinceCoverage: true},
		{ID: "b", Service: "orders", Operation: "POST /", Count: 5, FirstSeen: healthNow.Add(-2 * time.Hour)},
	}}
	h := BuildHealth(in)
	issue := issueFor(t, h, "service", "orders")
	if len(issue.Signals) != 1 || issue.Signals[0].Ref != "b" {
		t.Fatalf("signals = %+v", issue.Signals)
	}
}

// A quiet spell is not where the store begins: a probe over the last hour
// that starts inside a 30-minute gap must not cut a day's range down to the
// end of that gap (Demo Shop on dev, 2026-11-17: 24 h showed 30 minutes).
func TestAQuietSpellDoesNotCutALongerRange(t *testing.T) {
	gapFrom, gapTo := coverageNow.Add(-70*time.Minute), coverageNow.Add(-40*time.Minute)
	probe := func(start time.Time) func(time.Duration) ([]Series, error) {
		return func(step time.Duration) ([]Series, error) {
			points := []Point{}
			for at := start; at.Before(coverageNow); at = at.Add(step) {
				v := 1.0
				if !at.Before(gapFrom) && at.Before(gapTo) {
					v = 0
				}
				points = append(points, Point{T: at.Unix(), V: v})
			}
			return []Series{{Points: points}}, nil
		}
	}
	s := serviceAt(&fakeLogsTraces{})
	hour := coverageNow.Add(-time.Hour)
	if at, _ := s.coverage("k", hour, coverageNow, probe(hour)); at == nil {
		t.Fatal("the hour starts in the gap, so its data begins later")
	}
	day := coverageNow.Add(-24 * time.Hour)
	if at, measured := s.coverage("k", day, coverageNow, probe(day)); at != nil || !measured {
		t.Fatalf("day: from=%v measured=%t, want the whole day covered", at, measured)
	}
	// The day's probe found data before the gap: the hour is answered again, not from the stale "begins".
	if at, _ := s.coverage("k", coverageNow.Add(-6*time.Hour), coverageNow, probe(coverageNow.Add(-6*time.Hour))); at != nil {
		t.Fatalf("6 h: from=%v, want covered", at)
	}
}
