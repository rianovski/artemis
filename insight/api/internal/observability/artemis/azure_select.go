package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Azure per project (2026-12-16): an application (project) of a workspace, or
// the whole workspace (project 0), checks the Azure resources it monitors;
// Artemis Insight's collector (azure_collector.go) reads only those, every minute, with
// Azure Monitor's batch API, and the application's Azure page lists its own and
// its workspace's. Before, the hub's exporter read every subscription every
// five minutes for administrators only.

var azureSelectSchema = []string{
	`CREATE TABLE IF NOT EXISTS observability.observability_azure_resources (
		workspace_id      BIGINT NOT NULL,
		resource_id       TEXT NOT NULL,
		resource_type     VARCHAR(128) NOT NULL,
		name              VARCHAR(300) NOT NULL,
		resource_group    VARCHAR(128) NOT NULL DEFAULT '',
		subscription_id   VARCHAR(64) NOT NULL,
		subscription_name VARCHAR(256) NOT NULL DEFAULT '',
		location          VARCHAR(64) NOT NULL,
		added_by          VARCHAR(128) NOT NULL DEFAULT '',
		added_at          TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	// project_id 0 is the whole workspace (what 50dd1f3 stored, per workspace only).
	`ALTER TABLE observability.observability_azure_resources ADD COLUMN IF NOT EXISTS project_id BIGINT NOT NULL DEFAULT 0;`,
	`ALTER TABLE observability.observability_azure_resources DROP CONSTRAINT IF EXISTS observability_azure_resources_pkey;`,
	`CREATE UNIQUE INDEX IF NOT EXISTS ux_obs_azure_resources ON observability.observability_azure_resources (workspace_id, project_id, resource_id);`,
	`CREATE INDEX IF NOT EXISTS ix_obs_azure_resources_id ON observability.observability_azure_resources (resource_id);`,
	// Per workspace again (2026-12-16, the user's call after a few hours per
	// application): checks made for one application become the workspace's.
	`DELETE FROM observability.observability_azure_resources a USING observability.observability_azure_resources b
		WHERE a.project_id <> 0 AND a.workspace_id = b.workspace_id AND a.resource_id = b.resource_id
		AND (b.project_id = 0 OR (b.project_id <> 0 AND a.project_id > b.project_id));`,
	`UPDATE observability.observability_azure_resources SET project_id = 0 WHERE project_id <> 0;`,
}

// AzureCatalogItem is one Azure resource the service principal sees, of a
// type Artemis reads.
type AzureCatalogItem struct {
	ID               string `json:"id"`
	Kind             string `json:"kind"`
	Type             string `json:"type"`
	Name             string `json:"name"`
	ResourceGroup    string `json:"resource_group"`
	SubscriptionID   string `json:"subscription_id"`
	SubscriptionName string `json:"subscription"`
	Location         string `json:"location"`
	// State is an App Service's or a VM's power state when Azure tells it.
	State string `json:"state,omitempty"`
}

// AzureCatalog is every resource that may be checked.
type AzureCatalog struct {
	GeneratedAt time.Time          `json:"generated_at"`
	Kinds       []AzureKindLabel   `json:"kinds"`
	Resources   []AzureCatalogItem `json:"resources"`
}

// AzureKindLabel names a kind for the checklist.
type AzureKindLabel struct {
	Key   string `json:"key"`
	Label string `json:"label"`
}

// AzureSelection is what one application of a workspace monitors (project
// 0: every application of it).
type AzureSelection struct {
	WorkspaceID int64              `json:"workspace_id"`
	ProjectID   int64              `json:"project_id"`
	Resources   []AzureCatalogItem `json:"resources"`
}

// AzureAnyProject reads a workspace's checks whatever application they are for.
const AzureAnyProject int64 = -1

// AzureKindLabels lists the kinds in page order.
func AzureKindLabels() []AzureKindLabel {
	out := make([]AzureKindLabel, 0, len(azureKinds))
	for _, k := range azureKinds {
		out = append(out, AzureKindLabel{Key: k.key, Label: k.label})
	}
	return out
}

// ErrAzureUnknownResource is a checked id the catalog does not hold.
var ErrAzureUnknownResource = errors.New("unknown Azure resource")

// maxAzureSelection bounds one workspace's checklist (the batch API reads 50
// a call; 5000 is 100 calls a minute, far under its quota).
const maxAzureSelection = 5000

func (a *SQLAdapter) ensureAzureSchema(ctx context.Context) {
	a.ensureSchema(ctx)
	for _, statement := range azureSelectSchema {
		_, _ = a.db.ExecContext(ctx, statement)
	}
}

// AzureSelection is what workspaceID checked for projectID (0: the whole
// workspace; AzureAnyProject: any of it); every workspace when workspaceID is 0.
func (a *SQLAdapter) AzureSelection(ctx context.Context, workspaceID, projectID int64) ([]AzureCatalogItem, error) {
	return a.azureSelection(ctx, workspaceID, projectID, false)
}

// AzureSelectionFor is what an application's Azure page lists: its own checks
// and its workspace's.
func (a *SQLAdapter) AzureSelectionFor(ctx context.Context, workspaceID, projectID int64) ([]AzureCatalogItem, error) {
	return a.azureSelection(ctx, workspaceID, projectID, true)
}

func (a *SQLAdapter) azureSelection(ctx context.Context, workspaceID, projectID int64, withWorkspace bool) ([]AzureCatalogItem, error) {
	a.ensureAzureSchema(ctx)
	query := `SELECT DISTINCT ON (resource_id) resource_id, resource_type, name, resource_group, subscription_id, subscription_name, location
		FROM observability.observability_azure_resources`
	args := []any{}
	if workspaceID > 0 {
		query += ` WHERE workspace_id = $1`
		args = append(args, workspaceID)
		switch {
		case withWorkspace:
			query += ` AND project_id IN (0, $2)`
			args = append(args, projectID)
		case projectID != AzureAnyProject:
			query += ` AND project_id = $2`
			args = append(args, projectID)
		}
	}
	query += ` ORDER BY resource_id`
	rows, err := a.db.QueryContext(ctx, query, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []AzureCatalogItem{}
	for rows.Next() {
		var item AzureCatalogItem
		if err := rows.Scan(&item.ID, &item.Type, &item.Name, &item.ResourceGroup, &item.SubscriptionID, &item.SubscriptionName, &item.Location); err != nil {
			return nil, err
		}
		if k := azureKindOf(item.Type); k != nil {
			item.Kind = k.key
		}
		out = append(out, item)
	}
	return out, rows.Err()
}

// SetAzureSelection replaces what workspaceID checked for projectID (0: the
// whole workspace) with items (already resolved against the catalog) and
// records who changed it.
func (a *SQLAdapter) SetAzureSelection(ctx context.Context, workspaceID, projectID int64, items []AzureCatalogItem, actor string) error {
	if workspaceID <= 0 || projectID < 0 {
		return ErrInvalidQuery
	}
	if len(items) > maxAzureSelection {
		return ErrInvalidQuery
	}
	a.ensureAzureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	ids := make([]string, 0, len(items))
	for _, item := range items {
		ids = append(ids, item.ID)
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM observability.observability_azure_resources
		WHERE workspace_id = $1 AND project_id = $2 AND NOT (resource_id = ANY(string_to_array($3, ',')))`, workspaceID, projectID, strings.Join(ids, ",")); err != nil {
		return err
	}
	for _, item := range items {
		if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_azure_resources
			(workspace_id, project_id, resource_id, resource_type, name, resource_group, subscription_id, subscription_name, location, added_by)
			VALUES ($1, $10, $2, $3, $4, $5, $6, $7, $8, $9)
			ON CONFLICT (workspace_id, project_id, resource_id) DO UPDATE SET name = EXCLUDED.name, resource_group = EXCLUDED.resource_group,
				subscription_name = EXCLUDED.subscription_name, location = EXCLUDED.location`,
			workspaceID, item.ID, strings.ToLower(item.Type), item.Name, item.ResourceGroup, item.SubscriptionID, item.SubscriptionName, strings.ToLower(item.Location), actor, projectID); err != nil {
			return err
		}
	}
	details, err := json.Marshal(map[string]any{"workspace_id": workspaceID, "project_id": projectID, "resources": len(items)})
	if err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('observability-azure', $1, 'select', $2, $3)`, strconv.FormatInt(workspaceID, 10), actor, string(details)); err != nil {
		return err
	}
	return tx.Commit()
}

