package httpapi

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// ObservabilitySilences keeps the times when monitors tell nobody.
type ObservabilitySilences interface {
	Silences(ctx context.Context, w artemis.Workspace) ([]artemis.Silence, error)
	SaveSilence(ctx context.Context, w artemis.Workspace, s artemis.Silence, by string) (artemis.Silence, error)
	DeleteSilence(ctx context.Context, w artemis.Workspace, id int64, by string) error
}

// WithSilences adds silences.
func (h *ObservabilityHandler) WithSilences(store ObservabilitySilences) *ObservabilityHandler {
	h.silences = store
	return h
}

// showSilences lists the workspace's silences and marks the groups they cover;
// monitors are still listed when they cannot be read.
func (h *ObservabilityHandler) showSilences(r *http.Request, ws artemis.Workspace, monitors []artemis.Monitor) []artemis.Silence {
	if h.silences == nil {
		return []artemis.Silence{}
	}
	silences, err := h.silences.Silences(r.Context(), ws)
	if err != nil {
		h.logFailure(r, "silences", err)
		return []artemis.Silence{}
	}
	artemis.ShowSilences(silences, monitors, time.Now())
	return silences
}

// monitorSilence: PUT makes a silence, or replaces ?id; DELETE ?id removes it.
// Whoever may change the workspace's monitors may do both.
func (h *ObservabilityHandler) monitorSilence(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if r.Method != http.MethodPut && r.Method != http.MethodDelete {
		writeMethodNotAllowed(w, "PUT, DELETE, OPTIONS")
		return
	}
	if h.silences == nil {
		writeJSONError(w, http.StatusServiceUnavailable, observabilityUnavailable)
		return
	}
	ws, ok := h.workspaceFor(w, r, caller)
	if !ok {
		return
	}
	id, ok := requestID(w, r)
	if !ok {
		return
	}
	if !canEditMonitor(caller) {
		writeJSONError(w, http.StatusForbidden, "You cannot silence monitors")
		return
	}
	var (
		saved artemis.Silence
		err   error
	)
	if r.Method == http.MethodDelete {
		err = h.silences.DeleteSilence(r.Context(), ws, id, caller.username)
	} else {
		var in artemis.Silence
		if json.NewDecoder(io.LimitReader(r.Body, 16<<10)).Decode(&in) != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		in.ID = id
		saved, err = h.silences.SaveSilence(r.Context(), ws, in, caller.username)
	}
	switch {
	case errors.Is(err, artemis.ErrInvalidSilence):
		writeJSONError(w, http.StatusBadRequest, artemis.SilenceReason(err))
	case errors.Is(err, artemis.ErrSilenceNotFound):
		writeJSONError(w, http.StatusNotFound, "This silence no longer exists")
	case err != nil:
		h.logFailure(r, "silence", err)
		writeJSONError(w, http.StatusInternalServerError, "The silence could not be saved")
	case r.Method == http.MethodDelete:
		writeJSON(w, r, http.StatusOK, map[string]any{"deleted": true})
	default:
		writeJSON(w, r, http.StatusOK, map[string]any{"silence": saved})
	}
}
