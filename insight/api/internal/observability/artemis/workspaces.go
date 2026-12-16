package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"regexp"
	"strings"
	"time"

	"artemis-insight/internal/observability/schemainit"
)

// Workspaces and projects (docs/OBSERVABILITY_WORKSPACES_PLAN.md, phase 1).
//
// A workspace is created by an administrator and is what teams are granted.
// A project is one data source inside it and is exactly one cluster/project
// label pair, the scope every page already queries (type Workspace). So a
// project exists, can be granted and opens before it sends anything, and the
// query layer is unchanged.
//
// observability_team_scopes (team × pair) is no longer read for access. It is
// seeded from once, and still written by SetGrant so an older image rolled
// back to sees the same grants.

// WorkspaceSchema mirrors the init_db.py block of 2026-11-12
// (TestWorkspaceSchemaMatchesTheMigration keeps the two in step).
var WorkspaceSchema = []string{
	`CREATE TABLE IF NOT EXISTS observability.observability_workspaces (
		id BIGSERIAL PRIMARY KEY,
		slug VARCHAR(63) NOT NULL UNIQUE,
		name VARCHAR(120) NOT NULL,
		created_by VARCHAR(255) NOT NULL DEFAULT '',
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_projects (
		id BIGSERIAL PRIMARY KEY,
		workspace_id BIGINT NOT NULL REFERENCES observability.observability_workspaces (id),
		kind VARCHAR(16) NOT NULL,
		name VARCHAR(120) NOT NULL,
		cluster VARCHAR(253) NOT NULL,
		project VARCHAR(253) NOT NULL,
		created_by VARCHAR(255) NOT NULL DEFAULT '',
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		updated_by VARCHAR(255) NOT NULL DEFAULT '',
		updated_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		UNIQUE (cluster, project)
	);`,
	`CREATE INDEX IF NOT EXISTS observability_projects_workspace_idx
		ON observability.observability_projects (workspace_id);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_workspace_teams (
		workspace_id BIGINT NOT NULL REFERENCES observability.observability_workspaces (id) ON DELETE CASCADE,
		team_id VARCHAR(64) NOT NULL,
		granted_by VARCHAR(255) NOT NULL DEFAULT '',
		granted_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		PRIMARY KEY (workspace_id, team_id)
	);`,
	`CREATE TABLE IF NOT EXISTS observability.observability_workspace_state (
		id SMALLINT PRIMARY KEY,
		seeded_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW()
	);`,
	// Phase 3: app keys (hashes only) and web origins.
	`ALTER TABLE observability.observability_projects ADD COLUMN IF NOT EXISTS origins JSONB NOT NULL DEFAULT '[]'::jsonb;`,
	`CREATE TABLE IF NOT EXISTS observability.observability_app_keys (
		id BIGSERIAL PRIMARY KEY,
		project_id BIGINT NOT NULL REFERENCES observability.observability_projects (id) ON DELETE CASCADE,
		key_sha256 CHAR(64) NOT NULL UNIQUE,
		key_hint VARCHAR(16) NOT NULL,
		created_by VARCHAR(255) NOT NULL DEFAULT '',
		created_at TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT NOW(),
		expires_at TIMESTAMP WITH TIME ZONE,
		revoked_at TIMESTAMP WITH TIME ZONE
	);`,
	`CREATE INDEX IF NOT EXISTS observability_app_keys_project_idx
		ON observability.observability_app_keys (project_id);`,
	`ALTER TABLE observability.observability_hub_settings ADD COLUMN IF NOT EXISTS applied_apps_revision VARCHAR(64) NOT NULL DEFAULT '';`,
	// Mobile RUM G0: a mobile or web project's own settings (journeys, user
	// hashing, R8 pipeline, the SDK's remote config).
	`ALTER TABLE observability.observability_projects ADD COLUMN IF NOT EXISTS mobile_settings JSONB NOT NULL DEFAULT '{}'::jsonb;`,
	// A cluster project may hold a web app's and a mobile app's keys at once:
	// each key says which ("web" or "mobile"), so either can move out again.
	// Empty on a web or mobile project (its kind says) and on keys made
	// before this column, which were all web.
	`ALTER TABLE observability.observability_app_keys ADD COLUMN IF NOT EXISTS app_kind VARCHAR(16) NOT NULL DEFAULT '';`,
	// Phase 18: where an agent project's agent runs. Empty is a Kubernetes
	// cluster; "linux" and "windows" are a group of VMs or of Windows Servers,
	// whose pages leave out what that OS cannot send.
	`ALTER TABLE observability.observability_projects ADD COLUMN IF NOT EXISTS platform VARCHAR(16) NOT NULL DEFAULT '';`,
}

