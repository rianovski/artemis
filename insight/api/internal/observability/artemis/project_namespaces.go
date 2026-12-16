package artemis

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"hash/fnv"
	"sort"
	"strings"
)

// Projects by namespace (docs/observability/OBSERVABILITY_PROJECT_NAMESPACES_PLAN.md).
//
// A cluster may hold several agent projects, each a set of namespaces. The
// agent decides a pod's project: its own label, else its namespace's project,
// else the cluster's default. A namespace's project is its own label
// artemis.example.com/project, else the agent project an administrator put it
// in here. The controller's answer carries the merged mapping; the agents
// read it from the controller's Deployment.

// maxProjectNamespaces bounds one project's list.
const maxProjectNamespaces = 500

// ErrNamespaceTaken is a namespace another project of the cluster holds.
var ErrNamespaceTaken = errors.New("artemis: namespace belongs to another project")

// projectNamespaceSchema adds the lists; it runs with WorkspaceSchema.
var projectNamespaceSchema = []string{
	`ALTER TABLE observability.observability_projects ADD COLUMN IF NOT EXISTS namespaces JSONB NOT NULL DEFAULT '[]'::jsonb;`,
}

// agentProjectSchema stores the mapping revision each controller published;
// it runs with the agent cluster schema.
var agentProjectSchema = []string{
	`ALTER TABLE observability.observability_agent_clusters ADD COLUMN IF NOT EXISTS applied_project_revision BIGINT;`,
}

// ProjectMap is what the controller is sent: namespace → project, and a
// revision that is a hash of it (0 for an empty mapping), so nothing has to
// be counted up and the same mapping always has the same revision.
type ProjectMap struct {
	Namespaces map[string]string `json:"namespaces"`
	Revision   int64             `json:"revision"`
}

// NamespaceProjectLabels reads, per namespace of a cluster, the project its
// own label names (namespaces without the label are left out).
type NamespaceProjectLabels interface {
	NamespaceProjectLabels(ctx context.Context, cluster string) (map[string]string, error)
}

// NormalizeProjectNamespaces trims, de-duplicates and sorts a project's
// namespaces; a name Kubernetes would refuse, or too many, is refused.
func NormalizeProjectNamespaces(names []string) ([]string, error) {
	seen := map[string]bool{}
	out := []string{}
	for _, name := range names {
		name = strings.TrimSpace(name)
		if name == "" || seen[name] {
			continue
		}
		if !namespaceNamePattern.MatchString(name) {
			return nil, ErrInvalidRegistry
		}
		seen[name] = true
		out = append(out, name)
	}
	if len(out) > maxProjectNamespaces {
		return nil, ErrInvalidRegistry
	}
	sort.Strings(out)
	return out, nil
}

// MergeProjectMap is the mapping a cluster's agents use: the namespaces
// chosen here, with each namespace's own label winning.
func MergeProjectMap(chosen, labels map[string]string) ProjectMap {
	out := map[string]string{}
	for ns, project := range chosen {
		out[ns] = project
	}
	for ns, project := range labels {
		if namespaceNamePattern.MatchString(ns) && projectLabelPattern.MatchString(project) {
			out[ns] = project
		}
	}
	return ProjectMap{Namespaces: out, Revision: projectMapRevision(out)}
}

func projectMapRevision(m map[string]string) int64 {
	if len(m) == 0 {
		return 0
	}
	keys := make([]string, 0, len(m))
	for ns := range m {
		keys = append(keys, ns)
	}
	sort.Strings(keys)
	h := fnv.New64a()
	for _, ns := range keys {
		fmt.Fprintf(h, "%s=%s\n", ns, m[ns])
	}
	// Positive and exact in JSON (53 bits), never 0.
	return int64(h.Sum64()&(1<<53-1)) | 1
}

