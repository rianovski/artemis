package artemis

import (
	"strings"
	"testing"
	"time"
)

func TestRepeatedCallsBecomeFindingsOnceJoined(t *testing.T) {
	s := NewService(breakdownFixture())
	rps := 2.0
	endpoints := []EndpointRow{{Name: "server root", RPS: &rps}, {Name: "poll", RPS: &rps, LongPoll: true}}
	// Nothing joined yet: no finding, and the join starts in the background.
	if got := s.repeatedCallFindings(demo, "orders", endpoints, Live); len(got) != 0 {
		t.Fatalf("findings before a join = %+v", got)
	}
	deadline := time.Now().Add(5 * time.Second)
	for {
		if s.cachedBreakdown(breakdownKey(demo, "orders", "server root", s.endOf(Live))) != nil {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("the background join never finished")
		}
		time.Sleep(10 * time.Millisecond)
	}
	got := s.repeatedCallFindings(demo, "orders", endpoints, Live)
	if len(got) != 1 {
		t.Fatalf("findings = %+v", got)
	}
	f := got[0]
	if f.Kind != "n_plus_one" || f.Severity != "warning" || f.Target.Name != "server root" || f.Trace == nil || f.Trace.ID != rootTrace {
		t.Errorf("finding = %+v", f)
	}
	if !strings.Contains(f.Evidence, "1 of 1 joined requests") || !strings.Contains(f.Evidence, "6 times, 240 ms") {
		t.Errorf("evidence = %q", f.Evidence)
	}
}

func TestRepeatedFindingSeverity(t *testing.T) {
	b := &RequestBreakdown{Joined: 10}
	small := repeatedFinding(b, "GET /a", RepeatedCall{Name: "GET", Kind: "http", System: "pricing", Requests: 1, MaxCalls: 5, MaxTotalMs: 20, Example: "x"})
	if small.Severity != "info" || small.Kind != "repeated_call" || !strings.Contains(small.Detail, "GET on pricing") {
		t.Errorf("small = %+v", small)
	}
	common := repeatedFinding(b, "GET /a", RepeatedCall{Name: "GET", Kind: "http", Requests: 5, MaxCalls: 5, MaxTotalMs: 20, Example: "x"})
	if common.Severity != "warning" {
		t.Errorf("most requests repeat it: %+v", common)
	}
}
