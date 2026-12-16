package httpapi

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strings"

	"artemis-insight/internal/observability/artemis"
)

// ObservabilityNotify is what Monitors › Notifications reads and saves;
// artemis.SQLAdapter is the real one.
type ObservabilityNotify interface {
	NotifySettings(ctx context.Context) (artemis.NotifySettings, error)
	SetNotifyEnabled(ctx context.Context, enabled bool, by string) (artemis.NotifySettings, error)
	NotifyRoutes(ctx context.Context) ([]artemis.NotifyRoute, error)
	SaveNotifyRoute(ctx context.Context, route artemis.NotifyRoute, by string) error
	DeleteNotifyRoute(ctx context.Context, team, by string) error
	NotifyTeams(ctx context.Context) ([]string, error)
	NotifyOutbox(ctx context.Context, limit int) ([]artemis.NotifyOutboxRow, error)
}

// WithNotify adds monitor notifications. serverEnabled reports the
// server-side lock (artemis.NotifyServerEnabled) and is shown, never changed, here.
func (h *ConsoleObservabilityHandler) WithNotify(store ObservabilityNotify, serverEnabled func() bool) *ConsoleObservabilityHandler {
	h.notify, h.notifyServerOn = store, serverEnabled
	return h
}

func (h *ConsoleObservabilityHandler) notifyAdmin(w http.ResponseWriter, caller observabilityCaller) bool {
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators manage notifications")
		return false
	}
	if h.notify == nil {
		writeJSONError(w, http.StatusServiceUnavailable, "Notifications are unavailable")
		return false
	}
	return true
}

// notifyElsewhere answers an administrator's read on a server that is not the
// control plane (module.go wires notifications only there): 200 and
// control_plane false, as agent-clusters does, so Monitors says where
// notifications live instead of showing a failure. A change still answers 503.
func (h *ConsoleObservabilityHandler) notifyElsewhere(w http.ResponseWriter, r *http.Request, caller observabilityCaller, empty map[string]any) bool {
	if h.notify != nil || !caller.admin || r.Method != http.MethodGet {
		return false
	}
	empty["control_plane"] = false
	writeJSON(w, r, http.StatusOK, empty)
	return true
}

type notifyState struct {
	artemis.NotifySettings
	// ServerEnabled is the server-side lock; sending needs it and Enabled.
	ServerEnabled bool                  `json:"server_enabled"`
	Routes        []artemis.NotifyRoute `json:"routes"`
	Teams         []string              `json:"teams"`
}

func (h *ConsoleObservabilityHandler) notifyServer() bool {
	return h.notifyServerOn != nil && h.notifyServerOn()
}

// notifySettings: GET the switch, the server-side lock (as a boolean) and the
// routes; PUT {enabled, confirm} flips the switch. Turning it on needs confirm.
func (h *ConsoleObservabilityHandler) notifySettings(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if h.notifyElsewhere(w, r, caller, map[string]any{"enabled": false, "revision": 0, "updated_by": "", "updated_at": nil, "server_enabled": false, "routes": []artemis.NotifyRoute{}, "teams": []string{}}) {
		return
	}
	if !h.notifyAdmin(w, caller) {
		return
	}
	read := func() (notifyState, error) {
		settings, err := h.notify.NotifySettings(r.Context())
		if err != nil {
			return notifyState{}, err
		}
		routes, err := h.notify.NotifyRoutes(r.Context())
		if err != nil {
			return notifyState{}, err
		}
		teams, err := h.notify.NotifyTeams(r.Context())
		if err != nil {
			return notifyState{}, err
		}
		return notifyState{NotifySettings: settings, ServerEnabled: h.notifyServer(), Routes: routes, Teams: teams}, nil
	}
	switch r.Method {
	case http.MethodGet:
		state, err := read()
		if err != nil {
			h.logFailure(r, "notify settings", err)
			writeJSONError(w, http.StatusInternalServerError, "Notification settings could not be read")
			return
		}
		writeJSON(w, r, http.StatusOK, state)
	case http.MethodPut:
		var body struct {
			Enabled bool `json:"enabled"`
			Confirm bool `json:"confirm"`
		}
		if err := json.NewDecoder(io.LimitReader(r.Body, 1<<10)).Decode(&body); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		if body.Enabled && !body.Confirm {
			writeJSONError(w, http.StatusBadRequest, "Turning notifications on needs an explicit confirmation")
			return
		}
		if _, err := h.notify.SetNotifyEnabled(r.Context(), body.Enabled, caller.username); err != nil {
			h.logFailure(r, "notify switch", err)
			writeJSONError(w, http.StatusInternalServerError, "The setting could not be saved")
			return
		}
		state, err := read()
		if err != nil {
			h.logFailure(r, "notify settings", err)
			writeJSONError(w, http.StatusInternalServerError, "Notification settings could not be read")
			return
		}
		writeJSON(w, r, http.StatusOK, state)
	default:
		writeMethodNotAllowed(w, "GET, PUT, OPTIONS")
	}
}

// notifyRoutes: PUT {team_id, chat_id, dm_critical} saves a team's route; an
// empty chat_id removes it.
func (h *ConsoleObservabilityHandler) notifyRoutes(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if !h.notifyAdmin(w, caller) {
		return
	}
	if r.Method != http.MethodPut {
		writeMethodNotAllowed(w, "PUT, OPTIONS")
		return
	}
	var route artemis.NotifyRoute
	if err := json.NewDecoder(io.LimitReader(r.Body, 4<<10)).Decode(&route); err != nil {
		writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
		return
	}
	var err error
	if strings.TrimSpace(route.ChatID) == "" {
		if strings.TrimSpace(route.TeamID) == "" {
			writeJSONError(w, http.StatusBadRequest, "choose a team")
			return
		}
		err = h.notify.DeleteNotifyRoute(r.Context(), route.TeamID, caller.username)
	} else {
		err = h.notify.SaveNotifyRoute(r.Context(), route, caller.username)
	}
	switch {
	case err == nil:
		routes, listErr := h.notify.NotifyRoutes(r.Context())
		if listErr != nil {
			h.logFailure(r, "notify routes", listErr)
			writeJSONError(w, http.StatusInternalServerError, "Routes could not be read")
			return
		}
		writeJSON(w, r, http.StatusOK, map[string]any{"routes": routes})
	case errors.Is(err, artemis.ErrInvalidNotifyRoute):
		writeJSONError(w, http.StatusBadRequest, strings.TrimPrefix(err.Error(), artemis.ErrInvalidNotifyRoute.Error()+": "))
	default:
		h.logFailure(r, "notify route save", err)
		writeJSONError(w, http.StatusInternalServerError, "The route could not be saved")
	}
}

// notifyOutbox: GET the newest 100 messages, held ones included.
func (h *ConsoleObservabilityHandler) notifyOutbox(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if h.notifyElsewhere(w, r, caller, map[string]any{"messages": []any{}}) {
		return
	}
	if !h.notifyAdmin(w, caller) {
		return
	}
	if r.Method != http.MethodGet {
		writeMethodNotAllowed(w, "GET, OPTIONS")
		return
	}
	rows, err := h.notify.NotifyOutbox(r.Context(), 100)
	if err != nil {
		h.logFailure(r, "notify outbox", err)
		writeJSONError(w, http.StatusInternalServerError, "The outbox could not be read")
		return
	}
	writeJSON(w, r, http.StatusOK, map[string]any{"messages": rows})
}
