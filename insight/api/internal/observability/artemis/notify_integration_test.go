package artemis

import (
	"context"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

func TestIntegrationHeldRowsAreNeverClaimedAndDuplicatesAreCoalesced(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	t.Cleanup(func() { db.Close() })
	store := NewSQLAdapter(db)
	ctx := context.Background()
	cluster := "notify-test-" + t.Name()
	t.Cleanup(func() {
		_, _ = db.ExecContext(ctx, "DELETE FROM observability.observability_notify_outbox WHERE cluster = $1", cluster)
		_, _ = db.ExecContext(ctx, "DELETE FROM observability.observability_notify_settings")
	})
	if s, err := store.NotifySettings(ctx); err != nil || s.Enabled {
		t.Fatalf("default settings = %+v, %v", s, err)
	}
	row := func(status, group string) NotifyOutboxRow {
		return NotifyOutboxRow{EventID: "e", MonitorID: 1, Monitor: "m", Group: group, Cluster: cluster, Project: "p", Team: "t", Channel: NotifyGroup,
			Recipient: "19:x", Severity: MonitorWarn, Title: "t", Body: "b", Status: status, DedupeKey: hashText(group)}
	}
	now := time.Now()
	if err := store.EnqueueNotifications(ctx, []NotifyOutboxRow{row(NotifyHeld, "a"), row(NotifyHeld, "a"), row(NotifyPending, "b")}, now.Add(-time.Minute)); err != nil {
		t.Fatal(err)
	}
	claimed, err := store.ClaimPendingNotifications(ctx, now, 50)
	if err != nil {
		t.Fatal(err)
	}
	for _, c := range claimed {
		if c.Cluster == cluster && c.Group != "b" {
			t.Fatalf("a held row was claimed: %+v", c)
		}
	}
	list, _ := store.NotifyOutbox(ctx, 100)
	held := 0
	for _, r := range list {
		if r.Cluster == cluster && r.Status == NotifyHeld {
			held++
		}
	}
	if held != 1 {
		t.Fatalf("held rows = %d, want 1 (the duplicate is coalesced)", held)
	}
	if _, err := store.SetNotifyEnabled(ctx, true, "ana"); err != nil {
		t.Fatal(err)
	}
	if again, _ := store.ClaimPendingNotifications(ctx, now.Add(time.Hour), 50); len(again) > 0 {
		for _, c := range again {
			if c.Cluster == cluster && c.Status != NotifyPending {
				t.Fatalf("claimed %+v", c)
			}
		}
	}
}