// Project kinds. An agent project is a cluster (Kubernetes or VM) or one
// project label inside it; mobile and web projects report through the hub's
// intake under the pair kind/slug. An Azure project (2026-12-16) sends
// nothing itself: it shows the Azure resources its workspace checks, under
// the pair azure/slug.
const (
	ProjectAgent  = "agent"
	ProjectMobile = "mobile"
	ProjectWeb    = "web"
	ProjectAzure  = "azure"
)

// TakesWebRUM says whether a project of this kind may hold browser RUM keys
// and sites: a web project of its own, or a cluster project that keeps its
// frontends' RUM under its own pair, next to its services.
func TakesWebRUM(kind string) bool { return kind == ProjectWeb || kind == ProjectAgent }

// TakesMobile says the same for a mobile app's keys and settings.
func TakesMobile(kind string) bool { return kind == ProjectMobile || kind == ProjectAgent }

// AppKinds are the apps a key can be for: what a cluster project's key says.
var AppKinds = []string{ProjectWeb, ProjectMobile}

// keyKindSQL is the app a key is for, in SQL over app_keys k joined to its
// project p: its own app_kind, else its project's kind (a cluster project's
// keys from before app_kind were all web).
const keyKindSQL = `COALESCE(NULLIF(k.app_kind, ''), CASE p.kind WHEN 'agent' THEN 'web' ELSE p.kind END)`

// ProjectKinds lists the kinds a project may have.
var ProjectKinds = []string{ProjectAgent, ProjectMobile, ProjectWeb, ProjectAzure}

var (
	// ErrInvalidRegistry is a name, slug, kind or pair the registry refuses.
	ErrInvalidRegistry = errors.New("artemis: invalid workspace or project")
	// ErrRegistryNotFound is a workspace or project id that does not exist.
	ErrRegistryNotFound = errors.New("artemis: workspace or project not found")
	// ErrRegistryConflict is a slug or pair already taken, or a workspace
	// that still holds projects.
	ErrRegistryConflict = errors.New("artemis: workspace or project conflicts")
)

var workspaceSlugPattern = regexp.MustCompile(`^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$`)

// projectLabelPattern is a Kubernetes label value, what an agent's project
// label can hold. A new agent project's cluster must also be a name the
// chart accepts (enrollClusterPattern).
var projectLabelPattern = regexp.MustCompile(`^[A-Za-z0-9]([-A-Za-z0-9_.]{0,61}[A-Za-z0-9])?$`)

// workspaceSeedLock serialises the one-time seeding between core-api replicas.
const workspaceSeedLock = 0x0b5e_5eed

// WorkspaceTeam is one team's grant on a workspace.
type WorkspaceTeam struct {
	TeamID    string    `json:"team_id"`
	GrantedBy string    `json:"granted_by"`
	GrantedAt time.Time `json:"granted_at"`
}

// Project is one data source of a workspace.
type Project struct {
	ID          int64     `json:"id"`
	WorkspaceID int64     `json:"workspace_id"`
	Kind        string    `json:"kind"`
	Name        string    `json:"name"`
	Cluster     string    `json:"cluster"`
	Project     string    `json:"project"`
	CreatedBy   string    `json:"created_by"`
	CreatedAt   time.Time `json:"created_at"`
	// Origins are the web pages a web project's RUM is accepted from.
	Origins []string `json:"origins"`
	// Namespaces are the namespaces an agent project holds in its cluster
	// (project_namespaces.go); empty for other kinds.
	Namespaces []string `json:"namespaces"`
	// Platform is where an agent project's agent runs: "" (Kubernetes),
	// PlatformLinux or PlatformWindows.
	Platform string `json:"platform"`
	// Keys are a mobile or web project's app keys (never the keys themselves).
	Keys []AppKey `json:"keys"`
	// Settings are a mobile or web project's own settings.
	Settings *MobileSettings `json:"settings,omitempty"`
}

// Pair is the label pair the project's data carries.
func (p Project) Pair() Workspace { return Workspace{Cluster: p.Cluster, Project: p.Project} }

// RegisteredWorkspace is a workspace with its projects and teams.
type RegisteredWorkspace struct {
	ID        int64           `json:"id"`
	Slug      string          `json:"slug"`
	Name      string          `json:"name"`
	CreatedBy string          `json:"created_by"`
	CreatedAt time.Time       `json:"created_at"`
	Projects  []Project       `json:"projects"`
	Teams     []WorkspaceTeam `json:"teams"`
}

