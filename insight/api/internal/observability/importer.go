package observability

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"strings"
	"time"
)

// While Artemis Insight and Artemis Insight both serve Observability (migration plan
// S3/S4), Artemis Insight copies what people made there: workspaces, projects,
// workspace grants, enabled monitors, security signals, the service catalog,
// SLO targets and issue status. It pulls Artemis Insight's export
// (GET /api/public/artemis/export, header X-API-Key) on start and every
// importEvery, on one replica.
//
// A row is only ever added, never changed or removed: something already here
// (by slug, cluster/project, or the row's own key) is left as it is, so an
// edit made in Artemis Insight survives the next pull. Deleting in Artemis Insight
// does not delete here.
//
// Env:
//
//	ARTEMIS_OBSERVABILITY_IMPORT_URL       Artemis Insight's base URL; empty = off
//	ARTEMIS_OBSERVABILITY_IMPORT_KEY       Artemis Insight's OBSERVABILITY_EXPORT_KEY
//	ARTEMIS_OBSERVABILITY_IMPORT_TEAM_MAP  web team id=Artemis Insight team id, comma separated
//	                                        (grants of unmapped teams are skipped)
//
// As the control plane (the default) the pull also copies what
// agents and the hub read (agent clusters, enrollment token hashes, agent
// certificate serials, hub settings, app key hashes), so agents keep their
// tokens and certificates when the edge points at Artemis Insight (plan step S5).
const (
	importLease = 74210104
	importEvery = 6 * time.Hour
	exportPath  = "/api/public/artemis/export"
)

// exportRows is another instance's artemis.Export: each row is its table's row as JSON.
type exportRows struct {
	Workspaces  []json.RawMessage `json:"workspaces"`
	Projects    []json.RawMessage `json:"projects"`
	Grants      []json.RawMessage `json:"grants"`
	Monitors    []json.RawMessage `json:"monitors"`
	Signals     []json.RawMessage `json:"siem_signals"`
	Catalog     []json.RawMessage `json:"service_catalog"`
	SLOs        []json.RawMessage `json:"slos"`
	IssueStatus []json.RawMessage `json:"issue_status"`
	Control     *struct {
		AgentClusters []json.RawMessage `json:"agent_clusters"`
		EnrollTokens  []json.RawMessage `json:"enroll_tokens"`
		AgentCerts    []json.RawMessage `json:"agent_certs"`
		HubSettings   []json.RawMessage `json:"hub_settings"`
		AppKeys       []json.RawMessage `json:"app_keys"`
	} `json:"control,omitempty"`
}

// ImportResult counts what one pull added.
type ImportResult struct {
	Workspaces, Projects, Grants, Monitors, Signals, Catalog, SLOs, IssueStatus int
	SkippedGrants                                                               int
	// The control plane's rows, when it was asked for.
	AgentClusters, EnrollTokens, AgentCerts, HubSettings, AppKeys int
}

// Importer pulls Artemis Insight's export into the observability schema.
type Importer struct {
	db      *sql.DB
	url     string
	key     string
	teamMap map[string]string
	client  *http.Client
	// control: this Artemis Insight is the control plane and asked for its rows.
	control bool
}

// ControlPlane reports whether this Artemis Insight serves agents and the hub.
// On unless ARTEMIS_OBSERVABILITY_CONTROL_PLANE is exactly "false": a second
// instance that only reads (a replica of another's data) switches it off.
func ControlPlane(env func(string) string) bool {
	return strings.TrimSpace(env("ARTEMIS_OBSERVABILITY_CONTROL_PLANE")) != "false"
}

// NewImporter is nil when the import is not configured.
func NewImporter(db *sql.DB, env func(string) string) *Importer {
	base := strings.TrimRight(strings.TrimSpace(env("ARTEMIS_OBSERVABILITY_IMPORT_URL")), "/")
	key := strings.TrimSpace(env("ARTEMIS_OBSERVABILITY_IMPORT_KEY"))
	if base == "" || key == "" {
		return nil
	}
	url := base + exportPath
	control := ControlPlane(env)
	if control {
		url += "?control=1"
	}
	return &Importer{db: db, url: url, key: key, teamMap: parseTeamMap(env("ARTEMIS_OBSERVABILITY_IMPORT_TEAM_MAP")),
		client: &http.Client{Timeout: 30 * time.Second}, control: control}
}

func parseTeamMap(raw string) map[string]string {
	out := map[string]string{}
	for _, pair := range strings.Split(raw, ",") {
		from, to, ok := strings.Cut(pair, "=")
		from, to = strings.TrimSpace(from), strings.TrimSpace(to)
		if ok && from != "" && to != "" {
			out[from] = to
		}
	}
	return out
}

