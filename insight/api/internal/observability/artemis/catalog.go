package artemis

import (
	"context"
	"errors"
	"net/url"
	"strings"
	"time"
)

// Phase 6: the service catalog. Datadog keeps who owns a service and where its
// code and runbook live; here the owner is an Artemis Insight team.

// CatalogEntry is what people record about one service of a workspace.
type CatalogEntry struct {
	Service       string    `json:"service"`
	TeamID        string    `json:"team_id"`
	Tier          string    `json:"tier"`
	RepositoryURL string    `json:"repository_url"`
	RunbookURL    string    `json:"runbook_url"`
	Description   string    `json:"description"`
	UpdatedBy     string    `json:"updated_by"`
	UpdatedAt     time.Time `json:"updated_at"`
}

// CatalogTiers are the tiers a service may have, most critical first.
var CatalogTiers = []string{"tier-1", "tier-2", "tier-3"}

// ErrInvalidCatalogEntry is an entry that fails validation.
var ErrInvalidCatalogEntry = errors.New("artemis: invalid catalog entry")

func validLink(raw string) bool {
	if raw == "" {
		return true
	}
	u, err := url.Parse(raw)
	return err == nil && len(raw) <= 500 && (u.Scheme == "https" || u.Scheme == "http") && u.Host != ""
}

// Validate checks an entry before it is stored.
func (e CatalogEntry) Validate() error {
	if !ValidLabel(e.Service) || len(e.TeamID) > 64 ||
		len(e.Description) > 1000 || !validLink(e.RepositoryURL) || !validLink(e.RunbookURL) ||
		(e.Tier != "" && !contains(CatalogTiers, e.Tier)) || strings.ContainsAny(e.TeamID, " \n\t,") {
		return ErrInvalidCatalogEntry
	}
	return nil
}

// CatalogEntries returns the workspace's recorded entries by service.
func (a *SQLAdapter) CatalogEntries(ctx context.Context, w Workspace) (map[string]CatalogEntry, error) {
	a.ensureSchema(ctx)
	rows, err := a.db.QueryContext(ctx, `
		SELECT service, team_id, tier, repository_url, runbook_url, description, updated_by, updated_at
		FROM observability.observability_service_catalog
		WHERE cluster = $1 AND project = $2`, w.Cluster, w.Project)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]CatalogEntry{}
	for rows.Next() {
		var e CatalogEntry
		if err := rows.Scan(&e.Service, &e.TeamID, &e.Tier, &e.RepositoryURL, &e.RunbookURL,
			&e.Description, &e.UpdatedBy, &e.UpdatedAt); err != nil {
			return nil, err
		}
		out[e.Service] = e
	}
	return out, rows.Err()
}

// SaveCatalogEntry stores one service's entry, replacing what was there.
func (a *SQLAdapter) SaveCatalogEntry(ctx context.Context, w Workspace, e CatalogEntry, actor string) error {
	if err := e.Validate(); err != nil {
		return err
	}
	a.ensureSchema(ctx)
	_, err := a.db.ExecContext(ctx, `
		INSERT INTO observability.observability_service_catalog
			(cluster, project, service, team_id, tier, repository_url, runbook_url, description, updated_by, updated_at)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, NOW())
		ON CONFLICT (cluster, project, service) DO UPDATE SET
			team_id = EXCLUDED.team_id, tier = EXCLUDED.tier,
			repository_url = EXCLUDED.repository_url, runbook_url = EXCLUDED.runbook_url,
			description = EXCLUDED.description, updated_by = EXCLUDED.updated_by, updated_at = NOW()`,
		w.Cluster, w.Project, e.Service, e.TeamID, e.Tier, e.RepositoryURL, e.RunbookURL,
		e.Description, actor)
	return err
}
