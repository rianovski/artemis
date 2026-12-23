package artemis

import (
	"strings"
	"testing"
	"time"
)

// The status stage reads every line, so a count has it only when a level is
// asked for.
func TestLogCountsReadLinesOnlyForLevels(t *testing.T) {
	for _, c := range []struct {
		name  string
		f     LogFilter
		by    string
		stage bool
	}{
		{"by service", LogFilter{}, "service_name", false},
		{"text by pod", LogFilter{Text: "timeout"}, "pod", false},
		{"one trace", LogFilter{TraceID: "0af7651916cd43dd8448eb211c80319c"}, "", false},
		{"by level", LogFilter{}, "detected_level", true},
		{"errors by service", LogFilter{Level: "error"}, "service_name", true},
		{"level in the search", LogFilter{Query: "level:error"}, "service_name", true},
	} {
		got := logSelectorBy(demo, c.f, c.by)
		if strings.Contains(got, "status_class") != c.stage {
			t.Errorf("%s: status stage = %v, want %v: %s", c.name, !c.stage, c.stage, got)
		}
		if c.f.Text != "" && !strings.Contains(got, `|= "timeout"`) || c.f.TraceID != "" && !strings.Contains(got, "| trace_id=") {
			t.Errorf("%s lost its filter: %s", c.name, got)
		}
	}
	// The rows still get their level from the status they name.
	lines := toLines([]LogStream{{Labels: map[string]string{"detected_level": "info"}, Lines: []LogEntry{{Line: `done status=404`}, {Line: `{"status":502}`}, {Line: `ok`}}}})
	levels := map[string]int{}
	for _, l := range lines {
		levels[l.Level]++
	}
	if levels["warn"] != 1 || levels["error"] != 1 || levels["info"] != 1 {
		t.Errorf("levels = %v", levels)
	}
}

func TestRestartsOverAWeekAreADifference(t *testing.T) {
	week := restartsOver(demo, 7*24*time.Hour)
	for _, want := range []string{"offset 168h", "clamp_min(", "kube_pod_created", "> time() - 604800"} {
		if !strings.Contains(week, want) {
			t.Errorf("no %q in %s", want, week)
		}
	}
	if strings.Contains(week, "[168h]") {
		t.Errorf("reads every sample of the week: %s", week)
	}
	if short := restartsOver(demo, 15*time.Minute); !strings.HasPrefix(short, "increase(") {
		t.Errorf("an alert's window: %s", short)
	}
}
