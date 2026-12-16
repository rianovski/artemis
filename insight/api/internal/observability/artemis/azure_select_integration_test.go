package artemis

import (
	"context"
	"testing"

	"artemis-insight/internal/observability/pgtesting"
)

// A workspace's checklist (project 0) is replaced as a whole; each of its
// applications' pages reads it; the collector reads every check, each
// resource once. A table from 50dd1f3 (primary key without project_id) keeps
// its rows.
func TestAzureSelectionIsReplacedPerWorkspace(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	for _, statement := range []string{`CREATE SCHEMA IF NOT EXISTS observability`, Schema[0],
		`DROP TABLE IF EXISTS observability.observability_azure_resources`,
		// The table as 50dd1f3 made it on production.
		`CREATE TABLE observability.observability_azure_resources (
			workspace_id BIGINT NOT NULL, resource_id TEXT NOT NULL, resource_type VARCHAR(128) NOT NULL, name VARCHAR(300) NOT NULL,
			resource_group VARCHAR(128) NOT NULL DEFAULT '', subscription_id VARCHAR(64) NOT NULL, subscription_name VARCHAR(256) NOT NULL DEFAULT '',
			location VARCHAR(64) NOT NULL, added_by VARCHAR(128) NOT NULL DEFAULT '', added_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
			PRIMARY KEY (workspace_id, resource_id))`,
		`INSERT INTO observability.observability_azure_resources (workspace_id, resource_id, resource_type, name, subscription_id, location)
			VALUES (9101, '/old', 'microsoft.web/sites', 'old', 's', 'southeastasia')`,
	} {
		if _, err := db.ExecContext(ctx, statement); err != nil {
			t.Fatal(err)
		}
	}
	store := NewSQLAdapter(db)
	app := AzureCatalogItem{ID: "/subscriptions/s/resourcegroups/rg/providers/microsoft.web/sites/orders", Type: "Microsoft.Web/sites", Name: "orders",
		ResourceGroup: "rg", SubscriptionID: "s", SubscriptionName: "Sub", Location: "SoutheastAsia"}
	vm := AzureCatalogItem{ID: "/subscriptions/s/resourcegroups/rg/providers/microsoft.compute/virtualmachines/vm1", Type: "microsoft.compute/virtualmachines", Name: "vm1", SubscriptionID: "s", Location: "eastasia"}
	ids := func(items []AzureCatalogItem, err error) []string {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
		out := []string{}
		for _, item := range items {
			out = append(out, item.ID)
		}
		return out
	}
	if got := ids(store.AzureSelection(ctx, 9101, 0)); len(got) != 1 || got[0] != "/old" {
		t.Fatalf("migrated = %v", got)
	}
	for _, step := range []struct {
		ws    int64
		items []AzureCatalogItem
	}{{9101, []AzureCatalogItem{app, vm}}, {9102, []AzureCatalogItem{app}}, {9101, []AzureCatalogItem{app}}} {
		if err := store.SetAzureSelection(ctx, step.ws, 0, step.items, "tester"); err != nil {
			t.Fatal(err)
		}
	}
	if got := ids(store.AzureSelection(ctx, 9101, 0)); len(got) != 1 || got[0] != app.ID {
		t.Fatalf("workspace 9101 = %v", got)
	}
	// Any application of 9101 shows the workspace's checks.
	if got := ids(store.AzureSelectionFor(ctx, 9101, 7)); len(got) != 1 || got[0] != app.ID {
		t.Fatalf("an application's page = %v", got)
	}
	one, _ := store.AzureSelection(ctx, 9101, 0)
	if one[0].Kind != "appservice" || one[0].Location != "southeastasia" || one[0].Type != "microsoft.web/sites" {
		t.Fatalf("stored = %+v", one[0])
	}
	count := 0
	for _, id := range ids(store.AzureSelection(ctx, 0, AzureAnyProject)) {
		if id == app.ID {
			count++
		}
		if id == vm.ID {
			t.Fatal("vm1 was unchecked but is still read")
		}
	}
	if count != 1 {
		t.Fatalf("orders read %d times", count)
	}
	if err := store.SetAzureSelection(ctx, 9101, 0, nil, "tester"); err != nil {
		t.Fatal(err)
	}
	if got := ids(store.AzureSelection(ctx, 9101, 0)); len(got) != 0 {
		t.Fatalf("cleared = %v", got)
	}
	if err := store.SetAzureSelection(ctx, 9101, -1, nil, "tester"); err == nil {
		t.Fatal("a negative project was accepted")
	}
	var audits int
	if err := db.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.audit_events WHERE domain = 'observability-azure' AND entity_id IN ('9101', '9102')`).Scan(&audits); err != nil || audits < 4 {
		t.Fatalf("audits = %d %v", audits, err)
	}
}

// Back to per workspace: running the schema moves an application's checks to
// its workspace, once each.
func TestAzureSelectionMovesApplicationChecksToTheWorkspace(t *testing.T) {
	db := pgtesting.OpenDB(t, pgtesting.SkipUnlessConfigured(t))
	ctx := context.Background()
	for _, statement := range append([]string{`CREATE SCHEMA IF NOT EXISTS observability`, Schema[0], `DROP TABLE IF EXISTS observability.observability_azure_resources`}, azureSelectSchema...) {
		if _, err := db.ExecContext(ctx, statement); err != nil {
			t.Fatal(err)
		}
	}
	for _, row := range []string{`(9201, 0, '/a')`, `(9201, 7, '/a')`, `(9201, 7, '/b')`, `(9201, 8, '/b')`, `(9201, 8, '/c')`} {
		if _, err := db.ExecContext(ctx, `INSERT INTO observability.observability_azure_resources (workspace_id, project_id, resource_id, resource_type, name, subscription_id, location)
			SELECT w, p, r, 'microsoft.web/sites', r, 's', 'southeastasia' FROM (VALUES `+row+`) v(w, p, r)`); err != nil {
			t.Fatal(err)
		}
	}
	for _, statement := range azureSelectSchema {
		if _, err := db.ExecContext(ctx, statement); err != nil {
			t.Fatal(err)
		}
	}
	rows, err := db.QueryContext(ctx, `SELECT project_id, resource_id FROM observability.observability_azure_resources WHERE workspace_id = 9201 ORDER BY resource_id`)
	if err != nil {
		t.Fatal(err)
	}
	defer rows.Close()
	got := []string{}
	for rows.Next() {
		var project int64
		var id string
		if err := rows.Scan(&project, &id); err != nil {
			t.Fatal(err)
		}
		if project != 0 {
			t.Fatalf("%s stays with application %d", id, project)
		}
		got = append(got, id)
	}
	if len(got) != 3 || got[0] != "/a" || got[1] != "/b" || got[2] != "/c" {
		t.Fatalf("workspace 9201 = %v", got)
	}
}
