package artemis

import "testing"

func TestNamedByPodKeepsEachPodsOwnLine(t *testing.T) {
	// Arrive unsorted: named() sorts, and the name must travel with its points.
	in := []Series{
		{Labels: map[string]string{"namespace": "b", "pod": "web-2"}, Points: []Point{{T: 1, V: 2}}},
		{Labels: map[string]string{"namespace": "a", "pod": "api-1"}, Points: []Point{{T: 1, V: 1}}},
	}
	out := namedByPod(in)
	if len(out) != 2 || out[0].Name != "a/api-1" || out[0].Points[0].V != 1 || out[1].Name != "b/web-2" || out[1].Points[0].V != 2 {
		t.Fatalf("pods got each other's lines: %+v", out)
	}
}

func TestTopSeriesRanksByMeanOverTheRange(t *testing.T) {
	line := func(pod string, vs ...float64) Series {
		s := Series{Labels: map[string]string{"pod": pod}}
		for i, v := range vs {
			s.Points = append(s.Points, Point{T: int64(i), V: v})
		}
		return s
	}
	// "spike" tops one step only; "steady" is busier over the range.
	got := topSeries([]Series{line("idle", 0, 0, 0), line("spike", 9, 0, 0), line("steady", 4, 4, 4)}, 2)
	if len(got) != 2 || got[0].Labels["pod"] != "steady" || got[1].Labels["pod"] != "spike" {
		t.Fatalf("top by mean: %+v", got)
	}
	if len(got[0].Points) != 3 {
		t.Fatalf("a kept series keeps every point: %+v", got[0])
	}
	if n := len(topSeries([]Series{line("one", 1)}, 5)); n != 1 {
		t.Fatalf("fewer than n stay as they are: %d", n)
	}
}

func TestOneImageTakesTheUnversionedTraffic(t *testing.T) {
	f := func(v float64) *float64 { return &v }
	span := []VersionRow{
		{Service: "orders", Version: "(no version)", Requests: f(100), ErrorPct: f(2), P95Ms: f(80)},
		{Service: "cart", Version: "(no version)", Requests: f(50)},
	}
	image := map[string][]VersionRow{
		"orders": {{Service: "orders", Version: "sha256:aaaa1111", Source: "image"}},
		"cart":   {{Service: "cart", Version: "sha256:bbbb", Source: "image"}, {Service: "cart", Version: "sha256:cccc", Source: "image"}},
	}
	got := map[string]VersionRow{}
	for _, row := range mergeImageVersions(span, image) {
		got[row.Version] = row
	}
	if o := got["sha256:aaaa1111"]; o.Requests == nil || *o.Requests != 100 || *o.ErrorPct != 2 || *o.P95Ms != 80 {
		t.Fatalf("the one image should carry the spans' numbers: %+v", o)
	}
	if c := got["sha256:bbbb"]; c.Requests != nil {
		t.Fatalf("two images cannot split the requests: %+v", c)
	}
	lines := nameImageTraffic([]NamedSeries{{Name: "orders (no version)"}, {Name: "cart (no version)"}, {Name: "web (no version)"}}, image)
	if lines[0].Name != "orders sha256:aaaa1111" || lines[1].Name != "cart (all versions)" || lines[2].Name != "web (no version)" {
		t.Fatalf("traffic names: %+v", lines)
	}
}