// Run pulls now and every importEvery until ctx ends.
func (im *Importer) Run(ctx context.Context) {
	for {
		result, err := im.Pull(ctx)
		if err != nil {
			if ctx.Err() != nil {
				return
			}
			slog.WarnContext(ctx, "observability import failed", slog.String("cause", err.Error()))
		} else {
			slog.InfoContext(ctx, "observability import done", slog.Any("added", result))
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(importEvery):
		}
	}
}

// Pull reads the export and adds what is missing, in one transaction.
func (im *Importer) Pull(ctx context.Context) (ImportResult, error) {
	export, err := im.fetch(ctx)
	if err != nil {
		return ImportResult{}, err
	}
	if !im.control {
		// Only the control plane takes the control plane's rows, whatever was sent.
		export.Control = nil
	}
	return Apply(ctx, im.db, export, im.teamMap)
}

func (im *Importer) fetch(ctx context.Context) (exportRows, error) {
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, im.url, nil)
	if err != nil {
		return exportRows{}, err
	}
	request.Header.Set("X-API-Key", im.key)
	response, err := im.client.Do(request)
	if err != nil {
		return exportRows{}, err
	}
	defer response.Body.Close()
	if response.StatusCode != http.StatusOK {
		return exportRows{}, fmt.Errorf("export answered %d", response.StatusCode)
	}
	var export exportRows
	if err := json.NewDecoder(io.LimitReader(response.Body, 32<<20)).Decode(&export); err != nil {
		return exportRows{}, fmt.Errorf("export: %w", err)
	}
	return export, nil
}

// copiedTables are copied whole (every column but id) when no row with the
// same natural key exists. key is that natural key; "" means the table's own
// primary or unique key decides (ON CONFLICT DO NOTHING).
var copiedTables = []struct {
	table string
	key   []string
}{
	{"observability_monitors", []string{"cluster", "project", "template", "service", "pattern"}},
	{"observability_siem_signals", []string{"cluster", "namespace", "workload", "rule"}},
	{"observability_service_catalog", nil},
	{"observability_slos", nil},
	{"observability_issue_status", nil},
}

// Apply adds the export's missing rows in one transaction.
func Apply(ctx context.Context, db *sql.DB, export exportRows, teamMap map[string]string) (ImportResult, error) {
	var result ImportResult
	tx, err := db.BeginTx(ctx, nil)
	if err != nil {
		return result, err
	}
	defer func() { _ = tx.Rollback() }()

	add := func(query string, args ...any) (int, error) {
		res, err := tx.ExecContext(ctx, query, args...)
		if err != nil {
			return 0, err
		}
		n, _ := res.RowsAffected()
		return int(n), nil
	}
	for _, row := range export.Workspaces {
		n, err := add(`INSERT INTO observability.observability_workspaces (slug, name, created_by, created_at, updated_by, updated_at)
			SELECT slug, name, created_by, created_at, updated_by, updated_at
			FROM json_populate_record(NULL::observability.observability_workspaces, $1::json)
			ON CONFLICT (slug) DO NOTHING`, string(row))
		if err != nil {
			return result, fmt.Errorf("workspace: %w", err)
		}
		result.Workspaces += n
	}
	for _, row := range export.Projects {
		n, err := add(`INSERT INTO observability.observability_projects
				(workspace_id, kind, name, cluster, project, created_by, created_at, updated_by, updated_at, origins, mobile_settings)
			SELECT w.id, r.kind, r.name, r.cluster, r.project, r.created_by, r.created_at, r.updated_by, r.updated_at, r.origins, r.mobile_settings
			FROM json_populate_record(NULL::observability.observability_projects, $1::json) r
			JOIN observability.observability_workspaces w ON w.slug = ($1::json ->> 'workspace_slug')
			ON CONFLICT (cluster, project) DO NOTHING`, string(row))
		if err != nil {
			return result, fmt.Errorf("project: %w", err)
		}
		result.Projects += n
	}
	for _, row := range export.Grants {
		var grant struct {
			WorkspaceSlug string `json:"workspace_slug"`
			TeamID        string `json:"team_id"`
		}
		if err := json.Unmarshal(row, &grant); err != nil {
			return result, fmt.Errorf("grant: %w", err)
		}
		team, ok := teamMap[grant.TeamID]
		if !ok {
			result.SkippedGrants++
			continue
		}
		n, err := add(`INSERT INTO observability.observability_workspace_teams (workspace_id, team_id, granted_by)
			SELECT id, $2, 'console import' FROM observability.observability_workspaces WHERE slug = $1
			ON CONFLICT DO NOTHING`, grant.WorkspaceSlug, team)
		if err != nil {
			return result, fmt.Errorf("grant: %w", err)
		}
		result.Grants += n
	}
	counts := []*int{&result.Monitors, &result.Signals, &result.Catalog, &result.SLOs, &result.IssueStatus}
	rows := [][]json.RawMessage{export.Monitors, export.Signals, export.Catalog, export.SLOs, export.IssueStatus}
	for i, t := range copiedTables {
		if len(rows[i]) == 0 {
			continue
		}
		queryFor, err := copyQuery(ctx, tx, t.table, t.key)
		if err != nil {
			return result, err
		}
		for _, row := range rows[i] {
			query, err := queryFor(row)
			if err != nil {
				return result, err
			}
			n, err := add(query, string(row))
			if err != nil {
				return result, fmt.Errorf("%s: %w", t.table, err)
			}
			*counts[i] += n
		}
	}
	if export.Control != nil {
		if err := applyControl(ctx, tx, export, &result, add); err != nil {
			return result, err
		}
	}
	return result, tx.Commit()
}