// ProjectInput is what an administrator sends to create or change a project.
type ProjectInput struct {
	WorkspaceID int64    `json:"workspace_id"`
	Kind        string   `json:"kind"`
	Name        string   `json:"name"`
	Cluster     string   `json:"cluster"`
	Project     string   `json:"project"`
	Origins     []string `json:"origins"`
	// Namespaces are what an agent project covers in its cluster; none is the
	// whole cluster (what no other project of it covers).
	Namespaces []string `json:"namespaces"`
	// Platform: "" or "kubernetes" for a cluster, "linux" or "windows" for a
	// group of hosts (agent projects only).
	Platform string `json:"platform"`
}

// Host platforms of an agent project (Project.Platform).
const (
	PlatformLinux   = "linux"
	PlatformWindows = "windows"
)

// Slugify turns a name into a workspace or app slug ("" when nothing is left).
func Slugify(name string) string {
	var b strings.Builder
	dash := false
	for _, r := range strings.ToLower(strings.TrimSpace(name)) {
		switch {
		case r >= 'a' && r <= 'z', r >= '0' && r <= '9':
			b.WriteRune(r)
			dash = false
		case b.Len() > 0 && !dash:
			b.WriteByte('-')
			dash = true
		}
	}
	slug := strings.Trim(b.String(), "-")
	if len(slug) > 63 {
		slug = strings.Trim(slug[:63], "-")
	}
	return slug
}

func cleanName(name string) (string, bool) {
	name = strings.Join(strings.Fields(name), " ")
	return name, name != "" && len([]rune(name)) <= 120
}

// ResolveProject validates an input and fills its pair: an agent project names
// its cluster (and project label, default the cluster); a mobile or web
// project reports as kind/slug(name).
func ResolveProject(in ProjectInput) (ProjectInput, error) {
	name, ok := cleanName(in.Name)
	if !ok || in.WorkspaceID <= 0 {
		return in, ErrInvalidRegistry
	}
	in.Name = name
	switch in.Kind {
	case ProjectAgent:
		in.Cluster, in.Project = strings.TrimSpace(in.Cluster), strings.TrimSpace(in.Project)
		namespaces, err := NormalizeProjectNamespaces(in.Namespaces)
		if err != nil {
			return in, ErrInvalidRegistry
		}
		in.Namespaces = namespaces
		// A project of some namespaces is named after itself; one of the
		// whole cluster reports as the cluster.
		if in.Project == "" && len(namespaces) > 0 {
			in.Project = Slugify(name)
		}
		if in.Project == "" {
			in.Project = in.Cluster
		}
		if !enrollClusterPattern.MatchString(in.Cluster) || !projectLabelPattern.MatchString(in.Project) {
			return in, ErrInvalidRegistry
		}
		switch in.Platform {
		case "", "kubernetes":
			in.Platform = ""
		case PlatformLinux, PlatformWindows:
			// A group of hosts has no namespaces to split it by.
			if len(namespaces) > 0 {
				return in, ErrInvalidRegistry
			}
		default:
			return in, ErrInvalidRegistry
		}
	case ProjectMobile, ProjectWeb, ProjectAzure:
		if len(in.Namespaces) > 0 || in.Platform != "" {
			return in, ErrInvalidRegistry
		}
		in.Cluster, in.Project = in.Kind, Slugify(name)
	default:
		return in, ErrInvalidRegistry
	}
	if !ValidLabel(in.Cluster) || !ValidLabel(in.Project) {
		return in, ErrInvalidRegistry
	}
	origins, err := CleanOrigins(in.Origins)
	if err != nil || (len(origins) > 0 && in.Kind != ProjectWeb) {
		return in, ErrInvalidRegistry
	}
	in.Origins = origins
	return in, nil
}

func (a *SQLAdapter) ensureWorkspaces(ctx context.Context) error {
	a.ensureSchema(ctx)
	a.workspaceSchema.Ensure(ctx, a.db, func(r *schemainit.Runner) {
		for _, statement := range WorkspaceSchema {
			r.Exec(statement)
		}
		for _, statement := range projectNamespaceSchema {
			r.Exec(statement)
		}
	})
	return a.seedWorkspaces(ctx)
}

