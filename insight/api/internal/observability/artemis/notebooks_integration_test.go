package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"testing"
	"time"

	"artemis-insight/internal/observability/pgtesting"
)

func TestIntegrationSavedViewsAndNotebooksStayInTheirWorkspace(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	// Closed by a cleanup, which runs after the row cleanup below (a defer
	// would close it first and leave the rows behind).
	t.Cleanup(func() { db.Close() })
	store := NewSQLAdapter(db)
	ctx := context.Background()
	w := Workspace{Cluster: "notebook-test", Project: t.Name()}
	other := Workspace{Cluster: w.Cluster, Project: "other"}
	t.Cleanup(func() {
		for _, table := range []string{"observability_saved_views", "observability_notebooks"} {
			_, _ = db.ExecContext(ctx, "DELETE FROM observability."+table+" WHERE cluster = $1", w.Cluster)
		}
	})

	view, err := store.SaveSavedView(ctx, w, SavedView{Page: "logs", Name: " Errors ", State: json.RawMessage(`{"level":"error"}`)}, "ana")
	if err != nil || view.Name != "Errors" || view.CreatedBy != "ana" || view.Shared {
		t.Fatalf("saved view = %+v, %v", view, err)
	}
	if list, _ := store.SavedViews(ctx, w, "logs", "budi"); len(list) != 0 {
		t.Fatalf("private view listed for another person: %+v", list)
	}
	if _, err := store.SavedViewByID(ctx, w, view.ID, "budi"); !errors.Is(err, ErrSavedViewNotFound) {
		t.Fatalf("private view read by another person = %v", err)
	}
	view.Shared = true
	if _, err := store.SaveSavedView(ctx, other, *view, "ana"); !errors.Is(err, ErrSavedViewNotFound) {
		t.Fatalf("cross-workspace update = %v", err)
	}
	if _, err := store.SaveSavedView(ctx, w, *view, "ana"); err != nil {
		t.Fatal(err)
	}
	if list, _ := store.SavedViews(ctx, w, "logs", "budi"); len(list) != 1 || string(list[0].State) != `{"level": "error"}` {
		t.Fatalf("shared view = %+v", list)
	}
	if list, _ := store.SavedViews(ctx, other, "logs", "ana"); len(list) != 0 {
		t.Fatalf("view leaked into another workspace: %+v", list)
	}
	if err := store.DeleteSavedView(ctx, other, view.ID); !errors.Is(err, ErrSavedViewNotFound) {
		t.Fatalf("cross-workspace delete = %v", err)
	}
	if err := store.DeleteSavedView(ctx, w, view.ID); err != nil {
		t.Fatal(err)
	}

	// Views saved on the pages removed in phase 11.0 list in their explorer.
	if _, err := db.ExecContext(ctx, `INSERT INTO observability.observability_saved_views (cluster, project, page, name, state, shared, created_by)
		VALUES ($1, $2, 'log-patterns', 'Old patterns', '{"service":"orders","q":"time out"}', TRUE, 'ana'),
		       ($1, $2, 'trace-analytics', 'Old routes', '{"group_by":"span.http.route","measure":"p95"}', FALSE, 'ana')`, w.Cluster, w.Project); err != nil {
		t.Fatal(err)
	}
	if list, _ := store.SavedViews(ctx, w, "logs", "budi"); len(list) != 1 || list[0].Page != "logs" || string(list[0].State) != `{"search":"service:orders \"time out\"","viz":"patterns"}` {
		t.Fatalf("legacy log view = %+v", list)
	}
	if list, _ := store.SavedViews(ctx, w, "traces", "ana"); len(list) != 1 || string(list[0].State) != `{"group_by":"span.http.route","measure":"p95","viz":"timeseries"}` {
		t.Fatalf("legacy trace view = %+v", list)
	}
	if _, err := store.SaveSavedView(ctx, w, SavedView{Page: "log-patterns", Name: "new", State: json.RawMessage(`{}`)}, "ana"); !errors.Is(err, ErrInvalidSavedView) {
		t.Fatalf("saving on a removed page = %v", err)
	}

	book := Notebook{Title: "Checkout 402", Cells: []NotebookCell{{Type: "text", Text: "why"}, {Type: "logs", Service: "orders", Level: "error"}}}
	saved, err := store.SaveNotebook(ctx, w, book, "ana")
	if err != nil || saved.CreatedBy != "ana" || len(saved.Cells) != 2 || saved.Cells[1].Service != "orders" {
		t.Fatalf("notebook = %+v, %v", saved, err)
	}
	if _, err := store.NotebookByID(ctx, other, saved.ID); !errors.Is(err, ErrNotebookNotFound) {
		t.Fatalf("cross-workspace read = %v", err)
	}
	saved.Title = "Checkout 402 (selesai)"
	updated, err := store.SaveNotebook(ctx, w, *saved, "budi")
	if err != nil || updated.CreatedBy != "ana" || updated.UpdatedBy != "budi" {
		t.Fatalf("update = %+v, %v", updated, err)
	}
	if list, err := store.Notebooks(ctx, w); err != nil || len(list) != 1 || list[0].Title != "Checkout 402 (selesai)" {
		t.Fatalf("list = %+v, %v", list, err)
	}
	if err := store.DeleteNotebook(ctx, w, saved.ID); err != nil {
		t.Fatal(err)
	}
}

