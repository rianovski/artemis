package artemis

import (
	"context"
	"errors"
	"testing"

	"artemis-insight/internal/observability/pgtesting"
)

func TestIntegrationDashboardsStayInTheirWorkspace(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	defer db.Close()
	store := NewSQLAdapter(db)
	ctx := context.Background()
	w := Workspace{Cluster: "dashboard-test", Project: t.Name()}
	other := Workspace{Cluster: w.Cluster, Project: "other"}
	draft := Dashboard{Name: " Requests ", Widgets: []Widget{{Title: "Rate", Type: "line", Query: MetricQuery{Metric: "requests_total", Aggregation: "sum", Function: "rate"}}}}
	saved, err := store.SaveDashboard(ctx, w, draft, "owner")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_, _ = db.ExecContext(ctx, "DELETE FROM observability.observability_dashboards WHERE cluster = $1 AND project = $2", w.Cluster, w.Project)
	})
	if saved.Name != "Requests" || saved.CreatedBy != "owner" || len(saved.Widgets) != 1 {
		t.Fatalf("saved = %+v", saved)
	}
	if _, err := store.DashboardByID(ctx, other, saved.ID); !errors.Is(err, ErrDashboardNotFound) {
		t.Fatalf("cross-workspace read = %v", err)
	}
	saved.Name = "Updated"
	if _, err := store.SaveDashboard(ctx, other, *saved, "intruder"); !errors.Is(err, ErrDashboardNotFound) {
		t.Fatalf("cross-workspace update = %v", err)
	}
	if err := store.DeleteDashboard(ctx, other, saved.ID); !errors.Is(err, ErrDashboardNotFound) {
		t.Fatalf("cross-workspace delete = %v", err)
	}
	updated, err := store.SaveDashboard(ctx, w, *saved, "leader")
	if err != nil || updated.CreatedBy != "owner" || updated.UpdatedBy != "leader" {
		t.Fatalf("update = %+v, %v", updated, err)
	}
	list, err := store.Dashboards(ctx, w)
	if err != nil || len(list) != 1 || list[0].Name != "Updated" {
		t.Fatalf("list = %+v, %v", list, err)
	}
	if err := store.DeleteDashboard(ctx, w, saved.ID); err != nil {
		t.Fatal(err)
	}
	list, err = store.Dashboards(ctx, w)
	if err != nil || len(list) != 0 {
		t.Fatalf("deleted list = %+v, %v", list, err)
	}
}

func TestIntegrationDashboardKeepsLayoutAndVariables(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	defer db.Close()
	store := NewSQLAdapter(db)
	ctx := context.Background()
	w := Workspace{Cluster: "dashboard-layout", Project: t.Name()}
	t.Cleanup(func() {
		_, _ = db.ExecContext(ctx, "DELETE FROM observability.observability_dashboards WHERE cluster = $1", w.Cluster)
	})
	draft := Dashboard{Name: "Ops", Variables: []DashboardVariable{{Name: "service", Label: "service_name", Default: "orders"}},
		Widgets: []Widget{
			{Title: "RPS", Type: "line", X: 0, Y: 0, W: 8, H: 3, Query: MetricQuery{Metric: "requests_total", Aggregation: "sum", Function: "rate"}},
			{Title: "Catatan", Type: "note", Text: "Runbook di wiki", X: 8, Y: 0, W: 4, H: 3},
			{Title: "Error log", Type: "log_stream", Search: "level:error", X: 0, Y: 3, W: 12, H: 4},
		}}
	saved, err := store.SaveDashboard(ctx, w, draft, "ana")
	if err != nil {
		t.Fatal(err)
	}
	got, err := store.DashboardByID(ctx, w, saved.ID)
	if err != nil || len(got.Variables) != 1 || got.Variables[0].Label != "service_name" || got.Widgets[1].Text != "Runbook di wiki" || got.Widgets[2].Search != "level:error" || got.Widgets[0].W != 8 {
		t.Fatalf("read back = %+v, %v", got, err)
	}
}
