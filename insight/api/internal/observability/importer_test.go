package observability

import (
	"context"
	"database/sql"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestImportIsOffUntilURLAndKeyAreSet(t *testing.T) {
	env := func(values map[string]string) func(string) string { return func(k string) string { return values[k] } }
	if NewImporter(nil, env(nil)) != nil {
		t.Fatal("no URL and key: the import must be off")
	}
	if NewImporter(nil, env(map[string]string{"ARTEMIS_OBSERVABILITY_IMPORT_URL": "https://x"})) != nil {
		t.Fatal("no key: the import must be off")
	}
	im := NewImporter(nil, env(map[string]string{"ARTEMIS_OBSERVABILITY_IMPORT_URL": "https://x/", "ARTEMIS_OBSERVABILITY_IMPORT_KEY": "k",
		"ARTEMIS_OBSERVABILITY_IMPORT_TEAM_MAP": "lab=7, network = 9 ,broken,=3"}))
	if im == nil || im.url != "https://x/api/public/artemis/export?control=1" {
		t.Fatalf("importer = %+v", im)
	}
	if len(im.teamMap) != 2 || im.teamMap["lab"] != "7" || im.teamMap["network"] != "9" {
		t.Fatalf("team map = %v", im.teamMap)
	}
}

// Artemis Insight's export as its route sends it (row_to_json rows, ids included).
const exportFixture = `{
 "workspaces": [{"id": 4, "slug": "demo-shop", "name": "DemoShop", "created_by": "admin", "created_at": "2026-11-12T09:44:37.26673+00:00", "updated_by": "admin", "updated_at": "2026-11-12T09:44:37.26673+00:00"}],
 "projects": [{"id": 4, "workspace_id": 4, "kind": "agent", "name": "demo-shop-dev", "cluster": "demo-shop-dev", "project": "demo-shop-dev", "created_by": "admin", "created_at": "2026-11-12T09:44:58+00:00", "updated_by": "admin", "updated_at": "2026-11-12T09:44:58+00:00", "origins": [], "mobile_settings": {}, "workspace_slug": "demo-shop"}],
 "grants": [{"workspace_slug": "demo-shop", "team_id": "lab"}, {"workspace_slug": "demo-shop", "team_id": "unmapped"}],
 "monitors": [{"id": 25, "cluster": "demo-shop-dev", "project": "demo-shop-dev", "name": "Service error rate", "template": "service_error_rate", "service": "", "pattern": "", "warn": 5, "critical": 10, "for_minutes": 5, "enabled": true, "created_by": "admin", "updated_by": "admin", "created_at": "2026-11-12T10:00:00+00:00", "updated_at": "2026-11-12T10:00:00+00:00", "evaluated_at": null, "evaluation_failed": false}],
 "siem_signals": [{"id": 2, "cluster": "demo-shop-dev", "namespace": "default", "workload": "proxy", "rule": "TD-006", "severity": "high", "status": "open", "resolution": "", "assignee": "", "suppressed_until": null, "first_seen": "2026-11-12T10:00:00+00:00", "last_seen": "2026-11-12T11:00:00+00:00", "matches": 3, "suppressed_matches": 0, "entities": [], "samples": [], "created_at": "2026-11-12T10:00:00+00:00", "updated_at": "2026-11-12T11:00:00+00:00"}],
 "service_catalog": [], "slos": [], "issue_status": []
}`

func count(t *testing.T, db *sql.DB, query string) int {
	t.Helper()
	var n int
	if err := db.QueryRow(query).Scan(&n); err != nil {
		t.Fatal(err)
	}
	return n
}

func TestImportAddsOnlyWhatIsMissing(t *testing.T) {
	db := testDB(t)
	ctx := context.Background()
	if err := Migrate(ctx, db); err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{
		`DELETE FROM observability.observability_siem_signals`,
		`DELETE FROM observability.observability_monitors`,
		`DELETE FROM observability.observability_app_keys`,
		`DELETE FROM observability.observability_workspace_teams`,
		`DELETE FROM observability.observability_projects`,
		`DELETE FROM observability.observability_workspaces`,
	} {
		if _, err := db.ExecContext(ctx, statement); err != nil {
			t.Fatal(err)
		}
	}
	served := 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != exportPath || r.Header.Get("X-API-Key") != "the-key" {
			http.Error(w, "no", http.StatusForbidden)
			return
		}
		served++
		_, _ = w.Write([]byte(exportFixture))
	}))
	defer server.Close()
	env := map[string]string{"ARTEMIS_OBSERVABILITY_IMPORT_URL": server.URL, "ARTEMIS_OBSERVABILITY_IMPORT_KEY": "the-key",
		"ARTEMIS_OBSERVABILITY_IMPORT_TEAM_MAP": "lab=7"}
	im := NewImporter(db, func(k string) string { return env[k] })

	first, err := im.Pull(ctx)
	if err != nil {
		t.Fatal(err)
	}
	want := ImportResult{Workspaces: 1, Projects: 1, Grants: 1, Monitors: 1, Signals: 1, SkippedGrants: 1}
	if first != want {
		t.Fatalf("first pull added %+v, want %+v", first, want)
	}
	// An edit made here must survive the next pull.
	if _, err := db.ExecContext(ctx, `UPDATE observability.observability_monitors SET warn = 2`); err != nil {
		t.Fatal(err)
	}
	second, err := im.Pull(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if second != (ImportResult{SkippedGrants: 1}) {
		t.Fatalf("second pull added %+v, want nothing", second)
	}
	if served != 2 {
		t.Fatalf("export served %d times", served)
	}
	if got := count(t, db, `SELECT count(*) FROM observability.observability_workspace_teams WHERE team_id = '7'`); got != 1 {
		t.Fatalf("mapped grants = %d", got)
	}
	if got := count(t, db, `SELECT warn::int FROM observability.observability_monitors`); got != 2 {
		t.Fatalf("the import changed an edited monitor: warn = %d", got)
	}
	if got := count(t, db, `SELECT count(*) FROM observability.observability_projects p
		JOIN observability.observability_workspaces w ON w.id = p.workspace_id WHERE w.slug = 'demo-shop' AND p.cluster = 'demo-shop-dev'`); got != 1 {
		t.Fatalf("project not under its workspace: %d", got)
	}

	wrong := NewImporter(db, func(k string) string {
		if k == "ARTEMIS_OBSERVABILITY_IMPORT_KEY" {
			return "wrong"
		}
		return env[k]
	})
	if _, err := wrong.Pull(ctx); err == nil {
		t.Fatal("a refused export must be an error, not an empty import")
	}
}

