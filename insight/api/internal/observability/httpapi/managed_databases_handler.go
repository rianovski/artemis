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

// ObservabilityManagedDatabases is the databases monitored from a form
// (phase 17.3d); artemis.SQLAdapter.
type ObservabilityManagedDatabases interface {
	ManagedDatabases(ctx context.Context) ([]artemis.ManagedDatabase, error)
	AddManagedDatabase(ctx context.Context, in artemis.ManagedDatabaseInput, by string) (artemis.ManagedDatabase, error)
	UpdateManagedDatabase(ctx context.Context, id int64, in artemis.ManagedDatabaseInput, by string) (artemis.ManagedDatabase, bool, error)
	DeleteManagedDatabase(ctx context.Context, id int64, by string) (bool, error)
}

// WithManagedDatabases lets administrators add databases to monitor.
func (h *ConsoleObservabilityHandler) WithManagedDatabases(store ObservabilityManagedDatabases) *ConsoleObservabilityHandler {
	h.databases = store
	return h
}

// managedDatabases:
//
//	GET    managed-databases        the list, with each one's last status (never a password)
//	POST   managed-databases        {cluster, project, name, engine, host, port, database, tls, mode, username, password}
//	PUT    managed-databases?id=    the same body; an empty password keeps the saved one (same user, same agent key)
//	DELETE managed-databases?id=
//
// Administrators only (observability:admin). The password is sealed to the
// cluster's agent key before it is stored and is never sent back.
func (h *ConsoleObservabilityHandler) managedDatabases(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators manage monitored databases")
		return
	}
	if h.databases == nil {
		writeJSONError(w, http.StatusServiceUnavailable, "Databases cannot be managed here")
		return
	}
	switch r.Method {
	case http.MethodGet:
		list, err := h.databases.ManagedDatabases(r.Context())
		if err != nil {
			h.logFailure(r, "managed databases", err)
			writeJSONError(w, http.StatusInternalServerError, "The databases could not be read")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"databases": list})
	case http.MethodPut:
		id, err := strconv.ParseInt(r.URL.Query().Get("id"), 10, 64)
		if err != nil || id <= 0 {
			writeJSONError(w, http.StatusBadRequest, "id is required")
			return
		}
		var in artemis.ManagedDatabaseInput
		if json.NewDecoder(io.LimitReader(r.Body, 16<<10)).Decode(&in) != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		if !h.canOpen(r, caller, artemis.Workspace{Cluster: in.Cluster, Project: in.Project}) {
			writeJSONError(w, http.StatusBadRequest, "unknown workspace")
			return
		}
		err = in.ValidEdit()
		var saved artemis.ManagedDatabase
		found := true
		if err == nil {
			saved, found, err = h.databases.UpdateManagedDatabase(r.Context(), id, in, caller.username)
		}
		in.Password = ""
		switch {
		case err == nil && !found:
			writeJSONError(w, http.StatusNotFound, "not found")
		case err == nil:
			writeJSON(w, r, http.StatusOK, saved)
		case errors.Is(err, artemis.ErrInvalidDatabase):
			writeJSONError(w, http.StatusBadRequest, strings.TrimPrefix(err.Error(), artemis.ErrInvalidDatabase.Error()+": "))
		default:
			h.logFailure(r, "managed database update", err)
			writeJSONError(w, http.StatusInternalServerError, "It could not be saved")
		}
	case http.MethodPost:
		var in artemis.ManagedDatabaseInput
		if json.NewDecoder(io.LimitReader(r.Body, 16<<10)).Decode(&in) != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		if !h.canOpen(r, caller, artemis.Workspace{Cluster: in.Cluster, Project: in.Project}) {
			writeJSONError(w, http.StatusBadRequest, "unknown workspace")
			return
		}
		err := in.Valid()
		var saved artemis.ManagedDatabase
		if err == nil {
			saved, err = h.databases.AddManagedDatabase(r.Context(), in, caller.username)
		}
		in.Password = ""
		switch {
		case err == nil:
			writeJSON(w, r, http.StatusCreated, saved)
		case errors.Is(err, artemis.ErrInvalidDatabase):
			writeJSONError(w, http.StatusBadRequest, strings.TrimPrefix(err.Error(), artemis.ErrInvalidDatabase.Error()+": "))
		default:
			h.logFailure(r, "managed database save", err)
			writeJSONError(w, http.StatusInternalServerError, "It could not be saved")
		}
	case http.MethodDelete:
		id, err := strconv.ParseInt(r.URL.Query().Get("id"), 10, 64)
		if err != nil || id <= 0 {
			writeJSONError(w, http.StatusBadRequest, "id is required")
			return
		}
		gone, err := h.databases.DeleteManagedDatabase(r.Context(), id, caller.username)
		switch {
		case err != nil:
			h.logFailure(r, "managed database delete", err)
			writeJSONError(w, http.StatusInternalServerError, "It could not be removed")
		case !gone:
			writeJSONError(w, http.StatusNotFound, "not found")
		default:
			w.WriteHeader(http.StatusNoContent)
		}
	default:
		writeMethodNotAllowed(w, "GET, POST, PUT, DELETE, OPTIONS")
	}
}
