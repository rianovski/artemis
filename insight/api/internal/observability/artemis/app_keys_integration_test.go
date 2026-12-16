package artemis

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"strings"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

// A key is stored only as its hash, rotation keeps the old one for its grace,
// revoking stops it at once, and the hub is told the list and its revision.
func TestAppKeysLifecycleAndHubAnswer(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	if err := store.ensureWorkspaces(ctx); err != nil {
		t.Fatal(err)
	}
	ws, err := store.CreateWorkspace(ctx, "Keys Test", "", "admin")
	if err != nil {
		t.Fatal(err)
	}
	agent, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: ws.ID, Kind: ProjectAgent, Name: "Cluster", Cluster: "keys-test-cluster"}, "admin")
	if err != nil {
		t.Fatal(err)
	}
	// A cluster project may hold browser RUM keys too; one without a key is not sent.
	if _, _, err := store.CreateAppKey(ctx, agent.ID, "", 0, "admin"); !errors.Is(err, ErrInvalidRegistry) {
		t.Fatalf("a cluster project's key that names no app = %v", err)
	}
	if _, k, err := store.CreateAppKey(ctx, agent.ID, ProjectWeb, 0, "admin"); err != nil || k.Kind != ProjectWeb {
		t.Fatalf("a web key for a cluster project = %+v %v", k, err)
	}
	web, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: ws.ID, Kind: ProjectWeb, Name: "Keys Shop", Origins: []string{"https://shop.example.com"}}, "admin")
	if err != nil {
		t.Fatal(err)
	}
	first, k1, err := store.CreateAppKey(ctx, web.ID, "", 0, "admin")
	if err != nil || !strings.HasPrefix(first, appKeyPrefix) || !strings.HasPrefix(first, k1.Hint) {
		t.Fatalf("first key = %q %+v %v", first, k1, err)
	}
	var stored string
	if err := db.QueryRowContext(ctx, `SELECT key_sha256 FROM observability.observability_app_keys WHERE id = $1`, k1.ID).Scan(&stored); err != nil {
		t.Fatal(err)
	}
	sum := sha256.Sum256([]byte(first))
	if stored != hex.EncodeToString(sum[:]) {
		t.Fatalf("stored %q is not the key's hash", stored)
	}

	appFor := func() HubApp {
		t.Helper()
		apps, err := store.HubApps(ctx)
		if err != nil {
			t.Fatal(err)
		}
		for _, app := range apps {
			if app.Cluster == "web" && app.Project == web.Project {
				return app
			}
		}
		return HubApp{}
	}
	if app := appFor(); len(app.KeySHA256) != 1 || len(app.Origins) != 1 || app.Origins[0] != "https://shop.example.com" {
		t.Fatalf("hub app = %+v", app)
	}

	// Rotation with a grace keeps both; with none the old ones stop now.
	_, k2, err := store.CreateAppKey(ctx, web.ID, "", time.Hour, "admin")
	if err != nil {
		t.Fatal(err)
	}
	if app := appFor(); len(app.KeySHA256) != 2 {
		t.Fatalf("after a rotation with grace: %+v", app)
	}
	_, k3, err := store.CreateAppKey(ctx, web.ID, "", 0, "admin")
	if err != nil {
		t.Fatal(err)
	}
	if app := appFor(); len(app.KeySHA256) != 1 {
		t.Fatalf("after a rotation without grace: %+v", app)
	}
	if err := store.RevokeAppKey(ctx, k3.ID, "admin"); err != nil {
		t.Fatal(err)
	}
	if err := store.RevokeAppKey(ctx, k3.ID, "admin"); !errors.Is(err, ErrRegistryNotFound) {
		t.Fatalf("revoking twice = %v", err)
	}
	if app := appFor(); app.Project != "" {
		t.Fatalf("a project with no active key is still sent: %+v", app)
	}

	// The registry lists the keys, newest first, by hint only.
	registry, err := store.Registry(ctx)
	if err != nil {
		t.Fatal(err)
	}
	var keys []AppKey
	for _, w := range registry {
		for _, p := range w.Projects {
			if p.ID == web.ID {
				keys = p.Keys
			}
		}
	}
	if len(keys) != 3 || keys[0].ID != k3.ID || keys[0].RevokedAt == nil || keys[1].ID != k2.ID || keys[2].ID != k1.ID {
		t.Fatalf("registry keys = %+v", keys)
	}

	// The hub gets the list and its revision, and reports what it runs.
	if _, _, err := store.CreateAppKey(ctx, web.ID, "", 0, "admin"); err != nil {
		t.Fatal(err)
	}
	answer, err := store.HubCheckIn(ctx, HubControlReport{})
	if err != nil || answer.MobileApps == nil || answer.MobileAppsRevision == "" {
		t.Fatalf("hub answer = %+v %v", answer, err)
	}
	status, err := store.HubAppsStatus(ctx)
	if err != nil || status.Revision != answer.MobileAppsRevision || status.AppliedRevision == status.Revision {
		t.Fatalf("status before the hub applied = %+v %v", status, err)
	}
	applied := answer.MobileAppsRevision
	if _, err := store.HubCheckIn(ctx, HubControlReport{AppliedAppsRevision: &applied}); err != nil {
		t.Fatal(err)
	}
	if _, err := store.HubCheckIn(ctx, HubControlReport{}); err != nil {
		t.Fatal(err)
	}
	if status, err = store.HubAppsStatus(ctx); err != nil || status.AppliedRevision != applied {
		t.Fatalf("an older controller's report cleared the applied revision: %+v %v", status, err)
	}

	if err := store.SetProjectOrigins(ctx, web.ID, []string{"https://b.example.com", "https://a.example.com"}, "admin"); err != nil {
		t.Fatal(err)
	}
	if app := appFor(); strings.Join(app.Origins, ",") != "https://a.example.com,https://b.example.com" {
		t.Fatalf("origins = %v", app.Origins)
	}
}

