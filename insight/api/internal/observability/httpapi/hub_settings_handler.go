package httpapi

import (
	"context"
	"crypto/subtle"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"strings"
	"time"

	"artemis-insight/internal/observability/artemis"
)

// ObservabilityHubSettings is what Manage Observability › Hub reads and saves.
type ObservabilityHubSettings interface {
	HubSettings(ctx context.Context) (artemis.HubSettingsState, error)
	SetHubSettings(ctx context.Context, settings artemis.HubSettings, by string) (artemis.HubSettingsState, error)
}

// ArtemisHubControl answers the hub's controller.
type ArtemisHubControl interface {
	HubCheckIn(ctx context.Context, report artemis.HubControlReport) (artemis.HubControlAnswer, error)
}

// WithHubSettings adds the hub's settings to Manage Observability.
func (h *ConsoleObservabilityHandler) WithHubSettings(store ObservabilityHubSettings) *ConsoleObservabilityHandler {
	h.hubSettings = store
	return h
}

// hubSettingsRoute: GET the hub's settings and how far the hub got with them;
// PUT new ones. Administrators only, like the rest of the Hub tab.
func (h *ConsoleObservabilityHandler) hubSettingsRoute(w http.ResponseWriter, r *http.Request, caller observabilityCaller) {
	if !caller.admin {
		writeJSONError(w, http.StatusForbidden, "Only administrators change the hub's settings")
		return
	}
	if h.hubSettings == nil {
		writeJSONError(w, http.StatusServiceUnavailable, "Hub settings are unavailable")
		return
	}
	switch r.Method {
	case http.MethodGet:
		state, err := h.hubSettings.HubSettings(r.Context())
		if err != nil {
			h.logFailure(r, "hub settings", err)
			writeJSONError(w, http.StatusInternalServerError, "Hub settings could not be read")
			return
		}
		writeJSON(w, r, http.StatusOK, state)
	case http.MethodPut:
		var settings artemis.HubSettings
		if err := json.NewDecoder(io.LimitReader(r.Body, 8<<10)).Decode(&settings); err != nil {
			writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
			return
		}
		state, err := h.hubSettings.SetHubSettings(r.Context(), settings, caller.username)
		switch {
		case err == nil:
			writeJSON(w, r, http.StatusOK, state)
		case errors.Is(err, artemis.ErrInvalidHubSettings):
			writeJSONError(w, http.StatusBadRequest, strings.TrimPrefix(err.Error(), artemis.ErrInvalidHubSettings.Error()+": "))
		default:
			h.logFailure(r, "hub settings save", err)
			writeJSONError(w, http.StatusInternalServerError, "The settings could not be saved")
		}
	default:
		writeMethodNotAllowed(w, "GET, PUT, OPTIONS")
	}
}

// WithHubControl lets the hub's controller ask for its settings with its own
// key (ARTEMIS_HUB_CONTROL_KEY). Without a key, or with one another integration
// also holds, the route refuses every call.
func (h *ArtemisEnrollHandler) WithHubControl(store ArtemisHubControl, key string, refused ...string) *ArtemisEnrollHandler {
	key = strings.TrimSpace(key)
	for _, other := range refused {
		if key != "" && key == strings.TrimSpace(other) {
			slog.Default().Warn("the Artemis hub control key is also another integration's key; the hub control route refuses it until it has its own")
			key = ""
		}
	}
	h.hubControl, h.hubKey = store, key
	return h
}

func (h *ArtemisEnrollHandler) hubControlAnswer(w http.ResponseWriter, r *http.Request) {
	if !h.control.allow(time.Now()) {
		writeJSONError(w, http.StatusTooManyRequests, "too many requests")
		return
	}
	presented := strings.TrimSpace(r.Header.Get("X-API-Key"))
	if h.hubControl == nil || h.hubKey == "" || presented == "" || subtle.ConstantTimeCompare([]byte(presented), []byte(h.hubKey)) != 1 {
		writeJSONError(w, http.StatusForbidden, "this key has no access to the hub's settings")
		return
	}
	var report artemis.HubControlReport
	if err := json.NewDecoder(io.LimitReader(r.Body, 32<<10)).Decode(&report); err != nil {
		writeJSONError(w, http.StatusBadRequest, "invalid JSON body")
		return
	}
	answer, err := h.hubControl.HubCheckIn(r.Context(), report)
	if err != nil {
		slog.Default().ErrorContext(r.Context(), "artemis hub control failed", "cause", err.Error())
		writeJSONError(w, http.StatusServiceUnavailable, "hub control is unavailable")
		return
	}
	writeJSON(w, r, http.StatusOK, answer)
}
