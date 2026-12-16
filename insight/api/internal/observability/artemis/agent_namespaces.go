package artemis

import (
	"context"
	"encoding/json"
	"errors"
	"sort"
	"strings"
)

// An administrator chooses, per cluster, which namespaces its agents send
// data from: every namespace (the default), only the chosen ones, or every one
// but the chosen ones. The choice travels in the controller's answer with a
// revision; the controller hands it to the agents and reports which revision
// they run, so the page can say whether the cluster has applied it. The
// agent's own system list (kube-system, security agents, ...) still applies on
// top of it: choosing a system namespace here does not bring its data back.
const (
	NamespacesAll     = "all"
	NamespacesInclude = "include"
	NamespacesExclude = "exclude"

	// maxPolicyNamespaces bounds a policy; a cluster with more namespaces
	// than this is better served by the other mode.
	maxPolicyNamespaces = 500
	// maxReportedNamespaces bounds what a controller's report may store.
	maxReportedNamespaces = 2000
)

// ErrInvalidNamespacePolicy is a mode not on the list, a name Kubernetes would
// refuse, too many names, or "include" with nothing chosen (which would send
// nothing: pausing the cluster says that more honestly).
var ErrInvalidNamespacePolicy = errors.New("artemis: invalid namespace policy")

// A namespace name is a DNS label, as a cluster name is.
var namespaceNamePattern = enrollClusterPattern

// NamespacePolicy is what a cluster's agents should send data from.
type NamespacePolicy struct {
	Mode       string   `json:"mode"`
	Namespaces []string `json:"namespaces"`
	Revision   int64    `json:"revision"`
}

// ReportedNamespace is a namespace the cluster's agents see.
type ReportedNamespace struct {
	Name string `json:"name"`
	Pods int    `json:"pods"`
	// System namespaces are never sent, whatever the policy says.
	System bool `json:"system,omitempty"`
	// Project is what the namespace's own label artemis.example.com/project
	// names ("" for none); it wins over the project chosen in Manage.
	Project string `json:"project,omitempty"`
}

// NormalizeNamespacePolicy checks a policy and returns it with its names
// trimmed, de-duplicated and sorted. "all" carries no names.
func NormalizeNamespacePolicy(mode string, names []string) (string, []string, error) {
	mode = strings.TrimSpace(mode)
	switch mode {
	case NamespacesAll:
		return mode, []string{}, nil
	case NamespacesInclude, NamespacesExclude:
	default:
		return "", nil, ErrInvalidNamespacePolicy
	}
	seen := map[string]bool{}
	out := []string{}
	for _, name := range names {
		name = strings.TrimSpace(name)
		if name == "" || seen[name] {
			continue
		}
		if !namespaceNamePattern.MatchString(name) {
			return "", nil, ErrInvalidNamespacePolicy
		}
		seen[name] = true
		out = append(out, name)
	}
	if len(out) > maxPolicyNamespaces {
		return "", nil, ErrInvalidNamespacePolicy
	}
	if mode == NamespacesInclude && len(out) == 0 {
		return "", nil, ErrInvalidNamespacePolicy
	}
	if mode == NamespacesExclude && len(out) == 0 {
		mode = NamespacesAll
	}
	sort.Strings(out)
	return mode, out, nil
}

// cleanReportedNamespaces keeps the valid names a controller reported, once
// each, sorted, at most maxReportedNamespaces.
func cleanReportedNamespaces(reported []ReportedNamespace) []ReportedNamespace {
	seen := map[string]int{}
	out := []ReportedNamespace{}
	for _, ns := range reported {
		if !namespaceNamePattern.MatchString(ns.Name) {
			continue
		}
		if i, ok := seen[ns.Name]; ok {
			// A namespace whose label changed is reported twice for a while.
			if out[i].Project == "" {
				out[i].Project = ns.Project
			}
			continue
		}
		if ns.Pods < 0 {
			ns.Pods = 0
		}
		seen[ns.Name] = len(out)
		out = append(out, ns)
		if len(out) == maxReportedNamespaces {
			break
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].Name < out[j].Name })
	return out
}

