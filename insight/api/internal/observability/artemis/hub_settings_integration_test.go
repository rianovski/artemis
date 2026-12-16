package artemis

import (
	"context"
	"testing"

	"artemis-insight/internal/observability/pgtesting"
)

func TestHubSettingsRevisionsAndCheckIn(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	if _, err := db.ExecContext(ctx, `DELETE FROM observability.observability_hub_settings`); err != nil {
		store.ensureSchema(ctx)
	}

	state, err := store.HubSettings(ctx)
	if err != nil || state.Revision != 0 || state.Settings.Guards["tempo"] != DefaultHubGuard {
		t.Fatalf("fresh = %+v %v", state, err)
	}
	// Before anyone changes anything the controller is told revision 0: keep the chart's values.
	answer, err := store.HubCheckIn(ctx, HubControlReport{Message: "started"})
	if err != nil || answer.Revision != 0 || answer.Guards["pyroscope"] != DefaultHubGuard {
		t.Fatalf("first check-in = %+v %v", answer, err)
	}

	tempo := HubGuardSettings{Enabled: true, HighPercent: 90, LowPercent: 80, MinAgeMinutes: 120}
	saved, err := store.SetHubSettings(ctx, HubSettings{Guards: map[string]HubGuardSettings{"tempo": tempo}}, "admin")
	if err != nil || saved.Revision != 1 || saved.Settings.Guards["tempo"] != tempo || saved.Settings.Guards["pyroscope"] != DefaultHubGuard || saved.ChangedBy != "admin" {
		t.Fatalf("saved = %+v %v", saved, err)
	}
	if _, err := store.SetHubSettings(ctx, HubSettings{Guards: map[string]HubGuardSettings{"tempo": {HighPercent: 99}}}, "admin"); err == nil {
		t.Fatal("invalid settings saved")
	}
	saved, err = store.SetHubSettings(ctx, HubSettings{Guards: map[string]HubGuardSettings{"pyroscope": {HighPercent: 80, LowPercent: 70, MinAgeMinutes: 60}}}, "admin")
	if err != nil || saved.Revision != 2 {
		t.Fatalf("second save = %+v %v", saved, err)
	}

	answer, err = store.HubCheckIn(ctx, HubControlReport{AppliedRevision: 1, Message: "applied revision 1"})
	if err != nil || answer.Revision != 2 || answer.Guards["pyroscope"].Enabled {
		t.Fatalf("check-in = %+v %v", answer, err)
	}
	state, err = store.HubSettings(ctx)
	if err != nil || state.AppliedRevision != 1 || state.Message != "applied revision 1" || state.LastSeenAt == nil || state.Revision != 2 {
		t.Fatalf("after check-in = %+v %v", state, err)
	}
	// The controller reports its volumes; a size is checked against them and
	// sent only while the volume is smaller.
	answer, err = store.HubCheckIn(ctx, HubControlReport{AppliedRevision: 2, Volumes: []HubClaim{
		{Name: "unified-tempo-data", Store: "tempo", CapacityGiB: 100, RequestedGiB: 100, MaxGrowthGiB: 40, Replicas: 2, Expandable: true},
	}})
	if err != nil || len(answer.VolumeGiB) != 0 || answer.RetentionHours["logs"] != 360 {
		t.Fatalf("volume check-in = %+v %v", answer, err)
	}
	if _, err := store.SetHubSettings(ctx, HubSettings{VolumeGiB: map[string]int{"unified-tempo-data": 200}}, "admin"); err == nil {
		t.Fatal("growth beyond the disks saved")
	}
	saved, err = store.SetHubSettings(ctx, HubSettings{RetentionHours: map[string]int{"logs": 168}, VolumeGiB: map[string]int{"unified-tempo-data": 120}}, "admin")
	if err != nil || saved.Settings.RetentionHours["logs"] != 168 || saved.Settings.VolumeGiB["unified-tempo-data"] != 120 || len(saved.Volumes) != 1 {
		t.Fatalf("volume save = %+v %v", saved, err)
	}
	answer, err = store.HubCheckIn(ctx, HubControlReport{AppliedRevision: 3})
	if err != nil || answer.VolumeGiB["unified-tempo-data"] != 120 || answer.RetentionHours["logs"] != 168 {
		t.Fatalf("growth answer = %+v %v", answer, err)
	}
	// Once the volume has grown, nothing more is asked; an old controller's
	// report without volumes keeps the list.
	answer, err = store.HubCheckIn(ctx, HubControlReport{AppliedRevision: 3, Volumes: []HubClaim{{Name: "unified-tempo-data", CapacityGiB: 120, RequestedGiB: 120, Expandable: true}}})
	if err != nil || len(answer.VolumeGiB) != 0 {
		t.Fatalf("after growth = %+v %v", answer, err)
	}
	if _, err := store.HubCheckIn(ctx, HubControlReport{AppliedRevision: 3}); err != nil {
		t.Fatal(err)
	}
	if state, err = store.HubSettings(ctx); err != nil || len(state.Volumes) != 1 || state.Volumes[0].CapacityGiB != 120 {
		t.Fatalf("kept volumes = %+v %v", state.Volumes, err)
	}

	var audited int
	if err := db.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.audit_events WHERE domain = 'artemis-hub'`).Scan(&audited); err != nil || audited != 3 {
		t.Fatalf("audited = %d %v", audited, err)
	}
}