func TestIntegrationIssueStatusStaysInItsWorkspace(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	defer db.Close()
	store := NewSQLAdapter(db)
	ctx := context.Background()
	w := Workspace{Cluster: "issue-test", Project: t.Name()}
	other := Workspace{Cluster: w.Cluster, Project: "other"}
	t.Cleanup(func() {
		_, _ = db.ExecContext(ctx, "DELETE FROM observability.observability_issue_status WHERE cluster = $1", w.Cluster)
	})
	if err := store.SetIssueState(ctx, w, "0123456789ab", "resolved", "ana"); err != nil {
		t.Fatal(err)
	}
	states, err := store.IssueStates(ctx, w)
	if err != nil || states["0123456789ab"].Status != "resolved" || states["0123456789ab"].UpdatedBy != "ana" {
		t.Fatalf("states = %+v, %v", states, err)
	}
	if found, _ := store.IssueStates(ctx, other); len(found) != 0 {
		t.Fatalf("status leaked into another workspace: %+v", found)
	}
	if err := store.SetIssueState(ctx, w, "0123456789ab", "open", "budi"); err != nil {
		t.Fatal(err)
	}
	if found, _ := store.IssueStates(ctx, w); len(found) != 0 {
		t.Fatalf("reopened issue kept a row: %+v", found)
	}
	for _, bad := range [][2]string{{"0123456789ab", "deleted"}, {"x' OR 1=1", "resolved"}} {
		if err := store.SetIssueState(ctx, w, bad[0], bad[1], "ana"); err != ErrInvalidIssueStatus {
			t.Errorf("%v = %v", bad, err)
		}
	}
}

func TestIntegrationSecurityDecisionsExpireAndAreAudited(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	defer db.Close()
	store := NewSQLAdapter(db)
	ctx := context.Background()
	w := Workspace{Cluster: "security-test", Project: t.Name()}
	t.Cleanup(func() {
		_, _ = db.ExecContext(ctx, "DELETE FROM observability.observability_security_states WHERE cluster = $1", w.Cluster)
		_, _ = db.ExecContext(ctx, "DELETE FROM observability.audit_events WHERE domain = 'observability-security' AND entity_id LIKE 'security-test/%'")
	})
	key := FindingKey("vuln", "artemis-demo", "orders", "CVE-2024-1")
	soon := time.Now().Add(48 * time.Hour)
	if err := store.SetFindingState(ctx, w, key, "accepted", "", &soon, "ana"); err != ErrInvalidFindingState {
		t.Fatalf("accepted without a reason = %v", err)
	}
	if err := store.SetFindingState(ctx, w, key, "accepted", "base image update planned", nil, "ana"); err != ErrInvalidFindingState {
		t.Fatalf("accepted without an expiry = %v", err)
	}
	if err := store.SetFindingState(ctx, w, key, "accepted", "base image update planned", &soon, "ana"); err != nil {
		t.Fatal(err)
	}
	states, err := store.FindingStates(ctx, w)
	if err != nil || states[key].Status != "accepted" || states[key].ExpiresAt == nil || states[key].Reason == "" {
		t.Fatalf("states = %+v, %v", states, err)
	}
	// An expired accepted risk is open again.
	if _, err := db.ExecContext(ctx, "UPDATE observability.observability_security_states SET expires_at = NOW() - INTERVAL '1 hour' WHERE cluster = $1", w.Cluster); err != nil {
		t.Fatal(err)
	}
	if found, _ := store.FindingStates(ctx, w); len(found) != 0 {
		t.Fatalf("expired decision still applies: %+v", found)
	}
	if err := store.SetFindingState(ctx, w, key, "open", "", nil, "budi"); err != nil {
		t.Fatal(err)
	}
	var audited int
	if err := db.QueryRowContext(ctx, "SELECT COUNT(*) FROM observability.audit_events WHERE domain = 'observability-security' AND entity_id = $1", w.Cluster+"/"+w.Project).Scan(&audited); err != nil || audited != 2 {
		t.Fatalf("audit rows = %d, %v", audited, err)
	}
}
