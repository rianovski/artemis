package artemis

import (
	"context"
	"errors"
	"sort"
	"testing"

	"artemis-insight/internal/observability/pgtesting"
)

func scopeRows(t *testing.T, store *SQLAdapter) []string {
	t.Helper()
	rows, err := store.db.Query(`SELECT team_id || ' ' || cluster || '/' || project FROM observability.observability_team_scopes ORDER BY 1`)
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	out := []string{}
	for rows.Next() {
		var s string
		if err := rows.Scan(&s); err != nil {
			t.Fatal(err)
		}
		out = append(out, s)
	}
	return out
}

func allowedKeys(t *testing.T, store *SQLAdapter, team string) []string {
	t.Helper()
	allowed, err := store.AllowedWorkspaces(context.Background(), []string{team})
	if err != nil {
		t.Fatal(err)
	}
	out := []string{}
	for key := range allowed {
		out = append(out, key)
	}
	sort.Strings(out)
	return out
}

// The seeding must leave every team with exactly the access it had, and
// writes must keep the old table in step so a rolled-back image agrees.
func TestWorkspacesSeedKeepAccessAndMirrorGrants(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	if _, err := db.ExecContext(ctx, `CREATE SCHEMA IF NOT EXISTS observability; CREATE TABLE IF NOT EXISTS observability.audit_events (
		id BIGSERIAL PRIMARY KEY, domain TEXT, entity_id TEXT, action TEXT, actor TEXT, details TEXT,
		created_at TIMESTAMPTZ DEFAULT NOW())`); err != nil {
		t.Fatal(err)
	}
	store := NewSQLAdapter(db)
	store.ensureSchema(ctx)
	for _, statement := range []string{
		`DROP TABLE IF EXISTS observability.observability_app_keys, observability.observability_workspace_teams, observability.observability_projects,
			observability.observability_workspaces, observability.observability_workspace_state`,
		`DELETE FROM observability.observability_team_scopes`,
		`INSERT INTO observability.observability_team_scopes (team_id, cluster, project, granted_by) VALUES
			('lab', 'shop-k3s', 'shop-platform', 'admin'),
			('lab', 'demo-shop-dev', 'demo-shop-dev', 'admin'),
			('demo-shop',  'demo-shop-dev', 'demo-shop-dev', 'admin'),
			('network',   'lab-vm', 'shop-platform', 'admin')`,
	} {
		if _, err := db.ExecContext(ctx, statement); err != nil {
			t.Fatal(err)
		}
	}
	before := scopeRows(t, store)
	beforeAccess := map[string][]string{}
	for _, team := range []string{"lab", "demo-shop", "network", "nobody"} {
		rows, _ := db.Query(`SELECT cluster || '/' || project FROM observability.observability_team_scopes WHERE team_id = $1 ORDER BY 1`, team)
		keys := []string{}
		for rows.Next() {
			var k string
			_ = rows.Scan(&k)
			keys = append(keys, k)
		}
		rows.Close()
		beforeAccess[team] = keys
	}

	// First read seeds: one workspace per granted pair, same access.
	for team, want := range beforeAccess {
		if got := allowedKeys(t, store, team); !wsEqual(got, want) {
			t.Fatalf("%s after seeding = %v, before = %v", team, got, want)
		}
	}
	registry, err := store.Registry(ctx)
	if err != nil || len(registry) != 3 {
		t.Fatalf("registry = %+v %v", registry, err)
	}
	slugs := []string{}
	for _, ws := range registry {
		slugs = append(slugs, ws.Slug)
		if len(ws.Projects) != 1 {
			t.Fatalf("seeded workspace %s has %d projects", ws.Slug, len(ws.Projects))
		}
	}
	sort.Strings(slugs)
	// shop-platform is a project label in two clusters: the second gets cluster-project.
	if want := []string{"demo-shop-dev", "shop-k3s-shop-platform", "shop-platform"}; !wsEqual(slugs, want) {
		t.Fatalf("slugs = %v", slugs)
	}
	if got := scopeRows(t, store); !wsEqual(got, before) {
		t.Fatalf("seeding changed the old table: %v", got)
	}

	// Seeding runs once: a project deleted later is not recreated by a restart.
	var demoShop RegisteredWorkspace
	for _, ws := range registry {
		if ws.Slug == "demo-shop-dev" {
			demoShop = ws
		}
	}
	fresh := NewSQLAdapter(db)
	if _, err := fresh.Registry(ctx); err != nil {
		t.Fatal(err)
	}

	// A mobile project added to the workspace is open to its teams at once,
	// and mirrored for a rolled-back image.
	app, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: demoShop.ID, Kind: ProjectMobile, Name: "Demo Shop Android"}, "admin")
	if err != nil || app.Cluster != "mobile" || app.Project != "demo-shop-android" {
		t.Fatalf("project = %+v %v", app, err)
	}
	if got := allowedKeys(t, store, "demo-shop"); !wsEqual(got, []string{"demo-shop-dev/demo-shop-dev", "mobile/demo-shop-android"}) {
		t.Fatalf("demo-shop = %v", got)
	}
	if got := scopeRows(t, store); !wsHas(got, "demo-shop mobile/demo-shop-android") || !wsHas(got, "lab mobile/demo-shop-android") {
		t.Fatalf("not mirrored: %v", got)
	}
	if _, err := store.CreateProject(ctx, ProjectInput{WorkspaceID: demoShop.ID, Kind: ProjectMobile, Name: "demo-shop android"}, "admin"); !errors.Is(err, ErrRegistryConflict) {
		t.Fatalf("duplicate pair = %v", err)
	}

	// Moving the app to a new workspace takes it away from the old teams.
	pay, err := store.CreateWorkspace(ctx, "Acme Pay", "", "admin")
	if err != nil || pay.Slug != "acme-pay" {
		t.Fatalf("workspace = %+v %v", pay, err)
	}
	if _, err := store.CreateWorkspace(ctx, "Acme  Pay", "", "admin"); !errors.Is(err, ErrRegistryConflict) {
		t.Fatalf("duplicate slug = %v", err)
	}
	if err := store.UpdateProject(ctx, app.ID, pay.ID, "Demo Shop Android", "admin"); err != nil {
		t.Fatal(err)
	}
	if got := allowedKeys(t, store, "demo-shop"); !wsEqual(got, []string{"demo-shop-dev/demo-shop-dev"}) {
		t.Fatalf("demo-shop after move = %v", got)
	}
	if err := store.SetWorkspaceTeam(ctx, pay.ID, "pay", true, "admin"); err != nil {
		t.Fatal(err)
	}
	if got := allowedKeys(t, store, "pay"); !wsEqual(got, []string{"mobile/demo-shop-android"}) {
		t.Fatalf("pay = %v", got)
	}
	if got := scopeRows(t, store); wsHas(got, "demo-shop mobile/demo-shop-android") || !wsHas(got, "pay mobile/demo-shop-android") {
		t.Fatalf("mirror after move = %v", got)
	}

	// The per-pair toggle (Menu Permissions until phase 2) changes the
	// workspace grant; a pair with no project gets its own workspace.
	if err := store.SetGrant(ctx, "demo-shop", Workspace{Cluster: "demo-shop-dev", Project: "demo-shop-dev"}, false, "admin"); err != nil {
		t.Fatal(err)
	}
	if got := allowedKeys(t, store, "demo-shop"); len(got) != 0 {
		t.Fatalf("demo-shop after revoke = %v", got)
	}
	if err := store.SetGrant(ctx, "network", Workspace{Cluster: "new-cluster", Project: "new-cluster"}, true, "admin"); err != nil {
		t.Fatal(err)
	}
	if got := allowedKeys(t, store, "network"); !wsEqual(got, []string{"lab-vm/shop-platform", "new-cluster/new-cluster"}) {
		t.Fatalf("network = %v", got)
	}
	if err := store.SetGrant(ctx, "network", Workspace{Cluster: "never", Project: "never"}, false, "admin"); err != nil {
		t.Fatalf("revoking an unregistered pair = %v", err)
	}

	// A workspace with projects cannot be deleted; an empty one can, with its grants.
	if err := store.DeleteWorkspace(ctx, pay.ID, "admin"); !errors.Is(err, ErrRegistryConflict) {
		t.Fatalf("delete non-empty = %v", err)
	}
	if err := store.DeleteProject(ctx, app.ID, "admin"); err != nil {
		t.Fatal(err)
	}
	if err := store.DeleteWorkspace(ctx, pay.ID, "admin"); err != nil {
		t.Fatal(err)
	}
	if got := allowedKeys(t, store, "pay"); len(got) != 0 {
		t.Fatalf("pay after delete = %v", got)
	}
	teams, err := store.WorkspaceTeams(ctx, Workspace{Cluster: "shop-k3s", Project: "shop-platform"})
	if err != nil || !wsEqual(teams, []string{"lab"}) {
		t.Fatalf("notify teams = %v %v", teams, err)
	}
	var audited int
	if err := db.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.audit_events WHERE domain = 'artemis-workspace'`).Scan(&audited); err != nil || audited < 8 {
		t.Fatalf("audited = %d %v", audited, err)
	}
}

func wsEqual(a, b []string) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range a {
		if a[i] != b[i] {
			return false
		}
	}
	return true
}

func wsHas(list []string, s string) bool {
	for _, v := range list {
		if v == s {
			return true
		}
	}
	return false
}
