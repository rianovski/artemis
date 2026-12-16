package artemis

import (
	"context"
	"database/sql"
	"errors"
	"strings"
	"sync/atomic"
	"time"

	"artemis-insight/internal/observability/schemainit"
)

// Schema is the per-team workspace grant. services/migrations/init_db.py runs
// the same statements on every deploy (TestSchemaMatchesTheMigration keeps
// them in step); ensureSchema runs them for a database the migration has not
// reached. Deny by default: a team sees a workspace only with a row here.
var Schema = []string{
	`CREATE SCHEMA IF NOT EXISTS observability;`,
	// Artemis Insight kept every module's audit trail in public.audit_events;
	// in Artemis Insight the module keeps its own, with the same columns.
	`CREATE TABLE IF NOT EXISTS observability.audit_events (
		audit_event_id SERIAL PRIMARY KEY,
		domain VARCHAR(80) NOT NULL,
		entity_id VARCHAR(100) NOT NULL,
		action VARCHAR(100) NOT NULL,
		actor VARCHAR(150) NOT NULL,
		details JSONB NOT NULL DEFAULT '{}'::jsonb,
		created_at TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP
	);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_team_scopes (
		team_id VARCHAR(64) NOT NULL,
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		granted_by VARCHAR(255) NOT NULL DEFAULT '',
		granted_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		PRIMARY KEY (team_id, cluster, project)
	);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_service_catalog (
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		service VARCHAR(253) NOT NULL,
		team_id VARCHAR(64) NOT NULL DEFAULT '',
		dependency_project_id VARCHAR(64) NOT NULL DEFAULT '',
		dependency_project_name VARCHAR(255) NOT NULL DEFAULT '',
		tier VARCHAR(16) NOT NULL DEFAULT '',
		repository_url TEXT NOT NULL DEFAULT '',
		runbook_url TEXT NOT NULL DEFAULT '',
		description TEXT NOT NULL DEFAULT '',
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		PRIMARY KEY (cluster, project, service)
	);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_dashboards (
		id BIGSERIAL PRIMARY KEY,
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		name VARCHAR(120) NOT NULL,
		widgets JSONB NOT NULL DEFAULT '[]'::jsonb,
		created_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	`CREATE INDEX IF NOT EXISTS observability_dashboards_workspace_idx
		ON observability.observability_dashboards (cluster, project);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_saved_views (
		id BIGSERIAL PRIMARY KEY,
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		page VARCHAR(32) NOT NULL,
		name VARCHAR(120) NOT NULL,
		state JSONB NOT NULL DEFAULT '{}'::jsonb,
		shared BOOLEAN NOT NULL DEFAULT FALSE,
		created_by VARCHAR(255) NOT NULL DEFAULT '',
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	`CREATE INDEX IF NOT EXISTS observability_saved_views_workspace_idx
		ON observability.observability_saved_views (cluster, project, page);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_notebooks (
		id BIGSERIAL PRIMARY KEY,
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		title VARCHAR(160) NOT NULL,
		cells JSONB NOT NULL DEFAULT '[]'::jsonb,
		created_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	`CREATE INDEX IF NOT EXISTS observability_notebooks_workspace_idx
		ON observability.observability_notebooks (cluster, project);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_issue_status (
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		issue_id VARCHAR(32) NOT NULL,
		status VARCHAR(16) NOT NULL,
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		PRIMARY KEY (cluster, project, issue_id)
	);`,
	`ALTER TABLE observability.observability_dashboards ADD COLUMN IF NOT EXISTS variables JSONB NOT NULL DEFAULT '[]'::jsonb;`,
	`CREATE TABLE IF NOT EXISTS observability.observability_monitors (
		id BIGSERIAL PRIMARY KEY,
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		name VARCHAR(120) NOT NULL,
		template VARCHAR(40) NOT NULL,
		service VARCHAR(253) NOT NULL DEFAULT '',
		pattern VARCHAR(200) NOT NULL DEFAULT '',
		warn DOUBLE PRECISION,
		critical DOUBLE PRECISION NOT NULL,
		for_minutes INTEGER NOT NULL DEFAULT 0,
		enabled BOOLEAN NOT NULL DEFAULT TRUE,
		created_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		evaluated_at TIMESTAMP WITH TIME ZONE,
		evaluation_failed BOOLEAN NOT NULL DEFAULT FALSE
	);`,
	`CREATE INDEX IF NOT EXISTS observability_monitors_workspace_idx
		ON observability.observability_monitors (cluster, project);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_monitor_states (
		monitor_id BIGINT NOT NULL REFERENCES observability.observability_monitors (id) ON DELETE CASCADE,
		group_key VARCHAR(512) NOT NULL,
		status VARCHAR(16) NOT NULL,
		value DOUBLE PRECISION,
		since TIMESTAMP WITH TIME ZONE NOT NULL,
		pending_status VARCHAR(16) NOT NULL DEFAULT '',
		pending_since TIMESTAMP WITH TIME ZONE,
		seen_at TIMESTAMP WITH TIME ZONE NOT NULL,
		PRIMARY KEY (monitor_id, group_key)
	);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_monitor_events (
		id BIGSERIAL PRIMARY KEY,
		monitor_id BIGINT NOT NULL REFERENCES observability.observability_monitors (id) ON DELETE CASCADE,
		group_key VARCHAR(512) NOT NULL,
		from_status VARCHAR(16) NOT NULL,
		to_status VARCHAR(16) NOT NULL,
		value DOUBLE PRECISION,
		at TIMESTAMP WITH TIME ZONE NOT NULL
	);`,
	`CREATE INDEX IF NOT EXISTS observability_monitor_events_monitor_idx
		ON observability.observability_monitor_events (monitor_id, at DESC);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_enroll_tokens (
		id BIGSERIAL PRIMARY KEY,
		token_hash VARCHAR(64) NOT NULL UNIQUE,
		cluster VARCHAR(63) NOT NULL,
		created_by VARCHAR(255) NOT NULL DEFAULT '',
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		expires_at TIMESTAMP WITH TIME ZONE NOT NULL,
		used_at TIMESTAMP WITH TIME ZONE,
		key_hash VARCHAR(64),
		revoked_at TIMESTAMP WITH TIME ZONE,
		cert_not_after TIMESTAMP WITH TIME ZONE
	);`,
	`ALTER TABLE observability.observability_enroll_tokens ADD COLUMN IF NOT EXISTS validity_days INTEGER NOT NULL DEFAULT 90;`,
	`ALTER TABLE observability.observability_enroll_tokens ADD COLUMN IF NOT EXISTS kind VARCHAR(16) NOT NULL DEFAULT 'cluster';`,
	`CREATE TABLE IF NOT EXISTS observability.observability_agent_clusters (
		cluster VARCHAR(63) PRIMARY KEY,
		desired_state VARCHAR(16) NOT NULL DEFAULT 'run',
		auto_update BOOLEAN NOT NULL DEFAULT TRUE,
		update_to VARCHAR(512) NOT NULL DEFAULT '',
		changed_by VARCHAR(255) NOT NULL DEFAULT '',
		changed_at TIMESTAMP WITH TIME ZONE,
		reported_state VARCHAR(16) NOT NULL DEFAULT '',
		reported_image VARCHAR(512) NOT NULL DEFAULT '',
		reported_workloads JSONB NOT NULL DEFAULT '[]'::jsonb,
		reported_message VARCHAR(1024) NOT NULL DEFAULT '',
		last_seen_at TIMESTAMP WITH TIME ZONE
	);`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS platform VARCHAR(16) NOT NULL DEFAULT 'kubernetes';`,
	`CREATE TABLE IF NOT EXISTS observability.observability_agent_hosts (
		cluster VARCHAR(63) NOT NULL,
		host VARCHAR(63) NOT NULL,
		os VARCHAR(16) NOT NULL DEFAULT '',
		os_version VARCHAR(128) NOT NULL DEFAULT '',
		arch VARCHAR(16) NOT NULL DEFAULT '',
		version VARCHAR(64) NOT NULL DEFAULT '',
		platform VARCHAR(16) NOT NULL DEFAULT '',
		docker BOOLEAN NOT NULL DEFAULT FALSE,
		iis BOOLEAN NOT NULL DEFAULT FALSE,
		iis_sites JSONB NOT NULL DEFAULT '[]'::jsonb,
		reported_state VARCHAR(16) NOT NULL DEFAULT '',
		message VARCHAR(1024) NOT NULL DEFAULT '',
		enrolled_at TIMESTAMP WITH TIME ZONE,
		last_seen_at TIMESTAMP WITH TIME ZONE,
		PRIMARY KEY (cluster, host)
	);`,
	`ALTER TABLE observability.observability_agent_hosts ADD COLUMN IF NOT EXISTS apm_targets JSONB;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS host_apm JSONB NOT NULL DEFAULT '{}'::jsonb;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS namespace_mode VARCHAR(8) NOT NULL DEFAULT 'all';`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS namespace_list JSONB NOT NULL DEFAULT '[]'::jsonb;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS namespace_revision BIGINT NOT NULL DEFAULT 0;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS applied_namespace_revision BIGINT;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS reported_namespaces JSONB NOT NULL DEFAULT '[]'::jsonb;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS apm_namespaces JSONB NOT NULL DEFAULT '[]'::jsonb;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS apm_overrides JSONB NOT NULL DEFAULT '{}'::jsonb;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS apm_revision BIGINT NOT NULL DEFAULT 0;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS applied_apm_revision BIGINT;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS apm_webhook VARCHAR(512);`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS reported_apm JSONB NOT NULL DEFAULT '[]'::jsonb;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS apm_restart JSONB;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS apm_restart_done BIGINT;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS apm_restart_queue JSONB NOT NULL DEFAULT '[]'::jsonb;`,
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS apm_restart_failures JSONB NOT NULL DEFAULT '[]'::jsonb;`,
	`CREATE TABLE IF NOT EXISTS observability.observability_agent_certs (
		serial VARCHAR(64) PRIMARY KEY,
		cluster VARCHAR(63) NOT NULL,
		not_after TIMESTAMP WITH TIME ZONE NOT NULL,
		issued_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		revoked_at TIMESTAMP WITH TIME ZONE
	);`,
	`CREATE INDEX IF NOT EXISTS observability_agent_certs_cluster_idx ON observability.observability_agent_certs (cluster);`,
	`INSERT INTO observability.observability_agent_certs (serial, cluster, not_after, issued_at)
		SELECT DISTINCT ON (s.serial) s.serial, s.cluster, s.not_after, s.issued_at FROM (
			SELECT UPPER(CASE WHEN LENGTH(details::jsonb->>'serial') % 2 = 1 THEN '0' || (details::jsonb->>'serial') ELSE details::jsonb->>'serial' END) AS serial,
				entity_id AS cluster, (details::jsonb->>'not_after')::timestamptz AS not_after, created_at AS issued_at
			FROM observability.audit_events
			WHERE domain = 'artemis-enrollment' AND action IN ('enrolled', 'renewed') AND details::jsonb ? 'serial' AND details::jsonb ? 'not_after'
		) s ORDER BY s.serial, s.issued_at
		ON CONFLICT (serial) DO NOTHING;`,
	`CREATE TABLE IF NOT EXISTS observability.observability_security_states (
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		finding_key VARCHAR(600) NOT NULL,
		status VARCHAR(16) NOT NULL,
		reason TEXT NOT NULL DEFAULT '',
		expires_at TIMESTAMP WITH TIME ZONE,
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		PRIMARY KEY (cluster, project, finding_key)
	);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_hub_settings (
		id SMALLINT PRIMARY KEY DEFAULT 1 CHECK (id = 1),
		settings JSONB NOT NULL DEFAULT '{}'::jsonb,
		revision BIGINT NOT NULL DEFAULT 0,
		changed_by VARCHAR(255) NOT NULL DEFAULT '',
		changed_at TIMESTAMP WITH TIME ZONE,
		applied_revision BIGINT NOT NULL DEFAULT 0,
		reported_message VARCHAR(1024) NOT NULL DEFAULT '',
		last_seen_at TIMESTAMP WITH TIME ZONE
	);`,
	`ALTER TABLE observability.observability_hub_settings ADD COLUMN IF NOT EXISTS reported_volumes JSONB NOT NULL DEFAULT '[]'::jsonb;`,
	`ALTER TABLE observability.observability_hub_settings ADD COLUMN IF NOT EXISTS reported_metric_retention VARCHAR(32) NOT NULL DEFAULT '';`,
	`CREATE TABLE IF NOT EXISTS observability.observability_slos (
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		service VARCHAR(253) NOT NULL,
		availability_target DOUBLE PRECISION NOT NULL,
		latency_target DOUBLE PRECISION NOT NULL,
		latency_threshold_ms INTEGER NOT NULL,
		window_days INTEGER NOT NULL,
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		PRIMARY KEY (cluster, project, service)
	);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_cve_details (
		id VARCHAR(100) PRIMARY KEY,
		data JSONB NOT NULL,
		fetched_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
}

// Grant is one team allowed into one workspace.
type Grant struct {
	TeamID    string    `json:"team_id"`
	Cluster   string    `json:"cluster"`
	Project   string    `json:"project"`
	GrantedBy string    `json:"granted_by"`
	GrantedAt time.Time `json:"granted_at"`
}

// ErrInvalidGrant is a grant without a team or with a malformed workspace.
var ErrInvalidGrant = errors.New("artemis: a grant needs a team id and a valid cluster and project")

// SQLAdapter keeps the grants.
type SQLAdapter struct {
	db              *sql.DB
	schema          *schemainit.Guard
	workspaceSchema *schemainit.Guard
	// workspacesSeeded is set once the one-time seeding is known to be done.
	workspacesSeeded atomic.Bool
	// box seals a connected Gatus's token (nil: tokens refused).
	box SecretBox
	// hubUsage reads how full each hub volume is, by claim, for auto-grow
	// (nil: volumes never grow on their own).
	hubUsage func(context.Context) (map[string]HubVolumeUse, error)
}

// WithHubUsage lets hub check-ins grow volumes set to grow (HubSettings.AutoGrow).
func (a *SQLAdapter) WithHubUsage(usage func(context.Context) (map[string]HubVolumeUse, error)) *SQLAdapter {
	a.hubUsage = usage
	return a
}

func NewSQLAdapter(db *sql.DB) *SQLAdapter {
	return &SQLAdapter{db: db, schema: schemainit.NewGuard("artemis"), workspaceSchema: schemainit.NewGuard("artemis-workspaces")}
}

func (a *SQLAdapter) ensureSchema(ctx context.Context) {
	a.schema.Ensure(ctx, a.db, func(r *schemainit.Runner) {
		for _, statement := range Schema {
			r.Exec(statement)
		}
		for _, statement := range SyntheticsSchema {
			r.Exec(statement)
		}
		for _, statement := range ManagedDatabasesSchema {
			r.Exec(statement)
		}
		for _, statement := range agentProjectSchema {
			r.Exec(statement)
		}
		for _, statement := range securityHistorySchema {
			r.Exec(statement)
		}
		for _, statement := range recentViewsSchema {
			r.Exec(statement)
		}
		for _, statement := range keptAnswersSchema {
			r.Exec(statement)
		}
	})
}

// Grants lists every team's access per project pair, for administrators: a
// workspace grant covers each of its projects. (The per-pair grant page reads
// this until it moves to workspaces.)
func (a *SQLAdapter) Grants(ctx context.Context) ([]Grant, error) {
	if err := a.ensureWorkspaces(ctx); err != nil {
		return nil, err
	}
	rows, err := a.db.QueryContext(ctx, `
		SELECT t.team_id, p.cluster, p.project, t.granted_by, t.granted_at
		FROM observability.observability_workspace_teams t
		JOIN observability.observability_projects p ON p.workspace_id = t.workspace_id
		ORDER BY p.cluster, p.project, t.team_id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	grants := []Grant{}
	for rows.Next() {
		var g Grant
		if err := rows.Scan(&g.TeamID, &g.Cluster, &g.Project, &g.GrantedBy, &g.GrantedAt); err != nil {
			return nil, err
		}
		grants = append(grants, g)
	}
	return grants, rows.Err()
}

// AllowedWorkspaces is the set of project pairs (Workspace.Key) any of these
// web team ids may open: every project of every workspace they are granted.
func (a *SQLAdapter) AllowedWorkspaces(ctx context.Context, teamIDs []string) (map[string]bool, error) {
	allowed := map[string]bool{}
	teams := []string{}
	for _, team := range teamIDs {
		if team = strings.TrimSpace(team); team != "" && !strings.Contains(team, ",") {
			teams = append(teams, team)
		}
	}
	if len(teams) == 0 {
		return allowed, nil
	}
	if err := a.ensureWorkspaces(ctx); err != nil {
		return nil, err
	}
	rows, err := a.db.QueryContext(ctx, `
		SELECT DISTINCT p.cluster, p.project
		FROM observability.observability_workspace_teams t
		JOIN observability.observability_projects p ON p.workspace_id = t.workspace_id
		WHERE t.team_id = ANY(string_to_array($1, ','))`, strings.Join(teams, ","))
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	for rows.Next() {
		var w Workspace
		if err := rows.Scan(&w.Cluster, &w.Project); err != nil {
			return nil, err
		}
		allowed[w.Key()] = true
	}
	return allowed, rows.Err()
}

// SetGrant adds or removes one team's access through a project pair: it
// changes the grant of the workspace that pair belongs to. Granting a pair
// that has no project yet gives it its own one-project workspace first.
func (a *SQLAdapter) SetGrant(ctx context.Context, teamID string, w Workspace, allowed bool, actor string) error {
	teamID = strings.TrimSpace(teamID)
	if teamID == "" || len(teamID) > 64 || strings.Contains(teamID, ",") || !ValidLabel(w.Cluster) || !ValidLabel(w.Project) {
		return ErrInvalidGrant
	}
	if err := a.ensureWorkspaces(ctx); err != nil {
		return err
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	id, found, err := workspaceIDForPair(ctx, tx, w, allowed, actor)
	if err != nil {
		return err
	}
	if !found {
		return nil
	}
	slug, err := lockWorkspace(ctx, tx, id)
	if err != nil {
		return err
	}
	if err := setWorkspaceTeam(ctx, tx, id, teamID, allowed, actor); err != nil {
		return err
	}
	if err := auditWorkspace(ctx, tx, slug, "team", actor, map[string]any{"team": teamID, "allowed": allowed, "via_cluster": w.Cluster, "via_project": w.Project}); err != nil {
		return err
	}
	return tx.Commit()
}

// AllSchema is every statement the module's tables need, in order: the
// statements each store also ensures on first use. Artemis Insight runs them at
// startup under its migration lock.
func AllSchema() []string {
	all := make([]string, 0, len(Schema)+len(SyntheticsSchema)+len(ManagedDatabasesSchema)+len(WorkspaceSchema)+len(notifySchema)+len(siemSchema))
	all = append(all, Schema...)
	all = append(all, SyntheticsSchema...)
	all = append(all, ManagedDatabasesSchema...)
	all = append(all, WorkspaceSchema...)
	all = append(all, notifySchema...)
	all = append(all, securityHistorySchema...)
	all = append(all, recentViewsSchema...)
	all = append(all, keptAnswersSchema...)
	all = append(all, azureSelectSchema...)
	return append(all, siemSchema...)
}
