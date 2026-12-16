package artemis

import (
	"context"
	"errors"
	"testing"

	"artemis-insight/internal/observability/pgtesting"
)

// A mobile project's settings are stored on its row, read back by the
// registry and by app name, and reach the hub; an agent project takes none.
func TestMobileSettingsRoundTrip(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	ws, err := store.CreateWorkspace(ctx, "Settings Test", "", "admin")
	if err != nil {
		t.Fatal(err)
	}
	app, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: ws.ID, Kind: ProjectMobile, Name: "Settings Android"}, "admin")
	if err != nil {
		t.Fatal(err)
	}
	agent, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: ws.ID, Kind: ProjectAgent, Name: "Cluster", Cluster: "settings-test-cluster"}, "admin")
	if err != nil {
		t.Fatal(err)
	}
	half := .5
	in := MobileSettings{HashUserIDs: true, R8Project: "Team/Settings", Config: &MobileRemoteConfig{Disabled: true, SessionSampleRate: &half},
		Journeys: []MobileJourneyDef{{Key: "checkout", Name: "Checkout", Steps: []MobileJourneyStepDef{{Name: "Pay", Operations: []string{"SubmitPayment"}}}}}}
	if err := store.SetMobileSettings(ctx, app.ID, in, "admin"); err != nil {
		t.Fatal(err)
	}
	// A cluster project takes the settings of the apps joined to it, mobile ones too.
	if err := store.SetMobileSettings(ctx, agent.ID, MobileSettings{HashUserIDs: true}, "admin"); err != nil {
		t.Fatalf("web settings on a cluster project = %v", err)
	}
	if err := store.SetMobileSettings(ctx, agent.ID, in, "admin"); err != nil {
		t.Fatalf("mobile settings on a cluster project = %v", err)
	}
	if err := store.SetMobileSettings(ctx, 999999, in, "admin"); !errors.Is(err, ErrRegistryNotFound) {
		t.Fatalf("settings on a missing project = %v", err)
	}
	byApp, err := store.MobileSettingsByApp(ctx)
	if err != nil {
		t.Fatal(err)
	}
	got := byApp[app.Project]
	if !got.HashUserIDs || got.R8Project != "Team/Settings" || len(got.Journeys) != 1 || got.Config == nil || !got.Config.Disabled || *got.Config.SessionSampleRate != .5 {
		t.Fatalf("by app = %+v", got)
	}
	registry, err := store.Registry(ctx)
	if err != nil {
		t.Fatal(err)
	}
	for _, w := range registry {
		for _, p := range w.Projects {
			if p.ID == app.ID && (p.Settings == nil || p.Settings.Journeys[0].Key != "checkout") {
				t.Fatalf("registry settings = %+v", p.Settings)
			}
			if p.ID == agent.ID && (p.Settings == nil || !p.Settings.HashUserIDs) {
				t.Fatalf("a cluster project's web settings = %+v", p.Settings)
			}
		}
	}
	if _, _, err := store.CreateAppKey(ctx, app.ID, "", 0, "admin"); err != nil {
		t.Fatal(err)
	}
	apps, err := store.HubApps(ctx)
	if err != nil {
		t.Fatal(err)
	}
	found := false
	for _, a := range apps {
		if a.Project == app.Project {
			found = true
			if !a.HashUserIDs || a.Config == nil || !a.Config.Disabled {
				t.Fatalf("hub app = %+v", a)
			}
		}
	}
	if !found {
		t.Fatal("the app is not in the hub's list")
	}
}
