package httpapi

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"strconv"
	"strings"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// ObservabilityRegistry keeps the workspaces administrators create and the
// projects inside them (docs/OBSERVABILITY_WORKSPACES_PLAN.md);
// artemis.SQLAdapter is the real one.
type ObservabilityRegistry interface {
	Projects(ctx context.Context) ([]artemis.ProjectRef, error)
	Registry(ctx context.Context) ([]artemis.RegisteredWorkspace, error)
	CreateWorkspace(ctx context.Context, name, slug, actor string) (artemis.RegisteredWorkspace, error)
	RenameWorkspace(ctx context.Context, id int64, name, actor string) error
	DeleteWorkspace(ctx context.Context, id int64, actor string) error
	CreateProject(ctx context.Context, in artemis.ProjectInput, actor string) (artemis.Project, error)
	UpdateProject(ctx context.Context, id, workspaceID int64, name, actor string) error
	DeleteProject(ctx context.Context, id int64, actor string) error
	MergeAppProject(ctx context.Context, sourceID, targetID int64, actor string) error
	SplitApp(ctx context.Context, clusterID int64, appKind, name, actor string) (artemis.Project, error)
	SetWorkspaceTeam(ctx context.Context, workspaceID int64, teamID string, allowed bool, actor string) error
	CreateAppKey(ctx context.Context, projectID int64, appKind string, grace time.Duration, actor string) (string, artemis.AppKey, error)
	RevokeAppKey(ctx context.Context, id int64, actor string) error
	SetProjectOrigins(ctx context.Context, projectID int64, origins []string, actor string) error
	SetProjectNamespaces(ctx context.Context, projectID int64, namespaces []string, actor string) (artemis.Project, error)
	SetMobileSettings(ctx context.Context, projectID int64, settings artemis.MobileSettings, actor string) error
	HubAppsStatus(ctx context.Context) (artemis.HubAppsState, error)
}

type registryKeyRequest struct {
	ProjectID int64 `json:"project_id"`
	// GraceHours is how long the project's current keys keep working (default 7 days).
	GraceHours *int64 `json:"grace_hours"`
	// Kind is the app the key is for ("web" or "mobile"): needed on a cluster project.
	Kind string `json:"kind"`
}

type registryOriginsRequest struct {
	ID      int64    `json:"id"`
	Origins []string `json:"origins"`
}

type registryNamespacesRequest struct {
	ID         int64    `json:"id"`
	Namespaces []string `json:"namespaces"`
}

type registrySettingsRequest struct {
	ID       int64                  `json:"id"`
	Settings artemis.MobileSettings `json:"settings"`
}

type registryWorkspaceRequest struct {
	ID   int64  `json:"id"`
	Name string `json:"name"`
	Slug string `json:"slug"`
}

type registryProjectRequest struct {
	ID int64 `json:"id"`
	artemis.ProjectInput
}

type registrySplitRequest struct {
	ID   int64  `json:"id"`
	Name string `json:"name"`
	// Kind is the app to take out: "web" (the default) or "mobile".
	Kind string `json:"kind"`
}

type registryMergeRequest struct {
	ID   int64 `json:"id"`
	Into int64 `json:"into"`
}

type registryTeamRequest struct {
	WorkspaceID int64  `json:"workspace_id"`
	TeamID      string `json:"team_id"`
	Allowed     bool   `json:"allowed"`
}

