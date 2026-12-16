package artemis

import (
	"testing"
	"time"
)

func TestMarkGapStart(t *testing.T) {
	start := time.Date(2026, 11, 17, 12, 48, 0, 0, time.UTC)
	step := time.Minute
	resume := start.Add(30 * time.Minute)
	issues := []Issue{{FirstSeen: resume}, {FirstSeen: resume}, {FirstSeen: resume.Add(step)}, {FirstSeen: resume.Add(10 * step)}}
	markGapStart(issues, start, step)
	for i, want := range []bool{true, true, true, false} {
		if issues[i].SinceCoverage != want {
			t.Errorf("issue %d SinceCoverage = %v, want %v", i, issues[i].SinceCoverage, want)
		}
	}
	two := []Issue{{FirstSeen: resume}, {FirstSeen: resume}}
	markGapStart(two, start, step)
	if two[0].SinceCoverage {
		t.Error("two issues starting together are still new")
	}
	early := []Issue{{FirstSeen: start}, {FirstSeen: start}, {FirstSeen: start}}
	markGapStart(early, start, step)
	if early[0].SinceCoverage {
		t.Error("issues from the range start are left to coverage")
	}
}