// SetAgentNamespaces saves an administrator's namespace policy for a cluster
// and raises its revision, so the controller applies it on its next check-in.
// Saving the policy the cluster already has changes nothing.
func (a *SQLAdapter) SetAgentNamespaces(ctx context.Context, cluster, mode string, names []string, by string) (NamespacePolicy, error) {
	if !enrollClusterPattern.MatchString(cluster) {
		return NamespacePolicy{}, ErrInvalidEnrollCluster
	}
	mode, names, err := NormalizeNamespacePolicy(mode, names)
	if err != nil {
		return NamespacePolicy{}, err
	}
	a.ensureSchema(ctx)
	tx, err := a.db.BeginTx(ctx, nil)
	if err != nil {
		return NamespacePolicy{}, err
	}
	defer tx.Rollback()
	var state, currentMode, currentList string
	var revision int64
	if err := tx.QueryRowContext(ctx, `
		INSERT INTO observability.observability_agent_clusters (cluster) VALUES ($1)
		ON CONFLICT (cluster) DO UPDATE SET cluster = EXCLUDED.cluster
		RETURNING desired_state, namespace_mode, namespace_list::text, namespace_revision`, cluster).
		Scan(&state, &currentMode, &currentList, &revision); err != nil {
		return NamespacePolicy{}, err
	}
	if state == AgentRemoved {
		return NamespacePolicy{}, ErrInvalidAgentAction
	}
	var current []string
	_ = json.Unmarshal([]byte(currentList), &current)
	if currentMode == mode && strings.Join(current, ",") == strings.Join(names, ",") {
		return NamespacePolicy{Mode: mode, Namespaces: names, Revision: revision}, nil
	}
	encoded, err := json.Marshal(names)
	if err != nil {
		return NamespacePolicy{}, err
	}
	if err := tx.QueryRowContext(ctx, `
		UPDATE observability.observability_agent_clusters
		SET namespace_mode = $2, namespace_list = $3::jsonb, namespace_revision = namespace_revision + 1,
			changed_by = $4, changed_at = NOW()
		WHERE cluster = $1 RETURNING namespace_revision`, cluster, mode, string(encoded), by).Scan(&revision); err != nil {
		return NamespacePolicy{}, err
	}
	if err := agentAudit(ctx, tx, cluster, "namespaces", by, map[string]any{
		"mode": mode, "namespaces": names, "revision": revision,
		"previous_mode": currentMode, "previous_namespaces": current,
	}); err != nil {
		return NamespacePolicy{}, err
	}
	if err := tx.Commit(); err != nil {
		return NamespacePolicy{}, err
	}
	return NamespacePolicy{Mode: mode, Namespaces: names, Revision: revision}, nil
}

// ClusterNamespaces is, per cluster, every namespace its cluster agent saw in
// the last 10 minutes with its pod count (artemis_cluster_namespace_pods,
// agent 0.16.0 and later): the choices Manage Observability offers, including
// the namespaces the cluster's policy no longer sends. Names and counts only.
func (s *Service) ClusterNamespaces(ctx context.Context) (map[string][]ReportedNamespace, error) {
	const key = "cluster-namespaces"
	if value, ok := s.cached(key); ok {
		return value.(map[string][]ReportedNamespace), nil
	}
	samples, err := s.q.Query(ctx, `max by (cluster, namespace, system, project) (last_over_time(artemis_cluster_namespace_pods[10m]))`, s.now())
	if err != nil {
		return nil, err
	}
	byCluster := map[string][]ReportedNamespace{}
	for _, sample := range samples {
		cluster := sample.Labels["cluster"]
		if cluster == "" {
			continue
		}
		byCluster[cluster] = append(byCluster[cluster], ReportedNamespace{
			Name: sample.Labels["namespace"], Pods: int(sample.Value), System: sample.Labels["system"] == "true",
			Project: sample.Labels["project"],
		})
	}
	for cluster, list := range byCluster {
		byCluster[cluster] = cleanReportedNamespaces(list)
	}
	s.remember(key, byCluster)
	return byCluster, nil
}