func (h *ConsoleObservabilityHandler) registryRoute(w http.ResponseWriter, r *http.Request, caller observabilityCaller, sub string) {
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators manage Observability workspaces")
		return
	}
	if h.registry == nil {
		writeJSONError(w, http.StatusServiceUnavailable, "Observability workspaces are unavailable")
		return
	}
	var err error
	var newKey string
	switch {
	case sub == "registry" && r.Method == http.MethodGet:
		h.writeRegistry(w, r, "")
		return
	case sub == "registry-app-key" && r.Method == http.MethodPost:
		var body registryKeyRequest
		if !decodeRegistry(w, r, &body) {
			return
		}
		grace := artemis.AppKeyGraceDefault
		if body.GraceHours != nil {
			grace = time.Duration(*body.GraceHours) * time.Hour
		}
		newKey, _, err = h.registry.CreateAppKey(r.Context(), body.ProjectID, body.Kind, grace, caller.username)
	case sub == "registry-app-key" && r.Method == http.MethodDelete:
		err = h.registry.RevokeAppKey(r.Context(), registryID(r), caller.username)
	case sub == "registry-origins" && r.Method == http.MethodPut:
		var body registryOriginsRequest
		if !decodeRegistry(w, r, &body) {
			return
		}
		err = h.registry.SetProjectOrigins(r.Context(), body.ID, body.Origins, caller.username)
	case sub == "registry-project-namespaces" && r.Method == http.MethodPut:
		var body registryNamespacesRequest
		if !decodeRegistry(w, r, &body) {
			return
		}
		_, err = h.registry.SetProjectNamespaces(r.Context(), body.ID, body.Namespaces, caller.username)
	case sub == "registry-mobile-settings" && r.Method == http.MethodPut:
		var body registrySettingsRequest
		if !decodeRegistry(w, r, &body) {
			return
		}
		err = h.registry.SetMobileSettings(r.Context(), body.ID, body.Settings, caller.username)
	case sub == "registry-workspace" && (r.Method == http.MethodPost || r.Method == http.MethodPut):
		var body registryWorkspaceRequest
		if !decodeRegistry(w, r, &body) {
			return
		}
		if r.Method == http.MethodPost {
			_, err = h.registry.CreateWorkspace(r.Context(), body.Name, body.Slug, caller.username)
		} else {
			err = h.registry.RenameWorkspace(r.Context(), body.ID, body.Name, caller.username)
		}
	case sub == "registry-workspace" && r.Method == http.MethodDelete:
		err = h.registry.DeleteWorkspace(r.Context(), registryID(r), caller.username)
	case sub == "registry-project" && (r.Method == http.MethodPost || r.Method == http.MethodPut):
		var body registryProjectRequest
		if !decodeRegistry(w, r, &body) {
			return
		}
		if r.Method == http.MethodPost {
			_, err = h.registry.CreateProject(r.Context(), body.ProjectInput, caller.username)
		} else {
			err = h.registry.UpdateProject(r.Context(), body.ID, body.WorkspaceID, body.Name, caller.username)
		}
	case sub == "registry-project" && r.Method == http.MethodDelete:
		err = h.registry.DeleteProject(r.Context(), registryID(r), caller.username)
	case sub == "registry-project-merge" && r.Method == http.MethodPost:
		var body registryMergeRequest
		if !decodeRegistry(w, r, &body) {
			return
		}
		err = h.registry.MergeAppProject(r.Context(), body.ID, body.Into, caller.username)
	case sub == "registry-project-split" && r.Method == http.MethodPost:
		var body registrySplitRequest
		if !decodeRegistry(w, r, &body) {
			return
		}
		if body.Kind == "" {
			body.Kind = artemis.ProjectWeb
		}
		_, err = h.registry.SplitApp(r.Context(), body.ID, body.Kind, body.Name, caller.username)
	case sub == "registry-team" && r.Method == http.MethodPut:
		var body registryTeamRequest
		if !decodeRegistry(w, r, &body) {
			return
		}
		err = h.registry.SetWorkspaceTeam(r.Context(), body.WorkspaceID, body.TeamID, body.Allowed, caller.username)
	case sub == "registry" || sub == "registry-workspace" || sub == "registry-project" || sub == "registry-team" || sub == "registry-app-key" || sub == "registry-origins" || sub == "registry-mobile-settings" || sub == "registry-project-merge" || sub == "registry-project-split" || sub == "registry-project-namespaces":
		writeMethodNotAllowed(w, "GET, POST, PUT, DELETE, OPTIONS")
		return
	default:
		writeJSONError(w, http.StatusNotFound, "not found")
		return
	}
	switch {
	case errors.Is(err, artemis.ErrNamespaceTaken):
		writeJSONError(w, http.StatusConflict, "A namespace belongs to another application of this cluster ("+strings.TrimPrefix(err.Error(), artemis.ErrNamespaceTaken.Error()+": ")+")")
		return
	case errors.Is(err, artemis.ErrInvalidRegistry):
		writeJSONError(w, http.StatusBadRequest, "Check the name, the kind, the cluster/project and the site addresses")
		return
	case errors.Is(err, artemis.ErrRegistryNotFound):
		writeJSONError(w, http.StatusNotFound, "Workspace or application not found")
		return
	case errors.Is(err, artemis.ErrRegistryConflict):
		writeJSONError(w, http.StatusConflict, "That name or cluster/project is already used, or the workspace still has applications")
		return
	case err != nil:
		h.logFailure(r, "registry "+sub, err)
		writeJSONError(w, http.StatusInternalServerError, "Observability workspaces could not be saved")
		return
	}
	slog.Default().InfoContext(r.Context(), "observability: registry changed", slog.String("route", sub),
		slog.String("method", r.Method), slog.String("by", caller.username))
	h.writeRegistry(w, r, newKey)
}