// ResolveAzureSelection keeps the catalog's record of each id (ids it does
// not hold are ErrAzureUnknownResource), de-duplicated.
func ResolveAzureSelection(catalog *AzureCatalog, ids []string) ([]AzureCatalogItem, error) {
	byID := make(map[string]AzureCatalogItem, len(catalog.Resources))
	for _, item := range catalog.Resources {
		byID[item.ID] = item
	}
	seen := map[string]bool{}
	out := make([]AzureCatalogItem, 0, len(ids))
	for _, raw := range ids {
		id := strings.ToLower(strings.TrimSpace(raw))
		if seen[id] {
			continue
		}
		item, ok := byID[id]
		if !ok {
			return nil, ErrAzureUnknownResource
		}
		seen[id] = true
		out = append(out, item)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].ID < out[j].ID })
	return out, nil
}

// AzureFor narrows the Azure page to what one workspace checked. A checked
// resource with no data yet is listed with no values (waiting for its first
// minute); kinds the workspace checked nothing of are left out.
func AzureFor(all *Azure, selected []AzureCatalogItem) *Azure {
	out := &Azure{GeneratedAt: all.GeneratedAt, Kinds: []AzureKind{}, Subscriptions: []string{}, Resources: []AzureResource{}}
	byID := map[string]AzureResource{}
	for _, r := range all.Resources {
		byID[r.ID] = r
	}
	byKind := map[string][]AzureResource{}
	subscriptions := map[string]bool{}
	for _, item := range selected {
		r, ok := byID[item.ID]
		if !ok {
			if item.Kind == "" {
				continue
			}
			r = AzureResource{ID: item.ID, Kind: item.Kind, Name: item.Name, ResourceGroup: item.ResourceGroup,
				Subscription: item.SubscriptionName, Values: map[string]*float64{}}
		}
		byKind[r.Kind] = append(byKind[r.Kind], r)
		if r.Subscription != "" {
			subscriptions[r.Subscription] = true
		}
	}
	for _, kind := range azureKinds {
		list := byKind[kind.key]
		if len(list) == 0 {
			continue
		}
		sort.SliceStable(list, func(i, j int) bool { return strings.ToLower(list[i].Name) < strings.ToLower(list[j].Name) })
		out.Kinds = append(out.Kinds, AzureKind{Key: kind.key, Label: kind.label, Count: len(list), Columns: azureColumns(tableColumns(kind.columns))})
		out.Resources = append(out.Resources, list...)
	}
	for name := range subscriptions {
		out.Subscriptions = append(out.Subscriptions, name)
	}
	sort.Strings(out.Subscriptions)
	return out
}