// seedWorkspaces runs once per database: every pair a team is granted today
// becomes its own workspace with one project, carrying exactly those grants,
// so nobody sees more or less than before. Pairs nobody is granted stay
// unassigned (administrators see them, as they do today).
func (a *SQLAdapter) seedWorkspaces(ctx context.Context) error {
	if a.workspacesSeeded.Load() {
		return nil
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx, `SELECT pg_advisory_xact_lock($1)`, workspaceSeedLock); err != nil {
		return err
	}
	var done bool
	if err := tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM observability.observability_workspace_state WHERE id = 1)`).Scan(&done); err != nil {
		return err
	}
	if done {
		a.workspacesSeeded.Store(true)
		return nil
	}
	rows, err := tx.QueryContext(ctx, `
		SELECT cluster, project, team_id, granted_by, granted_at
		FROM observability.observability_team_scopes ORDER BY cluster, project, team_id`)
	if err != nil {
		return err
	}
	grants := map[string][]Grant{}
	order := []Workspace{}
	for rows.Next() {
		var g Grant
		if err := rows.Scan(&g.Cluster, &g.Project, &g.TeamID, &g.GrantedBy, &g.GrantedAt); err != nil {
			rows.Close()
			return err
		}
		pair := Workspace{Cluster: g.Cluster, Project: g.Project}
		if !ValidLabel(pair.Cluster) || !ValidLabel(pair.Project) {
			continue
		}
		if grants[pair.Key()] == nil {
			order = append(order, pair)
		}
		grants[pair.Key()] = append(grants[pair.Key()], g)
	}
	rows.Close()
	if err := rows.Err(); err != nil {
		return err
	}
	seeded := 0
	for _, pair := range order {
		var exists bool
		if err := tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM observability.observability_projects WHERE cluster = $1 AND project = $2)`,
			pair.Cluster, pair.Project).Scan(&exists); err != nil {
			return err
		}
		if exists {
			continue
		}
		id, err := createWorkspaceFor(ctx, tx, pair, "seed")
		if err != nil {
			return err
		}
		for _, g := range grants[pair.Key()] {
			if _, err := tx.ExecContext(ctx, `
				INSERT INTO observability.observability_workspace_teams (workspace_id, team_id, granted_by, granted_at)
				VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING`, id, g.TeamID, g.GrantedBy, g.GrantedAt); err != nil {
				return err
			}
		}
		seeded++
	}
	if _, err := tx.ExecContext(ctx, `INSERT INTO observability.observability_workspace_state (id) VALUES (1) ON CONFLICT DO NOTHING`); err != nil {
		return err
	}
	if err := auditWorkspace(ctx, tx, "seed", "seed", "system", map[string]any{"workspaces": seeded}); err != nil {
		return err
	}
	if err := tx.Commit(); err != nil {
		return err
	}
	a.workspacesSeeded.Store(true)
	return nil
}

// createWorkspaceFor makes a one-project workspace for a pair, named after
// the project label (the cluster too when they differ), with a free slug.
func createWorkspaceFor(ctx context.Context, tx *sql.Tx, pair Workspace, actor string) (int64, error) {
	name := pair.Project
	if pair.Cluster != pair.Project {
		name = pair.Project + " (" + pair.Cluster + ")"
	}
	slug, err := freeSlug(ctx, tx, []string{Slugify(pair.Project), Slugify(pair.Cluster + "-" + pair.Project)})
	if err != nil {
		return 0, err
	}
	var id int64
	if err := tx.QueryRowContext(ctx, `
		INSERT INTO observability.observability_workspaces (slug, name, created_by, updated_by)
		VALUES ($1, $2, $3, $3) RETURNING id`, slug, truncateRunes(name, 120), actor).Scan(&id); err != nil {
		return 0, err
	}
	if _, err := tx.ExecContext(ctx, `
		INSERT INTO observability.observability_projects (workspace_id, kind, name, cluster, project, created_by, updated_by)
		VALUES ($1, $2, $3, $4, $5, $6, $6)`, id, ProjectAgent, truncateRunes(pair.Project, 120), pair.Cluster, pair.Project, actor); err != nil {
		return 0, err
	}
	return id, nil
}