// A web and a mobile project fold into one cluster project and come out
// again: keys keep working and say which app they are for, sites and
// settings follow their app, the projects go and come back.
func TestMergeAndSplitAppsOfACluster(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	ws, err := store.CreateWorkspace(ctx, "Merge Test", "", "admin")
	if err != nil {
		t.Fatal(err)
	}
	other, err := store.CreateWorkspace(ctx, "Merge Other", "", "admin")
	if err != nil {
		t.Fatal(err)
	}
	cluster, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: ws.ID, Kind: ProjectAgent, Name: "Merge cluster", Cluster: "merge-test"}, "admin")
	if err != nil {
		t.Fatal(err)
	}
	if err := store.SetProjectOrigins(ctx, cluster.ID, []string{"https://admin.example.com"}, "admin"); err != nil {
		t.Fatalf("sites on a cluster project = %v", err)
	}
	web, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: ws.ID, Kind: ProjectWeb, Name: "Merge Shop", Origins: []string{"https://shop.example.com", "https://admin.example.com"}}, "admin")
	if err != nil {
		t.Fatal(err)
	}
	if err := store.SetMobileSettings(ctx, web.ID, MobileSettings{HashUserIDs: true}, "admin"); err != nil {
		t.Fatal(err)
	}
	_, webKey, err := store.CreateAppKey(ctx, web.ID, "", 0, "admin")
	if err != nil {
		t.Fatal(err)
	}
	mobile, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: ws.ID, Kind: ProjectMobile, Name: "Merge Android"}, "admin")
	if err != nil {
		t.Fatal(err)
	}
	mobileSettings := MobileSettings{R8Project: "Team/Merge", Journeys: []MobileJourneyDef{{Key: "pay", Name: "Pay", Steps: []MobileJourneyStepDef{{Name: "Pay", Operations: []string{"Pay"}}}}}}
	if err := store.SetMobileSettings(ctx, mobile.ID, mobileSettings, "admin"); err != nil {
		t.Fatal(err)
	}
	mobileKeyText, mobileKey, err := store.CreateAppKey(ctx, mobile.ID, "", 0, "admin")
	if err != nil || mobileKey.Kind != ProjectMobile {
		t.Fatalf("mobile key = %+v %v", mobileKey, err)
	}
	stray, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: other.ID, Kind: ProjectWeb, Name: "Merge Stray"}, "admin")
	if err != nil {
		t.Fatal(err)
	}

	for name, pair := range map[string][2]int64{
		"into another workspace": {stray.ID, cluster.ID},
		"a cluster into a web":   {cluster.ID, web.ID},
		"a web into a mobile":    {web.ID, mobile.ID},
		"into itself":            {web.ID, web.ID},
	} {
		if err := store.MergeAppProject(ctx, pair[0], pair[1], "admin"); !errors.Is(err, ErrInvalidRegistry) {
			t.Errorf("merge %s = %v", name, err)
		}
	}
	if err := store.MergeAppProject(ctx, web.ID, cluster.ID, "admin"); err != nil {
		t.Fatal(err)
	}
	if err := store.MergeAppProject(ctx, mobile.ID, cluster.ID, "admin"); err != nil {
		t.Fatal(err)
	}

	merged := true
	hubApp := func() HubApp {
		t.Helper()
		apps, err := store.HubApps(ctx)
		if err != nil {
			t.Fatal(err)
		}
		var got HubApp
		for _, app := range apps {
			if merged && (app.Cluster == "web" && app.Project == web.Project || app.Cluster == "mobile" && app.Project == mobile.Project) {
				t.Fatalf("a moved app's own pair is still sent: %+v", app)
			}
			if app.Cluster == "merge-test" {
				got = app
			}
		}
		return got
	}
	got := hubApp()
	if got.Name != "merge-test" || len(got.KeySHA256) != 2 || !got.HashUserIDs ||
		strings.Join(got.Origins, ",") != "https://admin.example.com,https://shop.example.com" {
		t.Fatalf("cluster app = %+v", got)
	}
	if name, err := store.MobileAppOfKey(ctx, mobileKeyText); err != nil || name != "merge-test" {
		t.Fatalf("the mobile key's app = %q %v", name, err)
	}
	byApp, err := store.MobileSettingsByApp(ctx)
	if err != nil || byApp["merge-test"].R8Project != "Team/Merge" {
		t.Fatalf("settings by app = %+v %v", byApp["merge-test"], err)
	}
	kindOf := func(id int64) (int64, string) {
		t.Helper()
		var holder int64
		var kind string
		if err := db.QueryRowContext(ctx, `SELECT project_id, app_kind FROM observability.observability_app_keys WHERE id = $1`, id).Scan(&holder, &kind); err != nil {
			t.Fatal(err)
		}
		return holder, kind
	}
	if holder, kind := kindOf(webKey.ID); holder != cluster.ID || kind != ProjectWeb {
		t.Fatalf("web key = %d %q", holder, kind)
	}
	// A second mobile app with its own settings would overwrite the first's.
	second, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: ws.ID, Kind: ProjectMobile, Name: "Merge iOS"}, "admin")
	if err != nil {
		t.Fatal(err)
	}
	if err := store.SetMobileSettings(ctx, second.ID, MobileSettings{R8Project: "Team/Other"}, "admin"); err != nil {
		t.Fatal(err)
	}
	if err := store.MergeAppProject(ctx, second.ID, cluster.ID, "admin"); !errors.Is(err, ErrRegistryConflict) {
		t.Fatalf("a second mobile app's settings = %v", err)
	}
	// Rotating the cluster's web key leaves its mobile key alone.
	if _, _, err := store.CreateAppKey(ctx, cluster.ID, ProjectWeb, 0, "admin"); err != nil {
		t.Fatal(err)
	}
	if got := hubApp(); len(got.KeySHA256) != 2 {
		t.Fatalf("after a web rotation the cluster sends %d keys", len(got.KeySHA256))
	}

	// The mobile app comes out with its key and settings; the web app stays.
	merged = false
	back, err := store.SplitApp(ctx, cluster.ID, ProjectMobile, "Merge Android", "admin")
	if err != nil || back.Cluster != "mobile" || back.Project != "merge-android" {
		t.Fatalf("split mobile = %+v %v", back, err)
	}
	if holder, kind := kindOf(mobileKey.ID); holder != back.ID || kind != "" {
		t.Fatalf("mobile key after split = %d %q", holder, kind)
	}
	if name, err := store.MobileAppOfKey(ctx, mobileKeyText); err != nil || name != "merge-android" {
		t.Fatalf("the mobile key's app after split = %q %v", name, err)
	}
	if got := hubApp(); len(got.KeySHA256) != 1 || !got.HashUserIDs || len(got.Origins) != 2 {
		t.Fatalf("cluster app after the mobile split = %+v", got)
	}
	// Then the web app; the cluster no longer takes any app.
	webBack, err := store.SplitApp(ctx, cluster.ID, ProjectWeb, "Merge Shop", "admin")
	if err != nil || webBack.Cluster != "web" || len(webBack.Origins) != 2 {
		t.Fatalf("split web = %+v %v", webBack, err)
	}
	if got := hubApp(); got.Cluster != "" {
		t.Fatalf("the cluster still takes apps after both splits: %+v", got)
	}
	if _, err := store.SplitApp(ctx, cluster.ID, ProjectWeb, "Nothing", "admin"); !errors.Is(err, ErrInvalidRegistry) {
		t.Fatalf("splitting an app the cluster does not hold = %v", err)
	}
	if _, err := store.SplitApp(ctx, webBack.ID, ProjectWeb, "Again", "admin"); !errors.Is(err, ErrInvalidRegistry) {
		t.Fatalf("splitting a web project = %v", err)
	}
	if err := store.MergeAppProject(ctx, webBack.ID, cluster.ID, "admin"); err != nil {
		t.Fatalf("joining again = %v", err)
	}
	if _, err := store.SplitApp(ctx, cluster.ID, ProjectWeb, "Merge Android", "admin"); err != nil {
		t.Fatalf("a web project may share a mobile project's name = %v", err)
	}
}
