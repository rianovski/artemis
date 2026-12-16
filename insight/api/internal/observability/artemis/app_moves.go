package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
)

// Where an app's data lives. A web or mobile app is either a project of its
// own (web/<slug>, mobile/<slug>) or joined to a cluster project of its
// workspace, so its RUM sits next to that cluster's services. Moving between
// the two takes the app's keys along: the builds already released keep their
// key and report under the new pair from the next hub sync. What was sent
// before stays under the old pair.

// moveSide is one project of a move, locked for the transaction.
type moveSide struct {
	kind, cluster, project, origins, slug string
	settings                              MobileSettings
	workspace                             int64
}

func readMoveSide(ctx context.Context, tx *sql.Tx, id int64) (moveSide, error) {
	var s moveSide
	var settings string
	err := tx.QueryRowContext(ctx, `
		SELECT p.kind, p.cluster, p.project, p.origins::text, p.mobile_settings::text, w.slug, p.workspace_id
		FROM observability.observability_projects p
		JOIN observability.observability_workspaces w ON w.id = p.workspace_id
		WHERE p.id = $1 FOR UPDATE OF p`, id).Scan(&s.kind, &s.cluster, &s.project, &s.origins, &settings, &s.slug, &s.workspace)
	if errors.Is(err, sql.ErrNoRows) {
		return s, ErrRegistryNotFound
	}
	_ = json.Unmarshal([]byte(settings), &s.settings)
	return s, err
}

func (s moveSide) originList() []string {
	var out []string
	_ = json.Unmarshal([]byte(s.origins), &out)
	return out
}

// mobileOwn says whether settings carry a mobile app's own fields (all but user hashing).
func mobileOwn(s MobileSettings) bool {
	return len(s.Journeys) > 0 || s.R8Project != "" || s.Config != nil || len(s.VitalBands) > 0
}

// withMobileOf returns s with the mobile fields of from.
func withMobileOf(s, from MobileSettings) MobileSettings {
	s.Journeys, s.R8Project, s.Config, s.VitalBands = from.Journeys, from.R8Project, from.Config, from.VitalBands
	return s
}