func freeSlug(ctx context.Context, tx *sql.Tx, candidates []string) (string, error) {
	taken := func(slug string) (bool, error) {
		var exists bool
		err := tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM observability.observability_workspaces WHERE slug = $1)`, slug).Scan(&exists)
		return exists, err
	}
	base := ""
	for _, slug := range candidates {
		if !workspaceSlugPattern.MatchString(slug) {
			continue
		}
		if base == "" {
			base = slug
		}
		used, err := taken(slug)
		if err != nil {
			return "", err
		}
		if !used {
			return slug, nil
		}
	}
	if base == "" {
		base = "workspace"
	}
	for n := 2; n < 1000; n++ {
		suffix := fmt.Sprintf("-%d", n)
		slug := base
		if len(slug)+len(suffix) > 63 {
			slug = strings.Trim(slug[:63-len(suffix)], "-")
		}
		slug += suffix
		used, err := taken(slug)
		if err != nil {
			return "", err
		}
		if !used {
			return slug, nil
		}
	}
	return "", ErrRegistryConflict
}

func truncateRunes(s string, n int) string {
	r := []rune(s)
	if len(r) > n {
		return string(r[:n])
	}
	return s
}

func auditWorkspace(ctx context.Context, tx *sql.Tx, entity, action, actor string, details map[string]any) error {
	encoded, err := json.Marshal(details)
	if err != nil {
		return err
	}
	_, err = tx.ExecContext(ctx, `INSERT INTO observability.audit_events (domain, entity_id, action, actor, details)
		VALUES ('artemis-workspace', $1, $2, $3, $4)`, entity, action, actor, string(encoded))
	return err
}

// Projects lists every registered project with its workspace's slug and name.
func (a *SQLAdapter) Projects(ctx context.Context) ([]ProjectRef, error) {
	if err := a.ensureWorkspaces(ctx); err != nil {
		return nil, err
	}
	rows, err := a.db.QueryContext(ctx, `
		SELECT p.id, p.workspace_id, w.slug, w.name, p.kind, p.name, p.cluster, p.project, p.platform
		FROM observability.observability_projects p
		JOIN observability.observability_workspaces w ON w.id = p.workspace_id
		ORDER BY w.name, p.name`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []ProjectRef{}
	for rows.Next() {
		var p ProjectRef
		if err := rows.Scan(&p.ProjectID, &p.WorkspaceID, &p.WorkspaceSlug, &p.WorkspaceName, &p.Kind, &p.ProjectName, &p.Cluster, &p.Project, &p.Platform); err != nil {
			return nil, err
		}
		out = append(out, p)
	}
	return out, rows.Err()
}

// ProjectRef is a registered project as the workspace list carries it.
type ProjectRef struct {
	Workspace
	ProjectID     int64  `json:"project_id"`
	ProjectName   string `json:"project_name"`
	Kind          string `json:"kind"`
	Platform      string `json:"platform,omitempty"`
	WorkspaceID   int64  `json:"workspace_id"`
	WorkspaceSlug string `json:"workspace_slug"`
	WorkspaceName string `json:"workspace_name"`
}

// Registry lists every workspace with its projects and teams, for administrators.
func (a *SQLAdapter) Registry(ctx context.Context) ([]RegisteredWorkspace, error) {
	if err := a.ensureWorkspaces(ctx); err != nil {
		return nil, err
	}
	rows, err := a.db.QueryContext(ctx, `
		SELECT id, slug, name, created_by, created_at FROM observability.observability_workspaces ORDER BY name, id`)
	if err != nil {
		return nil, err
	}
	byID := map[int64]*RegisteredWorkspace{}
	out := []*RegisteredWorkspace{}
	for rows.Next() {
		w := &RegisteredWorkspace{Projects: []Project{}, Teams: []WorkspaceTeam{}}
		if err := rows.Scan(&w.ID, &w.Slug, &w.Name, &w.CreatedBy, &w.CreatedAt); err != nil {
			rows.Close()
			return nil, err
		}
		byID[w.ID] = w
		out = append(out, w)
	}
	rows.Close()
	if err := rows.Err(); err != nil {
		return nil, err
	}
	keys, err := a.appKeysByProject(ctx)
	if err != nil {
		return nil, err
	}
	projects, err := a.db.QueryContext(ctx, `
		SELECT id, workspace_id, kind, name, cluster, project, created_by, created_at, origins::text, mobile_settings::text, namespaces::text, platform
		FROM observability.observability_projects ORDER BY name, id`)
	if err != nil {
		return nil, err
	}
	for projects.Next() {
		var p Project
		var origins, settings, namespaces string
		if err := projects.Scan(&p.ID, &p.WorkspaceID, &p.Kind, &p.Name, &p.Cluster, &p.Project, &p.CreatedBy, &p.CreatedAt, &origins, &settings, &namespaces, &p.Platform); err != nil {
			projects.Close()
			return nil, err
		}
		if json.Unmarshal([]byte(origins), &p.Origins) != nil || p.Origins == nil {
			p.Origins = []string{}
		}
		p.Namespaces = decodeNames(namespaces)
		if p.Kind == ProjectMobile || TakesWebRUM(p.Kind) {
			p.Settings = &MobileSettings{}
			_ = json.Unmarshal([]byte(settings), p.Settings)
		}
		p.Keys = keys[p.ID]
		if p.Keys == nil {
			p.Keys = []AppKey{}
		}
		if w := byID[p.WorkspaceID]; w != nil {
			w.Projects = append(w.Projects, p)
		}
	}
	projects.Close()
	if err := projects.Err(); err != nil {
		return nil, err
	}
	teams, err := a.db.QueryContext(ctx, `
		SELECT workspace_id, team_id, granted_by, granted_at
		FROM observability.observability_workspace_teams ORDER BY team_id`)
	if err != nil {
		return nil, err
	}
	defer teams.Close()
	for teams.Next() {
		var id int64
		var t WorkspaceTeam
		if err := teams.Scan(&id, &t.TeamID, &t.GrantedBy, &t.GrantedAt); err != nil {
			return nil, err
		}
		if w := byID[id]; w != nil {
			w.Teams = append(w.Teams, t)
		}
	}
	if err := teams.Err(); err != nil {
		return nil, err
	}
	list := make([]RegisteredWorkspace, 0, len(out))
	for _, w := range out {
		list = append(list, *w)
	}
	return list, nil
}

// CreateWorkspace adds an empty workspace. An empty slug is made from the name.
func (a *SQLAdapter) CreateWorkspace(ctx context.Context, name, slug, actor string) (RegisteredWorkspace, error) {
	name, ok := cleanName(name)
	if !ok {
		return RegisteredWorkspace{}, ErrInvalidRegistry
	}
	if slug = strings.TrimSpace(slug); slug == "" {
		slug = Slugify(name)
	}
	if !workspaceSlugPattern.MatchString(slug) {
		return RegisteredWorkspace{}, ErrInvalidRegistry
	}
	if err := a.ensureWorkspaces(ctx); err != nil {
		return RegisteredWorkspace{}, err
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return RegisteredWorkspace{}, err
	}
	defer tx.Rollback()
	w := RegisteredWorkspace{Slug: slug, Name: name, CreatedBy: actor, Projects: []Project{}, Teams: []WorkspaceTeam{}}
	err = tx.QueryRowContext(ctx, `
		INSERT INTO observability.observability_workspaces (slug, name, created_by, updated_by)
		VALUES ($1, $2, $3, $3) ON CONFLICT (slug) DO NOTHING RETURNING id, created_at`, slug, name, actor).Scan(&w.ID, &w.CreatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return RegisteredWorkspace{}, ErrRegistryConflict
	}
	if err != nil {
		return RegisteredWorkspace{}, err
	}
	if err := auditWorkspace(ctx, tx, slug, "create", actor, map[string]any{"name": name}); err != nil {
		return RegisteredWorkspace{}, err
	}
	return w, tx.Commit()
}

// RenameWorkspace changes a workspace's name; the slug stays.
func (a *SQLAdapter) RenameWorkspace(ctx context.Context, id int64, name, actor string) error {
	name, ok := cleanName(name)
	if !ok || id <= 0 {
		return ErrInvalidRegistry
	}
	if err := a.ensureWorkspaces(ctx); err != nil {
		return err
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var slug, before string
	err = tx.QueryRowContext(ctx, `SELECT slug, name FROM observability.observability_workspaces WHERE id = $1 FOR UPDATE`, id).Scan(&slug, &before)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrRegistryNotFound
	}
	if err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_workspaces SET name = $2, updated_by = $3, updated_at = NOW() WHERE id = $1`, id, name, actor); err != nil {
		return err
	}
	if err := auditWorkspace(ctx, tx, slug, "rename", actor, map[string]any{"before": before, "after": name}); err != nil {
		return err
	}
	return tx.Commit()
}

