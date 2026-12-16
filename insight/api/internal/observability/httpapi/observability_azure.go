package httpapi

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strconv"
	"strings"

	"artemis-insight/internal/observability/artemis"
)

// Azure per workspace (2026-12-16): administrators check the Azure resources
// a workspace monitors (Manage Observability › Setup › Azure); the Azure page
// of each of its applications lists them, for everyone who may open it. The
// store keeps a project_id (0: the whole workspace) from a few hours per
// application; the API takes 0 only.

// ObservabilityAzureSelections keeps what each application and workspace checked.
type ObservabilityAzureSelections interface {
	AzureSelection(ctx context.Context, workspaceID, projectID int64) ([]artemis.AzureCatalogItem, error)
	AzureSelectionFor(ctx context.Context, workspaceID, projectID int64) ([]artemis.AzureCatalogItem, error)
	SetAzureSelection(ctx context.Context, workspaceID, projectID int64, items []artemis.AzureCatalogItem, actor string) error
}

// ObservabilityAzureCatalog lists every Azure resource that may be checked.
type ObservabilityAzureCatalog interface {
	Catalog(ctx context.Context, refresh bool) (*artemis.AzureCatalog, error)
}

// WithAzure adds the checklist and the per-workspace Azure page; catalog nil
// (no service principal) lists nothing to check.
func (h *ConsoleObservabilityHandler) WithAzure(selections ObservabilityAzureSelections, catalog ObservabilityAzureCatalog) *ConsoleObservabilityHandler {
	h.azureSelect = selections
	h.azureCatalog = catalog
	return h
}

type azureSelectionRequest struct {
	WorkspaceID int64 `json:"workspace_id"`
	// ProjectID is the application the checks are for; 0 is every application of the workspace.
	ProjectID int64    `json:"project_id"`
	IDs       []string `json:"ids"`
}

// azureUnavailable is what the checklist answers without a principal.
const azureUnavailable = "Azure is not connected on this install"

// projectOf is the registered workspace and project of the pair (0, 0: none).
func (h *ConsoleObservabilityHandler) projectOf(r *http.Request, ws artemis.Workspace) (int64, int64, error) {
	return h.projectOfContext(r.Context(), ws)
}

func (h *ConsoleObservabilityHandler) projectOfContext(ctx context.Context, ws artemis.Workspace) (int64, int64, error) {
	if h.registry == nil {
		return 0, 0, nil
	}
	projects, err := h.registry.Projects(ctx)
	if err != nil {
		return 0, 0, err
	}
	for _, p := range projects {
		if p.Workspace == ws {
			return p.WorkspaceID, p.ProjectID, nil
		}
	}
	return 0, 0, nil
}

