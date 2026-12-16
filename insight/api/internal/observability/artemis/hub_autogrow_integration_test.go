package artemis

import (
	"context"
	"testing"

	"artemis-insight/internal/observability/pgtesting"
)

// A check-in grows a volume set to grow once it passes its mark: the saved
// size rises (audited), the answer asks the controller for it, and nothing
// more is asked until the volume has grown and passes the mark again.
func TestHubAutoGrowCheckIn(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	const gib = 1 << 30
	used := 0.85
	capacity := 49.0
	store := NewSQLAdapter(db).WithHubUsage(func(context.Context) (map[string]HubVolumeUse, error) {
		return map[string]HubVolumeUse{"data-artemis-vmstorage-0": {UsedBytes: used * capacity * gib, CapacityBytes: capacity * gib}}, nil
	})
	store.ensureSchema(ctx)
	// Other tests count the hub's audit rows: leave none behind.
	t.Cleanup(func() {
		_, _ = db.ExecContext(context.Background(), `DELETE FROM observability.audit_events WHERE domain = 'artemis-hub'; DELETE FROM observability.observability_hub_settings`)
	})
	if _, err := db.ExecContext(ctx, `DELETE FROM observability.observability_hub_settings; DELETE FROM observability.audit_events WHERE action = 'auto-grow'`); err != nil {
		t.Fatal(err)
	}
	report := func(capacityGiB, requestedGiB int) HubControlReport {
		return HubControlReport{Volumes: []HubClaim{{Name: "data-artemis-vmstorage-0", CapacityGiB: capacityGiB, RequestedGiB: requestedGiB, MaxGrowthGiB: 100, Expandable: true}}}
	}
	if _, err := store.HubCheckIn(ctx, report(50, 50)); err != nil {
		t.Fatal(err)
	}
	// 85% is past the mark, but nothing grows before anyone saves auto-grow.
	saved, err := store.SetHubSettings(ctx, HubSettings{AutoGrow: map[string]HubAutoGrow{"data-artemis-vmstorage-0": {AtPercent: 80, StepGiB: 10, MaxGiB: 70}}}, "admin")
	if err != nil || saved.Settings.AutoGrow["data-artemis-vmstorage-0"].MaxGiB != 70 {
		t.Fatalf("save = %+v %v", saved, err)
	}

	answer, err := store.HubCheckIn(ctx, report(50, 50))
	if err != nil || answer.VolumeGiB["data-artemis-vmstorage-0"] != 60 {
		t.Fatalf("first growth = %+v %v", answer.VolumeGiB, err)
	}
	state, _ := store.HubSettings(ctx)
	if state.Settings.VolumeGiB["data-artemis-vmstorage-0"] != 60 || state.Settings.AutoGrow["data-artemis-vmstorage-0"].StepGiB != 10 {
		t.Fatalf("saved after growth = %+v", state.Settings)
	}
	var audited int
	if err := db.QueryRowContext(ctx, `SELECT count(*) FROM observability.audit_events WHERE action = 'auto-grow' AND entity_id = 'data-artemis-vmstorage-0'`).Scan(&audited); err != nil || audited != 1 {
		t.Fatalf("audit = %d %v", audited, err)
	}
	// The controller has asked for 60 GiB, Longhorn is still growing it: nothing more.
	answer, err = store.HubCheckIn(ctx, report(50, 60))
	if err != nil || answer.VolumeGiB["data-artemis-vmstorage-0"] != 0 {
		t.Fatalf("while growing = %+v %v", answer.VolumeGiB, err)
	}
	// Grown, but the kubelet still shows the old filesystem at 85%: nothing more.
	answer, err = store.HubCheckIn(ctx, report(60, 60))
	if err != nil || len(answer.VolumeGiB) != 0 {
		t.Fatalf("stale kubelet = %+v %v", answer.VolumeGiB, err)
	}
	// The filesystem caught up and fills again: one more step, capped at 70.
	capacity, used = 59, 0.9
	if answer, err = store.HubCheckIn(ctx, report(60, 60)); err != nil || answer.VolumeGiB["data-artemis-vmstorage-0"] != 70 {
		t.Fatalf("second growth = %+v %v", answer.VolumeGiB, err)
	}
	capacity = 69
	if answer, err = store.HubCheckIn(ctx, report(70, 70)); err != nil || len(answer.VolumeGiB) != 0 {
		t.Fatalf("at the cap = %+v %v", answer.VolumeGiB, err)
	}
	if err := db.QueryRowContext(ctx, `SELECT count(*) FROM observability.audit_events WHERE action = 'auto-grow'`).Scan(&audited); err != nil || audited != 2 {
		t.Fatalf("audit = %d %v", audited, err)
	}
}
