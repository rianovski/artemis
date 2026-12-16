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

// ObservabilitySynthetics is the managed check list (phase 17.1b) and the
// connected Gatus (17.1c).
type ObservabilitySynthetics interface {
	SyntheticChecksState(ctx context.Context) (artemis.SyntheticChecksState, error)
	AddSyntheticCheck(ctx context.Context, c artemis.SyntheticCheck, by string) (artemis.SyntheticCheck, error)
	UpdateSyntheticCheck(ctx context.Context, id int64, c artemis.SyntheticCheck, by string) (artemis.SyntheticCheck, bool, error)
	DeleteSyntheticCheck(ctx context.Context, id int64, by string) (bool, error)
	AddGatusSource(ctx context.Context, in artemis.GatusSourceInput, by string) (artemis.GatusSource, error)
	DeleteGatusSource(ctx context.Context, id int64, by string) (bool, error)
}

// WithSynthetics lets administrators add checks and connect a Gatus; targets
// pass policy.
func (h *ConsoleObservabilityHandler) WithSynthetics(store ObservabilitySynthetics, policy artemis.TargetPolicy) *ConsoleObservabilityHandler {
	h.synthetics, h.targetPolicy = store, policy
	return h
}

// syntheticChecks:
//
//	GET    synthetic-checks            the list, its revision and what the hub applied, and the connected Gatus
//	POST   synthetic-checks            {cluster, project, name, url, interval_seconds, max_response_ms, status_below, cert_min_days}
//	PUT    synthetic-checks?id=        the same body; the workspace stays
//	DELETE synthetic-checks?id=
//	POST   synthetic-checks/gatus      {name, url, token, cluster, project, groups}
//	DELETE synthetic-checks/gatus?id=
//
// Administrators only (observability:admin).
func (h *ConsoleObservabilityHandler) syntheticChecks(w http.ResponseWriter, r *http.Request, caller observabilityCaller, sub string) {
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators manage uptime checks")
		return
	}
	if h.synthetics == nil {
		writeJSONError(w, http.StatusServiceUnavailable, "Uptime checks cannot be managed here")
		return
	}
	gatus := sub == "synthetic-checks/gatus"
	switch {
	case r.Method == http.MethodGet && !gatus:
		state, err := h.synthetics.SyntheticChecksState(r.Context())
		if err != nil {
			h.logFailure(r, "synthetic checks", err)
			writeJSONError(w, http.StatusInternalServerError, "The checks could not be read")
			return
		}
		writeJSON(w, r, http.StatusOK, state)
	case r.Method == http.MethodPost:
		body := io.LimitReader(r.Body, 16<<10)
		var err error
		var saved any
		if gatus {
			var in artemis.GatusSourceInput
			if json.NewDecoder(body).Decode(&in) != nil {
				writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
				return
			}
			if !h.canOpen(r, caller, artemis.Workspace{Cluster: in.Cluster, Project: in.Project}) {
				writeJSONError(w, http.StatusBadRequest, "unknown workspace")
				return
			}
			if err = in.Valid(h.targetPolicy); err == nil {
				saved, err = h.synthetics.AddGatusSource(r.Context(), in, caller.username)
			}
		} else {
			var c artemis.SyntheticCheck
			if json.NewDecoder(body).Decode(&c) != nil {
				writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
				return
			}
			c.ID = 0
			if !h.canOpen(r, caller, artemis.Workspace{Cluster: c.Cluster, Project: c.Project}) {
				writeJSONError(w, http.StatusBadRequest, "unknown workspace")
				return
			}
			if err = c.Valid(h.targetPolicy); err == nil {
				saved, err = h.synthetics.AddSyntheticCheck(r.Context(), c, caller.username)
			}
		}
		switch {
		case err == nil:
			writeJSON(w, r, http.StatusCreated, saved)
		case errors.Is(err, artemis.ErrInvalidSynthetic):
			writeJSONError(w, http.StatusBadRequest, strings.TrimPrefix(err.Error(), artemis.ErrInvalidSynthetic.Error()+": "))
		default:
			h.logFailure(r, "synthetic check save", err)
			writeJSONError(w, http.StatusInternalServerError, "It could not be saved")
		}
	case r.Method == http.MethodPut && !gatus:
		id, err := strconv.ParseInt(r.URL.Query().Get("id"), 10, 64)
		if err != nil || id <= 0 {
			writeJSONError(w, http.StatusBadRequest, "id is required")
			return
		}
		var c artemis.SyntheticCheck
		if json.NewDecoder(io.LimitReader(r.Body, 16<<10)).Decode(&c) != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		c.ID = id
		if !h.canOpen(r, caller, artemis.Workspace{Cluster: c.Cluster, Project: c.Project}) {
			writeJSONError(w, http.StatusBadRequest, "unknown workspace")
			return
		}
		var saved artemis.SyntheticCheck
		found := true
		if err = c.Valid(h.targetPolicy); err == nil {
			saved, found, err = h.synthetics.UpdateSyntheticCheck(r.Context(), id, c, caller.username)
		}
		switch {
		case err == nil && !found:
			writeJSONError(w, http.StatusNotFound, "not found")
		case err == nil:
			writeJSON(w, r, http.StatusOK, saved)
		case errors.Is(err, artemis.ErrInvalidSynthetic):
			writeJSONError(w, http.StatusBadRequest, strings.TrimPrefix(err.Error(), artemis.ErrInvalidSynthetic.Error()+": "))
		default:
			h.logFailure(r, "synthetic check update", err)
			writeJSONError(w, http.StatusInternalServerError, "It could not be saved")
		}
	case r.Method == http.MethodDelete:
		id, err := strconv.ParseInt(r.URL.Query().Get("id"), 10, 64)
		if err != nil || id <= 0 {
			writeJSONError(w, http.StatusBadRequest, "id is required")
			return
		}
		var gone bool
		if gatus {
			gone, err = h.synthetics.DeleteGatusSource(r.Context(), id, caller.username)
		} else {
			gone, err = h.synthetics.DeleteSyntheticCheck(r.Context(), id, caller.username)
		}
		switch {
		case err != nil:
			h.logFailure(r, "synthetic check delete", err)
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

// canOpen says whether want is a workspace the caller may open.
func (h *ConsoleObservabilityHandler) canOpen(r *http.Request, caller observabilityCaller, want artemis.Workspace) bool {
	if h.metrics == nil {
		return false
	}
	list, err := h.visible(r, caller)
	if err != nil {
		h.logFailure(r, "workspaces", err)
		return false
	}
	for _, summary := range list {
		if summary.Workspace == want {
			return true
		}
	}
	return false
}
