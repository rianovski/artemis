package artemis

import (
	"context"
	"errors"
	"strings"
	"testing"

	"artemis-insight/internal/observability/pgtesting"
)

// reverseBox stands in for Fernet: what is stored must not be the token.
type reverseBox struct{}

func (reverseBox) Encrypt(p string) (string, error) { return "sealed:" + reverse(p), nil }
func (reverseBox) Decrypt(s string) (string, error) {
	return reverse(strings.TrimPrefix(s, "sealed:")), nil
}
func reverse(s string) string {
	r := []rune(s)
	for i, j := 0, len(r)-1; i < j; i, j = i+1, j-1 {
		r[i], r[j] = r[j], r[i]
	}
	return string(r)
}

func TestSyntheticChecksReachTheHubAndGatusTokensAreSealed(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	store.ensureSchema(ctx)
	for _, table := range []string{"observability_synthetic_checks", "observability_gatus_sources", "observability_hub_settings"} {
		if _, err := db.ExecContext(ctx, `DELETE FROM observability.`+table); err != nil {
			t.Fatal(err)
		}
	}
	policy := NewTargetPolicy("", "")
	check := SyntheticCheck{Cluster: "demo-shop-dev", Project: "demo-shop-dev", Name: "Demo Shop SIT", URL: "https://sit.shop.example.net",
		IntervalSeconds: 60, MaxResponseMs: 5000, StatusBelow: 400, CertMinDays: 7}
	if err := check.Valid(policy); err != nil {
		t.Fatal(err)
	}
	saved, err := store.AddSyntheticCheck(ctx, check, "admin")
	if err != nil || saved.ID == 0 || !saved.ViaProxy || saved.CreatedBy != "admin" {
		t.Fatalf("%+v %v", saved, err)
	}
	if _, err := store.AddSyntheticCheck(ctx, check, "admin"); !errors.Is(err, ErrInvalidSynthetic) {
		t.Fatalf("a second check of the same name: %v", err)
	}

	answer, err := store.HubCheckIn(ctx, HubControlReport{Message: "started"})
	if err != nil || answer.SyntheticChecks == nil || len(*answer.SyntheticChecks) != 1 || answer.SyntheticChecksRevision == "" {
		t.Fatalf("%+v %v", answer, err)
	}
	if got := (*answer.SyntheticChecks)[0]; got.URL != check.URL || !got.ViaProxy || got.CertMinDays != 7 {
		t.Fatalf("%+v", got)
	}
	state, err := store.SyntheticChecksState(ctx)
	if err != nil || state.Revision != answer.SyntheticChecksRevision || state.AppliedRevision != "" {
		t.Fatalf("%+v %v", state, err)
	}
	applied := answer.SyntheticChecksRevision
	if _, err := store.HubCheckIn(ctx, HubControlReport{AppliedSyntheticsRevision: &applied}); err != nil {
		t.Fatal(err)
	}
	if state, _ = store.SyntheticChecksState(ctx); state.AppliedRevision != applied {
		t.Fatalf("applied %+v", state)
	}

	// Edit in place: the hub gets a new revision with the new values.
	edit := check
	edit.Name, edit.IntervalSeconds, edit.MaxResponseMs = "Demo Shop SIT login", 120, 8000
	if err := edit.Valid(policy); err != nil {
		t.Fatal(err)
	}
	edited, ok, err := store.UpdateSyntheticCheck(ctx, saved.ID, edit, "admin")
	if err != nil || !ok || edited.ID != saved.ID || edited.Name != "Demo Shop SIT login" || edited.IntervalSeconds != 120 || edited.CreatedBy != "admin" {
		t.Fatalf("edit: %+v %v %v", edited, ok, err)
	}
	answer, _ = store.HubCheckIn(ctx, HubControlReport{})
	if answer.SyntheticChecksRevision == applied || (*answer.SyntheticChecks)[0].MaxResponseMs != 8000 {
		t.Fatalf("the hub did not get the edit: %+v", answer)
	}
	moved := edit
	moved.Cluster = "console-k3s"
	if _, _, err := store.UpdateSyntheticCheck(ctx, saved.ID, moved, "admin"); !errors.Is(err, ErrInvalidSynthetic) {
		t.Fatalf("workspace change: %v", err)
	}
	second := check
	second.Name = "Second"
	other, err := store.AddSyntheticCheck(ctx, second, "admin")
	if err != nil {
		t.Fatal(err)
	}
	clash := second
	clash.Name = "Demo Shop SIT login"
	if _, _, err := store.UpdateSyntheticCheck(ctx, other.ID, clash, "admin"); !errors.Is(err, ErrInvalidSynthetic) {
		t.Fatalf("name clash: %v", err)
	}
	if _, err := store.DeleteSyntheticCheck(ctx, other.ID, "admin"); err != nil {
		t.Fatal(err)
	}
	if _, ok, err := store.UpdateSyntheticCheck(ctx, 999999, edit, "admin"); ok || err != nil {
		t.Fatalf("missing check: %v %v", ok, err)
	}
	applied = ""

	if gone, err := store.DeleteSyntheticCheck(ctx, saved.ID, "admin"); err != nil || !gone {
		t.Fatal(gone, err)
	}
	if gone, _ := store.DeleteSyntheticCheck(ctx, saved.ID, "admin"); gone {
		t.Fatal("deleted twice")
	}
	answer, _ = store.HubCheckIn(ctx, HubControlReport{})
	if answer.SyntheticChecks == nil || len(*answer.SyntheticChecks) != 0 || answer.SyntheticChecksRevision == applied {
		t.Fatalf("an empty list is still sent: %+v", answer)
	}

	in := GatusSourceInput{Name: "Lab", URL: "https://lab-gatus.example.com/", Token: "s3cret", Cluster: "console-k3s", Groups: []string{"DevOps"}}
	if err := in.Valid(policy); err != nil {
		t.Fatal(err)
	}
	if _, err := store.AddGatusSource(ctx, in, "admin"); !errors.Is(err, ErrInvalidSynthetic) {
		t.Fatalf("a token without a key: %v", err)
	}
	store.WithSecretBox(reverseBox{})
	src, err := store.AddGatusSource(ctx, in, "admin")
	if err != nil || src.Name != "lab" || src.URL != "https://lab-gatus.example.com" || !src.HasToken {
		t.Fatalf("%+v %v", src, err)
	}
	var stored string
	if err := db.QueryRowContext(ctx, `SELECT token FROM observability.observability_gatus_sources WHERE id = $1`, src.ID).Scan(&stored); err != nil || strings.Contains(stored, "s3cret") {
		t.Fatalf("token stored in clear: %v", err)
	}
	sources, err := store.GatusSources(ctx)
	if err != nil || len(sources) != 1 || sources[0].token != "s3cret" || sources[0].Groups[0] != "DevOps" {
		t.Fatalf("%+v %v", sources, err)
	}
	if gone, err := store.DeleteGatusSource(ctx, src.ID, "admin"); err != nil || !gone {
		t.Fatal(gone, err)
	}
}