// DeleteWorkspace removes a workspace that holds no project, and its grants.
func (a *SQLAdapter) DeleteWorkspace(ctx context.Context, id int64, actor string) error {
	if id <= 0 {
		return ErrInvalidRegistry
	}
	if err := a.ensureWorkspaces(ctx); err != nil {
		return err
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var slug string
	err = tx.QueryRowContext(ctx, `SELECT slug FROM observability.observability_workspaces WHERE id = $1 FOR UPDATE`, id).Scan(&slug)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrRegistryNotFound
	}
	if err != nil {
		return err
	}
	var projects int
	if err := tx.QueryRowContext(ctx, `SELECT COUNT(*) FROM observability.observability_projects WHERE workspace_id = $1`, id).Scan(&projects); err != nil {
		return err
	}
	if projects > 0 {
		return ErrRegistryConflict
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM observability.observability_workspaces WHERE id = $1`, id); err != nil {
		return err
	}
	if err := auditWorkspace(ctx, tx, slug, "delete", actor, map[string]any{}); err != nil {
		return err
	}
	return tx.Commit()
}

// CreateProject adds a project to a workspace. A pair already registered
// elsewhere is a conflict: one pair belongs to one project.
func (a *SQLAdapter) CreateProject(ctx context.Context, in ProjectInput, actor string) (Project, error) {
	in, err := ResolveProject(in)
	if err != nil {
		return Project{}, err
	}
	if err := a.ensureWorkspaces(ctx); err != nil {
		return Project{}, err
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return Project{}, err
	}
	defer tx.Rollback()
	slug, err := lockWorkspace(ctx, tx, in.WorkspaceID)
	if err != nil {
		return Project{}, err
	}
	p := Project{WorkspaceID: in.WorkspaceID, Kind: in.Kind, Name: in.Name, Cluster: in.Cluster, Project: in.Project, CreatedBy: actor, Origins: in.Origins, Namespaces: in.Namespaces, Platform: in.Platform, Keys: []AppKey{}}
	if len(in.Namespaces) > 0 {
		if err := checkNamespacesFree(ctx, tx, in.Cluster, 0, in.Namespaces); err != nil {
			return Project{}, err
		}
	}
	origins, _ := json.Marshal(in.Origins)
	namespaces, _ := json.Marshal(in.Namespaces)
	err = tx.QueryRowContext(ctx, `
		INSERT INTO observability.observability_projects (workspace_id, kind, name, cluster, project, created_by, updated_by, origins, namespaces, platform)
		VALUES ($1, $2, $3, $4, $5, $6, $6, $7::jsonb, $8::jsonb, $9) ON CONFLICT (cluster, project) DO NOTHING RETURNING id, created_at`,
		p.WorkspaceID, p.Kind, p.Name, p.Cluster, p.Project, actor, string(origins), string(namespaces), p.Platform).Scan(&p.ID, &p.CreatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return Project{}, ErrRegistryConflict
	}
	if err != nil {
		return Project{}, err
	}
	if err := mirrorWorkspaceGrants(ctx, tx, p.WorkspaceID); err != nil {
		return Project{}, err
	}
	if err := auditWorkspace(ctx, tx, slug, "project-create", actor, map[string]any{"kind": p.Kind, "name": p.Name, "cluster": p.Cluster, "project": p.Project, "namespaces": p.Namespaces, "platform": p.Platform}); err != nil {
		return Project{}, err
	}
	return p, tx.Commit()
}

// UpdateProject renames a project or moves it to another workspace. Moving
// changes who may open it: the new workspace's teams gain it and the old
// one's lose it.
func (a *SQLAdapter) UpdateProject(ctx context.Context, id, workspaceID int64, name, actor string) error {
	name, ok := cleanName(name)
	if !ok || id <= 0 || workspaceID <= 0 {
		return ErrInvalidRegistry
	}
	if err := a.ensureWorkspaces(ctx); err != nil {
		return err
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var before Project
	err = tx.QueryRowContext(ctx, `SELECT workspace_id, name, cluster, project FROM observability.observability_projects WHERE id = $1 FOR UPDATE`, id).
		Scan(&before.WorkspaceID, &before.Name, &before.Cluster, &before.Project)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrRegistryNotFound
	}
	if err != nil {
		return err
	}
	slug, err := lockWorkspace(ctx, tx, workspaceID)
	if err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `UPDATE observability.observability_projects SET workspace_id = $2, name = $3, updated_by = $4, updated_at = NOW() WHERE id = $1`,
		id, workspaceID, name, actor); err != nil {
		return err
	}
	if before.WorkspaceID != workspaceID {
		if err := unmirrorPair(ctx, tx, before.Pair()); err != nil {
			return err
		}
		if err := mirrorWorkspaceGrants(ctx, tx, workspaceID); err != nil {
			return err
		}
	}
	if err := auditWorkspace(ctx, tx, slug, "project-update", actor, map[string]any{
		"cluster": before.Cluster, "project": before.Project, "name": name,
		"from_workspace": before.WorkspaceID, "to_workspace": workspaceID,
	}); err != nil {
		return err
	}
	return tx.Commit()
}

// DeleteProject removes a project. Its data is kept; the pair shows to
// administrators as unassigned again while it still reports.
func (a *SQLAdapter) DeleteProject(ctx context.Context, id int64, actor string) error {
	if id <= 0 {
		return ErrInvalidRegistry
	}
	if err := a.ensureWorkspaces(ctx); err != nil {
		return err
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var p Project
	var slug string
	err = tx.QueryRowContext(ctx, `
		SELECT p.cluster, p.project, w.slug FROM observability.observability_projects p
		JOIN observability.observability_workspaces w ON w.id = p.workspace_id
		WHERE p.id = $1 FOR UPDATE OF p`, id).Scan(&p.Cluster, &p.Project, &slug)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrRegistryNotFound
	}
	if err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM observability.observability_projects WHERE id = $1`, id); err != nil {
		return err
	}
	if err := unmirrorPair(ctx, tx, p.Pair()); err != nil {
		return err
	}
	if err := auditWorkspace(ctx, tx, slug, "project-delete", actor, map[string]any{"cluster": p.Cluster, "project": p.Project}); err != nil {
		return err
	}
	return tx.Commit()
}