// azure serves a workspace's Azure page: the resources it checked, with
// their latest values, and one resource's charts.
func (h *ConsoleObservabilityHandler) azure(w http.ResponseWriter, r *http.Request, caller observabilityCaller, sub string) {
	if r.Method != http.MethodGet {
		writeMethodNotAllowed(w, "GET, OPTIONS")
		return
	}
	if h.metrics == nil || h.azureSelect == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	workspaceID, projectID, err := h.projectOf(r, ws)
	if err != nil {
		h.logFailure(r, "azure workspace", err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	selected := []artemis.AzureCatalogItem{}
	if workspaceID > 0 {
		if selected, err = h.azureSelect.AzureSelectionFor(r.Context(), workspaceID, projectID); err != nil {
			h.logFailure(r, "azure selection", err)
			writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
			return
		}
	}
	if sub == "azure" {
		if len(selected) == 0 {
			writeJSON(w, r, http.StatusOK, &artemis.Azure{Kinds: []artemis.AzureKind{}, Subscriptions: []string{}, Resources: []artemis.AzureResource{}})
			return
		}
		all, err := h.metrics.Azure(r.Context())
		if err != nil {
			h.logFailure(r, "azure", err)
			writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
			return
		}
		writeJSON(w, r, http.StatusOK, artemis.AzureFor(all, selected))
		return
	}
	id := strings.ToLower(strings.TrimSpace(r.URL.Query().Get("id")))
	checked := false
	for _, item := range selected {
		if item.ID == id {
			checked = true
			break
		}
	}
	if !checked {
		writeJSONError(w, http.StatusNotFound, "resource not found")
		return
	}
	rng, ok := artemis.ParseRange(r.URL.Query().Get("range"))
	if !ok {
		writeJSONError(w, http.StatusBadRequest, "unknown range")
		return
	}
	detail, err := h.metrics.AzureResource(r.Context(), rng, id)
	if errors.Is(err, artemis.ErrInvalidQuery) {
		writeJSONError(w, http.StatusBadRequest, "invalid resource")
		return
	}
	if err != nil {
		h.logFailure(r, "azure", err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	if detail == nil {
		writeJSONError(w, http.StatusNotFound, "No data yet: Azure publishes a resource's metrics about two minutes late")
		return
	}
	writeJSON(w, r, http.StatusOK, detail)
}

// azureSetup serves the checklist: the catalog and what an application, or a
// whole workspace, checked. GET without project_id lists the workspace's
// checks for any of its applications (the Setup card's count).
func (h *ConsoleObservabilityHandler) azureSetup(w http.ResponseWriter, r *http.Request, caller observabilityCaller, sub string) {
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators choose Azure resources")
		return
	}
	if h.azureSelect == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	if sub == "azure-catalog" {
		if r.Method != http.MethodGet {
			writeMethodNotAllowed(w, "GET, OPTIONS")
			return
		}
		if h.azureCatalog == nil {
			writeJSONError(w, http.StatusServiceUnavailable, azureUnavailable)
			return
		}
		catalog, err := h.azureCatalog.Catalog(r.Context(), r.URL.Query().Get("refresh") == "1")
		if err != nil {
			h.logFailure(r, "azure catalog", err)
			writeJSONError(w, http.StatusBadGateway, "Azure did not answer: try again in a minute")
			return
		}
		writeJSON(w, r, http.StatusOK, catalog)
		return
	}
	switch r.Method {
	case http.MethodGet:
		id, err := strconv.ParseInt(r.URL.Query().Get("workspace_id"), 10, 64)
		if err != nil || id <= 0 {
			writeJSONError(w, http.StatusBadRequest, "workspace_id is required")
			return
		}
		project := artemis.AzureAnyProject
		if raw := r.URL.Query().Get("project_id"); raw != "" {
			if project, err = strconv.ParseInt(raw, 10, 64); err != nil || project < 0 {
				writeJSONError(w, http.StatusBadRequest, "invalid project_id")
				return
			}
		}
		items, err := h.azureSelect.AzureSelection(r.Context(), id, project)
		if err != nil {
			h.logFailure(r, "azure selection", err)
			writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
			return
		}
		writeJSON(w, r, http.StatusOK, artemis.AzureSelection{WorkspaceID: id, ProjectID: project, Resources: items})
	case http.MethodPut:
		if h.azureCatalog == nil {
			writeJSONError(w, http.StatusServiceUnavailable, azureUnavailable)
			return
		}
		var body azureSelectionRequest
		if err := json.NewDecoder(io.LimitReader(r.Body, 2<<20)).Decode(&body); err != nil || body.WorkspaceID <= 0 || body.ProjectID < 0 {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		// Azure resources are chosen per workspace (project 0); an application's
		// page shows its workspace's.
		if body.ProjectID != 0 {
			writeJSONError(w, http.StatusBadRequest, "Azure resources are chosen per workspace")
			return
		}
		catalog, err := h.azureCatalog.Catalog(r.Context(), false)
		if err != nil {
			h.logFailure(r, "azure catalog", err)
			writeJSONError(w, http.StatusBadGateway, "Azure did not answer: try again in a minute")
			return
		}
		items, err := artemis.ResolveAzureSelection(catalog, body.IDs)
		if errors.Is(err, artemis.ErrAzureUnknownResource) {
			writeJSONError(w, http.StatusBadRequest, "One of the resources is no longer in Azure: reload the list")
			return
		}
		if err == nil {
			err = h.azureSelect.SetAzureSelection(r.Context(), body.WorkspaceID, body.ProjectID, items, caller.username)
		}
		if errors.Is(err, artemis.ErrInvalidQuery) {
			writeJSONError(w, http.StatusBadRequest, "Too many resources for one workspace")
			return
		}
		if err != nil {
			h.logFailure(r, "azure selection", err)
			writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
			return
		}
		answer := azureSelectionAnswer{AzureSelection: artemis.AzureSelection{WorkspaceID: body.WorkspaceID, ProjectID: body.ProjectID, Resources: items}}
		if len(items) > 0 {
			answer.Application = h.azureApplication(r, body.WorkspaceID, caller.username)
		}
		writeJSON(w, r, http.StatusOK, answer)
	default:
		writeMethodNotAllowed(w, "GET, PUT, OPTIONS")
	}
}

// azureSelectionAnswer is a saved checklist and the application its data
// shows in.
type azureSelectionAnswer struct {
	artemis.AzureSelection
	Application *artemis.Project `json:"application,omitempty"`
}

// azureApplication is the workspace's Azure application (kind azure: its menu
// is the Azure page only), made as "<workspace> Azure" the first time the
// workspace checks something, so Setup › Azure is the one place to start
// (the user, 2026-12-16). Nil when the registry cannot say; the checks are
// saved either way.
func (h *ConsoleObservabilityHandler) azureApplication(r *http.Request, workspaceID int64, actor string) *artemis.Project {
	if h.registry == nil {
		return nil
	}
	workspaces, err := h.registry.Registry(r.Context())
	if err != nil {
		h.logFailure(r, "azure application", err)
		return nil
	}
	for _, ws := range workspaces {
		if ws.ID != workspaceID {
			continue
		}
		for _, p := range ws.Projects {
			if p.Kind == artemis.ProjectAzure {
				p := p
				return &p
			}
		}
		for _, name := range []string{ws.Name + " Azure", ws.Slug + " Azure"} {
			made, err := h.registry.CreateProject(r.Context(), artemis.ProjectInput{WorkspaceID: workspaceID, Kind: artemis.ProjectAzure, Name: name}, actor)
			if err == nil {
				return &made
			}
			if !errors.Is(err, artemis.ErrRegistryConflict) {
				h.logFailure(r, "azure application", err)
				return nil
			}
		}
		return nil
	}
	return nil
}

// azureAPM reads an Azure application's APM pages (artemis.Service).
type azureAPM interface {
	AzureOverview(ctx context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, r artemis.Range) (*artemis.Overview, error)
	AzureUniversalServices(ctx context.Context, w artemis.Workspace, items []artemis.AzureCatalogItem, r artemis.Range) (*artemis.UniversalServices, error)
}

// azurePage answers an Azure application's Performance ("overview") or
// Discovered Services ("usm") page from its workspace's checked App Services.
func (h *ConsoleObservabilityHandler) azurePage(w http.ResponseWriter, r *http.Request, want artemis.Workspace, page string, rng artemis.Range) {
	reader, ok := h.metrics.(azureAPM)
	if !ok || h.azureSelect == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	items, err := h.azureItems(r, want)
	var body any
	if err == nil {
		if page == "usm" {
			body, err = reader.AzureUniversalServices(r.Context(), want, items, rng)
		} else {
			var overview *artemis.Overview
			overview, err = reader.AzureOverview(r.Context(), want, items, rng)
			if err == nil {
				h.withSiteP95(r.Context(), overview, items, rng)
			}
			body = overview
		}
	}
	if err != nil {
		h.logFailure(r, "azure "+page, err)
		writeJSONError(w, http.StatusBadGateway, observabilityUnavailable)
		return
	}
	writeJSON(w, r, http.StatusOK, body)
}

// azureItems is what an Azure application shows: its workspace's checks.
func (h *ConsoleObservabilityHandler) azureItems(r *http.Request, want artemis.Workspace) ([]artemis.AzureCatalogItem, error) {
	if h.azureSelect == nil {
		return nil, nil
	}
	workspaceID, projectID, err := h.projectOf(r, want)
	if err != nil || workspaceID <= 0 {
		return nil, err
	}
	return h.azureSelect.AzureSelectionFor(r.Context(), workspaceID, projectID)
}

// noteAzureScope tells the metric pages (explorer, inventory, dashboards)
// what an Azure application reads before they run.
func (h *ConsoleObservabilityHandler) noteAzureScope(r *http.Request, want artemis.Workspace) {
	if want.Cluster != artemis.ProjectAzure {
		return
	}
	items, err := h.azureItems(r, want)
	if err != nil {
		h.logFailure(r, "azure scope", err)
		return
	}
	artemis.SetAzureScope(want, items)
}
