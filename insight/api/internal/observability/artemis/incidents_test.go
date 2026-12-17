package artemis

import (
	"errors"
	"strings"
	"testing"
	"time"
)

func strPtr(s string) *string { return &s }

func TestNewIncidentTrimsAndOpens(t *testing.T) {
	now := time.Date(2026, 12, 17, 3, 0, 0, 0, time.UTC)
	in, err := NewIncident(Incident{Title: "  checkout: 5xx  ", Service: " checkout ", Severity: "high", Assignee: " dana ", Summary: "errors\n", IssueID: "abc"}, "rian", now)
	if err != nil {
		t.Fatal(err)
	}
	if in.Title != "checkout: 5xx" || in.Service != "checkout" || in.Assignee != "dana" || in.Status != "open" || in.CreatedBy != "rian" {
		t.Fatalf("unexpected incident %+v", in)
	}
	if len(in.Timeline) != 2 || in.Timeline[0].Kind != "opened" || in.Timeline[1].Kind != "assigned" || in.Timeline[1].Text != "dana" {
		t.Fatalf("unexpected timeline %+v", in.Timeline)
	}
}

func TestNewIncidentRejectsBadInput(t *testing.T) {
	now := time.Now()
	for name, in := range map[string]Incident{
		"no title":     {Title: "  ", Severity: "high"},
		"bad severity": {Title: "x", Severity: "urgent"},
		"long title":   {Title: strings.Repeat("x", 256), Severity: "low"},
		"long summary": {Title: "x", Severity: "low", Summary: strings.Repeat("x", 4001)},
	} {
		if _, err := NewIncident(in, "rian", now); !errors.Is(err, ErrInvalidIncident) {
			t.Errorf("%s: want ErrInvalidIncident, got %v", name, err)
		}
	}
}

func TestIncidentLifecycle(t *testing.T) {
	start := time.Date(2026, 12, 17, 3, 0, 0, 0, time.UTC)
	in, _ := NewIncident(Incident{Title: "db slow", Severity: "medium"}, "rian", start)

	// Acknowledging takes it: the person who acknowledges becomes the assignee.
	if err := ApplyIncidentChange(&in, IncidentChange{Status: strPtr("acknowledged")}, "dana", start.Add(4*time.Minute)); err != nil {
		t.Fatal(err)
	}
	if in.Status != "acknowledged" || in.Assignee != "dana" || in.AcknowledgedAt == nil || !in.AcknowledgedAt.Equal(start.Add(4*time.Minute)) {
		t.Fatalf("after ack: %+v", in)
	}
	// The same change again changes nothing and is refused.
	if err := ApplyIncidentChange(&in, IncidentChange{Status: strPtr("acknowledged")}, "dana", start.Add(5*time.Minute)); !errors.Is(err, ErrInvalidIncident) {
		t.Fatalf("repeat ack: want ErrInvalidIncident, got %v", err)
	}
	if err := ApplyIncidentChange(&in, IncidentChange{Severity: strPtr("critical"), Note: "spreading to orders"}, "dana", start.Add(6*time.Minute)); err != nil {
		t.Fatal(err)
	}
	if err := ApplyIncidentChange(&in, IncidentChange{Status: strPtr("resolved")}, "dana", start.Add(30*time.Minute)); err != nil {
		t.Fatal(err)
	}
	if in.Status != "resolved" || in.ResolvedAt == nil || in.Severity != "critical" {
		t.Fatalf("after resolve: %+v", in)
	}
	// Reopening clears the resolution but keeps when it was first taken.
	if err := ApplyIncidentChange(&in, IncidentChange{Status: strPtr("open")}, "rian", start.Add(40*time.Minute)); err != nil {
		t.Fatal(err)
	}
	if in.ResolvedAt != nil || in.AcknowledgedAt == nil {
		t.Fatalf("after reopen: %+v", in)
	}
	kinds := []string{}
	for _, e := range in.Timeline {
		kinds = append(kinds, e.Kind)
	}
	if got := strings.Join(kinds, ","); got != "opened,assigned,acknowledged,severity,note,resolved,reopened" {
		t.Fatalf("timeline kinds %s", got)
	}
}

func TestResolveWithoutAcknowledgeCountsAsTaken(t *testing.T) {
	start := time.Date(2026, 12, 17, 3, 0, 0, 0, time.UTC)
	in, _ := NewIncident(Incident{Title: "x", Severity: "low"}, "rian", start)
	if err := ApplyIncidentChange(&in, IncidentChange{Status: strPtr("resolved")}, "rian", start.Add(time.Minute)); err != nil {
		t.Fatal(err)
	}
	if in.AcknowledgedAt == nil || !in.AcknowledgedAt.Equal(*in.ResolvedAt) {
		t.Fatalf("want acknowledged at resolve time, got %+v", in)
	}
}

func TestIncidentChangeRejectsUnknownStatusAndAckOfResolved(t *testing.T) {
	now := time.Now()
	in, _ := NewIncident(Incident{Title: "x", Severity: "low"}, "rian", now)
	if err := ApplyIncidentChange(&in, IncidentChange{Status: strPtr("closed")}, "rian", now); !errors.Is(err, ErrInvalidIncident) {
		t.Fatalf("want ErrInvalidIncident, got %v", err)
	}
	_ = ApplyIncidentChange(&in, IncidentChange{Status: strPtr("resolved")}, "rian", now)
	if err := ApplyIncidentChange(&in, IncidentChange{Status: strPtr("acknowledged")}, "rian", now); !errors.Is(err, ErrInvalidIncident) {
		t.Fatalf("ack of resolved: want ErrInvalidIncident, got %v", err)
	}
}