// SetWorkspaceTeam grants or revokes one team's access to a workspace.
func (a *SQLAdapter) SetWorkspaceTeam(ctx context.Context, workspaceID int64, teamID string, allowed bool, actor string) error {
	teamID = strings.TrimSpace(teamID)
	if workspaceID <= 0 || teamID == "" || len(teamID) > 64 || strings.Contains(teamID, ",") {
		return ErrInvalidRegistry
	}
	if err := a.ensureWorkspaces(ctx); err != nil {
		return err
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	slug, err := lockWorkspace(ctx, tx, workspaceID)
	if err != nil {
		return err
	}
	if err := setWorkspaceTeam(ctx, tx, workspaceID, teamID, allowed, actor); err != nil {
		return err
	}
	if err := auditWorkspace(ctx, tx, slug, "team", actor, map[string]any{"team": teamID, "allowed": allowed}); err != nil {
		return err
	}
	return tx.Commit()
}

func setWorkspaceTeam(ctx context.Context, tx *sql.Tx, workspaceID int64, teamID string, allowed bool, actor string) error {
	if allowed {
		if _, err := tx.ExecContext(ctx, `
			INSERT INTO observability.observability_workspace_teams (workspace_id, team_id, granted_by)
			VALUES ($1, $2, $3) ON CONFLICT DO NOTHING`, workspaceID, teamID, actor); err != nil {
			return err
		}
		return mirrorWorkspaceGrants(ctx, tx, workspaceID)
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM observability.observability_workspace_teams WHERE workspace_id = $1 AND team_id = $2`, workspaceID, teamID); err != nil {
		return err
	}
	_, err := tx.ExecContext(ctx, `
		DELETE FROM observability.observability_team_scopes s
		USING observability.observability_projects p
		WHERE p.workspace_id = $1 AND s.cluster = p.cluster AND s.project = p.project AND s.team_id = $2`, workspaceID, teamID)
	return err
}

func lockWorkspace(ctx context.Context, tx *sql.Tx, id int64) (string, error) {
	var slug string
	err := tx.QueryRowContext(ctx, `SELECT slug FROM observability.observability_workspaces WHERE id = $1 FOR UPDATE`, id).Scan(&slug)
	if errors.Is(err, sql.ErrNoRows) {
		return "", ErrRegistryNotFound
	}
	return slug, err
}

// mirrorWorkspaceGrants writes the workspace's grants into the old per-pair
// table, so an image rolled back to (which reads only that table) sees them.
func mirrorWorkspaceGrants(ctx context.Context, tx *sql.Tx, workspaceID int64) error {
	_, err := tx.ExecContext(ctx, `
		INSERT INTO observability.observability_team_scopes (team_id, cluster, project, granted_by)
		SELECT t.team_id, p.cluster, p.project, t.granted_by
		FROM observability.observability_workspace_teams t
		JOIN observability.observability_projects p ON p.workspace_id = t.workspace_id
		WHERE t.workspace_id = $1
		ON CONFLICT (team_id, cluster, project) DO NOTHING`, workspaceID)
	return err
}

func unmirrorPair(ctx context.Context, tx *sql.Tx, pair Workspace) error {
	_, err := tx.ExecContext(ctx, `DELETE FROM observability.observability_team_scopes WHERE cluster = $1 AND project = $2`, pair.Cluster, pair.Project)
	return err
}

// workspaceIDForPair finds the workspace a pair's project belongs to; with
// create, a pair without a project gets its own one-project workspace (how
// the per-pair grant toggles keep working until the page moves to workspaces).
func workspaceIDForPair(ctx context.Context, tx *sql.Tx, pair Workspace, create bool, actor string) (int64, bool, error) {
	var id int64
	err := tx.QueryRowContext(ctx, `SELECT workspace_id FROM observability.observability_projects WHERE cluster = $1 AND project = $2`,
		pair.Cluster, pair.Project).Scan(&id)
	if err == nil {
		return id, true, nil
	}
	if !errors.Is(err, sql.ErrNoRows) {
		return 0, false, err
	}
	if !create {
		return 0, false, nil
	}
	id, err = createWorkspaceFor(ctx, tx, pair, actor)
	return id, err == nil, err
}