// SetProjectNamespaces replaces an agent project's namespaces. A namespace
// another project of the same cluster holds is refused (ErrNamespaceTaken).
func (a *SQLAdapter) SetProjectNamespaces(ctx context.Context, id int64, names []string, actor string) (Project, error) {
	names, err := NormalizeProjectNamespaces(names)
	if err != nil || id <= 0 {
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
	var p Project
	var before string
	err = tx.QueryRowContext(ctx, `
		SELECT workspace_id, kind, name, cluster, project, namespaces::text
		FROM observability.observability_projects WHERE id = $1 FOR UPDATE`, id).
		Scan(&p.WorkspaceID, &p.Kind, &p.Name, &p.Cluster, &p.Project, &before)
	if errors.Is(err, sql.ErrNoRows) {
		return Project{}, ErrRegistryNotFound
	}
	if err != nil {
		return Project{}, err
	}
	p.ID = id
	if p.Kind != ProjectAgent {
		return Project{}, ErrInvalidRegistry
	}
	if err := checkNamespacesFree(ctx, tx, p.Cluster, id, names); err != nil {
		return Project{}, err
	}
	encoded, _ := json.Marshal(names)
	if _, err := tx.ExecContext(ctx, `
		UPDATE observability.observability_projects SET namespaces = $2::jsonb, updated_by = $3, updated_at = NOW() WHERE id = $1`,
		id, string(encoded), actor); err != nil {
		return Project{}, err
	}
	slug, err := lockWorkspace(ctx, tx, p.WorkspaceID)
	if err != nil {
		return Project{}, err
	}
	if err := auditWorkspace(ctx, tx, slug, "project-namespaces", actor, map[string]any{
		"cluster": p.Cluster, "project": p.Project, "namespaces": names, "previous": decodeNames(before),
	}); err != nil {
		return Project{}, err
	}
	p.Namespaces = names
	return p, tx.Commit()
}

// checkNamespacesFree refuses a namespace another agent project of the
// cluster (other than except) holds. One cluster's projects are changed one at
// a time, so two saves cannot both take the same namespace.
func checkNamespacesFree(ctx context.Context, tx *sql.Tx, cluster string, except int64, names []string) error {
	if _, err := tx.ExecContext(ctx, `SELECT pg_advisory_xact_lock(hashtext('artemis-project-ns:' || $1))`, cluster); err != nil {
		return err
	}
	taken, err := takenNamespaces(ctx, tx, cluster, except)
	if err != nil {
		return err
	}
	for _, ns := range names {
		if other, ok := taken[ns]; ok {
			return fmt.Errorf("%w: %s is in %s", ErrNamespaceTaken, ns, other)
		}
	}
	return nil
}

// takenNamespaces is, for a cluster, each namespace an agent project other
// than except holds, with that project's name.
func takenNamespaces(ctx context.Context, tx *sql.Tx, cluster string, except int64) (map[string]string, error) {
	rows, err := tx.QueryContext(ctx, `
		SELECT name, namespaces::text FROM observability.observability_projects
		WHERE cluster = $1 AND kind = $2 AND id <> $3`, cluster, ProjectAgent, except)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]string{}
	for rows.Next() {
		var name, list string
		if err := rows.Scan(&name, &list); err != nil {
			return nil, err
		}
		for _, ns := range decodeNames(list) {
			out[ns] = name
		}
	}
	return out, rows.Err()
}

// ChosenProjectNamespaces is, for a cluster, namespace → project label of
// every namespace an administrator put in one of its agent projects.
func (a *SQLAdapter) ChosenProjectNamespaces(ctx context.Context, cluster string) (map[string]string, error) {
	if err := a.ensureWorkspaces(ctx); err != nil {
		return nil, err
	}
	rows, err := a.db.QueryContext(ctx, `
		SELECT project, namespaces::text FROM observability.observability_projects
		WHERE cluster = $1 AND kind = $2 ORDER BY id`, cluster, ProjectAgent)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]string{}
	for rows.Next() {
		var project, list string
		if err := rows.Scan(&project, &list); err != nil {
			return nil, err
		}
		for _, ns := range decodeNames(list) {
			out[ns] = project
		}
	}
	return out, rows.Err()
}

// WithNamespaceLabels reads the namespaces' own project labels, for the
// mapping the controllers are sent.
func (e *Enrollment) WithNamespaceLabels(labels NamespaceProjectLabels) *Enrollment {
	e.labels = labels
	return e
}

// projectsAnswer is the mapping for a cluster, or nil when part of it cannot
// be read: the controller then keeps the one it published, rather than
// dropping namespaces to the default for a while.
func (e *Enrollment) projectsAnswer(ctx context.Context, cluster string) *ProjectMap {
	chosen, err := e.store.ChosenProjectNamespaces(ctx, cluster)
	if err != nil {
		return nil
	}
	labels := map[string]string{}
	if e.labels != nil {
		labels, err = e.labels.NamespaceProjectLabels(ctx, cluster)
		if err != nil {
			return nil
		}
	}
	m := MergeProjectMap(chosen, labels)
	return &m
}

// NamespaceProjectLabels reads the project label each namespace of a cluster
// carries, as its cluster agent reports it (artemis_cluster_namespace_pods,
// agent 0.18.16 and later).
func (s *Service) NamespaceProjectLabels(ctx context.Context, cluster string) (map[string]string, error) {
	labels, err := s.allNamespaceProjectLabels(ctx)
	if err != nil {
		return nil, err
	}
	out := labels[cluster]
	if out == nil {
		out = map[string]string{}
	}
	return out, nil
}

func (s *Service) allNamespaceProjectLabels(ctx context.Context) (map[string]map[string]string, error) {
	const key = "namespace-project-labels"
	if value, ok := s.cached(key); ok {
		return value.(map[string]map[string]string), nil
	}
	// When a namespace's label changed, both values are reported for a
	// while: the one seen last wins (tlast_over_time is its time).
	samples, err := s.q.Query(ctx, `max by (cluster, namespace, project) (tlast_over_time(artemis_cluster_namespace_pods{project!=""}[10m]))`, s.now())
	if err != nil {
		return nil, err
	}
	out := map[string]map[string]string{}
	seenAt := map[string]float64{}
	for _, sample := range samples {
		cluster, ns, project := sample.Labels["cluster"], sample.Labels["namespace"], sample.Labels["project"]
		if cluster == "" || !namespaceNamePattern.MatchString(ns) || !projectLabelPattern.MatchString(project) {
			continue
		}
		key := cluster + "/" + ns
		if at, ok := seenAt[key]; ok && (at > sample.Value || (at == sample.Value && out[cluster][ns] < project)) {
			continue
		}
		seenAt[key] = sample.Value
		if out[cluster] == nil {
			out[cluster] = map[string]string{}
		}
		out[cluster][ns] = project
	}
	s.remember(key, out)
	return out, nil
}