const controlFixture = `{
 "workspaces": [{"slug": "mobile-ws", "name": "Mobile", "created_by": "admin", "created_at": "2026-11-12T10:00:00+00:00", "updated_by": "admin", "updated_at": "2026-11-12T10:00:00+00:00"}],
 "projects": [{"id": 11, "kind": "mobile", "name": "app", "cluster": "mobile", "project": "app", "created_by": "admin", "created_at": "2026-11-12T10:00:00+00:00", "updated_by": "admin", "updated_at": "2026-11-12T10:00:00+00:00", "origins": [], "mobile_settings": {}, "workspace_slug": "mobile-ws"}],
 "grants": [], "monitors": [], "siem_signals": [], "service_catalog": [], "slos": [], "issue_status": [],
 "control": {
  "agent_clusters": [{"cluster": "c1", "desired_state": "run", "auto_update": true, "update_to": "", "changed_by": "", "changed_at": null, "reported_state": "running", "reported_image": "", "reported_workloads": [], "reported_message": "", "last_seen_at": null}],
  "enroll_tokens": [{"id": 3, "token_hash": "` + "ab" + `", "cluster": "c1", "created_by": "admin", "created_at": "2026-11-12T10:00:00+00:00", "expires_at": "2027-11-12T10:00:00+00:00", "used_at": null, "key_hash": null, "revoked_at": null, "cert_not_after": null}],
  "agent_certs": [{"serial": "0a1b", "cluster": "c1", "not_after": "2027-01-01T00:00:00+00:00", "issued_at": "2026-11-12T10:00:00+00:00", "revoked_at": null}],
  "hub_settings": [{"id": 1, "settings": {"x": 1}, "revision": 4, "changed_by": "admin", "changed_at": null, "applied_revision": 4, "reported_message": "", "last_seen_at": null}],
  "app_keys": [{"id": 9, "project_id": 11, "key_sha256": "` + "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc" + `", "key_hint": "abcd", "created_by": "admin", "created_at": "2026-11-12T10:00:00+00:00", "expires_at": null, "revoked_at": null, "project_cluster": "mobile", "project_project": "app"}]
 }
}`

func TestImportCopiesTheControlPlaneOnlyWhenItIsOn(t *testing.T) {
	db := testDB(t)
	ctx := context.Background()
	if err := Migrate(ctx, db); err != nil {
		t.Fatal(err)
	}
	for _, statement := range []string{
		`DELETE FROM observability.observability_agent_clusters`, `DELETE FROM observability.observability_enroll_tokens`,
		`DELETE FROM observability.observability_agent_certs`, `DELETE FROM observability.observability_hub_settings`,
		`DELETE FROM observability.observability_app_keys`, `DELETE FROM observability.observability_workspace_teams`,
		`DELETE FROM observability.observability_projects`, `DELETE FROM observability.observability_workspaces`,
	} {
		if _, err := db.ExecContext(ctx, statement); err != nil {
			t.Fatal(err)
		}
	}
	askedControl := false
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		askedControl = r.URL.Query().Get("control") == "1"
		_, _ = w.Write([]byte(controlFixture))
	}))
	defer server.Close()
	env := map[string]string{"ARTEMIS_OBSERVABILITY_IMPORT_URL": server.URL, "ARTEMIS_OBSERVABILITY_IMPORT_KEY": "k",
		"ARTEMIS_OBSERVABILITY_CONTROL_PLANE": "false"}
	read := func(k string) string { return env[k] }

	if _, err := NewImporter(db, read).Pull(ctx); err != nil {
		t.Fatal(err)
	}
	if askedControl {
		t.Fatal("the control plane was asked for while Artemis Insight is not it")
	}
	delete(env, "ARTEMIS_OBSERVABILITY_CONTROL_PLANE") // the default: this instance is the control plane
	result, err := NewImporter(db, read).Pull(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if !askedControl {
		t.Fatal("control=1 was not sent")
	}
	if result.AgentClusters != 1 || result.EnrollTokens != 1 || result.AgentCerts != 1 || result.HubSettings != 1 || result.AppKeys != 1 {
		t.Fatalf("control rows added = %+v", result)
	}
	if got := count(t, db, `SELECT count(*) FROM observability.observability_app_keys k
		JOIN observability.observability_projects p ON p.id = k.project_id WHERE p.cluster = 'mobile' AND p.project = 'app'`); got != 1 {
		t.Fatalf("app key not on its project here: %d", got)
	}
	if got := count(t, db, `SELECT revision::int FROM observability.observability_hub_settings`); got != 4 {
		t.Fatalf("hub settings revision = %d", got)
	}
	again, err := NewImporter(db, read).Pull(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if again.AgentClusters+again.EnrollTokens+again.AgentCerts+again.HubSettings+again.AppKeys != 0 {
		t.Fatalf("second pull added control rows: %+v", again)
	}
}