// MergeAppProject folds a web or mobile project into a cluster project of the
// same workspace: its keys move over (marked with the app they are for), a
// web app's sites are added to the cluster's, a mobile app's settings become
// the cluster's (refused when the cluster already has a mobile app's
// settings), and user hashing is kept if either had it. The app's project is
// removed; what it sent before stays under its old pair (administrators see
// it as unassigned while it is in range).
func (a *SQLAdapter) MergeAppProject(ctx context.Context, sourceID, targetID int64, actor string) error {
	if sourceID <= 0 || targetID <= 0 || sourceID == targetID {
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
	// Lock in id order so two moves never wait on each other.
	first, second := sourceID, targetID
	if first > second {
		first, second = second, first
	}
	sides := map[int64]moveSide{}
	for _, id := range []int64{first, second} {
		s, err := readMoveSide(ctx, tx, id)
		if err != nil {
			return err
		}
		sides[id] = s
	}
	source, target := sides[sourceID], sides[targetID]
	if (source.kind != ProjectWeb && source.kind != ProjectMobile) || target.kind != ProjectAgent || source.workspace != target.workspace {
		return ErrInvalidRegistry
	}
	settings := target.settings
	settings.HashUserIDs = settings.HashUserIDs || source.settings.HashUserIDs
	origins := target.originList()
	if source.kind == ProjectMobile && mobileOwn(source.settings) {
		if mobileOwn(target.settings) {
			return ErrRegistryConflict
		}
		settings = withMobileOf(settings, source.settings)
	}
	if source.kind == ProjectWeb {
		origins = append(origins, source.originList()...)
	}
	clean, err := CleanOrigins(origins)
	if err != nil {
		return ErrInvalidRegistry
	}
	encodedOrigins, _ := json.Marshal(clean)
	encodedSettings, _ := json.Marshal(settings)
	if _, err := tx.ExecContext(ctx, `
		UPDATE observability.observability_app_keys SET project_id = $2, app_kind = $3 WHERE project_id = $1`,
		sourceID, targetID, source.kind); err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `
		UPDATE observability.observability_projects
		SET origins = $2::jsonb, mobile_settings = $3::jsonb, updated_by = $4, updated_at = NOW()
		WHERE id = $1`, targetID, string(encodedOrigins), string(encodedSettings), actor); err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM observability.observability_projects WHERE id = $1`, sourceID); err != nil {
		return err
	}
	if err := unmirrorPair(ctx, tx, Workspace{Cluster: source.cluster, Project: source.project}); err != nil {
		return err
	}
	if err := auditWorkspace(ctx, tx, source.slug, "project-merge", actor, map[string]any{
		"app": source.kind, "from": source.cluster + "/" + source.project, "into": target.cluster + "/" + target.project,
	}); err != nil {
		return err
	}
	return tx.Commit()
}

// SplitApp takes the web or mobile app a cluster project holds out into a
// project of its own in the same workspace: the keys for that app, a web
// app's sites or a mobile app's settings, and user hashing move. The cluster
// keeps user hashing only while it still holds the other app.
func (a *SQLAdapter) SplitApp(ctx context.Context, clusterID int64, appKind, name, actor string) (Project, error) {
	if clusterID <= 0 || (appKind != ProjectWeb && appKind != ProjectMobile) {
		return Project{}, ErrInvalidRegistry
	}
	if err := a.ensureWorkspaces(ctx); err != nil {
		return Project{}, err
	}
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return Project{}, err
	}
	defer tx.Rollback()
	cluster, err := readMoveSide(ctx, tx, clusterID)
	if err != nil {
		return Project{}, err
	}
	if cluster.kind != ProjectAgent {
		return Project{}, ErrInvalidRegistry
	}
	in, err := ResolveProject(ProjectInput{WorkspaceID: cluster.workspace, Kind: appKind, Name: name})
	if err != nil {
		return Project{}, err
	}
	counts := map[string]int{}
	rows, err := tx.QueryContext(ctx, `
		SELECT `+keyKindSQL+`, COUNT(*) FROM observability.observability_app_keys k
		JOIN observability.observability_projects p ON p.id = k.project_id
		WHERE k.project_id = $1 GROUP BY 1`, clusterID)
	if err != nil {
		return Project{}, err
	}
	for rows.Next() {
		var kind string
		var n int
		if err := rows.Scan(&kind, &n); err != nil {
			rows.Close()
			return Project{}, err
		}
		counts[kind] = n
	}
	rows.Close()
	if err := rows.Err(); err != nil {
		return Project{}, err
	}
	sites := cluster.originList()
	holds := counts[appKind] > 0 || (appKind == ProjectWeb && len(sites) > 0) || (appKind == ProjectMobile && mobileOwn(cluster.settings))
	if !holds {
		return Project{}, ErrInvalidRegistry
	}

	moved := MobileSettings{HashUserIDs: cluster.settings.HashUserIDs}
	left := cluster.settings
	leftOrigins := sites
	newOrigins := []string{}
	if appKind == ProjectWeb {
		newOrigins, leftOrigins = sites, []string{}
	} else {
		moved = withMobileOf(moved, cluster.settings)
		left = withMobileOf(left, MobileSettings{})
	}
	other := ProjectMobile
	if appKind == ProjectMobile {
		other = ProjectWeb
	}
	if counts[other] == 0 {
		left.HashUserIDs = false
	}
	if newOrigins == nil {
		newOrigins = []string{}
	}
	if leftOrigins == nil {
		leftOrigins = []string{}
	}
	encodedNew, _ := json.Marshal(newOrigins)
	encodedMoved, _ := json.Marshal(moved)
	encodedLeftOrigins, _ := json.Marshal(leftOrigins)
	encodedLeft, _ := json.Marshal(left)

	p := Project{WorkspaceID: cluster.workspace, Kind: appKind, Name: in.Name, Cluster: in.Cluster, Project: in.Project, CreatedBy: actor, Origins: newOrigins, Keys: []AppKey{}}
	err = tx.QueryRowContext(ctx, `
		INSERT INTO observability.observability_projects (workspace_id, kind, name, cluster, project, created_by, updated_by, origins, mobile_settings)
		VALUES ($1, $2, $3, $4, $5, $6, $6, $7::jsonb, $8::jsonb) ON CONFLICT (cluster, project) DO NOTHING RETURNING id, created_at`,
		p.WorkspaceID, p.Kind, p.Name, p.Cluster, p.Project, actor, string(encodedNew), string(encodedMoved)).Scan(&p.ID, &p.CreatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return Project{}, ErrRegistryConflict
	}
	if err != nil {
		return Project{}, err
	}
	if _, err := tx.ExecContext(ctx, `
		UPDATE observability.observability_app_keys k SET project_id = $2, app_kind = ''
		FROM observability.observability_projects p
		WHERE p.id = k.project_id AND k.project_id = $1 AND `+keyKindSQL+` = $3`, clusterID, p.ID, appKind); err != nil {
		return Project{}, err
	}
	if _, err := tx.ExecContext(ctx, `
		UPDATE observability.observability_projects
		SET origins = $2::jsonb, mobile_settings = $3::jsonb, updated_by = $4, updated_at = NOW()
		WHERE id = $1`, clusterID, string(encodedLeftOrigins), string(encodedLeft), actor); err != nil {
		return Project{}, err
	}
	if err := mirrorWorkspaceGrants(ctx, tx, cluster.workspace); err != nil {
		return Project{}, err
	}
	if err := auditWorkspace(ctx, tx, cluster.slug, "project-split", actor, map[string]any{
		"app": appKind, "from": cluster.cluster + "/" + cluster.project, "into": p.Cluster + "/" + p.Project,
	}); err != nil {
		return Project{}, err
	}
	return p, tx.Commit()
}