// applyControl copies the control plane's rows: each table's own key decides
// what is already here; an app key moves to the project with its cluster/project.
func applyControl(ctx context.Context, tx *sql.Tx, export exportRows, result *ImportResult, add func(string, ...any) (int, error)) error {
	c := export.Control
	tables := []struct {
		table string
		rows  []json.RawMessage
		count *int
	}{
		{"observability_agent_clusters", c.AgentClusters, &result.AgentClusters},
		{"observability_enroll_tokens", c.EnrollTokens, &result.EnrollTokens},
		{"observability_agent_certs", c.AgentCerts, &result.AgentCerts},
		{"observability_hub_settings", c.HubSettings, &result.HubSettings},
	}
	for _, t := range tables {
		if len(t.rows) == 0 {
			continue
		}
		queryFor, err := copyQuery(ctx, tx, t.table, nil)
		if err != nil {
			return err
		}
		for _, row := range t.rows {
			query, err := queryFor(row)
			if err != nil {
				return err
			}
			n, err := add(query, string(row))
			if err != nil {
				return fmt.Errorf("%s: %w", t.table, err)
			}
			*t.count += n
		}
	}
	for _, row := range c.AppKeys {
		n, err := add(`INSERT INTO observability.observability_app_keys (project_id, key_sha256, key_hint, created_by, created_at, expires_at, revoked_at)
			SELECT p.id, r.key_sha256, r.key_hint, r.created_by, r.created_at, r.expires_at, r.revoked_at
			FROM json_populate_record(NULL::observability.observability_app_keys, $1::json) r
			JOIN observability.observability_projects p
			  ON p.cluster = ($1::json ->> 'project_cluster') AND p.project = ($1::json ->> 'project_project')
			ON CONFLICT (key_sha256) DO NOTHING`, string(row))
		if err != nil {
			return fmt.Errorf("app key: %w", err)
		}
		result.AppKeys += n
	}
	return nil
}

// copyQuery returns, per JSON row, an insert into table naming only the
// columns (but id) the row carries, so a column it leaves out takes its
// default instead of NULL (json_populate_record fills a missing key with NULL).
func copyQuery(ctx context.Context, tx *sql.Tx, table string, key []string) (func(json.RawMessage) (string, error), error) {
	rows, err := tx.QueryContext(ctx, `SELECT column_name FROM information_schema.columns
		WHERE table_schema = 'observability' AND table_name = $1 AND column_name <> 'id' ORDER BY ordinal_position`, table)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	columns := []string{}
	for rows.Next() {
		var c string
		if err := rows.Scan(&c); err != nil {
			return nil, err
		}
		columns = append(columns, c)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	if len(columns) == 0 {
		return nil, errors.New(table + " does not exist")
	}
	full := "observability." + table
	conflict := " ON CONFLICT DO NOTHING"
	if len(key) > 0 {
		match := make([]string, len(key))
		for i, k := range key {
			match[i] = fmt.Sprintf(`e.%q = r.%q`, k, k)
		}
		conflict = fmt.Sprintf(" WHERE NOT EXISTS (SELECT 1 FROM %s e WHERE %s)", full, strings.Join(match, " AND "))
	}
	return func(row json.RawMessage) (string, error) {
		var fields map[string]json.RawMessage
		if err := json.Unmarshal(row, &fields); err != nil {
			return "", fmt.Errorf("%s: %w", table, err)
		}
		present := []string{}
		for _, c := range columns {
			if _, ok := fields[c]; ok {
				present = append(present, fmt.Sprintf("%q", c))
			}
		}
		if len(present) == 0 {
			return "", fmt.Errorf("%s: row has no known column", table)
		}
		return fmt.Sprintf(`INSERT INTO %s (%s) SELECT r.%s FROM json_populate_record(NULL::%s, $1::json) r`,
			full, strings.Join(present, ", "), strings.Join(present, ", r."), full) + conflict, nil
	}, nil
}
