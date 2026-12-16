package artemis

import (
	"context"
	"errors"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

func TestIntegrationSiemRulesSettingsAndSeen(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	t.Cleanup(func() { db.Close() })
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	store.ensureSchema(ctx)
	ws := Workspace{Cluster: "siem-rules-test", Project: "shop"}
	other := Workspace{Cluster: "siem-rules-test", Project: "blog"}
	t.Cleanup(func() {
		_, _ = db.ExecContext(ctx, `DELETE FROM observability.observability_siem_rules WHERE cluster = $1`, ws.Cluster)
		_, _ = db.ExecContext(ctx, `DELETE FROM observability.observability_siem_rule_settings WHERE cluster = $1`, ws.Cluster)
		_, _ = db.ExecContext(ctx, `DELETE FROM observability.observability_siem_seen WHERE rule = 'ZZ-001'`)
		_, _ = db.ExecContext(ctx, `DELETE FROM observability.observability_siem_rule_state WHERE rule = 'ZZ-001'`)
		_, _ = db.ExecContext(ctx, `DELETE FROM observability.observability_siem_signals WHERE cluster = $1`, ws.Cluster)
	})

	// A custom rule is the workspace's: another workspace cannot change it.
	draft := SiemDetectionRule{SiemRule: SiemRule{Title: "Card declined burst", Severity: "medium"}, Source: "app_logs", Query: `"card declined"`, Window: 10, Threshold: 20}
	saved, err := store.CreateSiemRule(ctx, ws, draft, "alice")
	if err != nil || !siemCustomID.MatchString(saved.ID) || saved.CreatedBy != "alice" || saved.Kind != siemThreshold {
		t.Fatalf("create %+v %v", saved, err)
	}
	if _, err := store.CreateSiemRule(ctx, ws, SiemDetectionRule{SiemRule: SiemRule{Title: "x", Severity: "low"}}, "alice"); !errors.Is(err, ErrInvalidSiemRule) {
		t.Fatalf("a bad rule was saved: %v", err)
	}
	saved.Threshold = 40
	if _, err := store.UpdateSiemRule(ctx, other, saved, "mallory"); !errors.Is(err, ErrUnknownSiemRule) {
		t.Fatalf("another workspace changed the rule: %v", err)
	}
	updated, err := store.UpdateSiemRule(ctx, ws, saved, "bob")
	if err != nil || updated.Threshold != 40 || updated.UpdatedBy != "bob" {
		t.Fatalf("update %+v %v", updated, err)
	}
	if list, err := store.CustomSiemRules(ctx, other.Cluster, other.Project); err != nil || len(list) != 0 {
		t.Fatalf("another workspace lists %+v %v", list, err)
	}
	if all, err := store.CustomSiemRules(ctx, "", ""); err != nil || len(all) == 0 {
		t.Fatalf("the runner lists %+v %v", all, err)
	}
	var audits int
	if err := db.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.audit_events WHERE domain = 'observability-siem' AND entity_id = $1`, saved.ID).Scan(&audits); err != nil || audits != 2 {
		t.Fatalf("audit rows %d %v", audits, err)
	}
	// A signal of the custom rule carries the rule's title.
	now := time.Now().UTC()
	if _, err := store.IngestSiem(ctx, "siem-rules-test", now, []siemBatch{{Key: siemKey{ws.Cluster, "web", "api", saved.ID}, Severity: "medium", First: now, Last: now, Count: 3}}, now); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_, _ = db.ExecContext(ctx, `DELETE FROM observability.observability_siem_cursor WHERE source = 'siem-rules-test'`)
	})
	signals, err := store.SiemSignalList(ctx, ws.Cluster, []string{"web"}, now.Add(-time.Hour))
	if err != nil || len(signals) != 1 || signals[0].Title != "Card declined burst" {
		t.Fatalf("signals %+v %v", signals, err)
	}
	counts, err := store.SiemRuleCounts(ctx, ws.Cluster, []string{"web"}, now.Add(-time.Hour))
	if err != nil || counts[saved.ID].Open != 1 || counts[saved.ID].Recent != 1 {
		t.Fatalf("counts %+v %v", counts, err)
	}
	if err := store.DeleteSiemRule(ctx, ws, saved.ID, "bob"); err != nil {
		t.Fatal(err)
	}
	if err := store.DeleteSiemRule(ctx, ws, saved.ID, "bob"); !errors.Is(err, ErrUnknownSiemRule) {
		t.Fatalf("deleted twice: %v", err)
	}
	// A host signal (namespace '') shows in a workspace without namespaces.
	if _, err := store.IngestSiem(ctx, "siem-rules-test", now, []siemBatch{{Key: siemKey{ws.Cluster, "", "vm1", "SH-001"}, Severity: "medium", First: now, Last: now, Count: 25}}, now); err != nil {
		t.Fatal(err)
	}
	if signals, err := store.SiemSignalList(ctx, ws.Cluster, nil, now.Add(-time.Hour)); err != nil || len(signals) != 1 || signals[0].Workload != "vm1" {
		t.Fatalf("host signals %+v %v", signals, err)
	}

	// Settings and state.
	if err := store.SetSiemRuleSetting(ctx, ws, "SA-001", true, "alice"); err != nil {
		t.Fatal(err)
	}
	if err := store.SetSiemRuleSetting(ctx, ws, "SA-001", false, "bob"); err != nil {
		t.Fatal(err)
	}
	settings, err := store.SiemRuleSettings(ctx)
	found := false
	for _, s := range settings {
		if s.Cluster == ws.Cluster && s.Rule == "SA-001" {
			found = !s.Enabled && s.UpdatedBy == "bob"
		}
	}
	if err != nil || !found {
		t.Fatalf("settings %+v %v", settings, err)
	}
	paused := now.Add(5 * time.Minute)
	if err := store.SaveSiemRuleState(ctx, SiemRuleState{Rule: "ZZ-001", LastRun: &now, LastError: "busy", Failures: 3, PausedUntil: &paused}); err != nil {
		t.Fatal(err)
	}
	states, err := store.SiemRuleStates(ctx)
	if st := states["ZZ-001"]; err != nil || st.Failures != 3 || st.PausedUntil == nil || st.LastOK != nil {
		t.Fatalf("state %+v %v", st, err)
	}

	// What a new-value rule saw.
	if learned, err := store.SiemLearned(ctx, "ZZ-001"); err != nil || learned {
		t.Fatalf("learned before reading %v %v", learned, err)
	}
	since := now.Add(-8 * 24 * time.Hour)
	if err := store.RecordSiemSeen(ctx, "ZZ-001", []siemSeenValue{{Scope: "c/ns/db", Value: "app", At: now}, {Scope: "c/ns/db", Value: "app", At: now.Add(-time.Hour)}}, since, true); err != nil {
		t.Fatal(err)
	}
	if learned, err := store.SiemLearned(ctx, "ZZ-001"); err != nil || !learned {
		t.Fatalf("not learned %v %v", learned, err)
	}
	if err := store.RecordSiemSeen(ctx, "ZZ-001", []siemSeenValue{{Scope: "c/ns/db", Value: "intruder", At: now}, {Scope: "c/ns/new", Value: "x", At: now}}, now, false); err != nil {
		t.Fatal(err)
	}
	known, err := store.SiemSeen(ctx, "ZZ-001", []string{"c/ns/db", "c/ns/new", "c/ns/none"})
	if err != nil {
		t.Fatal(err)
	}
	db1, fresh := known["c/ns/db"], known["c/ns/new"]
	if db1 == nil || !db1.Values["app"] || !db1.Values["intruder"] || db1.Since.Sub(since).Abs() > time.Second ||
		fresh == nil || fresh.Since.Sub(now).Abs() > time.Second || known["c/ns/none"] != nil {
		t.Fatalf("seen %+v %+v", db1, fresh)
	}
}
