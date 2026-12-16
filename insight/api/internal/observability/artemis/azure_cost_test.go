package artemis

import (
	"context"
	"errors"
	"testing"
	"time"
)

func TestAzureCostSumsPerResourceType(t *testing.T) {
	got := BuildAzureCost([]AzureServiceCost{
		{Service: "SQL Database", Subscription: "B", Recent: 10, Previous: 5},
		{Service: "SQL Database", Subscription: "A", Recent: 30, Previous: 20},
		{Service: "SQL Database", Subscription: "Gone", Recent: 0, Previous: 7},
		{Service: "Bandwidth", Subscription: "A", Recent: 99},
	}, "2026-11-01")
	if len(got.Kinds) != 1 || got.Kinds[0].Kind != "sql" || got.Kinds[0].Recent != 40 || got.Kinds[0].Previous != 32 {
		t.Fatalf("kinds = %+v", got.Kinds)
	}
	subs := got.Kinds[0].Subscriptions
	if len(subs) != 2 || subs[0].Name != "A" || subs[1].Name != "B" {
		t.Fatalf("subscriptions = %+v", subs)
	}
}

func TestAzureCostReaderKeepsOneReadForItsLifetime(t *testing.T) {
	calls := 0
	var fail error
	now := time.Date(2026, 11, 2, 0, 0, 0, 0, time.UTC)
	r := NewAzureCostReader(func(context.Context) ([]AzureServiceCost, string, error) {
		calls++
		return nil, "2026-11-01", fail
	})
	r.now = func() time.Time { return now }
	r.AzureCost(context.Background())
	r.AzureCost(context.Background())
	if calls != 1 {
		t.Fatalf("calls = %d", calls)
	}
	now = now.Add(11 * time.Minute)
	fail = errors.New("down")
	if _, err := r.AzureCost(context.Background()); err == nil || calls != 2 {
		t.Fatalf("err = %v, calls = %d", err, calls)
	}
}
