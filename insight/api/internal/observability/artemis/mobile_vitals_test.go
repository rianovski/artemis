package artemis

import (
	"context"
	"math"
	"strings"
	"testing"
)

func TestMobileVitalBands(t *testing.T) {
	cold, _ := mobileVitalByKey("ttid_cold")
	for _, tc := range []struct {
		value float64
		want  string
	}{{1500, "good"}, {2000, "good"}, {2001, "needs_work"}, {5000, "poor"}} {
		v := tc.value
		if got := cold.rate(&v); got != tc.want {
			t.Errorf("cold start %v = %q, want %q", v, got, tc.want)
		}
	}
	if cold.rate(nil) != "" {
		t.Error("no value has no rating")
	}
	memory, _ := mobileVitalByKey("memory")
	if v := 900.0; memory.rate(&v) != "" || memory.hasPoor() {
		t.Error("memory has no band")
	}
	seen := map[string]bool{}
	for _, def := range MobileVitalDefs() {
		if seen[def.Key] {
			t.Errorf("vital %s twice", def.Key)
		}
		seen[def.Key] = true
		if def.Good != nil && def.Poor != nil && *def.Good >= *def.Poor {
			t.Errorf("%s: good %v must be under poor %v", def.Key, *def.Good, *def.Poor)
		}
		if def.hasPoor() != (def.Poor != nil) {
			t.Errorf("%s: a band needs a poor event", def.Key)
		}
	}
}

func TestMobileVitalQueries(t *testing.T) {
	q := vitalQueries{m: mobileQueries{sel: `{cluster="mobile",project="demo",source="mobile"}`}}
	cold, _ := mobileVitalByKey("ttid_cold")
	got := q.quantile(cold, "app_version", "1h")
	want := `quantile_over_time(0.75, {cluster="mobile",project="demo",source="mobile"} | kind="app_start" | kind!="replay" | logfmt app_version, duration_ms, start_type | start_type="cold" | unwrap duration_ms | __error__="" [1h]) by (app_version)`
	if got != want {
		t.Errorf("quantile:\n got %s\nwant %s", got, want)
	}
	if got := q.sum("screen", "frames_slow", "", "1h"); got != `sum (sum_over_time({cluster="mobile",project="demo",source="mobile"} | kind="screen" | kind!="replay" | logfmt frames_slow | unwrap frames_slow | __error__="" [1h]))` {
		t.Errorf("sum: %s", got)
	}
}

func TestAnAppsOwnBandsReplaceTheDefaults(t *testing.T) {
	defs := vitalsFor(map[string]MobileVitalBand{"ttid_cold": {Poor: floatPtr(3000)}, "slow_frames": {Good: floatPtr(2), Poor: floatPtr(10)}})
	cold, _ := vitalIn(defs, "ttid_cold")
	if !cold.Custom || *cold.Good != 2000 || *cold.Poor != 3000 || cold.poorFilter != "duration_ms >= 3000" || cold.PoorEvent != "a cold start of 3 s or more" {
		t.Fatalf("cold = %+v", cold)
	}
	if v := 3500.0; cold.rate(&v) != "poor" {
		t.Error("3.5 s is poor under the app's band")
	}
	slow, _ := vitalIn(defs, "slow_frames")
	if *slow.Poor != 10 || slow.poorFilter != "frames_slow >= 30" {
		t.Errorf("a ratio's poor events stay per screen view: %+v", slow)
	}
	if warm, _ := vitalIn(defs, "ttid_warm"); warm.Custom {
		t.Error("an untouched vital keeps its default")
	}
	if def, _ := mobileVitalByKey("ttid_cold"); *def.Poor != 5000 || def.Custom {
		t.Error("the default table was changed")
	}
	if durationText(800) != "800 ms" || durationText(1500) != "1.5 s" {
		t.Error(durationText(800), durationText(1500))
	}
}

func TestVitalBandsAreChecked(t *testing.T) {
	ok := func(b map[string]MobileVitalBand) (MobileSettings, error) {
		return CleanMobileSettings(ProjectMobile, MobileSettings{VitalBands: b})
	}
	for name, bad := range map[string]map[string]MobileVitalBand{
		"unknown vital":        {"fps": {Poor: floatPtr(1)}},
		"vital without a band": {"memory": {Poor: floatPtr(500)}},
		"good over the poor":   {"ttid_cold": {Good: floatPtr(6000)}},
		"good equal to poor":   {"ttid_cold": {Good: floatPtr(3000), Poor: floatPtr(3000)}},
		"negative":             {"ttid_cold": {Poor: floatPtr(-1)}},
		"percent over 100":     {"slow_frames": {Poor: floatPtr(120)}},
		"not a number":         {"ttid_cold": {Poor: floatPtr(math.NaN())}},
	} {
		if _, err := ok(bad); err == nil {
			t.Errorf("%s was accepted", name)
		}
	}
	got, err := ok(map[string]MobileVitalBand{"ttid_cold": {Good: floatPtr(2000), Poor: floatPtr(3000)}, "ttfd": {Poor: floatPtr(5000)}})
	if err != nil || len(got.VitalBands) != 1 || got.VitalBands["ttid_cold"].Good != nil || *got.VitalBands["ttid_cold"].Poor != 3000 {
		t.Fatalf("a value equal to the default is not kept: %+v %v", got.VitalBands, err)
	}
	if _, err := CleanMobileSettings(ProjectWeb, MobileSettings{VitalBands: map[string]MobileVitalBand{"ttid_cold": {Poor: floatPtr(3000)}}}); err == nil {
		t.Error("a web project has no mobile vitals")
	}
}

func TestTheVitalPagesUseTheAppsBands(t *testing.T) {
	f := &fakeLogsTraces{}
	settings := fakeMobileSettings{"orders": {VitalBands: map[string]MobileVitalBand{"ttid_cold": {Poor: floatPtr(3000)}}}}
	s := NewService(f).WithMobileSettings(settings)
	r, _ := ParseRange("1h")
	got, err := s.MobileVitalOf(context.Background(), demo, r, RumFilter{App: "orders"}, "ttid_cold")
	if err != nil {
		t.Fatal(err)
	}
	if *got.Vital.Poor != 3000 || !got.Vital.Custom {
		t.Fatalf("vital = %+v", got.Vital)
	}
	joined := strings.Join(f.logQL, "\n")
	if !strings.Contains(joined, "duration_ms >= 3000") || strings.Contains(joined, "duration_ms >= 5000") {
		t.Fatalf("poor events do not follow the app's band:\n%s", joined)
	}
	other, err := s.MobileSummaryOf(context.Background(), demo, r, RumFilter{App: "billing"})
	if err != nil || *other.Vitals[0].Poor != 5000 {
		t.Fatalf("another app keeps the defaults: %v", err)
	}
}
