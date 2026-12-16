package artemis

import (
	"context"
	"errors"
	"testing"
)

// A refused week-before comparison leaves the page standing, and says so;
// any other refused read still fails it.
func TestSecurityStandsWhenTheWeekBeforeIsTooLarge(t *testing.T) {
	r, _ := ParseRange("1h")
	f := &fakeQuerier{instant: []rule{{contains: "unless on (cluster, namespace, node, workload, binary)", err: errors.New("status 422 execution: query exceeds storage limits")}}}
	got, err := NewService(f).Security(context.Background(), demo, r)
	if err != nil {
		t.Fatalf("the optional read failed the page: %v", err)
	}
	if !got.RuntimeNewMissing {
		t.Fatal("the page does not say the New marks are missing")
	}
	f = &fakeQuerier{instant: []rule{{contains: "artemis_posture_control_failed", err: errors.New("boom")}}}
	if _, err := NewService(f).Security(context.Background(), demo, r); err == nil {
		t.Fatal("a needed read failed and the page still answered")
	}
}