// writeRegistry answers every workspace with its projects and teams, the
// reporting pairs no project holds yet and whether the hub has the app list.
// key is a key just made: the only answer that carries one.
func (h *ConsoleObservabilityHandler) writeRegistry(w http.ResponseWriter, r *http.Request, key string) {
	workspaces, err := h.registry.Registry(r.Context())
	if err != nil {
		h.logFailure(r, "registry", err)
		writeJSONError(w, http.StatusInternalServerError, "Observability workspaces could not be read")
		return
	}
	registered := map[string]bool{}
	for _, ws := range workspaces {
		for _, p := range ws.Projects {
			registered[p.Pair().Key()] = true
		}
	}
	unassigned := []artemis.WorkspaceSummary{}
	if h.metrics != nil {
		discovered, err := h.metrics.Workspaces(r.Context())
		if err != nil {
			// The registry is still worth showing; unassigned pairs are a hint.
			h.logFailure(r, "workspaces for the registry", err)
		}
		removed := h.removedClusters(r)
		for _, summary := range discovered {
			if !registered[summary.Key()] && !removed[summary.Cluster] {
				summary.Reporting = true
				unassigned = append(unassigned, summary)
			}
		}
	}
	answer := map[string]any{"workspaces": workspaces, "unassigned": unassigned, "kinds": artemis.ProjectKinds, "vitals": artemis.MobileVitalDefs(),
		"cluster_namespaces": h.registryNamespaces(r)}
	if hub, err := h.registry.HubAppsStatus(r.Context()); err != nil {
		h.logFailure(r, "hub app status", err)
	} else {
		answer["hub_apps"] = hub
	}
	if key != "" {
		answer["key"] = key
		w.Header().Set("Cache-Control", "no-store")
	}
	writeJSON(w, r, http.StatusOK, answer)
}

func decodeRegistry(w http.ResponseWriter, r *http.Request, into any) bool {
	if err := json.NewDecoder(io.LimitReader(r.Body, 16<<10)).Decode(into); err != nil {
		writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
		return false
	}
	return true
}

func registryID(r *http.Request) int64 {
	id, _ := strconv.ParseInt(r.URL.Query().Get("id"), 10, 64)
	return id
}

// registryNamespaces is, per cluster whose agents report, the namespaces they
// see with each one's own project label: the clusters a new project can be
// made on and what an agent project's namespaces are chosen from. A failed
// read answers none.
func (h *ConsoleObservabilityHandler) registryNamespaces(r *http.Request) map[string][]artemis.ReportedNamespace {
	out := map[string][]artemis.ReportedNamespace{}
	reader, ok := h.metrics.(clusterNamespaceReader)
	if !ok {
		return out
	}
	seen, err := reader.ClusterNamespaces(r.Context())
	if err != nil {
		h.logFailure(r, "cluster namespaces for the registry", err)
		return out
	}
	removed := h.removedClusters(r)
	for cluster, list := range seen {
		if len(list) > 0 && !removed[cluster] {
			out[cluster] = list
		}
	}
	return out
}
